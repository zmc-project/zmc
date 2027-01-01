//! Віджети і діалоги (§7 специфікації).
//!
//! Віджети — звичайні елементи GPUI (V-1.2). Спільне з панелями — лише палітра
//! (§5) і метрики тексту (§4.2), щоб шрифт і кольори збігалися.

use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, InteractiveElement as _, IntoElement, Keystroke, ParentElement, Pixels, Styled, div, px};
use mc_text::column::ByteCol;
use mc_text::usertext::UserText as _;
use mc_text::{TextMetrics, display_width, pad_right, strip_hotkey};
use mc_theme::{Style, Theme};

pub mod input_rows;
pub mod screen;

use screen::{record_fill, record_stroke, record_text};

/// Текст у шрифті панелей із заданою парою кольорів.
pub fn text(s: impl Into<String>, style: Style, metrics: &TextMetrics) -> AnyElement {
    let s: String = s.into();
    // Ширина — рівно в знакомісцях: природна ширина гліфів трохи інша, і
    // шматки підпису (гаряча літера окремо) накопичували б зсув.
    let width = metrics.width_of(display_width(&s));
    // Те саме правило, що й у панелі: комірка не стискається і не переносить
    // рядок, надлишок обрізається. Інакше довгий підпис у діалозі їде вниз.
    let cell = div()
        .flex_none()
        .whitespace_nowrap()
        .overflow_hidden()
        .font(metrics.font.clone())
        .text_size(metrics.font_size)
        .line_height(metrics.line_height)
        .text_color(style.fg)
        .bg(style.bg)
        .w(width);
    if s.chars().all(in_grid_font) {
        return cell.child(s.clone()).child(record_text(s, (style.fg, style.bg))).into_any_element();
    }
    // Знак, якого моноширинного шрифту може не бути (стрілки, `↵`, CJK),
    // береться з шрифту-замінника з іншою шириною гліфа, і все після нього
    // в рядку з'їжджає з сітки знакомісць. Такий знак стоїть у своїй комірці
    // своєї ширини, решта — шматками між ними.
    let mut row = cell.relative().flex();
    let mut run = String::new();
    for c in s.chars() {
        // Комбінувальний знак лишається з тим, до якого він належить.
        if in_grid_font(c) || mc_text::char_width(c) == 0 {
            run.push(c);
            continue;
        }
        if !run.is_empty() {
            let part = std::mem::take(&mut run);
            row = row.child(div().flex_none().w(metrics.width_of(display_width(&part))).child(part));
        }
        row = row.child(div().flex_none().overflow_hidden().w(metrics.width_of(mc_text::char_width(c))).child(c.to_string()));
    }
    if !run.is_empty() {
        row = row.child(div().flex_none().w(metrics.width_of(display_width(&run))).child(run));
    }
    row.child(record_text(s, (style.fg, style.bg))).into_any_element()
}

/// Знаки, які моноширинний шрифт інтерфейсу має напевно: латиниця з
/// розширеннями, грецька, кирилиця, рамки й блоки. Решта може прийти зі
/// шрифту-замінника іншої ширини.
fn in_grid_font(c: char) -> bool {
    c.is_ascii()
        || ('\u{a0}'..='\u{24f}').contains(&c)
        || ('\u{370}'..='\u{52f}').contains(&c)
        || ('\u{2010}'..='\u{2027}').contains(&c)
        || ('\u{2500}'..='\u{259f}').contains(&c)
}

/// Рамка діалогу (I-7.1), як її малює MC (`frame_draw`, `lib/widget/frame.c`):
///
/// * зовнішнє кільце в одне знакомісце — просто тло діалогу, без лінії;
/// * усередині нього — рамка: рядок згори й знизу, колонка ліворуч і
///   праворуч, зі штрихом по центру (`dframe`, чорний по сірому);
/// * заголовок по центру верхнього штриха (`dtitle`, синій по сірому);
/// * тінь (`tty_draw_box_shadow`): дві колонки праворуч, зсунуті на рядок
///   униз, і рядок знизу, зсунутий на дві колонки праворуч. Жорсткий
///   прямокутник, не розмиття.
///
/// `content` — ширина **вмісту** в знакомісцях; рамка бере ще по одному
/// знакомісцю з кожного боку, зовнішнє кільце — ще по одному.
pub fn dialog(
    title: &str,
    content: usize,
    style: Style,
    title_style: Style,
    shadow: Style,
    metrics: &TextMetrics,
    body: AnyElement,
) -> AnyElement {
    let m = metrics;
    // Рамка й проміжок до вмісту з кожного боку: у MC рамка на `x = 1`, вміст
    // з `x = 3` (`x1 = 3` у `quick_dialog_skip` і ручних діалогах), тож разом
    // із кільцем діалог на 6 ширший за вміст.
    let width = content + 4;
    let t = m.line_thickness;
    let (ox, oy) = (
        m.snap((m.cell_width - t) / 2.),
        m.snap((m.line_height - t) / 2.),
    );
    let oy_bottom = m.line_height - oy - t;
    let stroke = |left: Pixels, top: Pixels, w: Pixels, h: Pixels| {
        div()
            .absolute()
            .left(left)
            .top(top)
            .w(w)
            .h(h)
            .bg(style.fg)
            .child(record_stroke())
            .into_any_element()
    };
    let border_row = |caption: Option<AnyElement>| {
        let mut row = div()
            .relative()
            .flex_none()
            .h(m.line_height)
            .child(stroke(ox, oy, m.width_of(width) - ox * 2., t));
        if let Some(caption) = caption {
            row = row.child(caption);
        }
        row
    };

    let title = format!(" {title} ");
    let title_width = display_width(&title);
    let title_left = m.width_of(width.saturating_sub(title_width) / 2);
    let framed = div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .w(m.width_of(width))
        .child(
            border_row(Some(
                div()
                    .absolute()
                    .left(title_left)
                    .top_0()
                    .h(m.line_height)
                    .child(text(title, title_style, m))
                    .into_any_element(),
            ))
            .into_any_element(),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .pl(m.cell_width * 2.)
                .pr(m.cell_width * 2.)
                .child(body),
        )
        .child(border_row(None).into_any_element())
        // Бічні штрихи — від верхнього краю верхнього штриха до нижнього
        // краю нижнього, щоб кути зійшлися без зарубок.
        .child(
            div()
                .absolute()
                .left(ox)
                .top(oy)
                .bottom(oy_bottom)
                .w(t)
                .bg(style.fg)
                .child(record_stroke()),
        )
        .child(
            div()
                .absolute()
                .left(m.width_of(width) - ox - t)
                .top(oy)
                .bottom(oy_bottom)
                .w(t)
                .bg(style.fg)
                .child(record_stroke()),
        );

    let outer = m.width_of(width) + m.cell_width * 2.;
    div()
        .relative()
        .flex_none()
        .child(
            div()
                .flex()
                .flex_col()
                .bg(style.bg)
                .pl(m.cell_width)
                .pr(m.cell_width)
                .pt(m.line_height)
                .pb(m.line_height)
                .child(record_fill(Some((style.fg, style.bg))))
                .child(framed),
        )
        // Тінь: праворуч дві колонки з рядка нижче, знизу рядок із двох
        // колонок праворуч.
        .child(
            div()
                .absolute()
                .left(outer)
                .top(m.line_height)
                .bottom(px(0.))
                .w(m.cell_width * 2.)
                // Тінь MC лише перефарбовує знакомісця під собою
                // (`tty_draw_box_shadow`) — у сітці текст лишається.
                .bg(shadow_fill(shadow.bg)),
        )
        .child(
            div()
                .absolute()
                .left(m.cell_width * 2.)
                .bottom(-m.line_height)
                .h(m.line_height)
                .w(outer)
                // Тінь MC лише перефарбовує знакомісця під собою
                // (`tty_draw_box_shadow`) — у сітці текст лишається.
                .bg(shadow_fill(shadow.bg)),
        )
        .into_any_element()
}

/// Рамка з написом (`groupbox_new`, `lib/widget/groupbox.c`). `width` —
/// повна ширина в знакомісцях разом із колонками рамки; напис стоїть у
/// колонці 1 верхнього штриха, вміст відступає на одне знакомісце з боків.
pub fn groupbox(
    title: &str,
    width: usize,
    style: Style,
    title_style: Style,
    metrics: &TextMetrics,
    body: AnyElement,
) -> AnyElement {
    let m = metrics;
    let t = m.line_thickness;
    let (ox, oy) = (
        m.snap((m.cell_width - t) / 2.),
        m.snap((m.line_height - t) / 2.),
    );
    let oy_bottom = m.line_height - oy - t;
    let border_row = |caption: Option<AnyElement>| {
        let mut row = div()
            .relative()
            .flex_none()
            .h(m.line_height)
            .child(
                div()
                    .absolute()
                    .left(ox)
                    .top(oy)
                    .w(m.width_of(width) - ox * 2.)
                    .h(t)
                    .bg(style.fg)
                    .child(record_stroke()),
            );
        if let Some(caption) = caption {
            row = row.child(caption);
        }
        row
    };
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .w(m.width_of(width))
        // Порожній заголовок — суцільна лінія (`groupbox_new (…, "")`).
        .child(border_row((!title.is_empty()).then(|| {
            div()
                .absolute()
                .left(m.cell_width)
                .top_0()
                .child(text(format!(" {title} "), title_style, m))
                .into_any_element()
        })))
        .child(
            div()
                .flex()
                .flex_col()
                .pl(m.cell_width)
                .pr(m.cell_width)
                .child(body),
        )
        .child(border_row(None))
        .child(
            div()
                .absolute()
                .left(ox)
                .top(oy)
                .bottom(oy_bottom)
                .w(t)
                .bg(style.fg)
                .child(record_stroke()),
        )
        .child(
            div()
                .absolute()
                .left(m.width_of(width) - ox - t)
                .top(oy)
                .bottom(oy_bottom)
                .w(t)
                .bg(style.fg)
                .child(record_stroke()),
        )
        .into_any_element()
}

