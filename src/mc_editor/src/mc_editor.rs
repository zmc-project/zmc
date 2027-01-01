//! Редактор (§19 специфікації).
//!
//! Движок — `crates/editor` від Zed: rope, undo/redo, виділення, підсвітка
//! tree-sitter. Наше — хром навколо і поведінка MC. `Project` не
//! створюється (I-19.4): без нього немає ні мережевого клієнта, ні бази.

use std::path::{Path, PathBuf};

use std::{
    cell::{Cell, RefCell},
    ops::Range,
};

mod chunk_colors;
pub mod extensions;
mod line_axer;
pub mod marks;
mod offsets;
mod shown;
pub mod indent;
mod syntax;

pub use line_axer::{CONTINUATION_INDENT, LineAxer};
pub use multi_buffer::Anchor;

/// Дії редактора Zed — для пунктів меню редактора.
pub use editor::actions as zed;

use gpui::{AppContext as _, Context, Entity, HighlightStyle, Task, Window};
use mc_textfile::usertext::UserText as _;
use language::language_settings::LanguageSettings;
use multi_buffer::{MultiBufferOffset, ToOffset as _};

/// Позначки переносу видимих рядків (`McEditor::wrap_marks`).
/// Подання буфера обміну з вертикальним блоком редактора: ширина й рядки
/// (R-152). Лише ZMC читає його; решта бачить текст.
const COLUMN_MIME: &str = "application/x-zmc-column";

/// Місце блоку якорями буфера (`McEditor::block_place`).
#[derive(Clone, Debug)]
pub struct BlockPlace(Vec<(Anchor, Anchor)>);

pub struct WrapMarks {
    /// На яку частку рядка прокручено вище першого видимого.
    pub offset: f32,
    pub marks: Vec<WrapMark>,
}

/// Шви вигляду (`McEditor::chunk_seams`).
pub struct Seams {
    /// На яку частку рядка прокручено вище першого видимого.
    pub offset: f32,
    /// Горизонтальна прокрутка в колонках.
    pub left: f32,
    /// Рядок екрана від першого видимого і колонка, де кінчається його текст.
    pub rows: Vec<(usize, usize)>,
}

#[derive(Clone, Copy)]
pub struct WrapMark {
    pub continuation: bool,
    pub broken: bool,
}

/// Прочитаний файл із буфером, готовим до показу (`McEditor::load`).
pub struct Loaded {
    path: PathBuf,
    buffer: Entity<language::Buffer>,
    /// Переноси — одиночні CR (старий Mac): `LineEnding` Zed їх не знає.
    cr_breaks: bool,
    charset: Option<Charset>,
    /// Збережена версія буфера; `None` — та, з якою його прочитано.
    saved: Option<clock::Global>,
}

/// Репліка документа з Opsbox (P-6.3): текст відкриття, правки від нього й
/// усе про файл.
pub struct Replica {
    pub replica: u16,
    pub buffer_id: u64,
    pub text: String,
    pub ops: Vec<text::Operation>,
    pub line_ending: language::LineEnding,
    pub cr_breaks: bool,
    pub charset: Option<Charset>,
    pub saved: clock::Global,
}

pub use mc_textfile::Charset;

/// Реєстр мов (граматики `grammars`) — для підсвітки коду поза редактором.
pub fn language_registry(cx: &mut gpui::App) -> std::sync::Arc<language::LanguageRegistry> {
    syntax::registry(cx)
}

/// Мова файла для підсвітки поза редактором (`syntax::language_for`).
pub async fn language_for(path: &Path, first_line: &str, cx: &mut gpui::AsyncApp) -> Option<std::sync::Arc<language::Language>> {
    syntax::language_for(path, first_line, cx).await
}

/// Поріг розміру файла в байтах (`filesize_threshold`, SPEC instant-open
/// FO-10.3): файл понад нього, відкритий після «Open it anyway», повного
/// розбору не має (FO-10.4).
pub fn set_syntax_size_limit(bytes: u64, cx: &mut gpui::App) {
    syntax::set_size_limit((bytes > 0).then_some(bytes as usize), cx)
}

/// Тема Zed змінилась (Ctl-s, скін, конфіг): кольори мов — за нею, відкриті
/// буфери перемальовуються.
pub fn syntax_theme_changed(cx: &mut gpui::App) {
    syntax::theme_changed(cx)
}

/// Назви мов підсвітки за абеткою (`SyntaxChoose`).
pub fn language_names(cx: &mut gpui::App) -> Vec<String> {
    syntax::language_names(cx)
}

/// Мови встановленого розширення Zed — у реєстр (B-036); назви мов.
pub fn register_extension(extension: &extensions::Installed, cx: &mut gpui::App) -> Vec<String> {
    syntax::register_extension(extension, cx)
}

/// Готує у фоні мови з `preload_languages` (`[editor]` конфігу). Результат —
/// імена, яких серед доступних мов нема.
pub fn preload_languages(names: &[String], cx: &mut gpui::App) -> Task<Vec<String>> {
    syntax::preload(names, cx)
}

/// Вид виділення: звичайне чи вертикальне (`column_highlight`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    Stream,
    Column,
}

/// Рух курсора для позначення (`CK_Mark*`, `CK_MarkColumn*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    Home,
    End,
    PageUp,
    PageDown,
    Top,
    Bottom,
    ParagraphUp,
    ParagraphDown,
    /// Перший і останній видимий рядок (`edit_begin_page`, `edit_end_page`).
    PageTop,
    PageBottom,
    /// Рядок угору чи вниз разом з екраном (`CK_MarkScrollUp`, `CK_MarkScrollDown`).
    ScrollUp,
    ScrollDown,
}

/// Що виділено — для рядка стану.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marked {
    None,
    Stream,
    Column,
    /// Шматки виділення за регекспом, скільки їх.
    Pieces(usize),
}

/// Блок MC (`mark1`, `mark2`): одне виділення редактора, перманентне
/// (`persistent_selections`). Виділення Zed завжди порожнє — це просто
/// курсор (SPEC I-19.8). Якорі з лівою прив'язкою зсуваються, як
/// позначки MC: вставка рівно на позначці її не рухає.
#[derive(Clone, Copy)]
struct Block {
    kind: MarkKind,
    start: Anchor,
    /// `None` — позначення триває, кінець іде за курсором (`mark2 = -1`):
    /// режим Sht-F3 / Alt-F3.
    end: Option<Anchor>,
}

/// Виділення з кількох шматків (SPEC I-19.8a) і межі, в яких їх
/// шукали, — для інверсії.
#[derive(Clone)]
struct Pieces {
    pieces: Vec<Range<Anchor>>,
    scope: Range<Anchor>,
}

#[derive(Clone)]
enum Marks {
    Block(Block),
    Pieces(Pieces),
}

/// Закладка: поставлена рукою (Alt-k) чи «Find all» (`EDITOR_BOOKMARK_COLOR`,
/// `EDITOR_BOOKMARK_FOUND_COLOR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookmarkKind {
    User,
    Found,
}

/// Типи-ключі рядкової підсвітки закладок (`Editor::highlight_rows`).
enum UserBookmarkRows {}
enum FoundBookmarkRows {}

/// Ключі підсвітки тексту закладок: колір знаків рядка. Ключ Zed для
/// ANSI-кольорів консолі — у нас консолі нема, числа вільні.
const USER_BOOKMARK_TEXT: editor::HighlightKey = editor::HighlightKey::ConsoleAnsiHighlight(usize::MAX);
const FOUND_BOOKMARK_TEXT: editor::HighlightKey = editor::HighlightKey::ConsoleAnsiHighlight(usize::MAX - 1);

/// Готові блоки з меню Edit MC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkPreset {
    Word,
    Line,
    All,
    Unmark,
}

/// Стан курсора і буфера для рядка стану.
pub struct Status {
    /// Колонка курсора з нуля.
    pub column: u32,
    /// Рядок курсора з нуля.
    pub line: u32,
    pub lines: u32,
    /// Перший видимий рядок з нуля.
    pub top_line: u32,
    /// Байтове зміщення курсора і розмір буфера.
    pub offset: usize,
    pub size: usize,
    /// Знак під курсором; `None` — кінець файлу.
    pub char_at: Option<char>,
    /// Що виділено (перша позначка в `[----]`).
    pub marked: Marked,
    pub modified: bool,
    /// Режим заміни (Insert, `edit->overwrite`).
    pub overwrite: bool,
    /// Кодування файла (`get_codepage_id (mc_global.source_codepage)`).
    pub charset: String,
}

impl Status {
    /// Перша позначка в `[----]`: `B` — блок, `C` — вертикальний
    /// (`editdraw.c:157`); шматків — їхня кількість.
    fn mark_text(&self) -> String {
        match self.marked {
            Marked::None => "-".to_string(),
            Marked::Stream => "B".to_string(),
            Marked::Column => "C".to_string(),
            Marked::Pieces(n) => n.to_string(),
        }
    }

    /// Колонка позначки `M` у `text` (bigjob doc-journal DJ-5.1).
    pub fn modified_column(&self) -> usize {
        1 + self.mark_text().len()
    }

    /// Рядок `[%c%c%c%c] %2ld L:[%3ld+%2ld %3ld/%3ld] *(%-4ld/%4ldb) [%s]  %s`
    /// (`status_string`); код знака — `format_character_code`, останнє —
    /// кодування файла.
    pub fn text(&self) -> String {
        let code = match self.char_at {
            None => "<EOF>   ".to_string(),
            Some(ch) if (ch as u32) < 128 => format!("{:3} 0x{:02X}", ch as u32, ch as u32),
            Some(ch) => format!("{:>8}", format!("U+{:04X}", ch as u32)),
        };
        let mark = self.mark_text();
        format!(
            "[{}{}-{}] {:2} L:[{:3}+{:2} {:3}/{:3}] *({:<4}/{:4}b) [{}]  {}",
            mark,
            if self.modified { 'M' } else { '-' },
            if self.overwrite { 'O' } else { '-' },
            self.column,
            self.top_line + 1,
            self.line.saturating_sub(self.top_line),
            self.line + 1,
            self.lines,
            self.offset,
            self.size,
            code,
            self.charset,
        )
    }
}

pub struct McEditor {
    pub path: PathBuf,
    pub editor: Entity<editor::Editor>,
    /// Файл із переносами CR (старий Mac): буфер тримає `\n`, у файл —
    /// `\r`. Спільне з редактором-близнюком того самого буфера.
    cr_breaks: std::rc::Rc<std::cell::Cell<bool>>,
    /// Кодова сторінка файла; `None` — UTF-8. Спільна з близнюком.
    charset: std::rc::Rc<RefCell<Option<Charset>>>,
    /// Перенос рядків переглядача (F2) — окремо від редактора.
    pub view_wrap: bool,
    /// Звідки шукати далі в переглядачі (`search_start` `mcview`): не
    /// каретка, а перший видимий рядок після прокрутки чи збіг + 1.
    pub view_search_start: usize,
    /// Буфер, яким його востаннє збережено (прочитано): зміни — правки
    /// відтоді, скасовані не рахуються. Порівнювати текст цілком не можна:
    /// рядок стану питає щокадру, а файл буває на десятки мегабайтів.
    saved: clock::Global,
    marks: Option<Marks>,
    /// Що зараз підсвічено як виділення — щоб не перемальовувати зайве.
    shown_marks: RefCell<Vec<Range<usize>>>,
    /// Підсвічені зараз однакові слова (`show_same_words`).
    shown_same: RefCell<Vec<Range<usize>>>,
    /// Виділення Zed, яке вже перенесено у виділення (миша).
    mirrored: RefCell<Vec<Range<usize>>>,
    /// Байт, звідки тягнуть мишею (I-4.17e): береться з точки натискання на
    /// першому кроці протягування, далі текст під нею може прокрутитися.
    drag_from: Option<usize>,
    /// Чи ввімкнено перенос (ширина переносу до показу, `prepare`).
    wrap_on: Cell<bool>,
    /// Рядків екрана в полі редактора, заданих до першого показу (`prepare`):
    /// Zed знає їх лише після першої розкладки, а прокрутка до низу й сторінки
    /// потрібні раніше (SPEC instant-open FO-9.1).
    rows: Cell<f64>,
    /// Рух екрана: показане відстає від місця (SPEC §64).
    slide: std::rc::Rc<RefCell<shown::Slide>>,
    /// Шматок із власним розбором, поки репліку не розібрано (FO-7.5).
    chunk: RefCell<Option<chunk_colors::ChunkColors>>,
    /// Режим заміни (Insert): набране заміняє знак під курсором.
    overwrite: bool,
    /// Закладки — якорі на початках рядків: правки рухають їх разом із
    /// текстом (`book_mark_inc`, `book_mark_dec` MC).
    bookmarks: RefCell<Vec<(Anchor, BookmarkKind)>>,
    /// Fake half tabs (`edit_options.fake_half_tabs`): у відступі
    /// ←, →, Backspace і Delete ходять і видаляють пробіли цілим кроком
    /// відступу (`half_tab`).
    pub fake_half_tabs: bool,
}

