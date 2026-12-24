//! Розкладений блок (MR-6.1 … MR-6.3): рядки екрана, де який знак, і
//! малювання. Місця — від лівого верхнього кута колонки тексту.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, BorderStyle, Bounds, ContentMask, Hsla, Pixels, Point, ShapedLine, SharedString, TextAlign, TextRun, Window, fill, point, px, quad, size,
};
use mc_markdown::{Align, Block, Kind, Marker, Spot, Table, Text, Wrap};

use super::flow::Flow;
use super::look::{Base, Look};

/// Відступ вкладеного списку, лінія й відступ цитати, проміжок під таблицею,
/// відступи заголовка всередині списку чи цитати — сталі, як досі.
const LIST_INDENT: Pixels = px(10.);
const QUOTE_BORDER: Pixels = px(4.);
const QUOTE_INDENT: Pixels = px(20.);
const TABLE_AFTER: Pixels = px(8.);
const INNER_HEADING_AFTER: Pixels = px(8.);
/// Виноски дрібніші за текст.
const FOOTNOTE: f32 = 0.85;
/// Радіус кутів тла коду в рядку.
const CHIP_RADIUS: Pixels = px(4.);
/// Товщина риски, що каже, яку частину широкого блока видно; низ її — `at`.
const SCROLL: Pixels = px(3.);
/// Товщина смужки знайденого, якого не видно.
const STRIP: Pixels = px(3.);

/// Кольори коду: відтинки з номером тега.
pub(crate) type CodeColors = Arc<[(Range<usize>, language::HighlightId)]>;

pub(crate) struct Laid {
    pub height: Pixels,
    /// Ширина, у яку вміщується блок.
    width: Pixels,
    body: Body,
    /// Лінії цитат ліворуч: `x`.
    quotes: Vec<Pixels>,
    markers: Vec<Placed>,
}

/// Маркер пункту чи мітка виноски.
struct Placed {
    at: Point<Pixels>,
    what: Mark,
}

enum Mark {
    Disc(Pixels),
    Label(Flow),
    Box(Pixels, bool),
}

enum Body {
    Text { at: Point<Pixels>, flow: Flow, chips: Vec<Range<usize>> },
    Code(Code),
    Grid(Grid),
    Rule(Bounds<Pixels>),
    Nothing,
}

struct Code {
    /// Рамка блока.
    frame: Bounds<Pixels>,
    /// Де починається перший рядок.
    at: Point<Pixels>,
    text: SharedString,
    lines: Vec<Range<usize>>,
    /// Ширина найдовшого рядка — за кількістю знакомісць: розкладати рядки,
    /// яких не видно, заради неї не треба.
    width: Pixels,
    colors: Option<CodeColors>,
    /// Розкладені рядки: лише ті, що вже були на екрані.
    shaped: RefCell<HashMap<usize, ShapedLine>>,
}

struct Grid {
    at: Point<Pixels>,
    /// Ширина всіх колонок.
    width: Pixels,
    columns: usize,
    rows: Vec<GridRow>,
}

struct GridRow {
    top: Pixels,
    height: Pixels,
    cells: Vec<Cell>,
}

struct Cell {
    at: Point<Pixels>,
    flow: Flow,
    chips: Vec<Range<usize>>,
    checkbox: Option<bool>,
}

fn is_chip(style: &mc_markdown::Style) -> bool {
    style.code
}

fn runs(text: &Text, base: &Base, look: &Look) -> Vec<TextRun> {
    text.runs().map(|(range, style)| look.run(range.len(), base, style)).collect()
}

fn chips(text: &Text) -> Vec<Range<usize>> {
    text.runs().filter(|(_, style)| is_chip(style)).map(|(range, _)| range).collect()
}