/// Рамка без кільця й заголовка, вміст упритул до неї — випадне меню
/// (`menubar_draw_drop`, `menu.c:184`). `rows` — рядки вмісту завширшки
/// `inner`; `None` — роздільник від рамки до рамки (`├──┤`). Тінь — як у
/// діалогу: дві колонки праворуч з рядка нижче, рядок знизу з колонки 2.
/// Заливка тіні. Тінь MC перефарбовує знакомісця під собою: текст під нею
/// видно сірим на чорному (`tty_draw_box_shadow`). Заливка поверх сітки
/// текст закрила б, тож непрозорий колір тіні стає напівпрозорим — текст під
/// тінню лишається видно, притемненим. Прозора тінь (`shadows = false`) —
/// як є.
pub fn shadow_fill(color: gpui::Hsla) -> gpui::Hsla {
    if color.a >= 1.0 { color.opacity(SHADOW_OPACITY) } else { color }
}

/// Непрозорість тіні: текст під нею читається, а діалог над нею виділяється.
const SHADOW_OPACITY: f32 = 0.6;

pub fn frame_box(
    rows: Vec<Option<AnyElement>>,
    inner: usize,
    style: Style,
    shadow: Style,
    metrics: &TextMetrics,
) -> AnyElement {
    let m = metrics;
    let t = m.line_thickness;
    let width = inner + 2;
    let (ox, oy) = (
        m.snap((m.cell_width - t) / 2.),
        m.snap((m.line_height - t) / 2.),
    );
    let hline = || {
        div()
            .relative()
            .flex_none()
            .h(m.line_height)
            .w(m.width_of(width))
            .child(
                div()
                    .absolute()
                    .left(ox)
                    .top(oy)
                    .w(m.width_of(width) - ox * 2.)
                    .h(t)
                    .bg(style.fg)
                    .child(record_stroke()),
            )
    };
    let count = rows.len();
    let mut body = div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .w(m.width_of(width))
        .bg(style.bg)
        .child(record_fill(Some((style.fg, style.bg))))
        .child(hline());
    for row in rows {
        body = body.child(match row {
            Some(row) => div()
                .flex()
                .h(m.line_height)
                .pl(m.cell_width)
                .pr(m.cell_width)
                .child(row)
                .into_any_element(),
            None => hline().into_any_element(),
        });
    }
    let oy_bottom = m.line_height - oy - t;
    body = body
        .child(hline())
        .child(
            div()
                .absolute()
                .left(ox)
                .top(oy)
                .bottom(oy_bottom)
                .w(t)
                .bg(style.fg)
                .child(record_stroke()),
        )
        .child(
            div()
                .absolute()
                .left(m.width_of(width) - ox - t)
                .top(oy)
                .bottom(oy_bottom)
                .w(t)
                .bg(style.fg)
                .child(record_stroke()),
        );
    let height = m.line_height * (count + 2) as f32;
    div()
        .relative()
        .flex_none()
        .child(body)
        .child(
            div()
                .absolute()
                .left(m.width_of(width))
                .top(m.line_height)
                .h(height)
                .w(m.cell_width * 2.)
                .bg(shadow_fill(shadow.bg)),
        )
        .child(
            div()
                .absolute()
                .left(m.cell_width * 2.)
                .top(height)
                .h(m.line_height)
                .w(m.width_of(width))
                .bg(shadow_fill(shadow.bg)),
        )
        .into_any_element()
}

/// Рамка `tty_draw_box`: прямокутник `cols`×`rows` знакомісць, лінії йдуть
/// посередині крайніх клітинок. Тла не має — кладеться поверх вмісту.
pub fn draw_box(cols: usize, rows: usize, style: Style, metrics: &TextMetrics) -> AnyElement {
    let m = metrics;
    let t = m.line_thickness;
    let (ox, oy) = (
        m.snap((m.cell_width - t) / 2.),
        m.snap((m.line_height - t) / 2.),
    );
    let (w, h) = (m.width_of(cols), m.line_height * rows as f32);
    let line = |left: Pixels, top: Pixels, width: Pixels, height: Pixels| {
        div()
            .absolute()
            .left(left)
            .top(top)
            .w(width)
            .h(height)
            .bg(style.fg)
            .child(record_stroke())
    };
    div()
        .relative()
        .flex_none()
        .w(w)
        .h(h)
        .child(line(ox, oy, w - ox * 2., t))
        .child(line(ox, h - m.line_height + oy, w - ox * 2., t))
        .child(line(ox, oy, t, h - oy * 2.))
        .child(line(w - ox - t, oy, t, h - oy * 2.))
        .into_any_element()
}

/// Рядки `listbox_draw` (`listbox.c:134`): текст із колонки 1 завширшки
/// `cols - 2`, обрізаний посередині (`str_fit_to_term`, `J_LEFT_FIT`); колір
/// вибраного — лише під текстом, крайні колонки лишаються тлом діалогу.
pub fn listbox_rows(
    items: &[String],
    top: usize,
    current: usize,
    rows: usize,
    cols: usize,
    normal: Style,
    selected: Style,
    metrics: &TextMetrics,
) -> AnyElement {
    let inner = cols.saturating_sub(2);
    let mut list = div().flex().flex_col().flex_none().w(metrics.width_of(cols));
    for i in 0..rows {
        let index = top + i;
        let text_value = items.get(index).map(String::as_str).unwrap_or("");
        let style = if index == current && index < items.len() { selected } else { normal };
        let fitted = pad_right(&mc_text::truncate_middle(text_value, inner), inner);
        let mut row = div()
            .flex()
            .flex_none()
            .h(metrics.line_height)
            .child(div().flex_none().w(metrics.cell_width))
            .child(text(fitted, style, metrics));
        if index < items.len()
            && let Some(click) = row_click()
        {
            let target = click_target();
            row = row.on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
                click(target, index, event.click_count, window, cx)
            });
        }
        list = list.child(row);
    }
    list.into_any_element()
}

/// Смуга прокрутки listbox (`listbox_drawscroll`): `^` і `v` на кінцях,
/// `*` — відносне місце вибраного; `None` — лишається лінія рамки.
pub fn listbox_scroll_marks(length: usize, top: usize, current: usize, rows: usize) -> Vec<Option<char>> {
    let mut marks = vec![None; rows];
    if rows == 0 || length <= rows {
        return marks;
    }
    if top != 0 {
        marks[0] = Some('^');
    }
    if top + rows != length && rows < length {
        marks[rows - 1] = Some('v');
    }
    let line = 1 + current * rows.saturating_sub(2) / length;
    if line < rows - 1 {
        marks[line] = Some('*');
    }
    marks
}

/// Компактний діалог (`dlg_create (…, compact = TRUE)`): рамка по краю,
/// без кільця, заголовок ` title ` по центру верхньої лінії, тінь як у
/// звичайного. `cols`×`rows` — повний розмір разом із рамкою. `marks` —
/// знаки смуги прокрутки поверх правої лінії, з рядка 1.
#[allow(clippy::too_many_arguments)]
pub fn compact_dialog(
    title: &str,
    cols: usize,
    rows: usize,
    style: Style,
    title_style: Style,
    shadow: Style,
    metrics: &TextMetrics,
    body: AnyElement,
    marks: &[Option<char>],
) -> AnyElement {
    let m = metrics;
    let (w, h) = (m.width_of(cols), m.line_height * rows as f32);
    let title = if title.is_empty() { String::new() } else { format!(" {title} ") };
    let title_x = cols.saturating_sub(display_width(&title)) / 2;
    let mut framed = div()
        .relative()
        .flex_none()
        .w(w)
        .h(h)
        .bg(style.bg)
        .child(record_fill(Some((style.fg, style.bg))))
        .child(draw_box(cols, rows, style, m))
        .child(
            div()
                .absolute()
                .left(m.width_of(title_x))
                .top_0()
                .child(text(title, title_style, m)),
        )
        .child(div().absolute().left(m.cell_width).top(m.line_height).child(body));
    for (i, mark) in marks.iter().enumerate() {
        if let Some(mark) = mark {
            framed = framed.child(
                div()
                    .absolute()
                    .left(m.width_of(cols - 1))
                    .top(m.line_height * (i + 1) as f32)
                    .bg(style.bg)
                    .child(text(mark.to_string(), style, m)),
            );
        }
    }
    div()
        .relative()
        .flex_none()
        .child(framed)
        .child(
            div()
                .absolute()
                .left(w)
                .top(m.line_height)
                .h(h)
                .w(m.cell_width * 2.)
                .bg(shadow_fill(shadow.bg)),
        )
        .child(
            div()
                .absolute()
                .left(m.cell_width * 2.)
                .top(h)
                .h(m.line_height)
                .w(w)
                .bg(shadow_fill(shadow.bg)),
        )
        .into_any_element()
}

/// Вертикальна лінія посередині клітинки на `rows` рядків: від середини
/// першого рядка до середини останнього, тож із рамкою дає стики `┬` `┴`.
pub fn vline(rows: usize, style: Style, metrics: &TextMetrics) -> AnyElement {
    let m = metrics;
    let t = m.line_thickness;
    let (ox, oy) = (
        m.snap((m.cell_width - t) / 2.),
        m.snap((m.line_height - t) / 2.),
    );
    let h = m.line_height * rows as f32;
    div()
        .relative()
        .flex_none()
        .w(m.cell_width)
        .h(h)
        .child(
            div()
                .absolute()
                .left(ox)
                .top(oy)
                .w(t)
                .h(h - oy * 2.)
                .bg(style.fg)
                .child(record_stroke()),
        )
        .into_any_element()
}