impl McEditor {
    /// Репліка документа Opsbox: буфер з тим самим текстом відкриття й
    /// номером репліки, правки від відкриття — поверх (P-6.3). Мова
    /// призначена, текст розібраний разом із вкладеннями: редактор
    /// показується лише з готовою підсвіткою — без миготіння «спершу без
    /// кольорів» (DR-048).
    pub fn load_replica<T: 'static>(path: &Path, replica: Replica, cx: &mut Context<T>) -> Task<anyhow::Result<Loaded>> {
        let path = path.to_path_buf();
        cx.spawn(async move |_, cx| {
            let Replica { replica, buffer_id, text, ops, line_ending, cr_breaks, charset, saved } = replica;
            let rope = cx.background_spawn(async move { language::Rope::from(text.as_str()) }).await;
            let id = language::BufferId::new(buffer_id)?;
            let buffer = cx.new(|cx| {
                let text = language::TextBuffer::new_normalized(clock::ReplicaId::new(replica), id, line_ending, rope);
                // Лише читання тримає редактор вигляду сирців, а не буфер: F4
                // з перегляду правлить той самий буфер.
                let mut buffer = language::Buffer::build(text, None, language::Capability::ReadWrite, cx);
                buffer.apply_ops(ops.into_iter().map(language::Operation::Buffer), cx);
                buffer
            });
            let text = buffer.read_with(cx, |buffer, _| buffer.text());
            syntax::prepare(buffer.clone(), &path, &text, cx).await;
            Ok(Loaded { path, buffer, cr_breaks, charset, saved: Some(saved) })
        })
    }

    /// Репліка для F4 у два етапи (SPEC instant-open FO-7.3, FO-7.4): мова
    /// призначена, пробний розбір — на початку тексту, повного розбору не
    /// чекає. Копія тексту й `Rope` — поза головним потоком.
    pub fn load_replica_unparsed<T: 'static>(path: &Path, replica: Replica, cx: &mut Context<T>) -> Task<anyhow::Result<Loaded>> {
        let path = path.to_path_buf();
        cx.spawn(async move |_, cx| {
            let Replica { replica, buffer_id, text, ops, line_ending, cr_breaks, charset, saved } = replica;
            let (rope, first_line, trial) = cx
                .background_spawn(async move {
                    let first_line = text.lines().next().unwrap_or_default().to_string();
                    let mut end = text.len().min(64 << 10);
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    let trial = text.get(..end).unwrap_or_default().to_string();
                    (language::Rope::from(text.as_str()), first_line, trial)
                })
                .await;
            let id = language::BufferId::new(buffer_id)?;
            let size = rope.len();
            let buffer = cx.new(|cx| {
                let text = language::TextBuffer::new_normalized(clock::ReplicaId::new(replica), id, line_ending, rope);
                let mut buffer = language::Buffer::build(text, None, language::Capability::ReadWrite, cx);
                buffer.apply_ops(ops.into_iter().map(language::Operation::Buffer), cx);
                buffer
            });
            syntax::prepare_unparsed(buffer.clone(), &path, &first_line, &trial, size, cx).await;
            Ok(Loaded { path, buffer, cr_breaks, charset, saved: Some(saved) })
        })
    }

    /// Зміщення у файлі байта `offset` буфера (SPEC instant-open FO-3.5):
    /// переноси й сторінка — за форматом файла.
    pub fn file_offset_of<T: 'static>(&self, offset: usize, cx: &Context<T>) -> u64 {
        let format = self.format(cx);
        let snapshot = self.snapshot(cx);
        let end = offsets::at(&snapshot, offset.min(snapshot.len().0));
        snapshot.text_for_range(MultiBufferOffset(0)..end).map(|chunk| mc_textfile::fileoffset::encoded_len(chunk, &format)).sum()
    }

    /// Байт буфера зміщення у файлі `offset` (FO-3.5).
    pub fn buffer_offset_of<T: 'static>(&self, offset: u64, cx: &Context<T>) -> usize {
        let format = self.format(cx);
        let snapshot = self.snapshot(cx);
        mc_textfile::fileoffset::text_offset_of_file(snapshot.text_for_range(MultiBufferOffset(0)..snapshot.len()), &format, offset)
    }

    /// Текст буфера між байтами `range`.
    pub fn text_range<T: 'static>(&self, range: Range<usize>, cx: &Context<T>) -> String {
        let snapshot = self.snapshot(cx);
        let range = offsets::range(&snapshot, range);
        snapshot.text_for_range(range).collect()
    }

    /// Повний розбір буфера скінчився.
    pub fn is_parsed<T: 'static>(&self, cx: &Context<T>) -> bool {
        self.buffer_entity(cx).is_none_or(|buffer| syntax::is_parsed(&buffer, cx))
    }

    /// Локальний буфер вікна файла (SPEC instant-open FO-4.1): правок у табір
    /// не шле; мова — за першим рядком файла `first_line`, розбір — з
    /// вкладеннями, як у редакторі.
    pub fn load_window<T: 'static>(path: &Path, text: String, first_line: String, cx: &mut Context<T>) -> Task<anyhow::Result<Loaded>> {
        let path = path.to_path_buf();
        cx.spawn(async move |_, cx| {
            let rope = cx.background_spawn({
                let text = text.clone();
                async move { language::Rope::from(text.as_str()) }
            })
            .await;
            let buffer = cx.new(|cx| {
                let id = language::BufferId::from(cx.entity_id().as_non_zero_u64());
                let text = language::TextBuffer::new_normalized(clock::ReplicaId::LOCAL, id, language::LineEnding::Unix, rope);
                language::Buffer::build(text, None, language::Capability::ReadWrite, cx)
            });
            syntax::prepare_window(buffer.clone(), &path, &first_line, &text, cx).await;
            Ok(Loaded { path, buffer, cr_breaks: false, charset: None, saved: None })
        })
    }

    /// Редактор над підготовленим буфером.
    pub fn open_loaded<T: 'static>(
        loaded: Loaded,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Self {
        let Loaded { path, buffer, cr_breaks, charset, saved } = loaded;
        indent::take_from_text(&buffer, cx);
        let mut editor = Self::on_buffer(path, buffer, window, cx);
        if let Some(saved) = saved {
            editor.saved = saved;
        }
        editor.cr_breaks.set(cr_breaks);
        *editor.charset.borrow_mut() = charset;
        editor
    }

    /// Другий редактор на тому самому буфері (SPEC I-3.3b): вигляд
    /// редактора (`read_only`) з незбереженими правками, живий, — або редактор
    /// вигляду сирців без повторного читання файла.
    pub fn twin<T: 'static>(&self, read_only: bool, window: &mut Window, cx: &mut Context<T>) -> Option<Self> {
        let buffer = self.editor.read(cx).buffer().read(cx).as_singleton()?;
        let mut twin = Self::on_buffer(self.path.clone(), buffer, window, cx);
        twin.saved = self.saved.clone();
        twin.cr_breaks = self.cr_breaks.clone();
        twin.charset = self.charset.clone();
        if read_only {
            twin.set_read_only(cx);
            twin.set_reader_wrap(cx);
        }
        Some(twin)
    }

    /// Лише для читання. Переносника не міняє: його ставить той, хто будує
    /// вигляд (FO-9.5) — перший етап F4 лишається з переносником редактора.
    pub fn set_read_only<T: 'static>(&self, cx: &mut Context<T>) {
        self.editor.update(cx, |editor, _| editor.set_read_only(true));
    }

    /// Переносник перегляду: по словах, на всю ширину, без гачків (DR-061,
    /// FO-9.5). Редактор стає з переносником редактора — «сокирою» (DR-051).
    pub fn set_reader_wrap<T: 'static>(&self, cx: &mut Context<T>) {
        self.editor.update(cx, |editor, cx| {
            editor
                .display_map
                .update(cx, |map, cx| map.set_external_line_wrapper(Some(LineAxer::wrapper(true)), cx));
        });
    }

    /// Прокрутка на `delta` колонок (переглядач без переносу).
    pub fn scroll_columns<T: 'static>(&self, delta: f64, window: &mut Window, cx: &mut Context<T>) {
        self.editor.update(cx, |editor, cx| {
            let mut position = editor.scroll_position(cx);
            position.x = (position.x + delta).max(0.);
            editor.set_scroll_position(position, window, cx);
        });
    }

    /// На початок чи в кінець файла (переглядач).
    pub fn scroll_edge<T: 'static>(&self, bottom: bool, window: &mut Window, cx: &mut Context<T>) {
        let rows = self.rows.get();
        self.stop_motion();
        self.editor.update(cx, |editor, cx| {
            let y = if bottom { last_page_y(editor, rows, window, cx) } else { 0. };
            editor.set_scroll_position(gpui::point(0., y), window, cx);
        });
    }

    /// Байт початку рядка `line` (з нуля).
    pub fn line_offset<T: 'static>(&self, line: u32, cx: &mut Context<T>) -> usize {
        let snapshot = self.snapshot(cx);
        let row = line.min(snapshot.max_point().row);
        snapshot.point_to_offset(language::Point::new(row, 0)).0
    }

    /// Скільки екранних рядків видно.
    pub fn page_rows<T: 'static>(&self, cx: &mut Context<T>) -> f64 {
        self.editor.read(cx).visible_line_count().unwrap_or(self.rows.get().max(1.))
    }

    /// Видима частина буфера: точки буфера (рядок, байт) першого видимого
    /// рядка екрана і рядка екрана під останнім видимим — без вікна GPUI (ріст
    /// вікна файла, FO-2.5; рядок стану, FO-4.4).
    pub fn visible_points<T: 'static>(&self, cx: &mut Context<T>) -> ((u32, u32), (u32, u32)) {
        self.points_of_screens(false, cx)
    }

    /// Те саме для всього, повз що екран їде: від показаного до місця (GL-5.6).
    fn points_in_motion<T: 'static>(&self, cx: &mut Context<T>) -> ((u32, u32), (u32, u32)) {
        self.points_of_screens(true, cx)
    }

    fn points_of_screens<T: 'static>(&self, in_motion: bool, cx: &mut Context<T>) -> ((u32, u32), (u32, u32)) {
        let rows = self.page_rows(cx).ceil() as u32;
        self.editor.update(cx, |editor, cx| {
            let place = editor.scroll_position(cx).y.max(0.);
            let shown = if in_motion { shown::top(editor, cx) } else { place };
            let snapshot = editor.display_snapshot(cx);
            let max = snapshot.max_point().row().0;
            let at = |row: u32| {
                let point = editor::display_map::DisplayPoint::new(editor::display_map::DisplayRow(row.min(max)), 0);
                let point = if row > max { snapshot.max_point() } else { point };
                let p = snapshot.display_point_to_point(point, text::Bias::Left);
                (p.row, p.column)
            };
            (at(place.min(shown) as u32), at(place.max(shown) as u32 + rows + 1))
        })
    }

    /// Ширина переносу до першого показу (SPEC instant-open FO-9.1): та сама
    /// формула, що й розкладка Zed (`element.rs`, `prepaint`): поле мінус
    /// смуга номерів з її відступом і мінус дві колонки запасу справа; без
    /// переносу — `MAX_LINE_LEN / 2` колонок. Смуг прокрутки й мінікарти
    /// наші редактори не мають. Інша ширина — ще один перенос на першому
    /// кадрі, а на великому буфері — секунди старого кадру. `width` — ширина
    /// поля редактора, `rows` — його висота в рядках; перенос, номери рядків
    /// і переносник ставляться раніше.
    pub fn prepare<T: 'static>(&self, width: gpui::Pixels, rows: usize, window: &mut Window, cx: &mut Context<T>) {
        self.rows.set(rows as f64);
        let wrap_on = self.wrap_on.get();
        self.editor.update(cx, |editor, cx| {
            // Шрифт переносу Zed бере зі стилю першого кадру (`set_style` у
            // розкладці), а до того карта переносу має шрифт вікна: перенос
            // по словах міряв би не тим шрифтом. Стиль — той, з яким
            // `Editor::render` будує елемент.
            let style = editor.style(cx).clone();
            editor.set_style(style, window, cx);
            let Some(wrap) = wrap_width(editor, wrap_on, width, window, cx) else { return };
            editor.display_map.update(cx, |map, cx| {
                map.set_wrap_width(Some(wrap), cx);
            });
        });
    }

    /// Чекає кінця фонового переносу Zed (FO-9.2): редактор стає на екран
    /// лише перенесеним, а доти на екрані лишається попередній кадр.
    /// Перенос іде: розклад ще не відповідає ширині й налаштуванням.
    pub fn is_wrapping<T: 'static>(&self, cx: &Context<T>) -> bool {
        self.editor.read(cx).display_map.read(cx).is_rewrapping(cx)
    }

    pub fn wrap_done<T: 'static>(&self, cx: &mut Context<T>) -> Task<()> {
        let editor = self.editor.downgrade();
        cx.spawn(async move |_, cx| {
            loop {
                let done = editor.read_with(cx, |editor, cx| !editor.display_map.read(cx).is_rewrapping(cx)).unwrap_or(true);
                if done {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_millis(4)).await;
            }
        })
    }

    /// Точка буфера `pos` — у першому рядку екрана (FO-7.4): рядок екрана,
    /// у якому вона лежить, а не початок рядка буфера.
    pub fn show_point_at_top<T: 'static>(&self, pos: mc_text::column::TextPos, window: &mut Window, cx: &mut Context<T>) {
        let line = self.line_text(pos.row, cx);
        let byte = mc_text::column::byte_col(&line, pos.column).get() as u32;
        self.show_byte_at_top(pos.row, byte, window, cx);
    }

    /// Байт `byte` рядка буфера `row` — у першому рядку екрана: посеред
    /// довгого рядка видно саме його, а не початок рядка (SS-2.5, R-65).
    pub fn show_byte_at_top<T: 'static>(&self, row: u32, byte: u32, window: &mut Window, cx: &mut Context<T>) {
        self.stop_motion();
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let point = snapshot.point_to_display_point(language::Point::new(row, byte), text::Bias::Left);
            editor.set_scroll_position(gpui::point(0., f64::from(point.row().0)), window, cx);
        });
    }

    /// Рядків у буфері (як `рядків` рядка стану).
    pub fn line_count<T: 'static>(&self, cx: &Context<T>) -> u32 {
        self.buffer(cx).map_or(1, |buffer| buffer.read(cx).max_point().row + 1)
    }

    /// Рядок файла (з нуля), що згори: позиція показу (SPEC I-18.12).
    /// Екранні рядки в режимах різні — файлові ні.
    pub fn top_line<T: 'static>(&self, window: &mut Window, cx: &mut Context<T>) -> u32 {
        self.status(window, cx).top_line
    }

    /// Каретка — рядок і знак (B-125): так її бачать `Get edit-col`,
    /// `ZMC_EDIT_COL`, переходи мовного сервера.
    pub fn caret_pos<T: 'static>(&self, cx: &mut Context<T>) -> mc_text::column::TextPos {
        let (row, byte) = self.caret_bytes(cx);
        let line = self.line_text(row, cx);
        mc_text::column::TextPos { row, column: mc_text::column::char_col(&line, line.clip(byte as usize)) }
    }

    /// Каретка — рядок і знакомісце на екрані: так колонку пише `filepos`
    /// MC (`curs_col`, `edit.c:510`).
    pub fn caret_screen<T: 'static>(&self, cx: &mut Context<T>) -> (u32, mc_text::column::ScreenCol) {
        let (row, byte) = self.caret_bytes(cx);
        let line = self.line_text(row, cx);
        (row, line.screen_col(line.clip(byte as usize), self.tab_size(cx)))
    }

    /// Текст рядка `row` (з 0) без переносу.
    pub fn line_text<T: 'static>(&self, row: u32, cx: &Context<T>) -> String {
        let snapshot = self.snapshot(cx);
        let row = row.min(snapshot.max_point().row);
        let end = language::Point::new(row, snapshot.line_len(multi_buffer::MultiBufferRow(row)));
        snapshot.text_for_range(language::Point::new(row, 0)..end).collect()
    }

    /// Перший непорожній рядок тексту, не довший за `columns` знакомісць;
    /// `None` — тексту нема.
    pub fn first_words<T: 'static>(&self, columns: usize, cx: &Context<T>) -> Option<String> {
        let snapshot = self.snapshot(cx);
        let line: String = snapshot
            .text_for_range(language::Point::new(0, 0)..snapshot.max_point())
            .flat_map(str::chars)
            .skip_while(|ch| ch.is_whitespace())
            .take_while(|ch| *ch != '\n')
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .take(columns + 1)
            .collect();
        let line = mc_text::truncate_right(line.trim_end(), columns);
        (!line.is_empty()).then_some(line)
    }

    /// Каретка на місце `pos`, з прокруткою до нього.
    pub fn goto_pos<T: 'static>(&self, pos: mc_text::column::TextPos, window: &mut Window, cx: &mut Context<T>) {
        let line = self.line_text(pos.row, cx);
        let byte = mc_text::column::byte_col(&line, pos.column);
        self.goto(pos.line(), byte.get() as u32, window, cx);
    }

    /// Каретка на рядок `row` (з 0) і знакомісце `screen` без прокрутки
    /// (`filepos`, `edit_load_position`).
    pub fn place_caret_screen<T: 'static>(&self, row: u32, screen: mc_text::column::ScreenCol, window: &mut Window, cx: &mut Context<T>) {
        let line = self.line_text(row, cx);
        let byte = line.at_screen(screen, self.tab_size(cx));
        self.set_caret(row, byte.get() as u32, window, cx);
    }

    /// Рядок і колонка каретки (з нуля), колонка — у байтах: лише всередині.
    fn caret_bytes<T: 'static>(&self, cx: &mut Context<T>) -> (u32, u32) {
        self.editor.update(cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            let point = editor.selections.newest::<language::Point>(&display).head();
            (point.row, point.column)
        })
    }

    /// Рядок файла `line` (з нуля) — згори, з його початку. Прокрутка —
    /// якорем у тексті: рядок згори Zed визначає під час малювання, уже з
    /// переносом (у щойно створеного редактора його ще нема). Каретка — на
    /// цей рядок, а з `keep_caret` — лишається, якщо її рядок видно.
    fn scroll_line_to_top<T: 'static>(&self, line: u32, keep_caret: bool, window: &mut Window, cx: &mut Context<T>) {
        self.stop_motion();
        let (caret_line, _) = self.caret_bytes(cx);
        let rows = self.page_rows(cx).max(1.) as u32;
        let move_caret = !keep_caret || caret_line < line || caret_line >= line + rows;
        self.editor.update(cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).snapshot(cx);
            let point = language::Point::new(line.min(buffer.max_point().row), 0);
            if move_caret {
                editor.change_selections(editor::SelectionEffects::no_scroll(), window, cx, |s| {
                    s.select_ranges([point..point])
                });
            }
            editor.set_scroll_anchor(
                editor::scroll::ScrollAnchor {
                    offset: gpui::Point::default(),
                    anchor: buffer.anchor_before(point),
                },
                window,
                cx,
            );
        });
    }

    /// Рядок файла `line` (з нуля) — згори, каретка на ньому.
    pub fn show_line_at_top<T: 'static>(&self, line: u32, window: &mut Window, cx: &mut Context<T>) {
        self.scroll_line_to_top(line, false, window, cx);
    }

    /// Рядок файла `line` (з нуля) — згори; каретка лишається, якщо її видно.
    pub fn show_line_at_top_keeping_caret<T: 'static>(&self, line: u32, window: &mut Window, cx: &mut Context<T>) {
        self.scroll_line_to_top(line, true, window, cx);
    }

    /// Каретка на рядок і колонку (з нуля) без прокрутки.
    fn set_caret<T: 'static>(&self, line: u32, column: u32, window: &mut Window, cx: &mut Context<T>) {
        self.editor.update(cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).snapshot(cx);
            let row = line.min(buffer.max_point().row);
            // Колонка в байтах — на межу знака (`clip_point` Zed).
            let point = buffer.clip_point(language::Point::new(row, column), text::Bias::Left);
            editor.change_selections(editor::SelectionEffects::no_scroll(), window, cx, |s| {
                s.select_ranges([point..point])
            });
        });
    }

    fn on_buffer<T: 'static>(
        path: PathBuf,
        buffer: Entity<language::Buffer>,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Self {
        let saved = buffer.read(cx).version();
        let slide = Default::default();
        // I-19.4: project = None.
        let editor = cx.new(|cx| {
            let mut editor = editor::Editor::for_buffer(buffer, None, window, cx);
            // Виділення блоку не йде в PRIMARY: туди пише лише Sht-миша
            // (B-071).
            editor.set_selection_to_primary(false);
            editor.shown_scroll = Some(shown::hook(&slide));
            // Як у MC: без номерів рядків (`line_state` вимкнено), без смуг
            // прокрутки й мінікарти.
            editor.set_show_gutter(false, cx);
            editor.set_show_line_numbers(false, cx);
            // Без гатера Zed лишає поле зліва — текст MC стоїть від краю.
            editor.set_offset_content(false, cx);
            // Напрямних відступів у MC нема; Zed малює їх, щойно в буфера є мова.
            editor.set_show_indent_guides(false, cx);
            editor.disable_scrollbars_and_minimap(window, cx);
            // Перенос «сокирою» по колонці (DR-051); переглядач ставить свій.
            editor
                .display_map
                .update(cx, |map, cx| map.set_external_line_wrapper(Some(LineAxer::wrapper(false)), cx));
            editor
        });
        // Набране в режимі заміни (`toggle_overwrite`).
        cx.subscribe_in(&editor, window, |_, editor, event, window, cx| {
            if let editor::EditorEvent::InputIgnored { text } = event {
                overwrite_input(editor, text, window, cx);
            }
        })
        .detach();
        Self {
            path,
            editor,
            cr_breaks: Default::default(),
            charset: Default::default(),
            view_wrap: false,
            view_search_start: 0,
            saved,
            marks: None,
            shown_marks: RefCell::new(Vec::new()),
            shown_same: RefCell::new(Vec::new()),
            mirrored: RefCell::new(Vec::new()),
            drag_from: None,
            wrap_on: Cell::new(false),
            rows: Cell::new(0.),
            slide,
            chunk: RefCell::new(None),
            overwrite: false,
            bookmarks: RefCell::new(Vec::new()),
            fake_half_tabs: true,
        }
    }

    /// Fake half tabs (`right_of_four_spaces`, `left_of_four_spaces`): курсор у
    /// відступі (перед ним на рядку лише пробіли й таби), на межі кроку
    /// відступу, і позаду (`forward == false`) чи попереду — цілий крок
    /// пробілами. Результат — довжина кроку в байтах. Крок — відступ файла
    /// (`indent`), а не пів табуляції з восьми, як у MC.
    fn half_tab<T: 'static>(&self, forward: bool, cx: &mut Context<T>) -> Option<usize> {
        if !self.fake_half_tabs {
            return None;
        }
        let unit = self.tab_size(cx).max(1);
        let cursor = self.cursor(cx);
        // Лише рядок курсора і `unit` байтів за ним, а не весь буфер на
        // кожну стрілку (codeReview261006 WGF #99). Кінець — на межі знака:
        // `unit` байтів за курсором може впасти посеред `п` (codeReview261009 #1).
        let snapshot = self.snapshot(cx);
        let here = offsets::at(&snapshot, cursor);
        let row = snapshot.offset_to_point(here).row;
        let begin = offsets::byte(snapshot.point_to_offset(language::Point::new(row, 0)));
        let range = offsets::range(&snapshot, begin..cursor + unit);
        let text: String = snapshot.text_for_range(range).collect();
        let at = text.clip(cursor - begin);
        let indent = text.part(text.line_start(at)..at);
        if indent.chars().any(|c| c != ' ' && c != '\t') {
            return None;
        }
        if indent.screen_col(indent.end(), unit).get() % unit != 0 {
            return None;
        }
        let cursor = at.get();
        let run = if forward {
            text.as_bytes().get(cursor..cursor + unit)
        } else {
            cursor.checked_sub(unit).and_then(|from| text.as_bytes().get(from..cursor))
        };
        run.filter(|run| run.iter().all(|b| *b == b' ')).map(|_| unit)
    }

    /// ← і → (`CK_Left`, `CK_Right`): у відступі — кроком fake half tabs.
    pub fn step<T: 'static>(&mut self, forward: bool, window: &mut Window, cx: &mut Context<T>) {
        self.move_cursor(if forward { Motion::Right } else { Motion::Left }, window, cx);
    }

    /// Backspace і Delete (`CK_BackSpace`, `CK_Delete`): у відступі — цілий
    /// крок fake half tabs, інакше як у Zed.
    /// Клавіша меню доповнення, поки воно відкрите (SPEC lscode LC-5.6): у
    /// Zed меню гортають прив'язки контексту `showing_completions`, а в
    /// keymap ZMC стрілки — рух каретки. `true` — клавішу взяло меню.
    pub fn completion_menu_key<T: 'static>(&self, key: &str, window: &mut Window, cx: &mut Context<T>) -> bool {
        use editor::actions as a;
        self.editor.update(cx, |editor, cx| {
            if !editor.has_visible_completions_menu() {
                return false;
            }
            match key {
                "up" => editor.context_menu_prev(&a::ContextMenuPrevious, window, cx),
                "down" => editor.context_menu_next(&a::ContextMenuNext, window, cx),
                "pageup" | "home" => editor.context_menu_first(&a::ContextMenuFirst, window, cx),
                "pagedown" | "end" => editor.context_menu_last(&a::ContextMenuLast, window, cx),
                "enter" | "tab" => {
                    if let Some(task) = editor.confirm_completion(&a::ConfirmCompletion::default(), window, cx) {
                        task.detach();
                    }
                }
                "escape" => editor.cancel(&a::Cancel, window, cx),
                _ => return false,
            }
            true
        })
    }

    pub fn delete_char<T: 'static>(&mut self, forward: bool, window: &mut Window, cx: &mut Context<T>) {
        if let Some(unit) = self.half_tab(forward, cx) {
            let cursor = self.cursor(cx);
            let range = if forward { cursor..cursor + unit } else { cursor - unit..cursor };
            self.edit(vec![(range.clone(), String::new())], window, cx);
            self.set_cursor(range.start, window, cx);
            return;
        }
        self.editor.update(cx, |editor, cx| {
            if forward {
                editor.delete(&editor::actions::Delete, window, cx);
            } else {
                editor.backspace(&editor::actions::Backspace, window, cx);
            }
        });
    }

    /// Insert (`CK_InsertOverwrite`): вставка чи заміна. У заміні введення
    /// Zed вимкнене, і набране приходить подією `InputIgnored` — його кладе
    /// `overwrite_input`. Курсор — підкресленням, щоб режим було видно.
    pub fn toggle_overwrite<T: 'static>(&mut self, cx: &mut Context<T>) {
        self.overwrite = !self.overwrite;
        let overwrite = self.overwrite;
        self.editor.update(cx, |editor, cx| {
            editor.set_input_enabled(!overwrite);
            editor.set_cursor_shape(
                if overwrite { language::CursorShape::Underline } else { language::CursorShape::Block },
                cx,
            );
        });
    }

    /// Ставить курсор на початок рядка `line` (з 1) і прокручує до нього —
    /// так редактор відкривається з переглядача різниць (`dview_edit`).
    pub fn goto_line<T: 'static>(&self, line: u32, window: &mut Window, cx: &mut Context<T>) {
        let point = language::Point::new(line.saturating_sub(1), 0);
        self.editor.update(cx, |editor, cx| {
            editor.change_selections(
                editor::SelectionEffects::scroll(editor::scroll::Autoscroll::center()),
                window,
                cx,
                |s| s.select_ranges([point..point]),
            );
        });
    }

    /// Курсор на рядок `line` (з 1) і байт `column` рядка.
    fn goto<T: 'static>(&self, line: u32, column: u32, window: &mut Window, cx: &mut Context<T>) {
        self.editor.update(cx, |editor, cx| {
            let buffer = editor.buffer().read(cx).snapshot(cx);
            let row = line.saturating_sub(1).min(buffer.max_point().row);
            // Колонка в байтах — на межу знака (`clip_point` Zed).
            let point = buffer.clip_point(language::Point::new(row, column), text::Bias::Left);
            editor.change_selections(
                editor::SelectionEffects::scroll(editor::scroll::Autoscroll::center()),
                window,
                cx,
                |s| s.select_ranges([point..point]),
            );
        });
    }


    /// Alt-n (`ShowNumbers`): номери рядків у гуттері.
    /// Позначки переносу для видимих екранних рядків: `rows` рядків від
    /// першого видимого (плюс один на дробову прокрутку). Кожен — чи він
    /// продовження (гачок ↪ на початку) і чи розірваний (гачок ↩ у кінці).
    pub fn wrap_marks<T: 'static>(&self, rows: usize, window: &Window, cx: &mut Context<T>) -> WrapMarks {
        let (snapshot, scroll) = self.editor.update(cx, |editor, cx| (editor.snapshot(window, cx), shown::top(editor, cx)));
        let first = scroll.floor().max(0.);
        // Продовження і чи з відступом: рядок на межі шматка — продовження
        // без відступу, і ↪ на ньому нема (FO-9.8).
        let infos: Vec<(bool, bool)> = snapshot
            .row_infos(editor::display_map::DisplayRow(first as u32))
            .take(rows + 2)
            .enumerate()
            .map(|(i, info)| {
                let continuation = info.buffer_row.is_none() && info.wrapped_buffer_row.is_some();
                let row = editor::display_map::DisplayRow(first as u32 + i as u32);
                (continuation, continuation && snapshot.soft_wrap_indent(row).unwrap_or(0) > 0)
            })
            .collect();
        let marks = (0..infos.len().saturating_sub(1).min(rows + 1))
            .map(|i| WrapMark {
                continuation: infos[i].1,
                broken: infos.get(i + 1).is_some_and(|next| next.0),
            })
            .collect();
        WrapMarks {
            offset: (scroll - first) as f32,
            marks,
        }
    }

    /// Шви вигляду (FO-9.6, B-190): видимі рядки екрана, що обриваються
    /// межею шматка там, де перенос по словах рядка не рвав би, — без
    /// позначки такий рядок не відрізнити від кінця рядка файла. Перенос по
    /// словах рве рядок, лише коли перше слово наступного рядка екрана не
    /// влазить; влазить — рядок обірвала межа шматка. Межа, що збіглася зі
    /// звичайним переносом, шва не дає. Колонки — ті самі, що в переносника
    /// (`LineAxer::columns`), і з переносом, і без нього (512 колонок).
    pub fn chunk_seams<T: 'static>(&self, rows: usize, window: &mut Window, cx: &mut Context<T>) -> Seams {
        let wrap_on = self.wrap_on.get();
        let (snapshot, wrap, top) = self.editor.update(cx, |editor, cx| {
            let width = editor.last_bounds().map(|bounds| bounds.size.width);
            let wrap = width.and_then(|width| wrap_width(editor, wrap_on, width, window, cx));
            (editor.snapshot(window, cx), wrap, shown::top(editor, cx))
        });
        let first = top.floor().max(0.) as u32;
        let mut seams = Seams { offset: (top - f64::from(first)) as f32, left: snapshot.scroll_position().x as f32, rows: Vec::new() };
        let Some(columns) = wrap.map(LineAxer::columns) else { return seams };
        let continuation: Vec<bool> = snapshot
            .row_infos(editor::display_map::DisplayRow(first))
            .take(rows + 2)
            .map(|info| info.buffer_row.is_none() && info.wrapped_buffer_row.is_some())
            .collect();
        let line = |n: usize| snapshot.display_snapshot.line(editor::display_map::DisplayRow(first + n as u32));
        let width = mc_textfile::column::display_width;
        for i in 0..continuation.len().saturating_sub(1).min(rows + 1) {
            if !continuation[i + 1] {
                continue;
            }
            let (row, next) = (line(i), line(i + 1));
            let used = width(&row);
            if used + width(next.split(' ').next().unwrap_or_default()) <= columns {
                seams.rows.push((i, used));
            }
        }
        seams
    }

    /// Перенос рядків (`LineAxer`): по колонці — або ніякого. Режим задається
    /// явно для кожного файла, тож власний перенос Zed для Markdown не діє.
    pub fn set_wrap<T: 'static>(&self, wrap: bool, cx: &mut Context<T>) {
        use language::language_settings::SoftWrap;
        self.wrap_on.set(wrap);
        // Рядки екрана стають інші (GL-2.6).
        self.stop_motion();
        self.editor.update(cx, |editor, cx| {
            editor.set_soft_wrap_mode(if wrap { SoftWrap::EditorWidth } else { SoftWrap::None }, cx);
        });
    }

    /// Номер першого рядка буфера в смузі — `base + 1` (вікно файла, SPEC
    /// instant-open FO-7.6); `None` — смуга порожня, поки `base` невідомий.
    pub fn set_line_number_base<T: 'static>(&self, base: Option<u64>, cx: &mut Context<T>) {
        let base = base.map(|base| u32::try_from(base).unwrap_or(u32::MAX));
        self.editor.update(cx, |editor, cx| {
            if editor.line_number_base != base {
                editor.line_number_base = base;
                cx.notify();
            }
        });
    }

    pub fn set_line_numbers<T: 'static>(&self, show: bool, cx: &mut Context<T>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_show_gutter(show, cx);
            editor.set_show_line_numbers(show, cx);
        });
    }

    pub fn text<T: 'static>(&self, cx: &Context<T>) -> String {
        self.editor.read(cx).text(cx)
    }

    /// Сторінка й переноси файла: як буфер стає байтами файла й назад
    /// (`mc_textfile::encode`, `mc_textfile::decode`).
    pub fn format<T: 'static>(&self, cx: &Context<T>) -> mc_textfile::TextFormat {
        mc_textfile::TextFormat {
            charset: self.charset.borrow().clone(),
            line_ending: self.buffer(cx).map_or(language::LineEnding::Unix, |buffer| buffer.read(cx).line_ending()),
            cr_breaks: self.cr_breaks.get(),
        }
    }

    /// Буфер байтами файла: переноси такими, якими були при читанні (MC
    /// пише байти як є, і CR LF файла з Windows не мусить ставати LF), і
    /// сторінкою файла.
    pub fn file_bytes<T: 'static>(&self, cx: &Context<T>) -> Vec<u8> {
        mc_textfile::encode(&self.text(cx), &self.format(cx))
    }

    /// Текст байтами сторінки файла, без переносів файла — для позиції
    /// курсора в байтах (`set_charset`).
    fn charset_bytes(&self, text: &str) -> Vec<u8> {
        match &*self.charset.borrow() {
            Some(charset) => charset.encode(text),
            None => text.as_bytes().to_vec(),
        }
    }

    /// Текст файла в UTF-8 (без запасної сторінки): стовпці lscode — байти
    /// UTF-8 файла (SPEC lscode LC-5.1).
    pub fn utf8(&self) -> bool {
        self.charset.borrow().is_none()
    }

    /// Назва кодування для рядка стану й діалогу.
    pub fn charset_name(&self) -> String {
        self.charset.borrow().as_ref().map_or_else(|| "UTF-8".to_string(), |c| c.name.clone())
    }

    /// Інше кодування файла (Alt-e, `edit_select_codepage_cmd`): ті самі байти
    /// читаються новою сторінкою. Незмінений буфер лишається незміненим,
    /// курсор — на тому самому байті файла.
    /// `false` — байти не складаються в UTF-8, лишається попереднє.
    /// Лише сторінка, без перекодування тексту: текст незміненого буфера
    /// перечитує новою сторінкою Opsbox (R-16).
    pub fn set_charset_only(&mut self, charset: Option<Charset>) {
        *self.charset.borrow_mut() = charset;
    }

    pub fn set_charset<T: 'static>(&mut self, charset: Option<Charset>, window: &mut Window, cx: &mut Context<T>) -> bool {
        let text = self.text(cx);
        let bytes = self.charset_bytes(&text);
        let cursor = self.cursor(cx).min(text.len());
        let at_byte = self.charset_bytes(text.before(text.clip(cursor))).len();
        let decoded = match &charset {
            Some(charset) => charset.decode(&bytes),
            None => match String::from_utf8(bytes.clone()) {
                Ok(text) => text,
                Err(_) => return false,
            },
        };
        let new_cursor = match &charset {
            Some(charset) => charset.decode(&bytes[..at_byte]).len(),
            None => match std::str::from_utf8(&bytes[..at_byte]) {
                Ok(prefix) => prefix.len(),
                Err(err) => err.valid_up_to(),
            },
        };
        let dirty = self.is_dirty(cx);
        *self.charset.borrow_mut() = charset;
        if decoded != text {
            self.replace(0..text.len(), &decoded, cx);
            if !dirty {
                self.mark_saved(cx);
            }
            self.set_cursor(new_cursor, window, cx);
        }
        true
    }

    /// Переноси файла відтепер — вибір «Save As» (`edit->lb`): 1 — LF,
    /// 2 — CR LF, 3 — CR; 0 — як були. MC тут перечитує файл
    /// (`edit_reload`), нам досить змінити, як буфер пишеться.
    /// Формат документа, який поставила інша репліка (archReview261011
    /// §9.6): текст уже прийшов правками, тож лише сторінка й переноси —
    /// без перекодування буфера.
    pub fn take_format<T: 'static>(&self, charset: Option<Charset>, lb: usize, cx: &mut Context<T>) {
        *self.charset.borrow_mut() = charset;
        self.set_line_breaks(lb, cx);
    }

    pub fn set_line_breaks<T: 'static>(&self, lb: usize, cx: &mut Context<T>) {
        let ending = match lb {
            1 | 3 => language::LineEnding::Unix,
            2 => language::LineEnding::Windows,
            _ => return,
        };
        self.cr_breaks.set(lb == 3);
        if let Some(buffer) = self.buffer(cx) {
            buffer.update(cx, |buffer, cx| buffer.set_line_ending(ending, cx));
        }
    }

    pub fn is_dirty<T: 'static>(&self, cx: &Context<T>) -> bool {
        self.buffer(cx)
            .is_some_and(|buffer| buffer.read(cx).has_edits_since(&self.saved))
    }

    /// Назва мови підсвітки буфера; без мови — `None`.
    pub fn language_name<T: 'static>(&self, cx: &Context<T>) -> Option<String> {
        let buffer = self.buffer(cx)?;
        buffer.read(cx).language().map(|language| language.name().to_string())
    }

    /// Мова підсвітки на вибір (`SyntaxChoose`, B-038): `Some` — за назвою,
    /// `None` — як при відкритті, за іменем файла й першим рядком.
    pub fn set_syntax<T: 'static>(&self, name: Option<String>, cx: &mut Context<T>) -> Task<()> {
        let Some(buffer) = self.buffer(cx) else {
            return Task::ready(());
        };
        let path = self.path.clone();
        let text = self.text(cx);
        cx.spawn(async move |_, cx| syntax::prepare_as(buffer, &path, &text, name, cx).await)
    }

    fn buffer<T: 'static>(&self, cx: &Context<T>) -> Option<Entity<language::Buffer>> {
        self.editor.read(cx).buffer().read(cx).as_singleton()
    }

    /// Рядок (з нуля) байта `offset`.
    pub fn line_of_offset<T: 'static>(&self, offset: usize, cx: &Context<T>) -> u32 {
        self.buffer(cx).map_or(0, |buffer| {
            let snapshot = buffer.read(cx).text_snapshot();
            // Файл міг змінитись: зміщення — на межу знака.
            let offset = snapshot.clip_offset(offset.min(snapshot.len()), language::Bias::Left);
            snapshot.offset_to_point(offset).row
        })
    }

    /// Рядки закладок (з нуля) за зростанням, без повторів; `kind` — лише
    /// такі. Рядок, на який злилися дві закладки, — одна.
    fn bookmark_rows<T: 'static>(&self, kind: Option<BookmarkKind>, cx: &Context<T>) -> Vec<u32> {
        use multi_buffer::ToPoint as _;
        let snapshot = self.snapshot(cx);
        let mut rows: Vec<u32> = self
            .bookmarks
            .borrow()
            .iter()
            .filter(|(_, k)| kind.is_none_or(|kind| kind == *k))
            .map(|(anchor, _)| anchor.to_point(&snapshot).row)
            .collect();
        rows.sort_unstable();
        rows.dedup();
        rows
    }

    /// Закладки, поставлені рукою, — для `filepos` (`book_mark_serialize`).
    pub fn bookmark_lines<T: 'static>(&self, cx: &Context<T>) -> Vec<u32> {
        self.bookmark_rows(Some(BookmarkKind::User), cx)
    }

    fn add_bookmark<T: 'static>(&self, row: u32, kind: BookmarkKind, cx: &Context<T>) {
        let snapshot = self.snapshot(cx);
        let row = row.min(snapshot.max_point().row);
        let anchor = snapshot.anchor_before(language::Point::new(row, 0));
        self.bookmarks.borrow_mut().push((anchor, kind));
    }

    fn remove_bookmarks<T: 'static>(&self, row: Option<u32>, kind: BookmarkKind, cx: &Context<T>) {
        use multi_buffer::ToPoint as _;
        let snapshot = self.snapshot(cx);
        self.bookmarks
            .borrow_mut()
            .retain(|(anchor, k)| *k != kind || row.is_some_and(|row| anchor.to_point(&snapshot).row != row));
    }

    /// Закладки з `filepos` (`book_mark_restore`).
    pub fn restore_bookmarks<T: 'static>(&self, lines: &[u32], cx: &mut Context<T>) {
        for &line in lines {
            self.add_bookmark(line, BookmarkKind::User, cx);
        }
        self.show_bookmarks(cx);
    }

    /// Alt-k (`CK_Bookmark`): закладка «Find all» на рядку знімається, а
    /// своя ставиться чи знімається.
    pub fn toggle_bookmark<T: 'static>(&self, cx: &mut Context<T>) {
        let (row, _) = self.caret_bytes(cx);
        self.remove_bookmarks(Some(row), BookmarkKind::Found, cx);
        if self.bookmark_rows(Some(BookmarkKind::User), cx).contains(&row) {
            self.remove_bookmarks(Some(row), BookmarkKind::User, cx);
        } else {
            self.add_bookmark(row, BookmarkKind::User, cx);
        }
        self.show_bookmarks(cx);
    }

    /// Alt-o (`CK_BookmarkFlush`): усі закладки геть.
    pub fn flush_bookmarks<T: 'static>(&self, cx: &mut Context<T>) {
        self.bookmarks.borrow_mut().clear();
        self.show_bookmarks(cx);
    }

    /// «Find all» (`edit_search`): старі закладки геть, на кожному рядку зі
    /// збігом — закладка знайденого.
    pub fn set_found_bookmarks<T: 'static>(&self, rows: &[u32], cx: &mut Context<T>) {
        self.bookmarks.borrow_mut().clear();
        for &row in rows {
            self.add_bookmark(row, BookmarkKind::Found, cx);
        }
        self.show_bookmarks(cx);
    }

    /// Alt-j / Alt-i (`CK_BookmarkNext`, `CK_BookmarkPrev`): на наступну чи
    /// попередню закладку; колонка лишається, рядок поза екраном — посередині.
    pub fn bookmark_step<T: 'static>(&self, next: bool, window: &mut Window, cx: &mut Context<T>) {
        // Колонка — екранна, як `edit_move_to_line` MC (`edit.c:3071`): байт
        // кириличного рядка на іншому рядку — інший знак чи середина знака
        // (codeReview261009 #23).
        let (row, screen) = self.caret_screen(cx);
        let rows = self.bookmark_rows(None, cx);
        let target = if next {
            rows.into_iter().find(|r| *r > row)
        } else {
            rows.into_iter().rev().find(|r| *r < row)
        };
        let Some(target) = target else {
            return;
        };
        let line = self.line_text(target, cx);
        let column = line.at_screen(screen, self.tab_size(cx)).get() as u32;
        let top = self.top_line(window, cx);
        let page = self.page_rows(cx).max(1.) as u32;
        if target >= top && target < top + page {
            self.set_caret(target, column, window, cx);
        } else {
            self.goto(target + 1, column, window, cx);
        }
    }

    /// Alt-[ / Alt-] (B-118, PRD §22.5): каретка — на відкривну чи закривну
    /// дужку найменшого блоку, що її охоплює (дужки — з синтаксичного дерева
    /// мови). Каретка на дужці блоку — до парної; уже на тій дужці, куди
    /// веде клавіша, — до охопного блоку, тож повтор клавіші йде назовні.
    pub fn block_edge<T: 'static>(&self, end: bool, window: &mut Window, cx: &mut Context<T>) {
        self.editor.update(cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            let head = editor.selections.newest::<MultiBufferOffset>(&display).head();
            let buffer = editor.buffer().read(cx).snapshot(cx);
            // `bracket_ranges`, а не `enclosing_bracket_ranges`: той лишає пари
            // лише найглибшого шару, а `token_tree` кожного макросу Rust —
            // окремий шар, і з `format!(…)` Alt-[ далі не пішов би. Охопні
            // пари з усіх шарів відбирає фільтр нижче.
            let Some(pairs) = buffer.bracket_ranges(head..head) else {
                return;
            };
            // Блок — лише пара `()`, `[]` чи `{}`: лапки рядка, `|…|`
            // замикання й `<…>` запит дужок мови теж дає, але блоку вони не
            // відкривають (I-19.16, R-93).
            let block = |open: &std::ops::Range<MultiBufferOffset>, close: &std::ops::Range<MultiBufferOffset>| {
                let open: String = buffer.text_for_range(open.clone()).collect();
                let close: String = buffer.text_for_range(close.clone()).collect();
                matches!((open.as_str(), close.as_str()), ("(", ")") | ("[", "]") | ("{", "}"))
            };
            let target = pairs
                .filter(|(open, close)| block(open, close))
                .filter(|(open, close)| if end { open.start <= head && head < close.start } else { open.start < head && head <= close.start })
                .min_by_key(|(open, close)| offsets::byte(close.end) - offsets::byte(open.start))
                .map(|(open, close)| if end { close.start } else { open.start });
            if let Some(target) = target {
                editor.change_selections(Default::default(), window, cx, |s| s.select_ranges([target..target]));
            }
        });
    }

    /// Закладки — рядком кольору `bookmark` / `bookmarkfound` скіна на всю
    /// ширину, знаки — його переднім планом.
    fn show_bookmarks<T: 'static>(&self, cx: &mut Context<T>) {
        let snapshot = self.snapshot(cx);
        let line = |row: u32| {
            let start = snapshot.anchor_before(language::Point::new(row, 0));
            let end = snapshot.anchor_after(language::Point::new(row, snapshot.line_len(multi_buffer::MultiBufferRow(row))));
            start..end
        };
        let user: Vec<_> = self.bookmark_rows(Some(BookmarkKind::User), cx).into_iter().map(line).collect();
        let found: Vec<_> = self.bookmark_rows(Some(BookmarkKind::Found), cx).into_iter().map(line).collect();
        let colors = cx.try_global::<mc_theme::BookmarkColors>().copied();
        self.editor.update(cx, |editor, cx| {
            editor.clear_row_highlights::<UserBookmarkRows>();
            editor.clear_row_highlights::<FoundBookmarkRows>();
            editor.clear_highlights(USER_BOOKMARK_TEXT, cx);
            editor.clear_highlights(FOUND_BOOKMARK_TEXT, cx);
            let Some(colors) = colors else {
                return;
            };
            let options = editor::RowHighlightOptions {
                autoscroll: false,
                include_gutter: true,
            };
            for range in &user {
                editor.highlight_rows::<UserBookmarkRows>(range.clone(), |cx| bookmark_bg(cx, BookmarkKind::User), options, cx);
            }
            for range in &found {
                editor.highlight_rows::<FoundBookmarkRows>(range.clone(), |cx| bookmark_bg(cx, BookmarkKind::Found), options, cx);
            }
            let fg = |color| HighlightStyle { color: Some(color), ..Default::default() };
            if !user.is_empty() {
                editor.highlight_text(USER_BOOKMARK_TEXT, user, fg(colors.user.fg), cx);
            }
            if !found.is_empty() {
                editor.highlight_text(FOUND_BOOKMARK_TEXT, found, fg(colors.found.fg), cx);
            }
        });
    }

    /// Позначає буфер як збережений. Сам запис робить викликач.
    pub fn mark_saved<T: 'static>(&mut self, cx: &Context<T>) {
        if let Some(buffer) = self.buffer(cx) {
            self.saved = buffer.read(cx).version();
        }
    }

    /// Збережено версію `version` — ту, з якою пішов запис, чи записану
    /// іншою реплікою.
    pub fn mark_saved_at(&mut self, version: clock::Global) {
        self.saved = version;
    }

    /// Версія буфера зараз.
    pub fn version<T: 'static>(&self, cx: &Context<T>) -> clock::Global {
        self.buffer(cx).map(|buffer| buffer.read(cx).version()).unwrap_or_default()
    }

    /// Буфер Zed під редактором.
    pub fn buffer_entity<T: 'static>(&self, cx: &Context<T>) -> Option<Entity<language::Buffer>> {
        self.buffer(cx)
    }

    /// Дані для рядка стану MC (`status_string`, `editdraw.c:148`).
    pub fn status<T: 'static>(&self, window: &Window, cx: &mut Context<T>) -> Status {
        let modified = self.is_dirty(cx);
        let tab = self.tab_size(cx);
        let status = self.editor.update(cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            let point = editor.selections.newest::<language::Point>(&display).head();
            let offset = editor
                .selections
                .newest::<multi_buffer::MultiBufferOffset>(&display)
                .head();
            let buffer = editor.buffer().read(cx).snapshot(cx);
            // Перший видимий — рядок файла, а не екранний: з переносом це
            // різні речі, а в рядку стану MC показує рядки файла (DR-051).
            let snapshot = editor.snapshot(window, cx);
            let top_row = snapshot.scroll_position().y.max(0.) as u32;
            let top_line = editor::DisplayPoint::new(editor::display_map::DisplayRow(top_row), 0)
                .to_point(&snapshot.display_snapshot)
                .row;
            Status {
                // Знакомісце на екрані, як `editdraw.c:161`: з табуляцією й
                // шириною знаків, а не байт (codeReview261006 #40).
                column: {
                    let start = multi_buffer::MultiBufferPoint::new(point.row, 0);
                    let end = multi_buffer::MultiBufferPoint::new(point.row, point.column);
                    let prefix: String = buffer.text_for_range(start..end).collect();
                    prefix.screen_col(prefix.end(), tab).get() as u32
                },
                line: point.row,
                lines: buffer.max_point().row + 1,
                top_line,
                offset: offset.0,
                size: buffer.len().0,
                char_at: buffer.chars_at(offset).next(),
                marked: Marked::None,
                modified,
                overwrite: self.overwrite,
                charset: String::new(),
            }
        });
        Status {
            marked: self.marked(cx),
            charset: self.charset_name(),
            ..status
        }
    }

    /// Байт курсора в тексті буфера.
    fn cursor<T: 'static>(&self, cx: &mut Context<T>) -> usize {
        self.editor.update(cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            offsets::byte(editor.selections.newest::<MultiBufferOffset>(&display).head())
        })
    }

    /// Байтове зміщення курсора (`buffer.curs1`).
    pub fn cursor_offset<T: 'static>(&self, cx: &mut Context<T>) -> usize {
        self.cursor(cx)
    }

    /// Курсор на байт `offset` із прокруткою до нього.
    pub fn goto_offset<T: 'static>(&self, offset: usize, window: &mut Window, cx: &mut Context<T>) {
        self.set_cursor(offset, window, cx);
    }

    /// Текст переписали на диску (конф-файл у своєму форматі, DR-055):
    /// буфер без незбережених змін бере новий текст. Замінюється лише
    /// відмінна середина, тож курсор поза нею лишається на місці.
    pub fn take_disk_text<T: 'static>(&mut self, text: &str, cx: &mut Context<T>) {
        if self.is_dirty(cx) {
            return;
        }
        if self.set_text(text, cx) {
            self.mark_saved(cx);
        }
    }

    /// Уміст файла новим текстом буфера (злиття різниць): лише `Decoded`
    /// — байти файла стають текстом тільки через `mc_textfile::decode`
    /// (OP-3.3). Правка, яку можна скасувати; `false` — текст той самий.
    pub fn load_file_text<T: 'static>(&mut self, decoded: &mc_textfile::Decoded, cx: &mut Context<T>) -> bool {
        self.set_text(decoded.text(), cx)
    }

    /// Новий текст буфера правкою, яку можна скасувати (Undo): замінюється
    /// лише відмінна середина, курсор поза нею лишається на місці. `false` —
    /// текст той самий.
    pub fn set_text<T: 'static>(&mut self, text: &str, cx: &mut Context<T>) -> bool {
        let old = self.text(cx);
        if old == text {
            return false;
        }
        let (old_range, new_range) = mc_textfile::usertext::changed_middle(&old, text);
        self.replace(old_range.start.get()..old_range.end.get(), text.part(new_range), cx);
        true
    }

    /// Заміна байтів `range` текстом (`edit_delete` + `edit_insert`).
    pub fn replace<T: 'static>(&mut self, range: Range<usize>, text: &str, cx: &mut Context<T>) {
        let range = offsets::range(&self.snapshot(cx), range);
        let text = text.to_string();
        self.editor.update(cx, |editor, cx| editor.edit([(range, text)], cx));
    }

    /// Кілька правок за зсувами в байтах — одним кроком (вивід програми на
    /// місце шматків).
    pub fn apply_edits<T: 'static>(&self, edits: Vec<(Range<usize>, String)>, cx: &mut Context<T>) {
        let snapshot = self.snapshot(cx);
        let edits: Vec<_> = edits.into_iter().map(|(range, text)| (offsets::range(&snapshot, range), text)).collect();
        self.editor.update(cx, |editor, cx| editor.edit(edits, cx));
    }

    /// Знайдене (`found_start`, `found_len`) — стилем `style` з тлом.
    pub fn show_found<T: 'static>(&self, found: Option<Range<usize>>, style: mc_theme::Style, cx: &mut Context<T>) {
        self.editor.update(cx, |editor, cx| match found {
            Some(range) if range.start < range.end => {
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let range = offsets::range(&snapshot, range);
                let anchors = snapshot.anchor_before(range.start)..snapshot.anchor_before(range.end);
                editor.highlight_text(
                    editor::HighlightKey::BufferSearchHighlights,
                    vec![anchors],
                    gpui::HighlightStyle {
                        color: Some(style.fg),
                        background_color: Some(style.bg),
                        ..Default::default()
                    },
                    cx,
                );
            }
            _ => editor.clear_highlights(editor::HighlightKey::BufferSearchHighlights, cx),
        });
    }

    /// Слово `word` усюди в показаному тексті — стилем `style`; `None` —
    /// підсвітки нема. Знайдене пошуком лишається своїм кольором.
    pub fn show_same_words<T: 'static>(&self, word: Option<&str>, style: mc_theme::Style, cx: &mut Context<T>) {
        const KEY: editor::HighlightKey = editor::HighlightKey::DocumentHighlightRead;
        /// Довгий рядок без переносу входить у показане цілком.
        const LIMIT: usize = 1 << 20;
        let ranges = word.map_or_else(Vec::new, |word| {
            let snapshot = self.snapshot(cx);
            let (first, last) = self.visible_points(cx);
            let start = offsets::byte(snapshot.point_to_offset(text::Point::new(first.0, 0)));
            let end = offsets::byte(snapshot.point_to_offset(text::Point::new(last.0, snapshot.line_len(multi_buffer::MultiBufferRow(last.0)))));
            let text = self.text_range(start..end.min(start + LIMIT), cx);
            same_words(&text, word).map(|at| start + at..start + at + word.len()).collect()
        });
        if *self.shown_same.borrow() == ranges {
            return;
        }
        *self.shown_same.borrow_mut() = ranges.clone();
        self.editor.update(cx, |editor, cx| {
            if ranges.is_empty() {
                editor.clear_highlights(KEY, cx);
                return;
            }
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let found: Vec<Range<usize>> = editor
                .text_highlights(editor::HighlightKey::BufferSearchHighlights, cx)
                .map(|(_, found)| found.iter().map(|range| offsets::byte(range.start.to_offset(&snapshot))..offsets::byte(range.end.to_offset(&snapshot))).collect())
                .unwrap_or_default();
            let anchors = ranges
                .into_iter()
                .filter(|range| !found.iter().any(|found| found.start < range.end && range.start < found.end))
                .map(|range| {
                    let range = offsets::range(&snapshot, range);
                    snapshot.anchor_before(range.start)..snapshot.anchor_before(range.end)
                })
                .collect();
            editor.highlight_text(KEY, anchors, HighlightStyle { color: Some(style.fg), background_color: Some(style.bg), ..Default::default() }, cx);
        });
    }

    fn snapshot<T: 'static>(&self, cx: &Context<T>) -> multi_buffer::MultiBufferSnapshot {
        self.editor.read(cx).buffer().read(cx).snapshot(cx)
    }

    fn anchor<T: 'static>(&self, offset: usize, cx: &Context<T>) -> Anchor {
        let snapshot = self.snapshot(cx);
        snapshot.anchor_before(offsets::at(&snapshot, offset))
    }

    /// Ширина табуляції редактора в знакомісцях: нею рахується колонка
    /// `filepos` (SS-1.3). За мовою буфера, як у рушія (`DisplayMap::tab_size`), а
    /// не за місцем у ньому: пошук мови місця перебирає всі вкладені діапазони
    /// файла, а рядок стану питає ширину щокадру.
    pub fn tab_size<T: 'static>(&self, cx: &Context<T>) -> usize {
        // Редактор завжди над одним буфером (`Editor::for_buffer`).
        self.editor.read(cx).buffer().read(cx).as_singleton().map_or(8, |buffer| LanguageSettings::for_buffer(buffer.read(cx), cx).tab_size.get() as usize)
    }

    /// Курсор на байт `byte` (на межі знака не далі нього), з прокруткою.
    fn set_cursor<T: 'static>(&self, byte: usize, window: &mut Window, cx: &mut Context<T>) {
        let offset = offsets::at(&self.snapshot(cx), byte);
        self.editor.update(cx, |editor, cx| {
            editor.change_selections(
                editor::SelectionEffects::scroll(editor::scroll::Autoscroll::fit()),
                window,
                cx,
                |s| s.select_ranges([offset..offset]),
            );
        });
    }

    /// Діапазони виділення в байтах, за зростанням. Вертикальний блок —
    /// по діапазону на рядок, і порожні теж (`with_empty`): F5 вставляє і
    /// порожні рядки блоку.
    fn ranges<T: 'static>(&self, with_empty: bool, cx: &mut Context<T>) -> Vec<Range<usize>> {
        let cursor = self.cursor(cx);
        let snapshot = self.snapshot(cx);
        let offset = |a: &Anchor| a.to_offset(&snapshot).0;
        let ranges = match &self.marks {
            None => Vec::new(),
            Some(Marks::Block(block)) => {
                let a = offset(&block.start);
                let b = block.end.as_ref().map_or(cursor, offset);
                match block.kind {
                    MarkKind::Stream => std::iter::once(a.min(b)..a.max(b)).collect(),
                    MarkKind::Column => {
                        let ranges = marks::column_ranges(&self.text(cx), a, b, self.tab_size(cx));
                        if ranges.iter().all(|r| r.is_empty()) {
                            Vec::new()
                        } else {
                            ranges
                        }
                    }
                }
            }
            Some(Marks::Pieces(p)) => p.pieces.iter().map(|r| offset(&r.start)..offset(&r.end)).collect(),
        };
        if with_empty {
            ranges
        } else {
            ranges.into_iter().filter(|r| !r.is_empty()).collect()
        }
    }

    /// Що виділено — для рядка стану.
    pub fn marked<T: 'static>(&self, cx: &mut Context<T>) -> Marked {
        if self.ranges(false, cx).is_empty() {
            return Marked::None;
        }
        match &self.marks {
            None => Marked::None,
            Some(Marks::Block(block)) if block.kind == MarkKind::Stream => Marked::Stream,
            Some(Marks::Block(_)) => Marked::Column,
            Some(Marks::Pieces(p)) => Marked::Pieces(p.pieces.len()),
        }
    }

    /// `eval_marks`: від початку першого шматка виділення до кінця
    /// останнього; порожнє — `None`. Межі пошуку «In selection».
    pub fn block_range<T: 'static>(&self, cx: &mut Context<T>) -> Option<Range<MultiBufferOffset>> {
        let ranges = self.ranges(false, cx);
        let start = ranges.first()?.start;
        let end = ranges.last()?.end;
        Some(offsets::range(&self.snapshot(cx), start..end))
    }

    /// Шматки виділення в байтах — пошук і заміна «In selection» по них.
    /// Місце блоку (без блоку — курсора) якорями: результат команди меню
    /// лягає саме сюди, хоч би людина за час Run пішла курсором чи зняла
    /// виділення (TS-11.1, R-06).
    pub fn block_place<T: 'static>(&self, cx: &mut Context<T>) -> BlockPlace {
        let snapshot = self.snapshot(cx);
        let ranges = self.mark_ranges(cx);
        if ranges.is_empty() {
            let at = snapshot.anchor_before(MultiBufferOffset(self.cursor(cx)));
            return BlockPlace(vec![(at, at)]);
        }
        BlockPlace(ranges.into_iter().map(|range| (snapshot.anchor_before(MultiBufferOffset(range.start)), snapshot.anchor_after(MultiBufferOffset(range.end)))).collect())
    }

    /// Шматки місця `place` зараз, байтами.
    pub fn place_ranges<T: 'static>(&self, place: &BlockPlace, cx: &mut Context<T>) -> Vec<Range<usize>> {
        let snapshot = self.snapshot(cx);
        place.0.iter().map(|(start, end)| {
            let (start, end) = (start.to_offset(&snapshot).0, end.to_offset(&snapshot).0);
            start..end.max(start)
        }).collect()
    }

    /// Виділення — шматки («Select all» над збігами, I-19.8a).
    pub fn pieces_marked(&self) -> bool {
        matches!(self.marks, Some(Marks::Pieces(_)))
    }

    pub fn mark_ranges<T: 'static>(&self, cx: &mut Context<T>) -> Vec<Range<usize>> {
        self.ranges(false, cx)
    }

    /// Завершене виділення потоком — межі байтами буфера (вікно файла, SPEC
    /// instant-open FO-4.3); виділення, що ще йде за курсором, — `None`.
    pub fn stream_mark<T: 'static>(&self, cx: &mut Context<T>) -> Option<Range<usize>> {
        match &self.marks {
            Some(Marks::Block(block)) if block.kind == MarkKind::Stream && block.end.is_some() => {
                let ranges = self.ranges(false, cx);
                Some(ranges.first()?.start..ranges.last()?.end)
            }
            _ => None,
        }
    }

    /// Виділення потоком `range` байтами буфера; `None` — зняти.
    pub fn set_stream_mark<T: 'static>(&mut self, range: Option<Range<usize>>, cx: &mut Context<T>) {
        match range {
            Some(range) => self.new_block(MarkKind::Stream, range.start, Some(range.end), cx),
            None => self.marks = None,
        }
    }

    /// Блок байтами файла — для програми (Sort, `%b`, Save block): сторінкою
    /// й переносами документа, як його записав би Save (OP-3.6).
    pub fn block_bytes<T: 'static>(&self, cx: &mut Context<T>) -> Option<Vec<u8>> {
        Some(mc_textfile::encode(&self.block_text(cx)?, &self.format(cx)))
    }

    /// Вивід програми — текстом буфера: форматом документа (OP-3.6).
    fn output_text<T: 'static>(&self, bytes: Vec<u8>, cx: &Context<T>) -> String {
        mc_textfile::decode_output(bytes, &self.format(cx))
    }

    /// Вивід програми (Alt-u) — у курсор, як `insert_text`.
    pub fn insert_output<T: 'static>(&mut self, bytes: Vec<u8>, after: bool, window: &mut Window, cx: &mut Context<T>) {
        let text = self.output_text(bytes, cx);
        self.insert_text(&text, after, window, cx);
    }

    /// Вивід програми на місце шматків `ranges` (Sort, `%b`): лягає на місце
    /// першого, решта видаляються; повертає, де тепер вивід.
    pub fn replace_output<T: 'static>(&mut self, ranges: Vec<Range<usize>>, bytes: Vec<u8>, cx: &mut Context<T>) -> Range<usize> {
        let text = self.output_text(bytes, cx);
        let at = ranges.first().map_or(0, |range| range.start);
        let len = text.len();
        let edits = ranges
            .into_iter()
            .enumerate()
            .map(|(index, range)| (range, if index == 0 { text.clone() } else { String::new() }))
            .collect();
        self.apply_edits(edits, cx);
        at..at + len
    }

    /// Текст виділення (`edit_get_block`): вертикальний блок і шматки —
    /// кожен з нового рядка.
    pub fn block_text<T: 'static>(&self, cx: &mut Context<T>) -> Option<String> {
        let ranges = self.ranges(true, cx);
        if self.ranges(false, cx).is_empty() {
            return None;
        }
        Some(marks::joined(&self.text(cx), &ranges))
    }

    fn new_block<T: 'static>(&mut self, kind: MarkKind, start: usize, end: Option<usize>, cx: &Context<T>) {
        self.marks = Some(Marks::Block(Block {
            kind,
            start: self.anchor(start, cx),
            end: end.map(|end| self.anchor(end, cx)),
        }));
    }

    /// Рух курсора Zed тут же, не через чергу дій: кінець блоку береться
    /// одразу після руху.
    fn move_cursor<T: 'static>(&self, motion: Motion, window: &mut Window, cx: &mut Context<T>) {
        use editor::actions as e;
        if matches!(motion, Motion::Left | Motion::Right)
            && let Some(unit) = self.half_tab(motion == Motion::Right, cx)
        {
            let cursor = self.cursor(cx);
            let to = if motion == Motion::Right { cursor + unit } else { cursor - unit };
            self.set_cursor(to, window, cx);
            return;
        }
        let rows = self.rows.get().max(1.);
        let turn = self.turn();
        self.editor.update(cx, |editor, cx| match motion {
            Motion::Left => editor.move_left(&e::MoveLeft, window, cx),
            Motion::Right => editor.move_right(&e::MoveRight, window, cx),
            Motion::Up => editor.move_up(&zed_actions::editor::MoveUp, window, cx),
            Motion::Down => editor.move_down(&zed_actions::editor::MoveDown, window, cx),
            Motion::WordLeft => editor.move_to_previous_word_start(&e::MoveToPreviousWordStart, window, cx),
            Motion::WordRight => editor.move_to_next_word_end(&e::MoveToNextWordEnd, window, cx),
            Motion::Home => editor.move_to_beginning_of_line(
                &e::MoveToBeginningOfLine {
                    stop_at_soft_wraps: true,
                    stop_at_indent: false,
                },
                window,
                cx,
            ),
            Motion::End => editor.move_to_end_of_line(
                &e::MoveToEndOfLine {
                    stop_at_soft_wraps: true,
                },
                window,
                cx,
            ),
            Motion::PageUp if let Some(shown::Turn { rows: lines, .. }) = turn => editor.move_up_by_lines(&e::MoveUpByLines { lines }, window, cx),
            Motion::PageDown if let Some(shown::Turn { rows: lines, .. }) = turn => editor.move_down_by_lines(&e::MoveDownByLines { lines }, window, cx),
            Motion::PageUp => editor.move_page_up(&e::MovePageUp::default(), window, cx),
            Motion::PageDown => editor.move_page_down(&e::MovePageDown::default(), window, cx),
            Motion::Top => editor.move_to_beginning(&e::MoveToBeginning, window, cx),
            Motion::Bottom => editor.move_to_end(&e::MoveToEnd, window, cx),
            Motion::ParagraphUp => editor.move_to_start_of_paragraph(&e::MoveToStartOfParagraph, window, cx),
            Motion::ParagraphDown => editor.move_to_end_of_paragraph(&e::MoveToEndOfParagraph, window, cx),
            Motion::PageTop | Motion::PageBottom => {
                // Стільки рядків угору чи вниз, скільки до краю видимого:
                // колонка лишається, як у `edit_move_up`.
                let snapshot = editor.snapshot(window, cx);
                let top = snapshot.scroll_position().y.max(0.).ceil() as u32;
                let rows = editor.visible_line_count().unwrap_or(rows).floor().max(1.) as u32;
                let display = editor.display_snapshot(cx);
                let head = editor.selections.newest_display(&display).head().row().0;
                if motion == Motion::PageTop {
                    for _ in top..head {
                        editor.move_up(&zed_actions::editor::MoveUp, window, cx);
                    }
                } else {
                    for _ in head..(top + rows).saturating_sub(1) {
                        editor.move_down(&zed_actions::editor::MoveDown, window, cx);
                    }
                }
            }
            Motion::ScrollUp | Motion::ScrollDown => {
                let up = motion == Motion::ScrollUp;
                let mut position = editor.scroll_position(cx);
                position.y = (position.y + if up { -1. } else { 1. }).max(0.);
                editor.set_scroll_position(position, window, cx);
                if up {
                    editor.move_up(&zed_actions::editor::MoveUp, window, cx);
                } else {
                    editor.move_down(&zed_actions::editor::MoveDown, window, cx);
                }
            }
        });
        self.turned(cx);
    }

    /// Рух курсора без позначки (`CK_TopOnScreen`, `CK_BottomOnScreen`, R-34).
    pub fn move_plain<T: 'static>(&self, motion: Motion, window: &mut Window, cx: &mut Context<T>) {
        self.move_cursor(motion, window, cx);
    }

    /// Sht-рух / Alt-рух (`CK_Mark*`, `CK_MarkColumn*`): курсор на кінці
    /// блоку — блок росте; інакше новий блок від курсора (`edit.c:3425`).
    /// У режимі Sht-F3 / Alt-F3 кінець і так іде за курсором.
    pub fn mark_move<T: 'static>(&mut self, kind: MarkKind, motion: Motion, window: &mut Window, cx: &mut Context<T>) {
        let cursor = self.cursor(cx);
        let snapshot = self.snapshot(cx);
        let (following, at_end) = match &self.marks {
            Some(Marks::Block(block)) => match block.end {
                None => (true, true),
                Some(end) => (false, end.to_offset(&snapshot).0 == cursor),
            },
            _ => (false, false),
        };
        match &mut self.marks {
            Some(Marks::Block(block)) if at_end => block.kind = kind,
            _ => self.new_block(kind, cursor, None, cx),
        }
        self.move_cursor(motion, window, cx);
        if !following {
            let end = self.cursor(cx);
            let end = self.anchor(end, cx);
            if let Some(Marks::Block(block)) = &mut self.marks {
                block.end = Some(end);
            }
        }
    }

    /// Sht-F3 / Alt-F3: режим позначки без Sht — почати блок від курсора;
    /// удруге — зафіксувати кінець (`edit_mark_cmd`).
    pub fn mark_toggle<T: 'static>(&mut self, kind: MarkKind, cx: &mut Context<T>) {
        let cursor = self.cursor(cx);
        let end = self.anchor(cursor, cx);
        match &mut self.marks {
            Some(Marks::Block(block)) if block.end.is_none() => block.end = Some(end),
            _ => self.new_block(kind, cursor, None, cx),
        }
    }

    /// `MarkWord` / `MarkLine` / `MarkAll` / `Unmark`: готовий блок MC.
    pub fn mark_preset<T: 'static>(&mut self, what: MarkPreset, window: &mut Window, cx: &mut Context<T>) {
        let cursor = self.cursor(cx);
        let text = self.text(cx);
        let range = match what {
            MarkPreset::Unmark => {
                self.marks = None;
                return;
            }
            MarkPreset::All => 0..text.len(),
            // `edit_mark_current_line_cmd`: від початку рядка до його кінця.
            MarkPreset::Line => {
                let at = text.clip(cursor);
                text.line_start(at).get()..text.line_end(at).get()
            }
            // `edit_get_current_word_extents`.
            MarkPreset::Word => {
                let word = text.word_around(text.clip(cursor), |c| c.is_alphanumeric() || c == '_');
                word.start.get()..word.end.get()
            }
        };
        self.set_cursor(cursor, window, cx);
        self.new_block(MarkKind::Stream, range.start, Some(range.end), cx);
    }

    /// Блок MC від початку рядка `first` до кінця рядка `last` (з 1),
    /// курсор — на `first`: посилання `файл#L10-L20` (bigjob
    /// claude-code-support CS-11.1).
    pub fn mark_lines<T: 'static>(&mut self, first: u32, last: u32, window: &mut Window, cx: &mut Context<T>) {
        let text = self.text(cx);
        let line_start = |line: u32| -> usize {
            if line <= 1 {
                return 0;
            }
            text.match_indices('\n').nth(line as usize - 2).map_or(text.len(), |(i, _)| i + 1)
        };
        let start = line_start(first);
        let end = text.line_end(text.clip(line_start(last.max(first)))).get();
        self.set_cursor(start, window, cx);
        self.new_block(MarkKind::Stream, start, Some(end), cx);
    }

    /// Шматки виділення за регекспом (SPEC I-19.8a) у межах `scope`.
    pub fn set_pieces<T: 'static>(&mut self, pieces: Vec<Range<usize>>, scope: Range<usize>, cx: &mut Context<T>) {
        let snapshot = self.snapshot(cx);
        let anchor = |at: usize| snapshot.anchor_before(offsets::at(&snapshot, at));
        self.marks = Some(Marks::Pieces(Pieces {
            pieces: pieces.into_iter().map(|r| anchor(r.start)..anchor(r.end)).collect(),
            scope: anchor(scope.start)..anchor(scope.end),
        }));
    }

    /// Alt-\*: інверсія — виділено все, чого не було, у межах пошуку
    /// (шматки) або всього файла.
    pub fn invert_marks<T: 'static>(&mut self, cx: &mut Context<T>) {
        let ranges = self.ranges(false, cx);
        let snapshot = self.snapshot(cx);
        let scope = match &self.marks {
            Some(Marks::Pieces(p)) => p.scope.start.to_offset(&snapshot).0..p.scope.end.to_offset(&snapshot).0,
            _ => 0..self.text(cx).len(),
        };
        let inverted = marks::complement(&ranges, scope.clone());
        self.set_pieces(inverted, scope, cx);
    }

    /// Правки одним кроком Undo.
    fn edit<T: 'static>(&self, edits: Vec<(Range<usize>, String)>, window: &mut Window, cx: &mut Context<T>) {
        let snapshot = self.snapshot(cx);
        let edits: Vec<_> = edits.into_iter().map(|(r, t)| (offsets::range(&snapshot, r), t)).collect();
        self.editor.update(cx, |editor, cx| {
            editor.transact(window, cx, |editor, _, cx| editor.edit(edits, cx));
        });
    }

    /// Вертикальний блок: рядок і колонка його лівого верхнього кута,
    /// ширина й текст рядків.
    fn column_block<T: 'static>(&self, cx: &mut Context<T>) -> Option<(usize, usize, usize, Vec<String>)> {
        let Some(Marks::Block(block)) = &self.marks else {
            return None;
        };
        if block.kind != MarkKind::Column {
            return None;
        }
        let snapshot = self.snapshot(cx);
        let a = block.start.to_offset(&snapshot).0;
        let b = block.end.map_or(self.cursor(cx), |e| e.to_offset(&snapshot).0);
        let text = self.text(cx);
        let tab = self.tab_size(cx);
        let ranges = marks::column_ranges(&text, a, b, tab);
        let width = marks::column_width(&text, a, b, tab);
        let row = marks::row_of(&text, a.min(b));
        let col = column_at(&text, a, tab).min(column_at(&text, b, tab));
        let pieces = ranges.iter().map(|r| text.part(text.clip_range(r.clone())).to_string()).collect();
        Some((row, col, width, pieces))
    }

    /// Вертикальний блок `pieces` з рядка й колонки курсора; новим блоком
    /// стає вставлене (`edit_insert_column_of_text`, `edit_set_markers`).
    fn insert_column<T: 'static>(&mut self, pieces: &[String], width: usize, window: &mut Window, cx: &mut Context<T>) {
        let text = self.text(cx);
        let tab = self.tab_size(cx);
        let cursor = self.cursor(cx);
        let row = marks::row_of(&text, cursor);
        let col = column_at(&text, cursor, tab);
        let edits = marks::column_insert(&text, row, col, pieces, width, tab);
        self.edit(edits, window, cx);
        let text = self.text(cx);
        let start = marks::offset_at(&text, row, col, tab);
        let end = marks::offset_at(&text, row + pieces.len().saturating_sub(1), col + width, tab);
        self.new_block(MarkKind::Column, start, Some(end), cx);
        self.set_cursor(start, window, cx);
    }

    /// F5 (`edit_block_copy_cmd`): копія перед курсором, курсор на місці.
    /// Блок лишається; вертикальний вставляється колонкою й стає новим
    /// блоком; шматки — кожен з нового рядка.
    /// `after` — «Cursor after inserted block»: курсор за вставленим.
    pub fn block_copy<T: 'static>(&mut self, after: bool, window: &mut Window, cx: &mut Context<T>) {
        if let Some((_, _, width, pieces)) = self.column_block(cx) {
            self.insert_column(&pieces, width, window, cx);
            return;
        }
        let Some(text) = self.block_text(cx) else {
            return;
        };
        let cursor = self.cursor(cx);
        let len = text.len();
        self.insert_ahead(cursor, text, window, cx);
        self.set_cursor(if after { cursor + len } else { cursor }, window, cx);
    }

    /// Вставка, що лягає перед межею виділення, яка стоїть рівно в точці
    /// вставки (`edit_insert_ahead` MC зсуває марки за `>=`): межа йде за
    /// вставлене, і блок не розтягується на нього (R-153). Набір звичайним
    /// `edit` межі не чіпає.
    fn insert_ahead<T: 'static>(&mut self, at: usize, text: String, window: &mut Window, cx: &mut Context<T>) {
        let len = text.len();
        let snapshot = self.snapshot(cx);
        let here = |anchor: &Anchor| anchor.to_offset(&snapshot).0 == at;
        let (block_start, block_end) = match &self.marks {
            Some(Marks::Block(block)) => (here(&block.start), block.end.as_ref().is_some_and(here)),
            _ => (false, false),
        };
        let pieces: Vec<(bool, bool)> = match &self.marks {
            Some(Marks::Pieces(p)) => p.pieces.iter().map(|r| (here(&r.start), here(&r.end))).collect(),
            _ => Vec::new(),
        };
        self.edit(vec![(at..at, text)], window, cx);
        let snapshot = self.snapshot(cx);
        let moved = snapshot.anchor_before(MultiBufferOffset(at + len));
        match &mut self.marks {
            Some(Marks::Block(block)) => {
                if block_start {
                    block.start = moved;
                }
                if block_end {
                    block.end = Some(moved);
                }
            }
            Some(Marks::Pieces(p)) => {
                for (range, (start, end)) in p.pieces.iter_mut().zip(pieces) {
                    if start {
                        range.start = moved;
                    }
                    if end {
                        range.end = moved;
                    }
                }
            }
            None => {}
        }
    }

    /// F6 (`edit_block_move_cmd`): виділення переїжджає до курсора й там
    /// лишається виділеним; курсор усередині виділення — нічого.
    pub fn block_move<T: 'static>(&mut self, after: bool, window: &mut Window, cx: &mut Context<T>) {
        let ranges = self.ranges(false, cx);
        if ranges.is_empty() {
            return;
        }
        let cursor = self.cursor(cx);
        if let Some((row, col, width, pieces)) = self.column_block(cx) {
            // Курсор у першому рядку блоку, між його колонками, — нічого.
            let text = self.text(cx);
            let tab = self.tab_size(cx);
            let x = column_at(&text, cursor, tab);
            let cursor_row = marks::row_of(&text, cursor);
            if cursor_row == row && x > col && x <= col + width {
                return;
            }
            // Курсор у рядках блоку правіше нього зсувається вліво на ширину.
            let x = if cursor_row >= row && cursor_row < row + pieces.len() {
                if x > col + width {
                    x - width
                } else if x > col {
                    col
                } else {
                    x
                }
            } else {
                x
            };
            self.edit(ranges.into_iter().map(|r| (r, String::new())).collect(), window, cx);
            let text = self.text(cx);
            let at = marks::offset_at(&text, cursor_row, x, tab);
            self.set_cursor(at, window, cx);
            self.insert_column(&pieces, width, window, cx);
            return;
        }
        if ranges.iter().any(|r| cursor > r.start && cursor < r.end) {
            return;
        }
        let text = self.text(cx);
        let moved = marks::joined(&text, &ranges);
        let before: usize = ranges.iter().filter(|r| r.end <= cursor).map(|r| r.len()).sum();
        let at = cursor - before;
        let snapshot = self.snapshot(cx);
        let deletes: Vec<_> = ranges.iter().map(|r| (offsets::range(&snapshot, r.clone()), String::new())).collect();
        // Місце вставки — у буфері після видалень.
        let insert = offsets::after_edit(at)..offsets::after_edit(at);
        self.editor.update(cx, |editor, cx| {
            editor.transact(window, cx, |editor, _, cx| {
                editor.edit(deletes, cx);
                editor.edit([(insert, moved.clone())], cx);
            });
        });
        self.new_block(MarkKind::Stream, at, Some(at + moved.len()), cx);
        self.set_cursor(if after { at + moved.len() } else { at }, window, cx);
    }

    /// Видаляє виділене одним кроком Undo; `false` — виділення нема.
    fn delete_marked<T: 'static>(&mut self, window: &mut Window, cx: &mut Context<T>) -> bool {
        let ranges = self.ranges(false, cx);
        let Some(first) = ranges.first().map(|r| r.start) else {
            return false;
        };
        self.edit(ranges.into_iter().map(|r| (r, String::new())).collect(), window, cx);
        self.marks = None;
        self.set_cursor(first, window, cx);
        true
    }

    /// F8 (`edit_block_delete_cmd`): виділене геть; нема — рядок.
    pub fn block_remove<T: 'static>(&mut self, window: &mut Window, cx: &mut Context<T>) {
        if !self.delete_marked(window, cx) {
            self.editor.update(cx, |editor, cx| {
                editor.delete_line(&editor::actions::DeleteLine, window, cx)
            });
        }
    }

    /// Alt-Del: виділене геть без кліпборда; нема — нічого.
    pub fn block_delete<T: 'static>(&mut self, window: &mut Window, cx: &mut Context<T>) {
        self.delete_marked(window, cx);
    }

    /// Ctl-Ins / Sht-Del: виділене в кліпборд; вирізати — ще й
    /// видалити.
    pub fn store<T: 'static>(&mut self, cut: bool, window: &mut Window, cx: &mut Context<T>) {
        let Some(text) = self.block_text(cx) else {
            return;
        };
        // Вертикальний блок — ще й поданням з ознакою колонки, як
        // `VERTICAL_MAGIC` у clipfile MC (`editcmd.c:1585`): Sht-Ins
        // покладе його знову колонкою (R-152). Інші програми бачать текст.
        match self.column_block(cx) {
            Some((_, _, width, pieces)) => {
                let column = format!("{width}\n{}", pieces.join("\n"));
                mc_clipboard::write_text_with(text, vec![(COLUMN_MIME.to_string(), column.into_bytes())], cx);
            }
            None => mc_clipboard::write_text(text, cx),
        }
        if cut {
            self.delete_marked(window, cx);
        }
    }

    /// Sht-Ins: текст кліпборда в курсор як є — без переставляння
    /// відступів Zed; вертикальний блок з Ctl-Ins — колонкою
    /// (`edit.c:2057`).
    pub fn paste<T: 'static>(&mut self, after: bool, window: &mut Window, cx: &mut Context<T>) {
        if let Some(column) = mc_clipboard::read_extra(COLUMN_MIME, cx)
            && let Some((width, pieces)) = column.split_once('\n').and_then(|(width, rest)| Some((width.parse::<usize>().ok()?, rest.split('\n').map(str::to_string).collect::<Vec<_>>())))
        {
            self.insert_column(&pieces, width, window, cx);
            return;
        }
        let Some(text) = mc_clipboard::read_text(cx) else {
            return;
        };
        self.insert_text(&text, after, window, cx);
    }

    /// Уміст файла (Insert file) у позицію курсора: лише `Decoded` (OP-3.3).
    pub fn insert_file_text<T: 'static>(&mut self, decoded: &mc_textfile::Decoded, after: bool, window: &mut Window, cx: &mut Context<T>) {
        self.insert_text(decoded.text(), after, window, cx);
    }

    /// Текст у курсор одним кроком Undo (`edit_insert_file`); `after` —
    /// курсор за вставленим («Cursor after inserted block»), інакше на місці.
    pub fn insert_text<T: 'static>(&mut self, text: &str, after: bool, window: &mut Window, cx: &mut Context<T>) {
        let cursor = self.cursor(cx);
        self.insert_ahead(cursor, text.to_string(), window, cx);
        self.set_cursor(if after { cursor + text.len() } else { cursor }, window, cx);
    }

    /// Натиснута миша: клік — порожнє виділення, тобто виділення нема;
    /// протягування дасть нове.
    pub fn mouse_down(&mut self) {
        self.marks = None;
        self.mirrored.borrow_mut().clear();
    }

    /// Відпущена миша: виділення Zed уже перенесено в наше — лишається
    /// курсор на його голові.
    pub fn mouse_up<T: 'static>(&mut self, window: &mut Window, cx: &mut Context<T>) {
        let head = offsets::at(&self.snapshot(cx), self.cursor(cx));
        let many = self.editor.update(cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            let all = editor.selections.all::<MultiBufferOffset>(&display);
            all.len() > 1 || all.iter().any(|s| s.start != s.end)
        });
        if many {
            self.editor.update(cx, |editor, cx| {
                editor.change_selections(Default::default(), window, cx, |s| s.select_ranges([head..head]))
            });
        }
        self.mirrored.borrow_mut().clear();
    }

    /// Ліву кнопку натиснуто в `at`: протягування, якщо буде, почнеться з того
    /// знака, що був під мишею тепер, — текст міг саме їхати.
    pub fn drag_start<T: 'static>(&mut self, at: gpui::Point<gpui::Pixels>, cx: &mut Context<T>) {
        self.drag_from = self.offset_under(at, cx);
    }

    /// Протягування мишею (I-4.17e): жест розпізнало вікно, тож це не клік —
    /// редактор лише позначає блок від точки натискання (`drag_start`) до миші
    /// `head`, а каретка стоїть. `column` — вертикальний блок (Alt). Поки миша за
    /// краєм, вікно гортає текст до неї й повторює виклик.
    pub fn drag_block<T: 'static>(&mut self, head: gpui::Point<gpui::Pixels>, column: bool, cx: &mut Context<T>) {
        let Some(from) = self.drag_from else { return };
        let Some(to) = self.offset_under(head, cx) else { return };
        self.new_block(if column { MarkKind::Column } else { MarkKind::Stream }, from, Some(to), cx);
        self.mirrored.borrow_mut().clear();
    }

    /// Байт тексту під точкою вікна — за останньою намальованою розкладкою.
    fn offset_under<T: 'static>(&self, position: gpui::Point<gpui::Pixels>, cx: &mut Context<T>) -> Option<usize> {
        self.editor.update(cx, |editor, cx| {
            let (point, _) = editor.display_point_at(position)?;
            let display = editor.display_snapshot(cx);
            let point = display.display_point_to_point(point, text::Bias::Left);
            Some(offsets::byte(display.buffer_snapshot().point_to_offset(point)))
        })
    }

    /// Виділення Zed стає нашим: одне — блоком, кілька — вертикальним блоком.
    /// Протягування мишею сюди не доходить (I-4.17e); виділення Zed дає
    /// подвійний і потрійний клік — слово й рядок.
    fn mirror_zed_selection<T: 'static>(&mut self, cx: &mut Context<T>) {
        let selections = self.editor.update(cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            editor
                .selections
                .all::<MultiBufferOffset>(&display)
                .into_iter()
                .map(|s| (s.tail().0, s.head().0))
                .collect::<Vec<_>>()
        });
        let key: Vec<Range<usize>> = selections.iter().map(|(t, h)| *t..*h).collect();
        if (selections.len() == 1 && selections[0].0 == selections[0].1) || *self.mirrored.borrow() == key {
            return;
        }
        *self.mirrored.borrow_mut() = key;
        let (first, last) = (selections[0], selections[selections.len() - 1]);
        if selections.len() > 1 {
            self.new_block(MarkKind::Column, first.0, Some(last.1), cx);
        } else {
            self.new_block(MarkKind::Stream, first.0, Some(first.1), cx);
        }
    }

    /// Підсвітка виділення стилем `editmarked` (чорне на cyan, без кольорів
    /// синтаксису). Спершу — перенесення виділення миші.
    pub fn sync_block<T: 'static>(&mut self, style: HighlightStyle, cx: &mut Context<T>) {
        self.mirror_zed_selection(cx);
        let ranges = self.ranges(false, cx);
        if *self.shown_marks.borrow() == ranges {
            return;
        }
        *self.shown_marks.borrow_mut() = ranges.clone();
        self.editor.update(cx, |editor, cx| {
            if ranges.is_empty() {
                editor.clear_highlights(editor::HighlightKey::Editor, cx);
                return;
            }
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let anchors = ranges
                .iter()
                .map(|r| {
                    let r = offsets::range(&snapshot, r.clone());
                    snapshot.anchor_before(r.start)..snapshot.anchor_before(r.end)
                })
                .collect();
            editor.highlight_text(editor::HighlightKey::Editor, anchors, style, cx);
        });
    }
}