/// Ширини колонок таблиці (MR-6.3) з найменшої й бажаної ширини кожної.
/// Вміщується — вільне ділиться порівну між тими, кому рівної частки досить;
/// не вміщується — колонки стискаються пропорційно, але не вже за найменшу.
fn column_widths(min: &[Pixels], max: &[Pixels], available: Pixels) -> Vec<Pixels> {
    let sum = |widths: &[Pixels]| widths.iter().fold(px(0.), |sum, width| sum + *width);
    if sum(max) > available {
        let (least, wanted) = (sum(min), sum(max));
        let share = if wanted > least { ((available - least) / (wanted - least)).max(0.) } else { 0. };
        return min.iter().zip(max).map(|(min, max)| (*min + (*max - *min) * share).floor()).collect();
    }
    let mut widths = max.to_vec();
    let mut fixed = vec![false; max.len()];
    loop {
        let free: Vec<usize> = (0..max.len()).filter(|index| !fixed[*index]).collect();
        if free.is_empty() {
            return widths;
        }
        let taken = (0..max.len()).filter(|index| fixed[*index]).fold(px(0.), |sum, index| sum + max[index]);
        let share = (available - taken) / free.len() as f32;
        let wider: Vec<usize> = free.iter().copied().filter(|index| max[*index] > share).collect();
        if wider.is_empty() {
            for index in free {
                widths[index] = share;
            }
            return widths;
        }
        for index in wider {
            fixed[index] = true;
        }
    }
}

impl Laid {
    pub fn new(block: &Block, width: Pixels, look: &Look, colors: Option<CodeColors>, window: &Window) -> Self {
        let m = &look.m;
        let mut base = match block.kind {
            Kind::Heading(level, _) => look.heading(level),
            _ => look.body(),
        };
        let mut quotes = Vec::new();
        let mut markers = Vec::new();
        let mut left = px(0.);
        let mut top = px(0.);
        for wrap in &block.wraps {
            match wrap {
                Wrap::Quote => {
                    quotes.push(left);
                    left += QUOTE_INDENT;
                    base.italic = true;
                    if !matches!(block.kind, Kind::Heading(..)) {
                        base.color = look.colors.quote_text;
                    }
                }
                Wrap::Item { marker, first } => {
                    left += LIST_INDENT;
                    if *first {
                        let line = m.text_line;
                        let what = match marker {
                            Marker::Bullet => Mark::Disc(m.list_disc),
                            Marker::Task(done) => Mark::Box((m.text * 0.8).round(), *done),
                            Marker::Number(number) => Mark::Label(label(&format!("{number}."), &look.body(), look, window)),
                        };
                        let (what_width, what_height) = match &what {
                            Mark::Disc(size) | Mark::Box(size, _) => (*size, *size),
                            Mark::Label(flow) => (flow.natural_width(), line),
                        };
                        markers.push(Placed { at: point(left + ((m.list_marker - what_width) / 2.).round(), look.snap((line - what_height) / 2.)), what });
                    }
                    left += m.list_marker;
                }
                Wrap::Footnote { label: name, first } => {
                    base.size = (base.size * FOOTNOTE).round();
                    base.line = look.snap(base.line * FOOTNOTE);
                    let flow = label(&format!("{name}."), &Base { italic: false, ..base }, look, window);
                    left += flow.natural_width() + px(8.);
                    if *first {
                        top += look.snap(px(4.));
                        markers.push(Placed { at: point(left - flow.natural_width() - px(8.), px(0.)), what: Mark::Label(flow) });
                    }
                }
            }
        }
        let inner = (width - left).max(m.text * 4.);
        let wrapped = !block.wraps.is_empty();
        let (body, bottom) = match &block.kind {
            Kind::Paragraph(text) | Kind::Html(text) | Kind::Heading(_, text) => {
                let heading = wrapped && matches!(block.kind, Kind::Heading(..));
                if heading {
                    top += look.snap(if matches!(block.kind, Kind::Heading(1, _)) { px(16.) } else { px(24.) });
                }
                let flow = Flow::new(text.shown(), base.size, base.line, &runs(text, &base, look), Some(inner), TextAlign::Left, window);
                let bottom = top + flow.height() + if heading { look.snap(INNER_HEADING_AFTER) } else { px(0.) };
                (Body::Text { at: point(left, top), flow, chips: chips(text) }, bottom)
            }
            Kind::Code(_, text) => {
                let mut start = 0;
                let lines: Vec<Range<usize>> = text
                    .shown()
                    .split('\n')
                    .map(|line| {
                        let range = start..start + line.strip_suffix('\r').unwrap_or(line).len();
                        start += line.len() + 1;
                        range
                    })
                    .collect();
                let cell = window.text_system().shape_line("0".into(), m.code, &[look.code(1, None)], None).width();
                let columns = lines.iter().map(|line| mc_markdown::piece(text.shown(), line.clone())).map(|line| mc_textfile::column::display_width(line) + 4 * line.matches('\t').count()).max().unwrap_or(0);
                let border = look.snap(px(1.));
                // Між блоками вже є проміжок; у списку й цитаті його нема.
                let margin = if wrapped { m.code_block_margin } else { px(0.) };
                top += margin;
                let height = m.code_line * lines.len() as f32 + (m.code_block_padding_y + border) * 2.;
                let frame = Bounds::new(point(left, top), size(inner, height));
                let code = Code {
                    frame,
                    at: point(left + m.code_block_padding_x + border, top + m.code_block_padding_y + border),
                    text: text.shown().to_string().into(),
                    lines,
                    width: cell * columns as f32,
                    colors,
                    shaped: Default::default(),
                };
                (Body::Code(code), top + height + margin)
            }
            Kind::Table(table) => {
                let grid = Grid::new(table, point(left, top), inner, &base, look, window);
                let bottom = grid.rows.last().map_or(top, |row| top + row.top + row.height) + if wrapped { look.snap(TABLE_AFTER) } else { px(0.) };
                (Body::Grid(grid), bottom)
            }
            Kind::Rule => (Body::Rule(Bounds::new(point(left, top), size(inner, look.snap(px(1.))))), top + look.snap(px(1.))),
            Kind::Nothing => (Body::Nothing, px(0.)),
        };
        // Маркер — на висоті першого рядка вмісту.
        let first = match &body {
            Body::Text { at, flow, .. } => at.y + look.snap((flow.line_height - m.text_line) / 2.).max(px(0.)),
            Body::Code(code) => code.at.y + look.snap((m.code_line - m.text_line) / 2.),
            Body::Grid(grid) => grid.at.y + m.table_cell_padding_y,
            Body::Rule(_) | Body::Nothing => px(0.),
        };
        for marker in &mut markers {
            marker.at.y += first;
        }
        Self { height: bottom, width: left + inner, body, quotes, markers }
    }