/// Горизонтальна лінія всередині діалогу (`hline_new (y, -1, -1)`): від
/// рамки до рамки, зі стиками `├` `┤`. `width` — ширина вмісту діалогу; лінія
/// виходить за нього на проміжок і клітинку рамки з кожного боку.
pub fn separator(width: usize, style: Style, metrics: &TextMetrics) -> AnyElement {
    let m = metrics;
    let t = m.line_thickness;
    let ox = m.snap((m.cell_width - t) / 2.);
    div()
        .relative()
        .flex_none()
        .h(m.line_height)
        .child(
            div()
                .absolute()
                .left(ox - m.cell_width * 2.)
                .top(m.snap((m.line_height - t) / 2.))
                // Той самий правий край, що в правої сторони рамки
                // (`width_of(content + 4) - ox`), інакше кут розійдеться.
                .w(m.width_of(width + 4) - ox * 2.)
                .h(t)
                .bg(style.fg)
                .child(record_stroke()),
        )
        .into_any_element()
}

/// Лінія з написом посередині (`hline_set_textv`). Напис несе тло діалогу,
/// тож перекриває лінію рівно на своїй ширині.
pub fn hline_with_text(
    caption: &str,
    width: usize,
    style: Style,
    metrics: &TextMetrics,
) -> AnyElement {
    let caption_width = mc_text::display_width(caption);
    let left = width.saturating_sub(caption_width) / 2;
    div()
        .relative()
        .flex_none()
        .h(metrics.line_height)
        .child(separator(width, style, metrics))
        .child(
            div()
                .absolute()
                .left(metrics.width_of(left))
                .top(px(0.))
                .child(text(caption.to_string(), style, metrics)),
        )
        .into_any_element()
}

/// Клік по рядку списку: адресат, номер рядка у списку й кількість кліків.
pub type RowClick = std::rc::Rc<dyn Fn(Option<u64>, usize, usize, &mut gpui::Window, &mut gpui::App)>;

thread_local! {
    /// Хто приймає кліки рядків списків. Віджети — лише будівники елементів
    /// і не знають, чий це діалог; ставить застосунок при старті. Кнопки
    /// клікає база діалогу застосунку.
    static ROW_CLICK: std::cell::RefCell<Option<RowClick>> = const { std::cell::RefCell::new(None) };
    /// Адресат кліків того, що зараз малюється.
    static TARGET: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Малювання для адресата `target`: клік рядка списку, намальованого в
/// `build`, несе адресата.
pub fn with_click_target<R>(target: u64, build: impl FnOnce() -> R) -> R {
    let previous = TARGET.with(|t| t.replace(Some(target)));
    let built = build();
    TARGET.with(|t| t.set(previous));
    built
}

fn click_target() -> Option<u64> {
    TARGET.with(|t| t.get())
}

/// Куди йдуть кліки рядків списків.
pub fn set_row_click(row: RowClick) {
    ROW_CLICK.with(|c| *c.borrow_mut() = Some(row));
}

fn row_click() -> Option<RowClick> {
    ROW_CLICK.with(|c| c.borrow().clone())
}

/// Елемент, що повідомляє, по якому знакомісцю клацнули: колонку й рядок
/// від його лівого верхнього кута. Потрібен там, де важить місце кліку —
/// поле вводу, кнопка прав Advanced chown.
pub fn on_cell_down(
    element: impl IntoElement,
    metrics: &TextMetrics,
    click: impl Fn(usize, usize, &gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    on_cell_select(element, metrics, click, None)
}

/// `on_cell_down` для елемента з власним виділенням (поле вводу, Prompt):
/// протягування в ньому розпізнає вікно й віддає позначене за міткою
/// `select` (`screen::record_drag_select`, I-4.17e); клік приходить сюди,
/// лише коли миша не зрушила.
pub fn on_cell_select(
    element: impl IntoElement,
    metrics: &TextMetrics,
    click: impl Fn(usize, usize, &gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    select: Option<u64>,
) -> AnyElement {
    let origin = std::rc::Rc::new(std::cell::Cell::new(gpui::Point::<Pixels>::default()));
    let placed = origin.clone();
    let (cell, line) = (metrics.cell_width, metrics.line_height);
    div()
        .relative()
        .flex_none()
        .child(element)
        .when_some(select, |el, tag| el.child(crate::screen::record_drag_select(tag)))
        .child(
            gpui::canvas(move |bounds, _, _| placed.set(bounds.origin), |_, _, _, _| {})
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
        )
        .on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
            let at = event.position - origin.get();
            let column = (at.x / cell).max(0.).floor() as usize;
            let row = (at.y / line).max(0.).floor() as usize;
            click(column, row, event, window, cx);
        })
        .into_any_element()
}

/// Кнопка. Типова показується як `[< текст >]`, як у MC. Кліку в неї нема:
/// клік веде той, хто її ставить (база діалогу). Проміжок між кнопками дає
/// рядок кнопок: у MC це рівно одне знакомісце.
pub fn button(label: &str, default: bool, focused: bool, theme: &Theme, metrics: &TextMetrics) -> AnyElement {
    let style = if focused {
        theme.dialog_focus
    } else {
        theme.dialog
    };
    let (open, close) = if default { ("[< ", " >]") } else { ("[ ", " ]") };
    let hot = if focused {
        theme.dialog_hotkey_focus
    } else {
        theme.dialog_hotkey
    };
    hotkey_text(open, label, close, style, hot, metrics)
}

/// Підпис із гарячою літерою окремим кольором (`hotkey_draw`,
/// `widget-common.c:262`).
pub fn hotkey_text(
    prefix: &str,
    label: &str,
    suffix: &str,
    style: Style,
    hot: Style,
    metrics: &TextMetrics,
) -> AnyElement {
    let (start, key, end) = mc_text::split_hotkey(label);
    let mut row = div().flex().flex_none().child(text(format!("{prefix}{start}"), style, metrics));
    if let Some(key) = key {
        row = row.child(text(key, hot, metrics));
    }
    if !end.is_empty() || !suffix.is_empty() {
        row = row.child(text(format!("{end}{suffix}"), style, metrics));
    }
    row.into_any_element()
}

/// Ширина кнопки в знакомісцях (`button_get_columns`): звичайна — текст + 4,
/// типова (`[< … >]`) — текст + 6.
pub fn button_width(label: &str, default: bool) -> usize {
    display_width(&strip_hotkey(label)) + if default { 6 } else { 4 }
}

/// Ширина ряду кнопок через одне знакомісце.
pub fn buttons_width(buttons: &[(&str, bool)]) -> usize {
    buttons
        .iter()
        .map(|(label, default)| button_width(label, *default) + 1)
        .sum::<usize>()
        .saturating_sub(1)
}

/// Ряд кнопок, як його ставить MC (`quick_dialog_skip`, `chown_buttons_create`):
/// через одне знакомісце, з `x = (cols - blen) / 2`, де `cols` — ширина
/// діалогу, а `blen` — ширина ряду. Ціле `x`, а не flex-центрування: інакше
/// ряд стає на пів знакомісця зсунутим. `content` — ширина вмісту діалогу
/// (діалог на 6 ширший, вміст починається з колонки 3).
pub fn button_row(
    buttons: &[(&str, bool, bool)],
    content: usize,
    theme: &Theme,
    metrics: &TextMetrics,
) -> AnyElement {
    let blen = buttons_width(
        &buttons.iter().map(|(label, default, _)| (*label, *default)).collect::<Vec<_>>(),
    );
    let x = ((content + 6).saturating_sub(blen) / 2).saturating_sub(3);
    button_row_at(buttons, x, theme, metrics)
}

/// Ряд кнопок через одне знакомісце з колонки вмісту `x`.
pub fn button_row_at(
    buttons: &[(&str, bool, bool)],
    x: usize,
    theme: &Theme,
    metrics: &TextMetrics,
) -> AnyElement {
    let mut row = div()
        .flex()
        .flex_none()
        .child(div().flex_none().w(metrics.width_of(x)));
    for (index, (label, default, focused)) in buttons.iter().enumerate() {
        if index > 0 {
            row = row.child(div().flex_none().w(metrics.cell_width));
        }
        row = row.child(button(label, *default, *focused, theme, metrics));
    }
    row.into_any_element()
}

thread_local! {
    /// `kill_buffer` MC: спільний для всіх полів вводу.
    static KILL_BUFFER: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Клавіші команд правки поля з розділу `[input]` робочого keymap
    /// (I-6.17): поля діалогів і Prompt беруть їх звідси, а не з коду.
    static INPUT_KEYS: std::cell::RefCell<Vec<(Keystroke, InputCommand)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Команда правки поля вводу з розділу `[input]` keymap (I-6.17).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputCommand {
    /// Слово ліворуч (`back_kill_word` MC).
    DeleteToWordBegin,
    /// Слово праворуч (`kill_word` MC).
    DeleteToWordEnd,
    /// Від початку рядка до курсора.
    DeleteToHome,
    /// Від курсора до кінця рядка — у спільний `kill_buffer` (`kill_line` MC).
    DeleteToEnd,
    /// Увесь рядок.
    DeleteLine,
    /// Рух клавішами MC з модифікаторами (`Ctl-a`, `Alt-b` тощо); стрілки,
    /// Home, End і Ctl-←/→ поле знає саме.
    Home,
    End,
    Left,
    Right,
    WordLeft,
    WordRight,
    /// Знак ліворуч / під курсором (`Ctl-h`, `Ctl-d` MC).
    Backspace,
    Delete,
    /// Вставити з kill buffer (`Ctl-y` MC); без клавіші kill buffer
    /// недосяжний (`zmcergo`, DR-526).
    Yank,
}

impl InputCommand {
    /// Команда за ім'ям рядка keymap.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "DeleteToWordBegin" => Self::DeleteToWordBegin,
            "DeleteToWordEnd" => Self::DeleteToWordEnd,
            "DeleteToHome" => Self::DeleteToHome,
            "DeleteToEnd" => Self::DeleteToEnd,
            "DeleteLine" => Self::DeleteLine,
            "Home" => Self::Home,
            "End" => Self::End,
            "Left" => Self::Left,
            "Right" => Self::Right,
            "WordLeft" => Self::WordLeft,
            "WordRight" => Self::WordRight,
            "Backspace" => Self::Backspace,
            "Delete" => Self::Delete,
            "Yank" => Self::Yank,
            _ => return None,
        })
    }
}

