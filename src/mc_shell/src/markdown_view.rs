//! Markdown у переглядачі: відрендерений документ у вигляді відповідей Claude
//! Web (DR-054) — тепле світле тло, шрифт із засічками, колонка по центру, код
//! у блоках. Рушій — `MarkdownElement` Zed. Сирий текст — у редакторі (F4,
//! SPEC I-18.10).
//!
//! Документ поділено на шматки — блоки верхнього рівня (абзац, заголовок,
//! список, код, таблиця), і малюються лише видимі, як файли в панелі: кадр не
//! залежить від довжини документа (DR-073). Шматок розбирається, коли його
//! вперше видно.

use std::collections::HashMap;
use std::cell::RefCell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Entity, FontStyle, FontWeight, IntoElement, ListOffset, ListState, ParentElement, Pixels,
    StyleRefinement, Styled, TextStyle, TextStyleRefinement, UnderlineStyle, div, point, px,
};
use markdown::{HeadingLevelStyles, Markdown, MarkdownElement, MarkdownStyle};
use mc_theme::markdown::{MarkdownTheme, Metrics, Syntax};

use super::*;
use mc_textfile::usertext::UserText as _;

/// Колонка тексту — від ширини вікна: на широкому — частка вікна з теми, на
/// вузькому (`narrow_below`) — уся ширина з полями (DR-090).
fn column_width(window: Pixels, m: &Metrics) -> Pixels {
    if window >= m.narrow_below { window * m.column_width } else { window }
}

/// Шматок документа: байти й рядки джерела.
struct Block {
    range: Range<usize>,
    /// Перший рядок (з нуля) і рядків у шматку.
    line: u32,
    lines: u32,
    /// Заголовок: щільно над своїм текстом, як у Claude Web.
    heading: bool,
}

pub(crate) struct MarkdownView {
    pub path: PathBuf,
    source: Arc<str>,
    blocks: Rc<Vec<Block>>,
    /// Розібрані шматки — з'являються, коли шматок уперше видно.
    parsed: Rc<RefCell<Vec<Option<Entity<Markdown>>>>>,
    /// Визначення посилань `[мітка]: адреса` — додаються до кожного шматка:
    /// вони діють на весь документ, а шматок розбирається окремо.
    definitions: Rc<str>,
    registry: Arc<language::LanguageRegistry>,
    list: ListState,
    /// Рядків у джерелі — рахуються раз, а не щокадру.
    total_lines: u32,
    /// Шматок, що має стати згори. Перша розкладка нового списку прокручує
    /// його на початок, тож запит повторюється одразу після неї.
    pending_top: Rc<std::cell::Cell<Option<usize>>>,
}

/// Блоки верхнього рівня джерела — за подіями того самого парсера з тими
/// самими опціями, що в `markdown`.
fn split(source: &str) -> (Vec<Block>, String) {
    use pulldown_cmark::{Event, Parser};
    let mut ranges: Vec<(Range<usize>, bool)> = Vec::new();
    let mut heading = false;
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut parser = Parser::new_ext(source, markdown::parser::PARSE_OPTIONS).into_offset_iter();
    for (event, range) in parser.by_ref() {
        match event {
            Event::Start(tag) => {
                if depth == 0 {
                    start = range.start;
                    heading = matches!(tag, pulldown_cmark::Tag::Heading { .. });
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    ranges.push((start..range.end, heading));
                }
            }
            _ if depth == 0 => ranges.push((range, false)),
            _ => {}
        }
    }
    let definitions: String = parser
        .reference_definitions()
        .iter()
        .map(|(label, def)| match &def.title {
            Some(title) => format!("\n[{label}]: <{}> \"{title}\"", def.dest),
            None => format!("\n[{label}]: <{}>", def.dest),
        })
        .collect();
    let mut blocks = Vec::with_capacity(ranges.len());
    let (mut line, mut at) = (0u32, 0usize);
    for (range, heading) in ranges {
        line += source.part(source.clip_range(at..range.start)).matches('\n').count() as u32;
        at = range.start;
        let lines = source.part(source.clip_range(range.clone())).trim_end_matches('\n').matches('\n').count() as u32 + 1;
        blocks.push(Block { range, line, lines, heading });
    }
    (blocks, definitions)
}