    // --- Рядки екрана --------------------------------------------------------

    pub fn rows(&self) -> usize {
        match &self.body {
            Body::Text { flow, .. } => flow.rows(),
            Body::Code(code) => code.lines.len(),
            Body::Grid(grid) => grid.rows.len().max(1),
            Body::Rule(_) | Body::Nothing => 1,
        }
    }

    /// Висота рядка тексту цього блока.
    pub fn line_height(&self, look: &Look) -> Pixels {
        match &self.body {
            Body::Code(code) => code.line_height(),
            _ => look.m.text_line,
        }
    }

    /// Верх рядка екрана.
    pub fn row_top(&self, row: usize) -> Pixels {
        match &self.body {
            Body::Text { at, flow, .. } => at.y + flow.line_height * row as f32,
            Body::Code(code) => code.at.y + code.line_height() * row as f32,
            Body::Grid(grid) => grid.at.y + grid.rows.get(row).map_or(px(0.), |row| row.top),
            Body::Rule(_) | Body::Nothing => px(0.),
        }
    }

    /// Рядок екрана на висоті `y`; вище першого — перший, нижче останнього —
    /// останній.
    pub fn row_at(&self, y: Pixels) -> usize {
        (1..self.rows()).take_while(|row| self.row_top(*row) <= y).last().unwrap_or(0)
    }