/// Знак слова: літера, цифра, `_`.
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Початки `word` у `text`, де воно стоїть цілим словом.
fn same_words<'a>(text: &'a str, word: &'a str) -> impl Iterator<Item = usize> + 'a {
    text.match_indices(word).map(|(at, _)| at).filter(move |at| {
        let before = text.get(..*at).and_then(|before| before.chars().next_back());
        let after = text.get(at + word.len()..).and_then(|after| after.chars().next());
        !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
    })
}

/// Тло рядка закладки з теми (`mc_theme::BookmarkColors`).
fn bookmark_bg(cx: &gpui::App, kind: BookmarkKind) -> gpui::Hsla {
    cx.try_global::<mc_theme::BookmarkColors>().map_or(gpui::Hsla::default(), |colors| match kind {
        BookmarkKind::User => colors.user.bg,
        BookmarkKind::Found => colors.found.bg,
    })
}

/// Набране в режимі заміни: кожен курсор заміняє знак під собою, крім кінця
/// рядка (`edit_execute_cmd`: `edit_delete`, коли знак не `\n`), і стає за
/// набраним.
fn overwrite_input(editor: &Entity<editor::Editor>, text: &str, window: &mut Window, cx: &mut gpui::App) {
    editor.update(cx, |editor, cx| {
        if editor.read_only(cx) {
            return;
        }
        let display = editor.display_snapshot(cx);
        let buffer = editor.buffer().read(cx).snapshot(cx);
        let mut edits = Vec::new();
        let mut cursors = Vec::new();
        let mut shift = 0isize;
        for selection in editor.selections.all::<MultiBufferOffset>(&display) {
            let (start, mut end) = (offsets::byte(selection.start), offsets::byte(selection.end));
            if start == end
                && let Some(c) = buffer.chars_at(selection.start).next()
                && c != '\n'
            {
                end += c.len_utf8();
            }
            let at = (start as isize + shift) as usize + text.len();
            cursors.push(offsets::after_edit(at)..offsets::after_edit(at));
            shift += text.len() as isize - (end - start) as isize;
            edits.push((selection.start..offsets::at(&buffer, end), text.to_string()));
        }
        editor.transact(window, cx, |editor, window, cx| {
            editor.edit(edits, cx);
            editor.change_selections(
                editor::SelectionEffects::scroll(editor::scroll::Autoscroll::fit()),
                window,
                cx,
                |s| s.select_ranges(cursors),
            );
        });
    });
}

