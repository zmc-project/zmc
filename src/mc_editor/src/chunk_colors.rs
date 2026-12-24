//! Кольори репліки до повного розбору (SPEC instant-open FO-7.5). Повний
//! розбір великого файла триває секунди, а редактор стає на екран, щойно в
//! нього текст і перенос. Поки розбору нема, кольори дає шматок тексту
//! **самої репліки** навколо видимого, по 64 КіБ перед ним і за ним:
//! тимчасовий буфер Zed із тією самою мовою й вкладеннями. Шматок малий, тож
//! розбирається синхронно, і кольори є в тому самому кадрі, а запас за
//! видимим — щоб гортання не розбирало його щокадру.
//! Діапазони кольорів лягають на репліку текстовими підсвітками без
//! перекладу: текст той самий.
//!
//! Правки репліки в межах шматка переносяться в його буфер, і Zed розбирає
//! їх наростанням; шматок будується наново лише на вихід видимого за його
//! межі. Повний розбір готовий — підсвітки шматка знімає наступна дія людини
//! (`chunk_colors_settle`), а не вони самі: екран міняється лише разом із
//! дією.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;

use gpui::{AppContext as _, Context, Entity};
use language::Buffer;

use crate::{McEditor, offsets, syntax};

/// Скільки тексту перед видимим бере шматок: досить, щоб розбір дійшов до
/// видимого з правильним станом (рядки, коментарі, що почались вище).
const BEFORE: usize = 64 << 10;

/// Скільки тексту за видимим бере шматок: наступний потрібен через десятки
/// екранів.
const AFTER: usize = 64 << 10;

/// Скільки тексту розфарбовано за краями видимого: кілька екранів. Кадри, що
/// гортають у цих межах, підсвіток не міняють.
const PAINT_AROUND: usize = 8 << 10;

/// Скільки чекати розбору шматка в потоці інтерфейсу: довше — кольори
/// прийдуть наступним кадром.
const SYNC_PARSE: Duration = Duration::from_millis(200);

/// Шматок репліки з власним розбором.
pub(crate) struct ChunkColors {
    buffer: Entity<Buffer>,
    /// Байти репліки, які він повторює.
    range: Range<usize>,
    /// Версія репліки, до якої перенесено правки.
    version: clock::Global,
    /// Версія шматка й байти в ньому, кольори яких лежать на редакторі:
    /// розфарбовується лише видиме із запасом, решта шматка — для стану розбору.
    painted: Option<(clock::Global, Range<usize>)>,
    /// Ключі підсвіток (`HighlightKey::HighlightsTreeView`) на редакторі.
    keys: Vec<usize>,
}