/// Ставить клавіші `[input]` робочого keymap (запис GPUI, `ctrl-backspace`);
/// нерозібрана клавіша пропускається.
pub fn set_input_keys(keys: Vec<(String, InputCommand)>) {
    let parsed = keys.into_iter().filter_map(|(key, command)| Some((Keystroke::parse(&key).ok()?, command))).collect();
    INPUT_KEYS.with(|k| *k.borrow_mut() = parsed);
}

/// Команда `[input]` на цю клавішу, якщо є.
pub fn input_command(keystroke: &Keystroke) -> Option<InputCommand> {
    INPUT_KEYS.with(|k| {
        k.borrow().iter().find(|(key, _)| key.key == keystroke.key && key.modifiers == keystroke.modifiers).map(|(_, command)| *command)
    })
}

/// Перша клавіша команди `[input]` у таблиці поля (SPEC key-place KP-1.4).
pub fn input_key(command: InputCommand) -> Option<Keystroke> {
    INPUT_KEYS.with(|k| k.borrow().iter().find(|(_, known)| *known == command).map(|(key, _)| key.clone()))
}

/// Однорядкове поле вводу (I-7.8 без IME — це окремий крок).
/// Правка рядка readline для Prompt (B-120): [`Input::readline`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readline {
    /// Ctl-w.
    UnixWordRubout,
    /// Ctl-u.
    UnixLineDiscard,
    /// Ctl-t.
    TransposeChars,
    /// Alt-t.
    TransposeWords,
    /// Alt-u.
    UpcaseWord,
    /// Alt-l.
    DowncaseWord,
    /// Alt-c.
    CapitalizeWord,
}

pub struct Input {
    value: String,
    /// Позиція курсора в `value` — завжди на межі графеми (SPEC §44).
    cursor: ByteCol,
    width: usize,
    /// Перша видима позиція (`term_first_shown` MC); на межі графеми.
    first_shown: std::cell::Cell<ByteCol>,
    /// Ширина, з якою поле малювали востаннє: клік знає, чи він на кнопці
    /// історії (R-158).
    shown_width: std::cell::Cell<usize>,
    /// Поле ще не чіпали (`in->first` MC): перший набраний знак або Delete
    /// замінюють увесь текст, будь-яка інша клавіша цей стан знімає.
    first: bool,
    /// Пароль (`INPUT_PASSWORD`): знаки показуються зірочками.
    masked: bool,
    /// Історія поля (`in->history` MC); `None` — поле без історії.
    history: Option<FieldHistory>,
    /// Позначене: відрізок від `.0` до `.1`, окремий від курсора, як блок
    /// редактора (I-4.17c, DR-455). Sht-стрілки тягнуть кінець, на якому
    /// стоїть курсор, і курсор з ним; протягування мишею позначає, не
    /// рушаючи курсора.
    mark: Option<(ByteCol, ByteCol)>,
    /// Рядки екрана, на які лягає текст Prompt (`input_rows`).
    rows: std::cell::RefCell<input_rows::Rows>,
}

/// Історія поля вводу (`WInput.history`, B-019): назва, записи від старих
/// до свіжих, де людина в ній зараз і що було набрано до першого кроку.
#[derive(Clone, Debug)]
struct FieldHistory {
    name: &'static str,
    entries: Vec<String>,
    /// Що зі значення йде в історію; `None` — нічого. Без нього — значення
    /// як є (`history_as`).
    entry_of: Option<fn(&str) -> Option<String>>,
    /// Запис на екрані; `None` — за найсвіжішим (набране людиною).
    pos: Option<usize>,
    draft: String,
}

impl Input {
    pub fn new(value: impl Into<String>, width: usize) -> Self {
        let value = value.into();
        Self {
            cursor: value.end(),
            value,
            width,
            first_shown: Default::default(),
            shown_width: Default::default(),
            first: true,
            masked: false,
            history: None,
            mark: None,
            rows: Default::default(),
        }
    }

    /// Позначене (`input_eval_marks`): від меншої позиції до більшої;
    /// порожнє — нема.
    pub fn marked(&self) -> Option<(ByteCol, ByteCol)> {
        let (from, to) = self.mark?;
        let (from, to) = (self.value.clip(from.get()), self.value.clip(to.get()));
        (from != to).then(|| (from.min(to), from.max(to)))
    }

    /// Текст позначеного — для явного копіювання. Масковане поле (пароль)
    /// тексту не віддає: у буфер обміну він не потрапляє (C-263, MK-1.5).
    pub fn marked_text(&self) -> Option<String> {
        if self.masked {
            return None;
        }
        let (first, last) = self.marked()?;
        Some(self.value.part(first..last).to_string())
    }

    /// Вирізати позначене (Sht-Del): текст іде викликачеві; у маскованому
    /// полі — нічого, і позначене лишається.
    pub fn cut_marked(&mut self) -> Option<String> {
        let text = self.marked_text()?;
        self.delete_marked();
        self.first = false;
        Some(text)
    }

    /// Зняти позначене: нове виділення деінде знімає попереднє (I-4.17b).
    pub fn unmark(&mut self) {
        self.mark = None;
    }

    /// Стерти позначене (`delete_region`); `false` — нічого не позначено.
    fn delete_marked(&mut self) -> bool {
        let Some((first, last)) = self.marked() else {
            self.mark = None;
            return false;
        };
        self.delete_between(first, last);
        self.mark = None;
        true
    }

    /// Протягування мишею (I-4.17e): позначене — від знака в колонці `from`
    /// видимої частини поля до знака в колонці `to`; курсор стоїть, бо
    /// протягування — не клік.
    pub fn mark_columns(&mut self, from: usize, to: usize) {
        let first = self.value.clip(self.first_shown.get().get());
        let at = |column| self.value.floor_grapheme(self.at_shown_col(first, column));
        self.mark = Some((at(from), at(to)));
        self.first = false;
    }

    /// Поле з історією `name` (назва — дослівно з MC: `mc.fm.mkdir`, `name`,
    /// `input2`…); `entries` — від старих до свіжих.
    pub fn with_history(mut self, name: &'static str, entries: Vec<String>) -> Self {
        self.history = Some(FieldHistory { name, entries, entry_of: None, pos: None, draft: String::new() });
        self
    }

    /// Значення йде в історію поля не як є, а як його перетворить
    /// `entry_of`; `None` — не йде зовсім (пароль в адресі машини, I-21.15a).
    pub fn history_as(mut self, entry_of: fn(&str) -> Option<String>) -> Self {
        if let Some(history) = self.history.as_mut() {
            history.entry_of = Some(entry_of);
        }
        self
    }

    /// Що з поля йде в історію на Done: її назва і запис. Порожнє значення
    /// не йде.
    pub fn history_entry(&self) -> Option<(&'static str, String)> {
        let history = self.history.as_ref()?;
        if self.value.trim().is_empty() {
            return None;
        }
        let entry = match history.entry_of {
            Some(entry_of) => entry_of(&self.value)?,
            None => self.value.clone(),
        };
        Some((history.name, entry))
    }

    /// `INPUT_LAST_TEXT`: значення — найсвіжіший запис історії, якщо він є.
    pub fn last_text(mut self) -> Self {
        if let Some(last) = self.history.as_ref().and_then(|h| h.entries.last()).cloned() {
            self.cursor = last.end();
            self.value = last;
        }
        self
    }

    /// Записи історії поля, від старих до свіжих.
    pub fn history_entries(&self) -> &[String] {
        self.history.as_ref().map_or(&[], |h| h.entries.as_slice())
    }

    /// Запис історії, що зараз у полі після Alt-p / Alt-n (`history.current`).
    pub fn history_pos(&self) -> Option<usize> {
        self.history.as_ref().and_then(|h| h.pos)
    }

    /// Кнопка історії (`draw_history_button`, `input.c:109`): нема історії —
    /// нема кнопки; на набраному — `^`, на найстаршому — `v`, між ними — `|`.
    pub fn history_button(&self) -> Option<char> {
        let history = self.history.as_ref().filter(|h| !h.entries.is_empty() && !self.masked)?;
        // Як MC і Prompt (`draw_history_button`): найновіший запис — набраний
        // текст (`^`), найстаріший — `v`, решта, і найновіший справжній, — `|`
        // (R-219).
        Some(match history.pos {
            None => '^',
            Some(0) => 'v',
            Some(_) => '|',
        })
    }

    /// Чи `column` (від початку поля шириною `width`) — на кнопці історії.
    pub fn on_history_button(&self, column: usize, width: usize) -> bool {
        self.history_button().is_some() && column + 3 >= width && column < width
    }

    /// `hist_prev`: попередній запис; перший крок пам'ятає набране.
    fn history_prev(&mut self) -> bool {
        let Some(history) = self.history.as_mut().filter(|h| !h.entries.is_empty()) else {
            return false;
        };
        let pos = match history.pos {
            None => {
                history.draft = self.value.clone();
                history.entries.len() - 1
            }
            Some(0) => return true,
            Some(pos) => pos - 1,
        };
        history.pos = Some(pos);
        let value = history.entries[pos].clone();
        self.assign(value);
        true
    }

