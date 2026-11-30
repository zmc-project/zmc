//! Вбудований термінал (§16 специфікації): полотно Run screen
//! (SPEC §37.9). Емулятор — в Opsbox; тут — сітка з його
//! кадрів, малювання й кодування клавіш і миші для програми.

mod boxdraw;

use gpui::{App, BorderStyle, Bounds, FontStyle, FontWeight, Hsla, Pixels, TextAlign, TextRun, Window, canvas, fill, outline, point, px, size};
use mc_text::TextMetrics;

pub mod canvas;
pub mod keys;

/// Форма курсора на сітці.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
    Hollow,
}

/// Комірка сітки, готова до малювання: кольори вже з урахуванням inverse,
/// dim і виділення.
#[derive(Clone, Debug)]
pub struct GridCell {
    pub row: usize,
    pub column: usize,
    /// Знак і комбінувальні знаки після нього.
    pub text: String,
    /// Широкий знак займає дві колонки.
    pub wide: bool,
    pub fg: Hsla,
    pub bg: Hsla,
    pub style: CellStyle,
}

/// Атрибути знака, що міняють його вигляд, крім кольору.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub undercurl: bool,
    pub strike: bool,
}

/// Малює сітку (SH-10.9) сам, на `canvas`, як `TerminalElement` Zed: фон —
/// прямокутники по колонках, текст — відрізки однакового стилю, кожен від своєї
/// колонки, гліфи з примусовою шириною знакомісця. Тоді гліф іншої ширини
/// (запасний шрифт) не зсуває решту рядка. Курсор — поверх сітки формою, яку
/// задала програма (DECSCUSR), кольором тексту під ним.
/// Сітка комірок елементом: фон, текст, курсор (`cursor` — форма й номер
/// комірки в `cells`).
pub fn grid_element(cells: Vec<GridCell>, cursor: Option<(CursorShape, usize)>, metrics: &TextMetrics) -> gpui::Canvas<()> {
    let metrics = metrics.clone();
    canvas(|_, _, _| {}, move |bounds, _, window, cx| paint_grid(bounds.origin, &cells, cursor, &metrics, window, cx))
}

fn paint_grid(
    origin: gpui::Point<Pixels>,
    cells: &[GridCell],
    cursor: Option<(CursorShape, usize)>,
    metrics: &TextMetrics,
    window: &mut Window,
    cx: &mut App,
) {
    let (cw, lh) = (metrics.cell_width, metrics.line_height);
    let at = |row: usize, column: usize| point(origin.x + cw * column as f32, origin.y + lh * row as f32);
    let columns = |cell: &GridCell| if cell.wide { 2 } else { 1 };

    // Фон: суміжні комірки одного кольору — один прямокутник.
    let mut index = 0;
    while index < cells.len() {
        let first = &cells[index];
        let mut width = columns(first);
        let mut next = index + 1;
        while let Some(cell) = cells.get(next)
            && cell.row == first.row
            && cell.column == first.column + width
            && cell.bg == first.bg
        {
            width += columns(cell);
            next += 1;
        }
        window.paint_quad(fill(
            Bounds::new(at(first.row, first.column), size(cw * width as f32, lh)),
            first.bg,
        ));
        index = next;
    }

    // Псевдографіка — геометрією (boxdraw), решта — текстом.
    let special = |cell: &GridCell| {
        let mut chars = cell.text.chars();
        chars.next().filter(|_| chars.next().is_none()).is_some_and(boxdraw::is_special)
    };
    for cell in cells.iter().filter(|cell| special(cell)) {
        paint_special(cell, cell.fg, at(cell.row, cell.column), metrics, window);
    }

    // Текст: відрізок — суміжні комірки одного стилю; широкий знак — окремо,
    // бо примусова ширина гліфа в нього — дві колонки; емодзі — окремо, бо
    // шрифт у нього свій (`paint_text`).
    let emoji = |cell: &GridCell| mc_text::is_emoji(&cell.text);
    let mut index = 0;
    while index < cells.len() {
        let first = &cells[index];
        if special(first) {
            index += 1;
            continue;
        }
        let mut text = first.text.clone();
        let mut next = index + 1;
        let mut width = 1;
        if !first.wide && !emoji(first) {
            while let Some(cell) = cells.get(next)
                && !cell.wide
                && !emoji(cell)
                && !special(cell)
                && cell.row == first.row
                && cell.column == first.column + width
                && cell.fg == first.fg
                && cell.style == first.style
            {
                text.push_str(&cell.text);
                width += 1;
                next += 1;
            }
        }
        let decorated = first.style.underline || first.style.undercurl || first.style.strike;
        if decorated || !text.trim().is_empty() {
            let span = if first.wide { 2 } else { width };
            paint_text(&text, at(first.row, first.column), first.fg, first.style, columns(first), span, metrics, window, cx);
        }
        index = next;
    }

    let Some((shape, index)) = cursor else {
        return;
    };
    let cell = &cells[index];
    let origin = at(cell.row, cell.column);
    let width = cw * columns(cell) as f32;
    let bar = px(2.);
    match shape {
        CursorShape::Bar => window.paint_quad(fill(Bounds::new(origin, size(bar, lh)), cell.fg)),
        CursorShape::Underline => window.paint_quad(fill(
            Bounds::new(point(origin.x, origin.y + lh - bar), size(width, bar)),
            cell.fg,
        )),
        CursorShape::Hollow => window.paint_quad(outline(
            Bounds::new(origin, size(width, lh)),
            cell.fg,
            BorderStyle::Solid,
        )),
        CursorShape::Block => {
            window.paint_quad(fill(Bounds::new(origin, size(width, lh)), cell.fg));
            if special(cell) {
                paint_special(cell, cell.bg, origin, metrics, window);
            } else {
                paint_text(&cell.text, origin, cell.bg, cell.style, columns(cell), columns(cell), metrics, window, cx);
            }
        }
    }
}