    /// Де екран може зупинитися біля висоти `y` (GL-5.1): верхи рядків екрана, а
    /// в рядку таблиці — ще й кожного рядка тексту клітинок. `true` — верх
    /// першого рядка блока.
    pub fn stops_near(&self, y: Pixels, look: &Look) -> Vec<(bool, Pixels)> {
        let here = self.row_at(y);
        let mut stops = Vec::new();
        for row in here.saturating_sub(1)..=(here + 2).min(self.rows().saturating_sub(1)) {
            let top = self.row_top(row);
            stops.push((row == 0, top));
            if let Body::Grid(grid) = &self.body {
                let lines = grid.rows.get(row).and_then(|row| row.cells.iter().map(|cell| cell.flow.rows()).max()).unwrap_or(1);
                stops.extend((1..lines).map(|line| (false, top + look.m.table_cell_padding_y + look.m.text_line * line as f32)));
            }
        }
        stops
    }

    /// Рядок екрана показаного знака.
    pub fn row_of(&self, spot: Spot) -> usize {
        match &self.body {
            Body::Text { flow, .. } => flow.row_of(spot.at),
            Body::Code(code) => code.line_of(spot.at),
            Body::Grid(grid) => spot.cell / grid.columns.max(1),
            Body::Rule(_) | Body::Nothing => 0,
        }
    }

    /// Перший показаний знак рядка екрана.
    pub fn row_spot(&self, row: usize) -> Spot {
        match &self.body {
            Body::Text { flow, .. } => Spot { cell: 0, at: flow.row_start(row) },
            Body::Code(code) => Spot { cell: 0, at: code.lines.get(row).map_or(0, |line| line.start) },
            Body::Grid(grid) => Spot { cell: row * grid.columns, at: 0 },
            Body::Rule(_) | Body::Nothing => Spot::default(),
        }
    }

    /// Показані знаки рядка екрана, у якому лежить `spot`; у таблиці — рядок
    /// клітинки.
    pub fn row_range(&self, spot: Spot) -> Range<usize> {
        match &self.body {
            Body::Text { flow, .. } => flow.row_range(flow.row_of(spot.at)),
            Body::Code(code) => code.lines.get(code.line_of(spot.at)).cloned().unwrap_or(0..0),
            Body::Grid(grid) => grid.cell(spot.cell).map_or(0..0, |cell| cell.flow.row_range(cell.flow.row_of(spot.at))),
            Body::Rule(_) | Body::Nothing => 0..0,
        }
    }

    // --- Убік ----------------------------------------------------------------

    /// На скільки блок довший за колонку.
    pub fn overflow(&self) -> Pixels {
        match &self.body {
            Body::Code(code) => (code.width - code.inner_width()).max(px(0.)),
            Body::Grid(grid) => (grid.at.x + grid.width - self.width).max(px(0.)),
            _ => px(0.),
        }
    }

    /// Зсув убік, за якого `spot` видно; `now` — теперішній.
    pub fn reveal(&self, spot: Spot, end: usize, now: Pixels, look: &Look, window: &Window) -> Pixels {
        let Some(bounds) = self.bounds(spot.cell, &(spot.at..end), look, window).first().copied() else { return now };
        let (left, right) = match &self.body {
            Body::Code(code) => (code.at.x, code.at.x + code.inner_width()),
            Body::Grid(grid) => (grid.at.x, self.width),
            _ => return now,
        };
        if bounds.left() - now >= left && bounds.right() - now <= right {
            return now;
        }
        (bounds.left() - left - (right - left) / 3.).clamp(px(0.), self.overflow())
    }

    // --- Точка й знак --------------------------------------------------------

    /// Межа знаків, найближча до точки; `sideways` — зсув блока вбік.
    pub fn hit(&self, at: Point<Pixels>, sideways: Pixels, look: &Look, window: &Window) -> Spot {
        match &self.body {
            Body::Text { at: origin, flow, .. } => Spot { cell: 0, at: flow.hit(at - *origin) },
            Body::Code(code) => {
                let at = at - code.at;
                let index = ((at.y / code.line_height()).max(0.) as usize).min(code.lines.len() - 1);
                let line = &code.lines[index];
                let x = at.x + sideways;
                Spot { cell: 0, at: line.start + if x <= px(0.) { 0 } else { code.line(index, look, window).closest_index_for_x(x) } }
            }
            Body::Grid(grid) => {
                let at = point(at.x + sideways, at.y) - grid.at;
                let Some(row) = grid.rows.iter().rposition(|row| row.top <= at.y).or(Some(0)).filter(|_| !grid.rows.is_empty()) else { return Spot::default() };
                let cells = &grid.rows[row].cells;
                let column = cells.iter().rposition(|cell| cell.at.x <= at.x).unwrap_or(0);
                let Some(cell) = cells.get(column) else { return Spot::default() };
                Spot { cell: row * grid.columns + column, at: cell.flow.hit(at - cell.at) }
            }
            Body::Rule(_) | Body::Nothing => Spot::default(),
        }
    }