/// Екранна колонка байта `at` у своєму рядку.
fn column_at(text: &str, at: usize, tab: usize) -> usize {
    let at = text.clip(at);
    let line = text.part(text.line_start(at)..at);
    line.screen_col(line.end(), tab).get()
}

/// Верх останньої сторінки переглядача: низ екрана — на останньому рядку
/// файла. Порожній рядок після фінального переводу рядка рядком файла не є
/// (`mcview_moveto_bottom`, `viewer/move.c:262`; codeReview261009 #26).
/// Перший рядок останньої сторінки; `rows` — висота з `prepare`, поки Zed
/// своєї не знає.
fn last_page_y(editor: &mut editor::Editor, rows: f64, window: &mut Window, cx: &mut Context<editor::Editor>) -> f64 {
    let rows = editor.visible_line_count().unwrap_or(rows);
    let snapshot = editor.snapshot(window, cx).display_snapshot;
    let mut last = snapshot.max_point().row();
    if last.0 > 0 && snapshot.line_len(last) == 0 {
        last.0 -= 1;
    }
    (last.0 as f64 + 1. - rows).max(0.)
}

/// Видимий текст тіла для сітки екрана (I-4.25, grid-twin GT-1.2):
/// `rows` екранних рядків від першого видимого, з горизонтальної
/// прокрутки, не довші за `columns` клітинок; і відступ тексту від
/// лівого краю редактора — ширина гуттера. Довгий рядок не копіюється
/// далі видимого.
pub fn visible_lines(editor: &Entity<editor::Editor>, rows: usize, columns: usize, window: &mut Window, cx: &mut gpui::App) -> (gpui::Pixels, Vec<String>) {
    editor.update(cx, |editor, cx| {
        let style = editor.style(cx).clone();
        let font_id = window.text_system().resolve_font(&style.text.font());
        let font_size = style.text.font_size.to_pixels(window.rem_size());
        let snapshot = editor.snapshot(window, cx);
        let gutter = snapshot.gutter_dimensions(font_id, font_size, &style, window, cx);
        let scroll = snapshot.scroll_position();
        let first = shown::top(editor, cx).max(0.).floor() as u32;
        let skip = scroll.x.max(0.).floor() as usize;
        let mut lines = vec![String::new()];
        let mut used = 0;
        'chunks: for chunk in snapshot.display_snapshot.text_chunks(editor::display_map::DisplayRow(first)) {
            for (i, part) in chunk.split('\n').enumerate() {
                if i > 0 {
                    if lines.len() >= rows {
                        break 'chunks;
                    }
                    lines.push(String::new());
                    used = 0;
                }
                for (cell, width) in mc_text::column::cells(part) {
                    if used >= skip + columns {
                        break;
                    }
                    if used >= skip {
                        lines.last_mut().expect("рядок").push_str(cell);
                    }
                    used += width;
                }
            }
        }
        (gutter.full_width(), lines)
    })
}