/// Рядок джерела (з нуля), що згори: рядок верхнього шматка, а в довгому
/// шматку, прокрученому частково, — пропорційно прокрученому.
fn top_line(list: &ListState, blocks: &[Block]) -> u32 {
    let top = list.logical_scroll_top();
    let Some(block) = blocks.get(top.item_ix) else {
        return blocks.last().map_or(0, |b| b.line + b.lines - 1);
    };
    let height = list.bounds_for_item(top.item_ix).map(|b| b.size.height);
    let inside = match height {
        Some(height) if height > px(0.) && block.lines > 1 => {
            ((top.offset_in_item / height) * block.lines as f32).floor() as u32
        }
        _ => 0,
    };
    block.line + inside.min(block.lines - 1)
}

impl MarkdownView {
    /// Документ із тексту — незбережений буфер редактора (F3 з редактора).
    pub(crate) fn from_text(path: &Path, text: String, cx: &mut App) -> Self {
        let registry = mc_editor::language_registry(cx);
        let (blocks, definitions) = split(&text);
        // Як редактор: рядок після останнього `\n` теж рядок.
        let total_lines = text.matches('\n').count() as u32 + 1;
        let count = blocks.len();
        // Невиміряний шматок — за оцінкою з числа рядків, щоб прокрутка
        // сторінками й відсоток мали сенс ще до показу.
        let lines: u32 = blocks.iter().map(|b| b.lines).sum();
        let average = (lines as f32 / count.max(1) as f32) * 26.;
        Self {
            path: path.to_path_buf(),
            source: text.into(),
            blocks: Rc::new(blocks),
            parsed: Rc::new(RefCell::new(vec![None; count])),
            definitions: definitions.into(),
            registry,
            list: ListState::new(count, gpui::ListAlignment::Top, px(600.)).with_uniform_item_height(px(average)),
            pending_top: Default::default(),
            total_lines,
        }
    }

    /// Джерело документа.
    pub(crate) fn source(&self) -> &str {
        &self.source
    }

    /// Рядок джерела (з нуля), що згори.
    pub(crate) fn top_line(&self) -> u32 {
        top_line(&self.list, &self.blocks)
    }

    /// Рядків у джерелі.
    pub(crate) fn lines(&self) -> u32 {
        self.total_lines
    }

    /// Байт початку рядка джерела `line` (з нуля).
    pub(crate) fn line_offset(&self, line: u32) -> usize {
        if line == 0 {
            return 0;
        }
        self.source
            .match_indices('\n')
            .nth(line as usize - 1)
            .map_or(0, |(i, _)| i + 1)
    }

    /// Рядок джерела `line` (з нуля) — згори: шматок, у якому він лежить (між
    /// шматками — наступний).
    pub(crate) fn show_line_at_top(&self, line: u32) {
        let ix = self
            .blocks
            .iter()
            .position(|b| b.line + b.lines > line)
            .unwrap_or(self.blocks.len().saturating_sub(1));
        self.list.scroll_to(ListOffset {
            item_ix: ix,
            offset_in_item: px(0.),
        });
        self.pending_top.set(Some(ix));
    }

    /// Рядок заголовка зі slug `slug`, як рахує GitHub: малі літери, пробіли
    /// — дефіси, інші знаки, крім букв, цифр, `-` і `_`, — геть; повтори —
    /// `-1`, `-2`.
    pub(crate) fn heading_line(&self, slug: &str) -> Option<u32> {
        let wanted = slug.to_lowercase();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for block in self.blocks.iter().filter(|b| b.heading) {
            let base = heading_slug(self.source.part(self.source.clip_range(block.range.clone())));
            let count = seen.entry(base.clone()).or_insert(0);
            let slug = if *count == 0 { base.clone() } else { format!("{base}-{count}") };
            *count += 1;
            if slug == wanted {
                return Some(block.line);
            }
        }
        None
    }