    /// Знак під точкою; `None` — під нею нема тексту.
    pub fn char_at(&self, at: Point<Pixels>, sideways: Pixels) -> Option<Spot> {
        match &self.body {
            Body::Text { at: origin, flow, .. } => flow.char_at(at - *origin).map(|at| Spot { cell: 0, at }),
            Body::Grid(grid) => {
                let at = point(at.x + sideways, at.y) - grid.at;
                grid.rows.iter().flat_map(|row| &row.cells).enumerate().find_map(|(cell, laid)| laid.flow.char_at(at - laid.at).map(|at| Spot { cell, at }))
            }
            _ => None,
        }
    }

    /// Чи точка на блоці, який гортається вбік.
    pub fn over_wide(&self, y: Pixels) -> bool {
        self.overflow() > px(0.) && y >= px(0.) && y < self.height
    }

    /// Де лежать показані знаки — без зсуву вбік.
    pub fn bounds(&self, cell: usize, range: &Range<usize>, look: &Look, window: &Window) -> Vec<Bounds<Pixels>> {
        match &self.body {
            Body::Text { at, flow, .. } => flow.bounds(range).into_iter().map(|bounds| bounds + *at).collect(),
            Body::Code(code) => {
                let (first, last) = (code.line_of(range.start), code.line_of(range.end));
                (first..=last)
                    .filter_map(|index| {
                        let line = &code.lines[index];
                        let (from, to) = (range.start.clamp(line.start, line.end), range.end.clamp(line.start, line.end));
                        let shaped = (from < to).then(|| code.line(index, look, window))?;
                        let (left, right) = (shaped.x_for_index(from - line.start), shaped.x_for_index(to - line.start));
                        Some(Bounds::new(code.at + point(left, code.line_height() * index as f32), size(right - left, code.line_height())))
                    })
                    .collect()
            }
            Body::Grid(grid) => grid.cell(cell).map_or_else(Vec::new, |cell| cell.flow.bounds(range).into_iter().map(|bounds| bounds + grid.at + cell.at).collect()),
            Body::Rule(_) | Body::Nothing => Vec::new(),
        }
    }

    /// Смужка під показаними знаками.
    pub fn strips(&self, cell: usize, range: &Range<usize>, look: &Look, window: &Window) -> Vec<Bounds<Pixels>> {
        self.bounds(cell, range, look, window).into_iter().map(|bounds| Bounds::new(point(bounds.left(), bounds.bottom() - STRIP), size(bounds.size.width, STRIP))).collect()
    }

    /// Смужка на ширину колонки під рядком екрана зі `spot`; `None` — над
    /// першим рядком.
    pub fn strip_after(&self, spot: Option<Spot>, column: Pixels) -> Bounds<Pixels> {
        let y = match spot {
            None => px(0.),
            Some(spot) => {
                let row = self.row_of(spot);
                match &self.body {
                    Body::Grid(grid) => grid.at.y + grid.rows.get(row).map_or(px(0.), |row| row.top + row.height) - STRIP,
                    Body::Code(code) => self.row_top(row) + code.line_height() - STRIP,
                    Body::Text { flow, .. } => self.row_top(row) + flow.line_height - STRIP,
                    Body::Rule(_) | Body::Nothing => px(0.),
                }
            }
        };
        Bounds::new(point(px(0.), y), size(column, STRIP))
    }

    // --- Малювання -----------------------------------------------------------