    /// `hist_next`: наступний запис; за найсвіжішим — набране.
    fn history_next(&mut self) -> bool {
        let Some(history) = self.history.as_mut() else {
            return false;
        };
        let value = match history.pos {
            None => return true,
            Some(pos) if pos + 1 >= history.entries.len() => {
                history.pos = None;
                std::mem::take(&mut history.draft)
            }
            Some(pos) => {
                history.pos = Some(pos + 1);
                history.entries[pos + 1].clone()
            }
        };
        self.assign(value);
        true
    }

    /// Запис, вибраний у списку історії (Alt-h).
    pub fn set_from_history(&mut self, value: impl Into<String>) {
        if let Some(history) = self.history.as_mut() {
            history.pos = None;
        }
        self.assign(value.into());
    }

    /// `input_assign_text`: текст цілком, курсор у кінці, поле «чіпали».
    fn assign(&mut self, value: String) {
        self.cursor = value.end();
        self.value = value;
        self.first = false;
        self.mark = None;
    }

    /// Поле пароля: замість знаків — `*`.
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// Знакомісце першої видимої позиції поля (`term_first_shown`): на
    /// скільки знакомісць текст зсунуто вліво.
    pub fn first_shown(&self) -> usize {
        let first = self.value.clip(self.first_shown.get().get());
        self.value.before(first).width()
    }

    /// Стиль поля: поки його не чіпали, текст сірий (`inputunchanged`).
    pub fn style(&self, theme: &Theme) -> Style {
        if self.first && !self.value.is_empty() {
            theme.input_unchanged
        } else {
            theme.input
        }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    /// Курсор — номер знака: так його передає протокол доповнення.
    pub fn cursor(&self) -> usize {
        self.value.before(self.cursor).chars().count()
    }

    /// Текст і курсор (номер знака), прийняті ззовні: доповнення Prompt.
    pub fn set_value_at(&mut self, value: impl Into<String>, cursor: usize) {
        self.set_value(value);
        let at = mc_text::column::byte_col(&self.value, mc_text::column::CharCol::new(cursor));
        self.cursor = self.value.floor_grapheme(at);
    }

    /// Текст, поставлений програмою (історія, підстановка імені), — це вже
    /// намір людини, тож стан «не чіпали» знімається.
    pub fn set_value(&mut self, value: impl Into<String>) {
        self.value = value.into();
        self.cursor = self.value.end();
        self.first = false;
        self.mark = None;
    }

    /// Клік мишею в полі (`input_mouse_callback`): курсор стає на знак у
    /// колонці `column` видимої частини поля, а поле вже «чіпане» — набраний
    /// далі знак не стирає текст.
    pub fn click(&mut self, column: usize) {
        self.first = false;
        self.mark = None;
        let first = self.value.clip(self.first_shown.get().get());
        self.cursor = self.value.floor_grapheme(self.at_shown_col(first, column));
    }

    /// `forward_word` / `backward_word`: межа слова — пробіл або пунктуація.
    /// Крок — графемою.
    fn word_edge(&self, forward: bool) -> ByteCol {
        let text = self.value.as_str();
        let sep = |g: &str| g.chars().next().is_some_and(|c| c.is_whitespace() || c.is_ascii_punctuation());
        let mut at = self.cursor;
        if forward {
            let grapheme = |at| text.part(at..text.next_grapheme(at));
            while at < text.end() && sep(grapheme(at)) {
                at = text.next_grapheme(at);
            }
            while at < text.end() && !sep(grapheme(at)) {
                at = text.next_grapheme(at);
            }
        } else {
            let grapheme = |at| text.part(text.prev_grapheme(at)..at);
            while at > text.start() && sep(grapheme(at)) {
                at = text.prev_grapheme(at);
            }
            while at > text.start() && !sep(grapheme(at)) {
                at = text.prev_grapheme(at);
            }
        }
        at
    }

    /// `delete_region`: текст між двома позиціями.
    fn delete_between(&mut self, a: ByteCol, b: ByteCol) {
        let (first, last) = (a.min(b), a.max(b));
        self.value.replace_range(first.get()..last.get(), "");
        self.cursor = self.value.clip(first.get());
    }

    /// `input_insert`: текст на місце курсора, як набраний.
    pub fn insert(&mut self, text: &str) {
        self.first = false;
        self.insert_str(text);
    }

    fn insert_str(&mut self, text: &str) {
        // Набране чи вставлене заміняє позначене (`insert_char`).
        self.delete_marked();
        let at = self.cursor.get();
        self.value.insert_str(at, text);
        // Набраний комбінувальний знак зливається з попереднім у графему:
        // курсор — за нею.
        self.cursor = self.value.floor_grapheme(self.value.clip(at + text.len()));
        if self.cursor.get() < at + text.len() {
            self.cursor = self.value.next_grapheme(self.cursor);
        }
    }

    /// Вставка з буфера обміну. У MC її приносить термінал потоком клавіш,
    /// і перевід рядка поле бере літерою (`input_callback`, `input.c:1049`);
    /// `\r` — теж перевід рядка (`key.c:1043`). Решта керуючих знаків — це
    /// клавіші, а не текст, і не вставляються. Як і набраний знак, вставка
    /// в неторкане поле замінює його текст.
    pub fn paste(&mut self, text: &str) {
        let text: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|&c| c == '\n' || !c.is_control())
            .collect();
        if text.is_empty() {
            return;
        }
        if std::mem::take(&mut self.first) {
            self.value.clear();
            self.cursor = self.value.start();
        }
        self.insert_str(&text);
    }

    /// Графема поля так, як її видно: недрукована — крапка
    /// (`str_term_substring`, `strutilutf8.c:493`), пароль — зірочка.
    /// Ширина шматка поля так, як його малює `shown` (R-183): `↵` і `.`
    /// замість керівних знаків — одне знакомісце, зірочка пароля — одне.
    fn shown_width(&self, from: ByteCol, to: ByteCol) -> usize {
        let text = self.value.as_str();
        let mut at = from;
        let mut width = 0;
        while at < to {
            let next = text.next_grapheme(at);
            width += display_width(&self.shown(text.part(at..next)));
            at = next;
        }
        width
    }

    /// Графема, що займає знакомісце `col` від позиції `from` за шириною
    /// показу; за кінцем — кінець.
    fn at_shown_col(&self, from: ByteCol, col: usize) -> ByteCol {
        let text = self.value.as_str();
        let mut at = from;
        let mut width = 0;
        while at < text.end() {
            let next = text.next_grapheme(at);
            let w = display_width(&self.shown(text.part(at..next)));
            if width + w > col {
                return at;
            }
            width += w;
            at = next;
        }
        text.end()
    }

    fn shown(&self, grapheme: &str) -> String {
        let first = grapheme.chars().next().unwrap_or(' ');
        if self.masked {
            "*".into()
        } else if first == '\n' {
            // Перевід рядка вставки (Prompt, SPEC §37 SH-7.8) — `↵`.
            "↵".into()
        } else if first.is_control() {
            ".".into()
        } else {
            grapheme.into()
        }
    }

    /// Шматок поля так, як його видно.
    fn shown_text(&self, text: &str) -> String {
        let mut out = String::new();
        let mut at = text.start();
        while at < text.end() {
            let next = text.next_grapheme(at);
            out.push_str(&self.shown(text.part(at..next)));
            at = next;
        }
        out
    }

    /// Правка рядка readline bash, якої нема в `[input]` MC (Prompt, B-120).
    /// Слова Ctl-w — до пробілу, як `unix-word-rubout`; решта — слова з
    /// букв і цифр, як у readline. Вбите йде в той самий kill buffer, що
    /// Ctl-k. `false` — нічого не змінилось.
    pub fn readline(&mut self, op: Readline) -> bool {
        let mut chars: Vec<char> = self.value.chars().collect();
        let len = chars.len();
        let mut at = self.cursor().min(len);
        let word = |c: char| c.is_alphanumeric();
        match op {
            Readline::UnixWordRubout | Readline::UnixLineDiscard => {
                let mut start = 0;
                if op == Readline::UnixWordRubout {
                    start = at;
                    while start > 0 && chars[start - 1].is_whitespace() {
                        start -= 1;
                    }
                    while start > 0 && !chars[start - 1].is_whitespace() {
                        start -= 1;
                    }
                }
                if start == at {
                    return false;
                }
                let killed: String = chars.drain(start..at).collect();
                KILL_BUFFER.with(|b| *b.borrow_mut() = Some(killed));
                at = start;
            }
            // `transpose-chars`: знак перед курсором і під ним; у кінці рядка
            // — два останні.
            Readline::TransposeChars => {
                if at == 0 || len < 2 {
                    return false;
                }
                if at == len {
                    at -= 1;
                }
                chars.swap(at - 1, at);
                at += 1;
            }
            // `transpose-words`: слово під курсором чи за ним — з тим, що
            // перед ним; у кінці рядка — два останні.
            Readline::TransposeWords => {
                let mut end2 = at;
                while end2 < len && !word(chars[end2]) {
                    end2 += 1;
                }
                if end2 == len {
                    while end2 > 0 && !word(chars[end2 - 1]) {
                        end2 -= 1;
                    }
                } else {
                    while end2 < len && word(chars[end2]) {
                        end2 += 1;
                    }
                }
                let mut start2 = end2;
                while start2 > 0 && word(chars[start2 - 1]) {
                    start2 -= 1;
                }
                let mut end1 = start2;
                while end1 > 0 && !word(chars[end1 - 1]) {
                    end1 -= 1;
                }
                let mut start1 = end1;
                while start1 > 0 && word(chars[start1 - 1]) {
                    start1 -= 1;
                }
                if start1 == end1 || start2 == end2 {
                    return false;
                }
                let swapped: Vec<char> = chars[start2..end2].iter().chain(&chars[end1..start2]).chain(&chars[start1..end1]).copied().collect();
                chars.splice(start1..end2, swapped);
                at = end2;
            }
            // `upcase-word`, `downcase-word`, `capitalize-word`: від курсора
            // до кінця слова; курсор — за ним.
            Readline::UpcaseWord | Readline::DowncaseWord | Readline::CapitalizeWord => {
                let mut start = at;
                while start < len && !word(chars[start]) {
                    start += 1;
                }
                if start == len {
                    return false;
                }
                let mut end = start;
                while end < len && word(chars[end]) {
                    end += 1;
                }
                let mapped: Vec<char> = chars[start..end]
                    .iter()
                    .enumerate()
                    .flat_map(|(i, c)| -> Vec<char> {
                        match op {
                            Readline::UpcaseWord => c.to_uppercase().collect(),
                            Readline::CapitalizeWord if i == 0 => c.to_uppercase().collect(),
                            _ => c.to_lowercase().collect(),
                        }
                    })
                    .collect();
                at = start + mapped.len();
                chars.splice(start..end, mapped);
            }
        }
        self.set_value_at(chars.into_iter().collect::<String>(), at);
        true
    }