    /// Прокрутка на `delta` пікселів.
    pub(crate) fn scroll_by(&self, delta: Pixels) {
        self.list.scroll_by(delta);
    }

    pub(crate) fn scroll_to(&self, bottom: bool) {
        if bottom {
            self.list.scroll_to_end();
        } else {
            self.list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        }
    }

    /// Висота видимої частини — для сторінкової прокрутки.
    pub(crate) fn page(&self) -> Pixels {
        self.list.viewport_bounds().size.height
    }

    /// Рядок тексту — крок стрілок.
    pub(crate) fn line(metrics: &Metrics) -> Pixels {
        metrics.text_line
    }

    fn percent(&self) -> usize {
        if self.list.is_scrolled_to_end() != Some(false) {
            return 100;
        }
        (self.top_line() as usize * 100 / self.lines().max(1) as usize).min(100)
    }
}

/// Файл, який показується відрендереним.
pub(crate) fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mkd" | "mdown"))
}

impl McShell {
    /// Клік на посиланні в переглядачі Markdown (bigjob claude-code-support
    /// CS-11.1): адреса зі схемою — браузеру; шлях — файл у редакторі, з
    /// `#L<n>` — на рядку n, з `#L<n>-L<m>` — рядки n…m блоком. Шлях —
    /// відносно Markdown-файлу, а якщо там файла нема — відносно директорії
    /// проєкту, де Markdown-файл лежить.
    pub(crate) fn open_doc_link(&mut self, url: &str, md: &mc_vfs::VfsPath, window: &mut Window, cx: &mut Context<Self>) {
        if url.contains("://") || url.starts_with("mailto:") {
            cx.open_url(url);
            return;
        }
        let (path, fragment) = url.split_once('#').unwrap_or((url, ""));
        let path = percent_decode(path);
        let (first, last) = line_fragment(fragment);
        // `#розділ` у тому самому документі — прокрутка до заголовка, а не
        // редактор (codeReview261006 #46).
        if path.is_empty() && first.is_none() && !fragment.is_empty() {
            let slug = percent_decode(fragment);
            match self.active_markdown().and_then(|view| view.heading_line(&slug)) {
                Some(line) => {
                    if let Some(view) = self.active_markdown() {
                        view.show_line_at_top(line);
                    }
                    cx.notify();
                }
                None => self.notice(format!("No such heading: #{slug}"), cx),
            }
            return;
        }
        // Кандидати — на тій самій машині, що й документ (B-123): посилання з
        // файла на сервері — файл того самого сервера.
        let mut candidates: Vec<mc_vfs::VfsPath> = Vec::new();
        if path.is_empty() {
            candidates.push(md.clone());
        } else if Path::new(&path).is_absolute() {
            candidates.push(md.with_path_on_machine(Path::new(&path)));
        } else {
            if let Some(dir) = md.parent() {
                candidates.push(path.split('/').filter(|part| !part.is_empty()).fold(dir, |at, part| at.join(part)));
            }
            // Далі — каталог проєкту звіту, а звіт поза проєктами — каталог
            // поточного проєкту (PJ-6.1).
            if let Some(local) = md.as_local() {
                let current = || self.current_project().and_then(|p| self.project_local_dir(&p.name));
                if let Some(project) = self.project_dir_of(local).or_else(current) {
                    candidates.push(mc_vfs::VfsPath::Local(project.join(&path)));
                }
            }
        }
        // Кандидати питаються разом, перший файл серед них — той.
        let work = move |host: mc_session::Session| async move {
            let probes: Vec<_> = candidates.iter().map(|c| (c.clone(), host.files().metadata(c, true))).collect();
            for (candidate, probe) in probes {
                if matches!(probe.await, Ok(ref meta) if !meta.is_dir()) {
                    return Some(candidate);
                }
            }
            None
        };
        // Файл — з екрана, де клацнули посилання, поки він той самий.
        self.call_result_in(self.screen_target(), crate::call::Call::action(), work, move |this, found, window, cx| match found {
            Some(file) => {
                let at = crate::open::At::Caret(mc_text::column::TextPos::at_line(first.unwrap_or(1), mc_text::column::CharCol::new(0)));
                this.open_file(crate::open::OpenRequest::edit(file).at(at).mark(last.filter(|_| first.is_some())), window, cx)
            }
            None => this.notice(format!("No such file: {path}"), cx),
        }, window, cx);
    }