    /// Малює блок у `origin`; `fills` — заливки знайденого й виділення (без
    /// зсуву вбік): над тлом, під текстом.
    pub fn paint(&self, origin: Point<Pixels>, sideways: Pixels, fills: &[(Bounds<Pixels>, Hsla)], look: &Look, window: &mut Window, cx: &mut App) {
        for x in &self.quotes {
            window.paint_quad(fill(Bounds::new(origin + point(*x, px(0.)), size(QUOTE_BORDER, self.height)), look.colors.quote_border));
        }
        for marker in &self.markers {
            marker.paint(origin, look, window, cx);
        }
        let paint_fills = |shift: Pixels, window: &mut Window| {
            for (bounds, color) in fills {
                window.paint_quad(fill(*bounds + origin - point(shift, px(0.)), *color));
            }
        };
        match &self.body {
            Body::Text { at, flow, chips } => {
                paint_chips(flow, chips, origin + *at, look, window);
                paint_fills(px(0.), window);
                flow.paint(origin + *at, window, cx);
            }
            Body::Code(code) => {
                let c = &look.colors;
                window.paint_quad(quad(code.frame + origin, look.m.code_block_radius, c.code_block_background, px(1.), c.code_block_border, BorderStyle::default()));
                let inside = Bounds::new(origin + point(code.at.x, code.frame.top()), size(code.inner_width(), code.frame.size.height));
                window.with_content_mask(Some(ContentMask { bounds: inside }), |window| {
                    paint_fills(sideways, window);
                    let mask = window.content_mask().bounds;
                    let start = origin + code.at - point(sideways, px(0.));
                    let height = code.line_height();
                    let first = ((mask.top() - start.y) / height).max(0.) as usize;
                    let last = (((mask.bottom() - start.y) / height).max(0.).ceil() as usize).min(code.lines.len());
                    for index in first..last {
                        let line = code.line(index, look, window);
                        line.paint(start + point(px(0.), height * index as f32), height, TextAlign::Left, None, window, cx).ok();
                    }
                });
                // Посередині нижнього поля.
                let bottom = code.frame.bottom() - look.snap((look.m.code_block_padding_y - SCROLL) / 2.);
                self.paint_scroll(origin + point(code.at.x, bottom), code.inner_width(), code.width, code.inner_width(), sideways, look, window);
            }
            Body::Grid(grid) => {
                let c = &look.colors;
                let visible = self.width - grid.at.x;
                let area = Bounds::new(origin + point(grid.at.x, px(0.)), size(visible, self.height));
                window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                    let mask = window.content_mask().bounds;
                    let start = origin + grid.at - point(sideways, px(0.));
                    let shown = |row: &&(usize, &GridRow)| start.y + row.1.top < mask.bottom() && start.y + row.1.top + row.1.height > mask.top();
                    let rows: Vec<(usize, &GridRow)> = grid.rows.iter().enumerate().filter(|row| shown(&row)).collect();
                    for (_, row) in &rows {
                        for cell in &row.cells {
                            paint_chips(&cell.flow, &cell.chips, start + cell.at, look, window);
                        }
                    }
                    paint_fills(sideways, window);
                    let line = look.snap(px(1.));
                    for (index, row) in &rows {
                        let color = if *index == 0 { c.table_header_rule } else { c.table_rule };
                        window.paint_quad(fill(Bounds::new(start + point(px(0.), row.top + row.height - line), size(grid.width.max(visible), line)), color));
                        for cell in &row.cells {
                            match cell.checkbox {
                                Some(done) => paint_box(start + cell.at, cell.flow.line_height, done, look, window),
                                None => cell.flow.paint(start + cell.at, window, cx),
                            }
                        }
                    }
                });
                let bottom = grid.at.y + grid.rows.last().map_or(px(0.), |row| row.top + row.height) + look.snap(TABLE_AFTER);
                self.paint_scroll(origin + point(grid.at.x, bottom), visible, grid.width, visible, sideways, look, window);
            }
            Body::Rule(bounds) => window.paint_quad(fill(*bounds + origin, look.colors.rule)),
            Body::Nothing => paint_fills(px(0.), window),
        }
    }

    /// Риска в блоці, довшому за колонку: яку частину видно; `at` — низ її
    /// смуги.
    #[allow(clippy::too_many_arguments)]
    fn paint_scroll(&self, at: Point<Pixels>, width: Pixels, whole: Pixels, shown: Pixels, sideways: Pixels, look: &Look, window: &mut Window) {
        if self.overflow() <= px(0.) {
            return;
        }
        let thumb = width * (shown / whole);
        let x = (width - thumb) * (sideways / self.overflow());
        window.paint_quad(fill(Bounds::new(at + point(x, -SCROLL), size(thumb, SCROLL)), look.colors.quote_border).corner_radii(SCROLL / 2.));
    }
}