/// Ширина переносу редактора з полем шириною `width` — та сама формула, що
/// й розкладка Zed (`element.rs`, `prepaint`): поле мінус смуга номерів з її
/// відступом і мінус дві колонки запасу справа; без переносу —
/// `MAX_LINE_LEN / 2` колонок. Смуг прокрутки й мінікарти наші редактори не
/// мають.
fn wrap_width(editor: &mut editor::Editor, wrap_on: bool, width: gpui::Pixels, window: &mut Window, cx: &mut Context<editor::Editor>) -> Option<gpui::Pixels> {
    let style = editor.style(cx).clone();
    let font_id = window.text_system().resolve_font(&style.text.font());
    let font_size = style.text.font_size.to_pixels(window.rem_size());
    let em_width = window.text_system().em_width(font_id, font_size).ok()?;
    if !wrap_on {
        return Some((window.text_system().em_layout_width(font_id, font_size) * 512.).ceil());
    }
    let gutter = editor.snapshot(window, cx).gutter_dimensions(font_id, font_size, &style, window, cx);
    Some(width - gutter.width - gutter.margin - em_width * 2.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn те_саме_слово_лише_цілим() {
        let text = "side sideways (side) їside inside side_1 side";
        let at: Vec<usize> = same_words(text, "side").collect();
        assert_eq!(at, [0, 15, text.len() - 4]);
    }
}