    pub(crate) fn render_markdown(&self, window: &Window) -> AnyElement {
        let Some(view) = self.active_markdown() else {
            return div().into_any_element();
        };
        let columns = self.metrics.columns_in(window.viewport_size().width);
        // Рядок стану — як у переглядачі сирців: ім'я файла, рядок джерела
        // згори й скільки прочитано.
        let shown_top = view.top_line();
        let right = format!("{:>9}/{}  {:>3}%", shown_top + 1, view.lines(), view.percent());
        // Тимчасова копія файла з сервера чи архіву — під адресою оригіналу.
        let shown = self.file().map_or_else(|| view.path.to_string_lossy().into_owned(), crate::views::FileScreen::shown_name);
        let name = mc_text::truncate_middle(&shown, columns.saturating_sub(right.len() + 2).max(1));
        let status = format!(
            "{}{right}",
            pad_right(&name, columns.saturating_sub(right.len()))
        );
        let theme = Rc::clone(&self.markdown_theme);
        let m = theme.metrics(self.conf.config().appearance.markdown_font_size);
        let style = markdown_style(&self.metrics, &self.theme, &theme, &m);
        let column = column_width(window.viewport_size().width, &m);
        let count = view.blocks.len();
        let blocks = Rc::clone(&view.blocks);
        let parsed = Rc::clone(&view.parsed);
        let definitions = Rc::clone(&view.definitions);
        let source = Arc::clone(&view.source);
        let registry = Arc::clone(&view.registry);
        // Посилання на файл і рядок (`шлях#L42`, CS-11.1) — відносно цього файла.
        // Посилання — відносно файла екрана, на його машині (B-123).
        let md = self.file().and_then(|file| file.named().cloned()).unwrap_or_else(|| mc_vfs::VfsPath::Local(view.path.clone()));
        // Розбір шматка — тут, у списку: список питає лише видимі.
        let item = move |ix: usize, _: &mut Window, cx: &mut App| -> AnyElement {
            let cached = parsed.borrow().get(ix).cloned().flatten();
            let markdown = match cached {
                Some(markdown) => markdown,
                None => {
                    let Some(block) = blocks.get(ix) else {
                        return div().into_any_element();
                    };
                    let text = format!("{}{}", source.part(source.clip_range(block.range.clone())), definitions);
                    let registry = registry.clone();
                    let markdown = cx.new(|cx| Markdown::new(text.into(), Some(registry), None, cx));
                    parsed.borrow_mut()[ix] = Some(markdown.clone());
                    markdown
                }
            };
            let heading = blocks.get(ix).is_some_and(|b| b.heading);
            div()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(column)
                        .px(m.column_margin)
                        // Кегль тексту `StyledText` бере з батька, а не з
                        // `base_text_style`.
                        .text_size(m.text)
                        // Висоту рядка абзаци й пункти списку теж беруть із
                        // батька (`height_is_multiple_of_line_height`).
                        .line_height(m.text_line)
                        // Відступи — з теми (`doc/MarkdownRender.md`): між
                        // блоками — `block` під кожним; над заголовком разом
                        // — `heading_before` (`mt` заголовка всередині
                        // елемента не діє: він перший у блоці); під ним —
                        // `heading_after`.
                        .pt(if ix == 0 {
                            m.document_top
                        } else if heading {
                            (m.heading_before - m.block).max(px(0.))
                        } else {
                            px(0.)
                        })
                        .pb(if ix + 1 == count {
                            m.document_bottom
                        } else if heading {
                            m.heading_after
                        } else {
                            m.block
                        })
                        .child(MarkdownElement::new(markdown, style.clone()).on_url_click({
                            let md = md.clone();
                            move |url, window, cx| {
                                let Some(Some(shell)) = window.root::<McShell>() else {
                                    cx.open_url(&url);
                                    return;
                                };
                                shell.update(cx, |this, cx| this.open_doc_link(&url, &md, window, cx));
                            }
                        })),
                )
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.background)
            .child(
                div()
                    .w_full()
                    .bg(self.theme.status_bar.bg)
                    .child(self.text(status, self.theme.status_bar, Some(columns))),
            )
            .child(gpui::list(view.list.clone(), item).flex_1().w_full())
            // Прокрутку (`show_line_at_top`, колесо) список застосовує під час
            // розкладки — уже після рядка стану: інший рядок згори —
            // перемалювати ще раз.
            .child({
                let list = view.list.clone();
                let blocks = Rc::clone(&view.blocks);
                let pending = Rc::clone(&view.pending_top);
                gpui::canvas(
                    move |_, window, _| {
                        if let Some(ix) = pending.take()
                            && list.logical_scroll_top().item_ix != ix
                        {
                            list.scroll_to(ListOffset {
                                item_ix: ix,
                                offset_in_item: px(0.),
                            });
                        }
                        if top_line(&list, &blocks) != shown_top {
                            window.on_next_frame(|window, _| window.refresh());
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0()
            })
            .into_any_element()
    }

    /// Прокрутка екрана Markdown клавішами переглядача. `false` — екран інший.
    pub(crate) fn markdown_scroll(&mut self, how: MarkdownScroll, cx: &mut Context<Self>) -> bool {
        let m = self.markdown_theme.metrics(self.conf.config().appearance.markdown_font_size);
        let Some(view) = self.active_markdown() else {
            return false;
        };
        match how {
            MarkdownScroll::Lines(n) => view.scroll_by(MarkdownView::line(&m) * n as f32),
            MarkdownScroll::Pages(n) => {
                let line = MarkdownView::line(&m);
                let page = (view.page() - line * 2.).max(line);
                view.scroll_by(page * n)
            }
            MarkdownScroll::Top => view.scroll_to(false),
            MarkdownScroll::Bottom => view.scroll_to(true),
        }
        cx.notify();
        true
    }
}

#[derive(Clone, Copy)]
pub(crate) enum MarkdownScroll {
    Lines(isize),
    Pages(f32),
    Top,
    Bottom,
}

/// Стиль документа з теми (`doc/MarkdownRender.md`): кольори — кроки шкал,
/// кеглі, інтервали й відступи — уже в цілих пікселях (`Metrics`).
fn markdown_style(metrics: &mc_text::TextMetrics, skin: &mc_theme::Theme, theme: &MarkdownTheme, m: &Metrics) -> MarkdownStyle {
    let c = &theme.colors;
    let mono: gpui::SharedString = theme.code_font.clone().map(Into::into).unwrap_or_else(|| metrics.font.family.clone());
    let heading = |level: usize| TextStyleRefinement {
        font_size: Some(m.headings[level - 1].into()),
        line_height: Some(m.heading_lines[level - 1].into()),
        font_weight: Some(FontWeight::BOLD),
        color: Some(c.heading),
        ..Default::default()
    };
    MarkdownStyle {
        base_text_style: TextStyle {
            font_family: theme.text_font.clone().into(),
            font_size: m.text.into(),
            line_height: m.text_line.into(),
            color: c.text,
            ..Default::default()
        },
        code_block: StyleRefinement::default()
            .font_family(mono.clone())
            .text_size(m.code)
            .line_height(m.code_line)
            .bg(c.code_block_background)
            .border_1()
            .border_color(c.code_block_border)
            .rounded(m.code_block_radius)
            .px(m.code_block_padding_x)
            .py(m.code_block_padding_y)
            .my(m.code_block_margin),
        code_block_overflow_x_scroll: true,
        inline_code: TextStyleRefinement {
            font_family: Some(mono),
            font_size: Some(m.code.into()),
            color: Some(c.inline_code_text),
            background_color: Some(c.inline_code_background),
            ..Default::default()
        },
        inline_code_border: Some(c.inline_code_border),
        inline_code_outset: Some(m.inline_code_outset),
        block_quote: TextStyleRefinement {
            color: Some(c.quote_text),
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        block_quote_border_color: c.quote_border,
        link: TextStyleRefinement {
            color: Some(c.link),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(c.link),
                wavy: false,
            }),
            ..Default::default()
        },
        rule_color: c.rule,
        syntax: std::sync::Arc::new(match &theme.syntax {
            Syntax::Editor => mc_theme::syntax_theme(&skin.palette),
            Syntax::Tags { default, tags } => mc_theme::syntax_theme_tags(*default, tags),
        }),
        selection_background_color: c.selection,
        heading_level_styles: Some(HeadingLevelStyles {
            h1: Some(heading(1)),
            h2: Some(heading(2)),
            h3: Some(heading(3)),
            h4: Some(heading(4)),
            h5: Some(heading(5)),
            h6: Some(heading(6)),
        }),
        heading_border_color: None,
        // Проміжок між абзацами дає `block` обгортки блоку; свій відступ
        // абзацу склався б із ним у цілий порожній рядок.
        paragraph_spacing: px(0.),
        paragraph_line_height: m.text_line.into(),
        list_spacing: px(0.),
        // Без сталого `mb_1` (4 px) під кожним пунктом списку: він не
        // залежить від кегля, і при дрібному тексті пункти розсувались на пів
        // рядка. Висоту рядка задає обгортка блоку.
        height_is_multiple_of_line_height: true,
        list_marker_width: Some(m.list_marker),
        list_disc: m.list_disc,
        strong_color: Some(c.strong),
        table_rules: Some(markdown::MarkdownTableRules {
            header: c.table_header_rule,
            row: c.table_rule,
            header_weight: FontWeight::BOLD,
        }),
        table_columns_min_size: true,
        table_cell_padding: point(m.table_cell_padding_x, m.table_cell_padding_y),
        ..Default::default()
    }
}

/// `%20` і подібне в шляху посилання — знаки.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = text.get(i + 1..i + 3).and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Фрагмент `L42` чи `L10-L20` (як у GitHub) — рядки з 1.
/// Slug заголовка (його джерела: `## Текст` чи Setext), як GitHub.
fn heading_slug(source: &str) -> String {
    let first = source.lines().next().unwrap_or_default().trim();
    let text = first.trim_start_matches('#').trim().trim_end_matches('#').trim();
    text.to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

fn line_fragment(fragment: &str) -> (Option<u32>, Option<u32>) {
    let Some(rest) = fragment.strip_prefix('L') else {
        return (None, None);
    };
    match rest.split_once("-L").or_else(|| rest.split_once('-')) {
        Some((first, last)) => (first.parse().ok(), last.trim_start_matches('L').parse().ok()),
        None => (rest.parse().ok(), None),
    }
}

#[cfg(test)]
mod link_tests {
    #[test]
    fn фрагмент_рядків() {
        assert_eq!(super::line_fragment("L42"), (Some(42), None));
        assert_eq!(super::line_fragment("L10-L20"), (Some(10), Some(20)));
        assert_eq!(super::line_fragment("heading"), (None, None));
        assert_eq!(super::line_fragment(""), (None, None));
        assert_eq!(super::heading_slug("## Що робить `cd -`?"), "що-робить-cd--");
        assert_eq!(super::heading_slug("Setext Title\n====="), "setext-title");
    }
}