fn label(text: &str, base: &Base, look: &Look, window: &Window) -> Flow {
    Flow::new(text, base.size, base.line, &[look.run(text.len(), base, Default::default())], None, TextAlign::Left, window)
}

/// Тло коду в рядку: рамка трохи ширша за текст і нижча за рядок.
fn paint_chips(flow: &Flow, chips: &[Range<usize>], at: Point<Pixels>, look: &Look, window: &mut Window) {
    let (c, outset) = (&look.colors, look.m.inline_code_outset);
    for bounds in chips.iter().flat_map(|range| flow.bounds(range)) {
        let inset = bounds.size.height * 0.1;
        let bounds = Bounds::new(at + point(bounds.left() - outset, bounds.top() + inset), size(bounds.size.width + outset * 2., bounds.size.height - inset * 2.));
        window.paint_quad(quad(bounds, CHIP_RADIUS, c.inline_code_background, px(1.), c.inline_code_border, BorderStyle::default()));
    }
}

/// Прапорець задачі на початку рядка заввишки `line`.
fn paint_box(at: Point<Pixels>, line: Pixels, done: bool, look: &Look, window: &mut Window) {
    let side = (look.m.text * 0.8).round();
    paint_checkbox(Bounds::new(at + point(px(0.), look.snap((line - side) / 2.)), size(side, side)), done, look.colors.text, window);
}