    /// Ctl-←/→ — на слово, як у графічних програмах; решта клавіш з Ctl і
    /// Alt — команди `[input]` keymap (I-6.17, `input_edit`).
    fn command_key(&mut self, keystroke: &Keystroke) -> bool {
        let m = &keystroke.modifiers;
        match (m.control && !m.alt, keystroke.key.as_str()) {
            (true, "left") => self.cursor = self.word_edge(false),
            (true, "right") => self.cursor = self.word_edge(true),
            _ => return false,
        }
        self.first = false;
        true
    }

    /// Позначення (`[input]` MC: MarkLeft, MarkRight, MarkToWordBegin,
    /// MarkToWordEnd, MarkToHome, MarkToEnd): Sht-←/→, Ctl-Sht-←/→,
    /// Sht-Home/End. Позначене — від місця, де почали, до курсора.
    fn mark_key(&mut self, keystroke: &Keystroke) -> bool {
        let m = &keystroke.modifiers;
        if !m.shift || m.alt || m.platform {
            return false;
        }
        let to = match (m.control, keystroke.key.as_str()) {
            (false, "left") => self.value.prev_grapheme(self.cursor),
            (false, "right") => self.value.next_grapheme(self.cursor),
            (true, "left") => self.word_edge(false),
            (true, "right") => self.word_edge(true),
            (false, "home") => self.value.start(),
            (false, "end") => self.value.end(),
            _ => return false,
        };
        // Кінець, на якому стоїть курсор, іде з ним; курсор поза позначеним
        // — нове позначене від курсора.
        self.mark = match self.marked() {
            Some((first, _)) if first == self.cursor => self.marked().map(|(_, last)| (last, to)),
            Some((_, last)) if last == self.cursor => self.marked().map(|(first, _)| (first, to)),
            _ => Some((self.cursor, to)),
        };
        self.cursor = to;
        self.first = false;
        true
    }

    /// Команда `[input]` (I-6.17): слова й рядок стираються без буфера
    /// обміну, до кінця — у спільний `kill_buffer`, як `kill_line` MC.
    pub fn input_edit(&mut self, command: InputCommand) {
        match command {
            InputCommand::Home => self.cursor = self.value.start(),
            InputCommand::End => self.cursor = self.value.end(),
            InputCommand::Left => self.cursor = self.value.prev_grapheme(self.cursor),
            InputCommand::Right => self.cursor = self.value.next_grapheme(self.cursor),
            InputCommand::WordLeft => self.cursor = self.word_edge(false),
            InputCommand::WordRight => self.cursor = self.word_edge(true),
            InputCommand::Backspace => {
                if !self.delete_marked() {
                    self.delete_between(self.value.prev_grapheme(self.cursor), self.cursor);
                }
            }
            InputCommand::Delete => {
                if !self.delete_marked() {
                    self.delete_between(self.cursor, self.value.next_grapheme(self.cursor));
                }
            }
            InputCommand::Yank => {
                if let Some(text) = KILL_BUFFER.with(|b| b.borrow().clone()) {
                    self.insert_str(&text);
                }
            }
            InputCommand::DeleteToWordBegin => self.delete_between(self.word_edge(false), self.cursor),
            InputCommand::DeleteToWordEnd => self.delete_between(self.cursor, self.word_edge(true)),
            InputCommand::DeleteToHome => self.delete_between(self.value.start(), self.cursor),
            InputCommand::DeleteToEnd => {
                let killed = self.value.split_off(self.cursor.get());
                KILL_BUFFER.with(|b| *b.borrow_mut() = Some(killed));
            }
            InputCommand::DeleteLine => self.delete_between(self.value.start(), self.value.end()),
        }
        self.mark = None;
        self.first = false;
    }

    /// Обробляє натискання. Повертає `true`, якщо клавіша спожита.
    pub fn handle_key(&mut self, keystroke: &Keystroke) -> bool {
        if self.mark_key(keystroke) {
            return true;
        }
        if let Some(command) = input_command(keystroke) {
            self.input_edit(command);
            return true;
        }
        let key = keystroke.key.as_str();
        // Backspace і Delete стирають позначене (`CK_BackSpace`, `CK_Delete`);
        // знак його заміняє (`insert_str`); решта клавіш позначку знімає.
        // Sht-Del — вирізання, команда вікна (`ClipboardCut`), а не правка
        // поля: без команди позначене не стирається мовчки, повз буфер
        // обміну (R-03).
        if key == "delete" && keystroke.modifiers.shift {
            return false;
        }
        let bare = !keystroke.modifiers.control && !keystroke.modifiers.alt && !keystroke.modifiers.platform;
        if bare && matches!(key, "backspace" | "delete") && self.delete_marked() {
            self.first = false;
            return true;
        }
        let printable = bare && keystroke.key_char.as_deref().is_some_and(|c| c.chars().count() == 1 && !c.chars().any(char::is_control));
        if !printable {
            self.mark = None;
        }
        // Історія (`[input]` keymap MC): Alt-p, Ctl-↓ — попереднє; Alt-n,
        // Ctl-↑ — наступне.
        if self.history.is_some() && !keystroke.modifiers.shift && !keystroke.modifiers.platform {
            let m = &keystroke.modifiers;
            match (m.alt && !m.control, m.control && !m.alt, keystroke.key.as_str()) {
                (true, false, "p") | (false, true, "down") => return self.history_prev(),
                (true, false, "n") | (false, true, "up") => return self.history_next(),
                _ => {}
            }
        }
        if (keystroke.modifiers.control || keystroke.modifiers.alt)
            && !keystroke.modifiers.shift
            && self.command_key(keystroke)
        {
            return true;
        }
        let plain = bare;
        // `in->first` (`input.c:1112`): знак і Delete на неторканому полі
        // спершу стирають увесь текст; решта клавіш лише знімає стан.
        if std::mem::take(&mut self.first) {
            let printable = plain
                && keystroke
                    .key_char
                    .as_deref()
                    .is_some_and(|c| c.chars().count() == 1 && !c.chars().next().unwrap().is_control());
            if printable || key == "delete" {
                self.value.clear();
                self.cursor = self.value.start();
                if key == "delete" {
                    return true;
                }
            }
        }
        match key {
            "backspace" if self.cursor > self.value.start() => {
                self.delete_between(self.value.prev_grapheme(self.cursor), self.cursor);
                true
            }
            "delete" if self.cursor < self.value.end() => {
                self.delete_between(self.cursor, self.value.next_grapheme(self.cursor));
                true
            }
            "left" => {
                self.cursor = self.value.prev_grapheme(self.cursor);
                true
            }
            "right" => {
                self.cursor = self.value.next_grapheme(self.cursor);
                true
            }
            "home" => {
                self.cursor = self.value.start();
                true
            }
            "end" => {
                self.cursor = self.value.end();
                true
            }
            _ => {
                if !plain {
                    return false;
                }
                let Some(ch) = keystroke.key_char.as_deref().filter(|c| {
                    c.chars().count() == 1 && !c.chars().next().unwrap().is_control()
                }) else {
                    return false;
                };
                let ch = ch.to_string();
                self.insert_str(&ch);
                true
            }
        }
    }

    /// Звідки показувати текст у полі шириною `field` (`input_update`,
    /// `input.c:1216`): поки курсор видно, зсув не змінюється; коли вийшов —
    /// курсор стає на третину поля.
    /// Зсув і курсор — у знакомісцях: широкий знак займає два.
    ///
    /// Зсув лишається від попереднього тексту, тож самого «курсор видно» мало:
    /// після довгого запису історії коротший стояв би весь ліворуч від видимого, і
    /// поле здавалося порожнім (так у MC). Тому те, що влазить цілком, видно з
    /// початку, а перед курсором у кінці тексту завжди є третина поля.
    fn visible_from(&self, field: usize) -> ByteCol {
        let text = self.value.as_str();
        let first = text.floor_grapheme(text.clip(self.first_shown.get().get()));
        // Ширини — за показом (`shown`), а не за текстом (R-183).
        let cursor_col = self.shown_width(text.start(), self.cursor);
        let first_col = self.shown_width(text.start(), first);
        // Графема під курсором має влізти в поле повністю.
        let cursor_width = self.shown_width(self.cursor, text.next_grapheme(self.cursor)).max(1);
        let tail_hidden = self.cursor == text.end() && cursor_col < first_col + field / 3;
        let first = if self.fits(field) {
            text.start()
        } else if self.cursor < first || cursor_col + cursor_width > first_col + field || tail_hidden {
            self.at_shown_col(text.start(), cursor_col.saturating_sub(field / 3))
        } else {
            first
        };
        self.first_shown.set(first);
        first
    }