impl McEditor {
    /// Кольори шматка навколо видимого, поки репліка не розібрана. Кличе
    /// той, хто бачить зміни редактора (прокрутка, правка, підміна).
    pub fn chunk_colors<T: 'static>(&self, cx: &mut Context<T>) {
        let Some(buffer) = self.buffer(cx) else { return };
        if self.chunk_language(&buffer, cx).is_none() {
            return;
        }
        if !self.chunk_follow(&buffer, cx) {
            self.chunk_drop(cx);
        }
        let (start, end) = self.visible_offsets(cx);
        let covered = self.chunk.borrow().as_ref().is_some_and(|chunk| chunk.range.start <= start && end <= chunk.range.end);
        if !covered {
            self.chunk_build(&buffer, start, end, cx);
        }
        self.chunk_paint(start..end, cx);
    }

    /// Дія людини: репліку вже розібрано — підсвітки шматка геть, кольори
    /// дає повний розбір.
    pub fn chunk_colors_settle<T: 'static>(&self, cx: &mut Context<T>) {
        let parsed = self.buffer(cx).is_some_and(|buffer| self.chunk_language(&buffer, cx).is_none());
        if parsed && self.chunk.borrow().is_some() {
            self.chunk_drop(cx);
        }
    }

    /// Мова шматка: буфер, що ще розбирається (FO-7.5), чи файл понад поріг,
    /// який повного розбору не має зовсім (FO-10.4). `None` — кольори дає
    /// повний розбір чи їх нема.
    fn chunk_language<T: 'static>(&self, buffer: &Entity<Buffer>, cx: &mut Context<T>) -> Option<std::sync::Arc<language::Language>> {
        match buffer.read(cx).language().cloned() {
            Some(language) => syntax::awaits_parse(buffer, cx).then_some(language),
            None => syntax::chunk_language(buffer, cx),
        }
    }

    /// Байти репліки від початку першого видимого рядка до кінця видимого; у
    /// русі — ще й усе, повз що екран їде.
    fn visible_offsets<T: 'static>(&self, cx: &mut Context<T>) -> (usize, usize) {
        let ((top_row, top_col), (bottom_row, bottom_col)) = self.points_in_motion(cx);
        let start = self.line_offset(top_row, cx) + top_col as usize;
        let end = self.line_offset(bottom_row, cx) + bottom_col as usize;
        (start, end.max(start))
    }

    /// Правки репліки — у шматок. `false` — правка перетнула його межу:
    /// шматок треба будувати наново.
    fn chunk_follow<T: 'static>(&self, buffer: &Entity<Buffer>, cx: &mut Context<T>) -> bool {
        let mut slot = self.chunk.borrow_mut();
        let Some(chunk) = slot.as_mut() else { return true };
        let snapshot = buffer.read(cx).snapshot();
        if snapshot.version() == &chunk.version {
            return true;
        }
        // Межі шматка й старі діапазони правок — у координатах старого тексту;
        // усі правки шматка лягають одним `edit`, теж у старих координатах.
        let (start, end) = (chunk.range.start, chunk.range.end);
        let (mut before, mut within) = (0isize, 0isize);
        let mut inside = Vec::new();
        for edit in snapshot.edits_since::<usize>(&chunk.version) {
            let delta = edit.new.len() as isize - edit.old.len() as isize;
            if edit.old.end <= start && edit.old.start < start {
                before += delta;
            } else if edit.old.start >= end && !(edit.old.is_empty() && edit.old.start == end) {
                continue;
            } else if edit.old.start >= start && edit.old.end <= end {
                let text: String = snapshot.text_for_range(edit.new.clone()).collect();
                inside.push((edit.old.start - start..edit.old.end - start, text));
                within += delta;
            } else {
                return false;
            }
        }
        if !inside.is_empty() {
            chunk.buffer.update(cx, |buffer, cx| buffer.edit(inside, None, cx));
        }
        let range = start.saturating_add_signed(before)..end.saturating_add_signed(before + within);
        chunk.range = range;
        chunk.version = snapshot.version().clone();
        true
    }

    /// Новий шматок навколо видимого `start..end`, байтами, а не цілими
    /// рядками — рядок файла в один рядок на десятки мегабайтів шматком не стає.
    fn chunk_build<T: 'static>(&self, buffer: &Entity<Buffer>, start: usize, end: usize, cx: &mut Context<T>) {
        let snapshot = buffer.read(cx).snapshot();
        let from = snapshot.clip_offset(start.saturating_sub(BEFORE), text::Bias::Right);
        let range = from..snapshot.clip_offset((end + AFTER).min(snapshot.len()), text::Bias::Left);
        let text: String = snapshot.text_for_range(range.clone()).collect();
        let language = self.chunk_language(buffer, cx);
        let registry = syntax::registry(cx);
        let chunk = cx.new(|cx| {
            let mut chunk = Buffer::local(text, cx);
            chunk.set_language_registry(registry);
            chunk.set_sync_parse_timeout(Some(SYNC_PARSE));
            chunk.set_language(language, cx);
            chunk
        });
        let keys = self.chunk.borrow_mut().take().map(|old| old.keys).unwrap_or_default();
        *self.chunk.borrow_mut() = Some(ChunkColors { buffer: chunk.clone(), range, version: snapshot.version().clone(), painted: None, keys });
        // Розбір не вклався в синхронний — кольори, коли скінчиться: редактор
        // сповіщає, і його спостерігач кличе `chunk_colors` знову.
        if !syntax::is_parsed(&chunk, cx) {
            let editor = self.editor.downgrade();
            let mut status = chunk.read(cx).parse_status();
            cx.spawn(async move |_, cx| {
                while *status.borrow() != language::ParseStatus::Idle {
                    if status.changed().await.is_err() {
                        return;
                    }
                }
                editor.update(cx, |_, cx| cx.notify()).ok();
            })
            .detach();
        }
    }

    /// Кольори видимих байтів репліки — на редактор, якщо для цієї версії шматка
    /// вони там ще не лежать.
    fn chunk_paint<T: 'static>(&self, visible: Range<usize>, cx: &mut Context<T>) {
        let mut slot = self.chunk.borrow_mut();
        let Some(chunk) = slot.as_mut() else { return };
        if !syntax::is_parsed(&chunk.buffer, cx) {
            return;
        }
        let snapshot = chunk.buffer.read(cx).snapshot();
        let within = |at: usize| at.saturating_sub(chunk.range.start).min(snapshot.len());
        let visible = within(visible.start)..within(visible.end);
        if chunk.painted.as_ref().is_some_and(|(version, painted)| version == snapshot.version() && painted.start <= visible.start && visible.end <= painted.end) {
            return;
        }
        let from = snapshot.clip_offset(visible.start.saturating_sub(PAINT_AROUND), text::Bias::Left);
        let to = snapshot.clip_offset((visible.end + PAINT_AROUND).min(snapshot.len()), text::Bias::Right);
        let mut by_id: BTreeMap<usize, Vec<Range<usize>>> = BTreeMap::new();
        let mut at = chunk.range.start + from;
        for piece in snapshot.chunks(from..to, language::LanguageAwareStyling { tree_sitter: true, diagnostics: false }) {
            let len = piece.text.len();
            if let Some(id) = piece.syntax_highlight_id {
                let ranges = by_id.entry(usize::from(id)).or_default();
                // Сусідні шматки того самого кольору — одна підсвітка.
                match ranges.last_mut() {
                    Some(last) if last.end == at => last.end = at + len,
                    _ => ranges.push(at..at + len),
                }
            }
            at += len;
        }
        let old_keys = std::mem::take(&mut chunk.keys);
        chunk.keys = by_id.keys().copied().collect();
        chunk.painted = Some((snapshot.version().clone(), from..to));
        self.editor.update(cx, |editor, cx| {
            for key in old_keys {
                editor.clear_highlights(editor::HighlightKey::HighlightsTreeView(key), cx);
            }
            let syntax = editor.style(cx).syntax.clone();
            let buffer = editor.buffer().read(cx).snapshot(cx);
            for (id, ranges) in by_id {
                let Some(style) = syntax.get(id).cloned() else { continue };
                let anchors = ranges
                    .into_iter()
                    .map(|range| {
                        let range = offsets::range(&buffer, range);
                        buffer.anchor_after(range.start)..buffer.anchor_before(range.end)
                    })
                    .collect();
                editor.highlight_text(editor::HighlightKey::HighlightsTreeView(id), anchors, style, cx);
            }
        });
    }

    /// Шматок геть разом із його підсвітками.
    fn chunk_drop<T: 'static>(&self, cx: &mut Context<T>) {
        let Some(chunk) = self.chunk.borrow_mut().take() else { return };
        self.editor.update(cx, |editor, cx| {
            for key in chunk.keys {
                editor.clear_highlights(editor::HighlightKey::HighlightsTreeView(key), cx);
            }
        });
    }
}