fn paint_checkbox(bounds: Bounds<Pixels>, done: bool, color: Hsla, window: &mut Window) {
    window.paint_quad(quad(bounds, px(2.), gpui::transparent_black(), px(1.), color, BorderStyle::default()));
    if done {
        let at = |x: f32, y: f32| bounds.origin + point(bounds.size.width * x, bounds.size.height * y);
        let mut path = gpui::PathBuilder::stroke((bounds.size.width / 8.).max(px(1.)));
        path.move_to(at(0.22, 0.52));
        path.line_to(at(0.43, 0.73));
        path.line_to(at(0.78, 0.28));
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

impl Placed {
    fn paint(&self, origin: Point<Pixels>, look: &Look, window: &mut Window, cx: &mut App) {
        let at = origin + self.at;
        match &self.what {
            Mark::Disc(side) => window.paint_quad(fill(Bounds::new(at, size(*side, *side)), look.colors.text).corner_radii(*side / 2.)),
            Mark::Label(flow) => flow.paint(at, window, cx),
            Mark::Box(side, done) => paint_checkbox(Bounds::new(at, size(*side, *side)), *done, look.colors.text, window),
        }
    }
}

impl Code {
    fn line_height(&self) -> Pixels {
        (self.frame.size.height - (self.at.y - self.frame.top()) * 2.) / self.lines.len() as f32
    }

    fn inner_width(&self) -> Pixels {
        self.frame.size.width - (self.at.x - self.frame.left()) * 2.
    }

    fn line_of(&self, at: usize) -> usize {
        self.lines.partition_point(|line| line.start <= at).saturating_sub(1)
    }

    /// Рядок коду — розкладається, коли його вперше треба.
    fn line(&self, index: usize, look: &Look, window: &Window) -> ShapedLine {
        if let Some(line) = self.shaped.borrow().get(&index) {
            return line.clone();
        }
        let range = self.lines[index].clone();
        let mut runs: Vec<TextRun> = Vec::new();
        let mut at = range.start;
        let colors = self.colors.as_deref().unwrap_or_default();
        for (run, id) in &colors[colors.partition_point(|(run, _)| run.end <= range.start)..] {
            if run.start >= range.end {
                break;
            }
            let (from, to) = (run.start.max(range.start), run.end.min(range.end));
            if from > at {
                runs.push(look.code(from - at, None));
            }
            runs.push(look.code(to - from, look.syntax.get(*id).and_then(|style| style.color)));
            at = to;
        }
        if at < range.end {
            runs.push(look.code(range.end - at, None));
        }
        let line = window.text_system().shape_line(mc_markdown::piece(&self.text, range).to_string().into(), look.m.code, &runs, None);
        self.shaped.borrow_mut().insert(index, line.clone());
        line
    }
}

impl Grid {
    fn cell(&self, cell: usize) -> Option<&Cell> {
        self.rows.get(cell / self.columns.max(1))?.cells.get(cell % self.columns.max(1))
    }

    fn new(table: &Table, at: Point<Pixels>, available: Pixels, base: &Base, look: &Look, window: &Window) -> Self {
        let m = &look.m;
        let columns = table.align.len();
        // Перша й остання колонки — впритул до країв колонки тексту.
        let sides = |column: usize| (if column == 0 { px(0.) } else { m.table_cell_padding_x }, if column + 1 == columns { px(0.) } else { m.table_cell_padding_x });
        let row_base = |row: usize| Base { bold: row == 0, ..*base };
        let (mut min, mut max) = (vec![px(0.); columns], vec![px(0.); columns]);
        for (row, cells) in table.rows.iter().enumerate() {
            for (column, text) in cells.iter().enumerate() {
                let (left, right) = sides(column);
                let flow = Flow::new(text.shown(), base.size, base.line, &runs(text, &row_base(row), look), None, TextAlign::Left, window);
                // Довгу адресу розриває, а не розпирає нею всю таблицю.
                let word = flow.longest_word(text.shown()).min(available / 3.);
                min[column] = min[column].max(word + left + right).ceil();
                max[column] = max[column].max(flow.natural_width() + left + right).ceil();
            }
        }
        let widths = column_widths(&min, &max, available);
        let (mut rows, mut top) = (Vec::with_capacity(table.rows.len()), px(0.));
        for (row, cells) in table.rows.iter().enumerate() {
            let mut x = px(0.);
            let mut height = base.line;
            let mut laid = Vec::with_capacity(columns);
            for (column, text) in cells.iter().enumerate() {
                let (left, right) = sides(column);
                let align = match table.align[column] {
                    Align::Left => TextAlign::Left,
                    Align::Center => TextAlign::Center,
                    Align::Right => TextAlign::Right,
                };
                let width = widths[column] - left - right;
                let flow = Flow::new(text.shown(), base.size, base.line, &runs(text, &row_base(row), look), Some(width), align, window);
                height = height.max(flow.height());
                laid.push(Cell { at: point(x + left, top + m.table_cell_padding_y), flow, chips: chips(text), checkbox: text.checkbox() });
                x += widths[column];
            }
            let height = height + m.table_cell_padding_y * 2. + look.snap(px(1.));
            rows.push(GridRow { top, height, cells: laid });
            top += height;
        }
        let width = widths.iter().fold(px(0.), |sum, width| sum + *width);
        Self { at, width, columns, rows }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ширини_колонок_таблиці() {
        let widths = |min: &[f32], max: &[f32], available: f32| {
            let pixels = |widths: &[f32]| widths.iter().map(|width| px(*width)).collect::<Vec<_>>();
            column_widths(&pixels(min), &pixels(max), px(available)).into_iter().map(f32::from).collect::<Vec<_>>()
        };
        // Вміщується: рівно, а ширша за рівну частку — за вмістом.
        assert_eq!(widths(&[1., 1.], &[10., 20.], 100.), [50., 50.]);
        assert_eq!(widths(&[1., 1., 1.], &[60., 20., 5.], 100.), [60., 20., 20.]);
        // Не вміщується: стискаються, але не вже за найдовше слово.
        assert_eq!(widths(&[20., 20.], &[20., 180.], 100.), [20., 80.]);
        assert_eq!(widths(&[80., 80.], &[90., 90.], 100.), [80., 80.]);
    }
}