    /// Текст і курсор за його останнім знаком влазять у `field` знакомісць.
    pub fn fits(&self, field: usize) -> bool {
        field > 0 && self.at_shown_col(self.value.start(), field - 1) == self.value.end()
    }

    pub fn render(&self, theme: &Theme, metrics: &TextMetrics) -> AnyElement {
        self.render_with(self.style(theme), metrics)
    }

    /// Те саме, але заданим стилем: командний рядок у MC не підсвічений, на
    /// відміну від поля вводу в діалозі.
    pub fn render_with(&self, style: Style, metrics: &TextMetrics) -> AnyElement {
        self.render_sized(style, metrics, self.width)
    }

    /// Поле заданої ширини. Останні три знакомісця — кнопка історії `[^]`,
    /// коли історія поля не порожня (`should_show_history_button`).
    pub fn render_sized(&self, style: Style, metrics: &TextMetrics, width: usize) -> AnyElement {
        self.render_with_history(style, metrics, width, self.history_button())
    }

    /// Поле з кнопкою історії, якщо вона є; курсор — лише в полі з фокусом.
    pub fn render_field(
        &self,
        style: Style,
        metrics: &TextMetrics,
        width: usize,
        focused: bool,
    ) -> AnyElement {
        self.shown_width.set(width);
        self.render_field_with_history(style, metrics, width, self.history_button(), focused)
    }

    /// Клік у стовпці `column` — на кнопці історії поля, як його востаннє
    /// намальовано.
    pub fn clicked_history_button(&self, column: usize) -> bool {
        self.on_history_button(column, self.shown_width.get())
    }

    /// Те саме з кнопкою історії ззовні (історія командного рядка — не
    /// поля).
    pub fn render_field_with_history(
        &self,
        style: Style,
        metrics: &TextMetrics,
        width: usize,
        history: Option<char>,
        focused: bool,
    ) -> AnyElement {
        if focused {
            return self.render_with_history(style, metrics, width, history);
        }
        let button = history.map(|c| format!("[{c}]")).unwrap_or_default();
        let field = width.saturating_sub(button.len()).max(1);
        let start = self.visible_from(field);
        let visible = self.shown_text(self.value.after(start));
        text(format!("{}{button}", pad_right(visible.fit_width(field), field)), style, metrics)
    }

    /// Поле з кнопкою історії `[^]`, `[v]` чи `[|]` — або без неї, коли
    /// історія порожня (`should_show_history_button`, `input.c:77`).
    pub fn render_with_history(
        &self,
        style: Style,
        metrics: &TextMetrics,
        width: usize,
        history: Option<char>,
    ) -> AnyElement {
        let button = history.map(|c| format!("[{c}]")).unwrap_or_default();
        let field = width.saturating_sub(button.len()).max(1);
        let start = self.visible_from(field);
        let pieces = self.pieces(start, self.value.end(), field, style, true);
        div()
            .flex()
            .w(metrics.width_of(width))
            .children(pieces.into_iter().map(|piece| piece.element(metrics)))
            .when(!button.is_empty(), |row| row.child(text(button, style, metrics)))
            .into_any_element()
    }
}

/// Шматок рядка поля: текст, кольори і чи стоїть на його лівому краї риска
/// курсора.
struct Piece {
    text: String,
    style: Style,
    bar: bool,
}

impl Piece {
    fn element(self, metrics: &TextMetrics) -> AnyElement {
        let cell = text(self.text, self.style, metrics);
        if !self.bar {
            return cell;
        }
        // Риска кольором тексту цієї клітинки — видно і на позначеному, і поза
        // ним.
        div()
            .relative()
            .flex_none()
            .child(cell)
            .child(div().absolute().top_0().left_0().w(px(2.)).h(metrics.line_height).bg(self.style.fg))
            .into_any_element()
    }
}

impl Input {
    /// Текст від `from` до `to` шматками рядка в `field` знакомісць, доповнений
    /// пропусками. Курсор і позначене — лише в полі з фокусом (`focused`).
    fn pieces(&self, from: ByteCol, to: ByteCol, field: usize, style: Style, focused: bool) -> Vec<Piece> {
        // Позначене — інверсією, як `inputmark` MC (cyan;black проти
        // black;cyan поля). Курсор без позначеного — теж інверсією клітинки;
        // з позначеним — вузькою рискою на лівому краї своєї клітинки, бо
        // друга інверсія на позначеному погасила б першу, і позначене
        // виглядало б на знак коротшим чи довшим (курсор MC — курсор
        // термінала, не колір клітинки).
        let inverted = Style::new(style.bg, style.fg);
        let marked = self.marked().filter(|_| focused);
        let cursor_at = focused.then_some(self.cursor);
        let text_all = self.value.as_str();
        let mut pieces: Vec<Piece> = Vec::new();
        let mut push = |text: &str, style: Style, bar: bool| match pieces.last_mut() {
            Some(last) if last.style == style && !bar => last.text.push_str(text),
            _ => pieces.push(Piece { text: text.to_string(), style, bar }),
        };
        let (mut at, mut used) = (from, 0usize);
        while at < to {
            let next = text_all.next_grapheme(at);
            let shown = self.shown(text_all.part(at..next));
            let w = shown.width();
            if used + w > field {
                break;
            }
            let in_mark = marked.is_some_and(|(first, last)| at >= first && at < last);
            let cursor = cursor_at == Some(at);
            let inverted_cell = if marked.is_some() { in_mark } else { cursor };
            push(&shown, if inverted_cell { inverted } else { style }, cursor && marked.is_some());
            used += w;
            at = next;
        }
        // За текстом — кінець поля чи рядка: там стоїть курсор, а позначений
        // перевід рядка видно клітинкою, бо свого знака він не має.
        let ends = at == to && (to == text_all.end() || text_all.after(to).starts_with('\n'));
        if ends && used < field {
            let cursor = cursor_at == Some(to);
            let in_mark = marked.is_some_and(|(first, last)| to >= first && to < last);
            if cursor || in_mark {
                let inverted_cell = if marked.is_some() { in_mark } else { cursor };
                push(" ", if inverted_cell { inverted } else { style }, cursor && marked.is_some());
                used += 1;
            }
        }
        push(&" ".repeat(field.saturating_sub(used)), style, false);
        pieces
    }
}

/// Прапорець. Фокус показується інверсією, як у MC.
pub fn checkbox(
    label: &str,
    checked: bool,
    focused: bool,
    theme: &Theme,
    metrics: &TextMetrics,
) -> AnyElement {
    let style = if focused {
        theme.dialog_focus
    } else {
        theme.dialog
    };
    let mark = if checked { "x" } else { " " };
    let hot = if focused {
        theme.dialog_hotkey_focus
    } else {
        theme.dialog_hotkey
    };
    hotkey_text(&format!("[{mark}] "), label, "", style, hot, metrics)
}

/// Недоступний прапорець (`widget_disable`): кольором `core.disabled`, фокуса
/// не отримує.
/// Рядок радіокнопки (`radio_callback`): `(*) ` чи `( ) ` і підпис з
/// гарячою літерою; рядок у фокусі зафарбований на всю ширину `width`.
pub fn radio_item(
    label: &str,
    selected: bool,
    focused: bool,
    width: usize,
    theme: &Theme,
    metrics: &TextMetrics,
) -> AnyElement {
    let (style, hot) = if focused {
        (theme.dialog_focus, theme.dialog_hotkey_focus)
    } else {
        (theme.dialog, theme.dialog_hotkey)
    };
    let mark = if selected { "(*) " } else { "( ) " };
    let used = 4 + display_width(&strip_hotkey(label));
    let tail = " ".repeat(width.saturating_sub(used));
    hotkey_text(mark, label, &tail, style, hot, metrics)
}

pub fn checkbox_disabled(label: &str, checked: bool, theme: &Theme, metrics: &TextMetrics) -> AnyElement {
    let mark = if checked { "x" } else { " " };
    text(format!("[{mark}] {}", strip_hotkey(label)), theme.disabled, metrics)
}