/// Знак псевдографіки кольором `color` у комірці з початком `origin`.
fn paint_special(
    cell: &GridCell,
    color: Hsla,
    origin: gpui::Point<Pixels>,
    metrics: &TextMetrics,
    window: &mut Window,
) {
    let Some(c) = cell.text.chars().next() else {
        return;
    };
    let scale = metrics.scale;
    let bounds = boxdraw::CellBox::new(
        f32::from(origin.x),
        f32::from(origin.y),
        f32::from(metrics.cell_width),
        f32::from(metrics.line_height),
        scale,
    );
    let thin = (f32::from(metrics.line_thickness) * scale).round().max(1.) as i32;
    let bg = if color == cell.fg { cell.bg } else { cell.fg };
    boxdraw::paint(c, bounds, thin, color, bg, scale, window);
}

/// Відрізок тексту з гліфами рівно по знакомісцю (`force_width`): кожен
/// гліф — `glyph_columns` колонок, увесь відрізок — `span`.
///
/// Підкреслення й закреслення — свої, від базової лінії шрифту: хвиляста
/// лінія GPUI вилазить за рядок на наступний.
#[allow(clippy::too_many_arguments)]
fn paint_text(
    text: &str,
    origin: gpui::Point<Pixels>,
    color: Hsla,
    style: CellStyle,
    glyph_columns: usize,
    span: usize,
    metrics: &TextMetrics,
    window: &mut Window,
    cx: &mut App,
) {
    let mut font = metrics.font.clone();
    if mc_text::is_emoji(text) {
        // Накреслень у кольорового шрифту нема: жирний і курсив — ті самі.
        font.family = mc_text::EMOJI_FONT.into();
    } else {
        if style.bold {
            font.weight = FontWeight::BOLD;
        }
        if style.italic {
            font.style = FontStyle::Italic;
        }
    }
    let run = TextRun {
        len: text.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(
        text.to_string().into(),
        metrics.font_size,
        &[run],
        Some(metrics.cell_width * glyph_columns as f32),
    );
    line.paint(origin, metrics.line_height, TextAlign::Left, None, window, cx)
        .ok();

    if !(style.underline || style.undercurl || style.strike) {
        return;
    }
    // Базова лінія — як її рахує `ShapedLine::paint`.
    let baseline = origin.y + (metrics.line_height - line.ascent - line.descent) / 2. + line.ascent;
    // Усе в пікселях пристрою: лінія в піксель завтовшки, як у VTE.
    let scale = metrics.scale;
    let device = |v: Pixels| (f32::from(v) * scale).round() as i32;
    let thick = (f32::from(metrics.font_size) / 14.).round().max(1.) as i32;
    let (x0, x1) = (device(origin.x), device(origin.x + metrics.cell_width * span as f32));
    let bottom = device(origin.y + metrics.line_height);
    let mut rect = |x: i32, y: i32, width: i32| {
        window.paint_quad(fill(
            Bounds::new(
                point(px(x as f32 / scale), px(y as f32 / scale)),
                size(px(width as f32 / scale), px(thick as f32 / scale)),
            ),
            color,
        ));
    };
    let under = (device(baseline) + thick).min(bottom - thick);
    if style.undercurl {
        // Хвиля з періодом у чотири лінії, в межах рядка.
        let top = under.min(bottom - 3 * thick);
        for x in (x0..x1).step_by(thick as usize) {
            let phase = (x - x0) / thick % 4;
            let lift = [0, 1, 2, 1][phase as usize] * thick;
            rect(x, top + lift, thick);
        }
    } else if style.underline {
        rect(x0, under, x1 - x0);
    }
    if style.strike {
        // Середина малих літер — близько третини кегля над базовою лінією.
        rect(x0, device(baseline - metrics.font_size * 0.3), x1 - x0);
    }
}

/// Клавіші вставки, як у gnome-terminal: Shift+Insert і Ctrl+Shift+V.
pub fn is_paste_key(keystroke: &gpui::Keystroke) -> bool {
    let m = &keystroke.modifiers;
    match keystroke.key.as_str() {
        "insert" => m.shift && !m.control && !m.alt && !m.platform,
        "v" => m.control && m.shift && !m.alt && !m.platform,
        _ => false,
    }
}