/// Рядок повідомлення, вирівняний по центру діалогу.
pub fn centered_line(s: &str, width: usize, style: Style, metrics: &TextMetrics) -> AnyElement {
    let w = display_width(s);
    let pad = width.saturating_sub(w) / 2;
    let line = format!("{}{}", " ".repeat(pad), s);
    div()
        .px(px(0.))
        .child(text(pad_right(&line, width), style, metrics))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn press(key: &str, ch: Option<&str>) -> Keystroke {
        Keystroke {
            modifiers: Modifiers::default(),
            key: key.into(),
            key_char: ch.map(|c| c.to_string()),
        }
    }

    /// Що йде в історію, вирішує поле: без перетворення — значення як є,
    /// з ним — перетворене, а `None` перетворення не пише нічого (R-01).
    #[test]
    fn history_entry_by_field() {
        assert_eq!(Input::new("x", 10).history_entry(), None);
        assert_eq!(Input::new(" ", 10).with_history("h", Vec::new()).history_entry(), None);
        assert_eq!(Input::new("a b", 10).with_history("h", Vec::new()).history_entry(), Some(("h", "a b".into())));
        let cut = |text: &str| text.split_once(':').map(|(head, _)| head.to_string());
        let field = |text: &str| Input::new(text, 10).with_history("h", Vec::new()).history_as(cut);
        assert_eq!(field("u:secret").history_entry(), Some(("h", "u".into())));
        assert_eq!(field("plain").history_entry(), None);
    }

    /// Команди `[input]` keymap (I-6.17): клавіша з таблиці — команда поля,
    /// без неї Ctl-BkSp стирає знак, як BkSp.
    #[test]
    fn input_keymap_commands() {
        let at = |cursor: usize, key: &str| {
            let mut input = Input::new("", 80);
            input.set_value_at("one two three", cursor);
            let taken = input.handle_key(&Keystroke::parse(key).unwrap());
            (taken, input.value().to_string(), input.cursor())
        };
        set_input_keys(Vec::new());
        assert_eq!(at(7, "ctrl-backspace").1, "one tw three");
        set_input_keys(vec![
            ("ctrl-backspace".into(), InputCommand::DeleteToWordBegin),
            ("ctrl-delete".into(), InputCommand::DeleteToWordEnd),
            ("ctrl-shift-backspace".into(), InputCommand::DeleteToHome),
            ("ctrl-shift-delete".into(), InputCommand::DeleteToEnd),
            ("alt-delete".into(), InputCommand::DeleteLine),
        ]);
        assert_eq!(at(7, "ctrl-backspace"), (true, "one  three".into(), 4));
        assert_eq!(at(3, "ctrl-delete"), (true, "one three".into(), 3));
        assert_eq!(at(7, "ctrl-shift-backspace"), (true, " three".into(), 0));
        assert_eq!(at(7, "ctrl-shift-delete"), (true, "one two".into(), 7));
        assert_eq!(at(7, "alt-delete"), (true, String::new(), 0));
        set_input_keys(Vec::new());
    }

    /// B-120: правка рядка readline.
    #[test]
    fn readline() {
        let at = |text: &str, cursor: usize, op: Readline| {
            let mut input = Input::new("", 80);
            input.set_value_at(text, cursor);
            input.readline(op);
            (input.value().to_string(), input.cursor())
        };
        assert_eq!(at("git commit -m", 13, Readline::UnixWordRubout), ("git commit ".into(), 11));
        assert_eq!(at("ls  /tmp/x  ", 12, Readline::UnixWordRubout), ("ls  ".into(), 4));
        assert_eq!(at("echo abc", 5, Readline::UnixLineDiscard), ("abc".into(), 0));
        assert_eq!(at("ab", 2, Readline::TransposeChars), ("ba".into(), 2));
        assert_eq!(at("abc", 1, Readline::TransposeChars), ("bac".into(), 2));
        assert_eq!(at("cp a b", 6, Readline::TransposeWords), ("cp b a".into(), 6));
        assert_eq!(at("one two three", 4, Readline::TransposeWords), ("two one three".into(), 7));
        assert_eq!(at("make test", 0, Readline::UpcaseWord), ("MAKE test".into(), 4));
        assert_eq!(at("MAKE TEST", 4, Readline::DowncaseWord), ("MAKE test".into(), 9));
        assert_eq!(at("hello world", 5, Readline::CapitalizeWord), ("hello World".into(), 11));
        let mut input = Input::new("", 80);
        input.set_value_at("ls", 0);
        assert!(!input.readline(Readline::UnixLineDiscard), "нічого вбивати");
    }

    #[test]
    fn перший_знак_замінює_неторканий_текст() {
        let key = |k: &str| Keystroke::parse(k).unwrap();
        let mut input = Input::new("old", 10);
        let mut a = key("a");
        a.key_char = Some("a".into());
        input.handle_key(&a);
        assert_eq!(input.value(), "a");
        let mut moved = Input::new("old", 10);
        moved.handle_key(&key("left"));
        moved.handle_key(&a);
        assert_eq!(moved.value(), "olad");
        let mut set = Input::new("", 10);
        set.set_value("name");
        set.handle_key(&a);
        assert_eq!(set.value(), "namea");
    }

    #[test]
    fn ввід_вставляє_і_стирає() {
        let mut input = Input::new("", 20);
        for ch in ["п", "р", "о"] {
            assert!(input.handle_key(&press(ch, Some(ch))));
        }
        assert_eq!(input.value(), "про");
        assert!(input.handle_key(&press("backspace", None)));
        assert_eq!(input.value(), "пр");
    }

    #[test]
    fn вставка_лишає_перевід_рядка_літерою() {
        let mut input = Input::new("old", 20);
        input.paste("ls\r\npwd\tx\r");
        assert_eq!(input.value(), "ls\npwdx\n");
        // Перевід рядка вставки видно як `↵` (SPEC §37 SH-7.8).
        assert_eq!(input.shown_text(input.value()), "ls↵pwdx↵");
        input.paste("");
        assert_eq!(input.value(), "ls\npwdx\n");
    }

    /// Крок курсора — графема: комбінувальний знак і емодзі з
    /// модифікатором не розрізаються; кожна клавіша на кожній позиції
    /// незручних рядків не панікує (PRD user-text §6).
    #[test]
    fn графеми_й_незручні_рядки() {
        let mut input = Input::new("e\u{301}x", 20);
        input.handle_key(&press("home", None));
        input.handle_key(&press("right", None));
        assert_eq!(input.cursor(), 2);
        input.handle_key(&press("backspace", None));
        assert_eq!(input.value(), "x");
        for text in mc_text::usertext::AWKWARD {
            for keys in [["left", "delete"], ["right", "backspace"], ["home", "right"], ["end", "left"]] {
                let mut input = Input::new(*text, 6);
                for _ in 0..12 {
                    for key in keys {
                        input.handle_key(&press(key, None));
                        let _ = input.visible_from(6);
                        assert!(input.value().is_char_boundary(input.cursor.get()));
                    }
                }
            }
            let mut input = Input::new(*text, 4);
            for column in 0..8 {
                input.click(column);
                assert!(input.value().is_char_boundary(input.cursor.get()));
            }
        }
    }

    /// Широкий знак займає два знакомісця: курсор у кінці рядка ієрогліфів
    /// лишається в полі.
    #[test]
    fn прокрутка_знакомісцями() {
        let input = Input::new("界界界界界", 6);
        let start = input.visible_from(6);
        let shown = input.value().after(start).width() + 1;
        assert!(shown <= 6, "{shown}");
    }

    /// Після довгого запису історії коротший видно, хоч би де лишився зсув; те,
    /// що влазить, — з початку.
    #[test]
    fn коротший_текст_після_довгого_видно() {
        let mut input = Input::new("x".repeat(200), 30);
        assert_eq!(input.visible_from(30).get(), 190);
        for (text, from) in [("ls -la", 0), ("29 знаків: рівно на поле з кур", 0)] {
            input.set_value("x".repeat(200));
            let _ = input.visible_from(30);
            input.set_value(text.chars().take(29).collect::<String>());
            assert_eq!(input.visible_from(30).get(), from, "{text}");
        }
        // Не влазить, але кінчається лівіше за старий зсув або одразу за ним.
        for length in [60, 189, 190, 191, 199] {
            input.set_value("x".repeat(200));
            let _ = input.visible_from(30);
            input.set_value("y".repeat(length));
            let shown = length - input.visible_from(30).get();
            assert!((10..30).contains(&shown), "{length}: видно {shown}");
        }
        // Посеред тексту зсув стоїть, поки курсор видно, як у MC.
        let from = input.visible_from(30);
        input.set_value_at("z".repeat(200), from.get() + 2);
        assert_eq!(input.visible_from(30), from);
    }

    #[test]
    fn керуючі_комбінації_не_вставляються() {
        let mut input = Input::new("", 20);
        let mut k = press("c", Some("c"));
        k.modifiers.control = true;
        assert!(!input.handle_key(&k));
        assert_eq!(input.value(), "");
    }

    /// Позначене в полі (`[input]` MC, B-189): Sht-стрілки позначають,
    /// Backspace стирає позначене, знак його заміняє, стрілка знімає.
    #[test]
    fn позначене_в_полі() {
        let key = |k: &str| Keystroke::parse(k).unwrap();
        let mut input = Input::new("hello world", 40);
        input.click(0);
        assert!(input.handle_key(&key("ctrl-shift-right")));
        assert_eq!(input.marked_text().as_deref(), Some("hello"));
        assert!(input.handle_key(&key("backspace")));
        assert_eq!(input.value(), " world");
        assert!(input.handle_key(&key("shift-end")));
        assert_eq!(input.marked_text().as_deref(), Some(" world"));
        assert!(input.handle_key(&key("left")));
        assert!(input.marked().is_none());
        // Миша позначає, не рушаючи курсора (I-4.17e).
        let cursor = input.cursor();
        input.mark_columns(1, 3);
        assert_eq!(input.marked_text().as_deref(), Some("wo"));
        assert_eq!(input.cursor(), cursor);
        let mut typed = key("x");
        typed.key_char = Some("x".into());
        assert!(input.handle_key(&typed));
        assert_eq!(input.value(), " xrld");
        input.mark_columns(2, 0);
        assert_eq!(input.cut_marked().as_deref(), Some(" x"));
        assert_eq!(input.value(), "rld");
        // Sht-стрілка з курсора поза позначеним — нове позначене від курсора.
        input.click(3);
        input.mark_columns(0, 1);
        assert!(input.handle_key(&key("shift-left")));
        assert_eq!(input.marked_text().as_deref(), Some("d"));
    }

    /// Sht-Del без команди позначеного не стирає (R-03), масковане поле
    /// позначеного тексту не віддає й не вирізає (MK-1.5, R-485).
    #[test]
    fn позначене_не_губиться_повз_буфер() {
        let key = |k: &str| Keystroke::parse(k).unwrap();
        let mut input = Input::new("hello", 40);
        input.mark_columns(0, 2);
        assert!(!input.handle_key(&key("shift-delete")));
        assert_eq!(input.value(), "hello");
        assert_eq!(input.marked_text().as_deref(), Some("he"));
        let mut secret = Input::new("secret", 40).masked();
        secret.mark_columns(0, 3);
        assert_eq!(secret.marked_text(), None);
        assert_eq!(secret.cut_marked(), None);
        assert_eq!(secret.value(), "secret");
        secret.unmark();
        assert!(secret.marked().is_none());
    }
}
