//! Малювання панелі: рамка, заголовки колонок, рядки, mini-status (§10).
//!
//! Розкладка колонок повторює формати MC (`panel_format`,
//! `mc/src/filemanager/panel.c:1884`), розташування написів у рамці —
//! `show_dir` там же.
//!
//! Панель — **набір вкладених коробок**, а лінія — межа між сусідніми
//! коробками (DR-018, DR-019). Лінію ніхто не позиціонує: вона є там, де одна
//! коробка закінчується й починається наступна, а кути і стики виходять із
//! того, що це прямокутники. Номерів рядків у геометрії немає.
//!
//! Міряється все в одиницях шрифта: знакомісце по горизонталі, рядок по
//! вертикалі. Відступ між лінією і текстом — пів знакомісця з боків, пів рядка
//! згори й знизу; стільки ж займає рамка-гліф у MC. Виняток — товщина лінії:
//! вона від кегля, але не масштабується разом із відступами.
//!
//! Єдине, що лягає **на** лінію — написи, які в MC на ній і сидять: шлях,
//! вільне місце, підсумок позначених. Вони розривають її своїм тлом.

use gpui::StyledImage as _;

use super::*;

/// Рядків GPUI в одному клацанні колеса (`SCROLL_LINES`).
const WHEEL_CLICK: f32 = 3.;

pub(crate) const SIZE_COLUMN: usize = 7;

pub(crate) const MTIME_COLUMN: usize = 12;

pub(crate) const MODE_COLUMN: usize = 10;

/// Поле формату списку — рядок таблиці `panel_fields`
/// (`mc/src/filemanager/panel.c:166`): ключ у рядку формату, заголовок,
/// ширина, розтягування й типове вирівнювання.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Field {
    Unsorted,
    Name,
    Version,
    Extension,
    Size,
    /// Розмір для mini-status: `SUB-DIR`, `SYMLINK` (`string_file_size_brief`).
    BSize,
    /// Символ типу перед іменем: `/ ~ @ ! * - + = |`.
    Type,
    Mtime,
    Atime,
    Ctime,
    Perm,
    /// Права вісімково (`string_file_perm_octal`).
    Mode,
    Nlink,
    Inode,
    Nuid,
    Ngid,
    Owner,
    Group,
    /// `*` на позначеному записі.
    Mark,
    Dot,
}

/// Вирівнювання поля (`align_crt_t`); `fit` — обрізання посередині.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Just {
    Left,
    Right,
    Center,
}

impl Field {
    /// Поля в порядку `panel_fields`: розбір формату бере перше, чий ключ
    /// є початком рядка.
    pub(crate) const TABLE: [(&'static str, Option<Field>); 22] = [
        ("unsorted", Some(Field::Unsorted)),
        ("name", Some(Field::Name)),
        ("version", Some(Field::Version)),
        ("extension", Some(Field::Extension)),
        ("size", Some(Field::Size)),
        ("bsize", Some(Field::BSize)),
        ("type", Some(Field::Type)),
        ("mtime", Some(Field::Mtime)),
        ("atime", Some(Field::Atime)),
        ("ctime", Some(Field::Ctime)),
        ("perm", Some(Field::Perm)),
        ("mode", Some(Field::Mode)),
        ("nlink", Some(Field::Nlink)),
        ("inode", Some(Field::Inode)),
        ("nuid", Some(Field::Nuid)),
        ("ngid", Some(Field::Ngid)),
        ("owner", Some(Field::Owner)),
        ("group", Some(Field::Group)),
        ("mark", Some(Field::Mark)),
        // `|` і `space` — не поля, а комірки розкладки.
        ("|", None),
        ("space", None),
        ("dot", Some(Field::Dot)),
    ];

    fn title(self) -> &'static str {
        match self {
            Field::Unsorted => "Unsorted",
            Field::Name => "Name",
            Field::Version => "Version",
            Field::Extension => "Extension",
            Field::Size => "Size",
            Field::BSize => "Block Size",
            Field::Type | Field::Mark | Field::Dot => " ",
            Field::Mtime => "Modify time",
            Field::Atime => "Access time",
            Field::Ctime => "Change time",
            Field::Perm => "Permission",
            Field::Mode => "Perm",
            Field::Nlink => "Nl",
            Field::Inode => "Inode",
            Field::Nuid => "UID",
            Field::Ngid => "GID",
            Field::Owner => "Owner",
            Field::Group => "Group",
        }
    }

    /// Ширина `min_size` з `panel_fields`.
    pub(crate) fn width(self) -> usize {
        match self {
            Field::Unsorted | Field::Name | Field::Version | Field::Extension => 12,
            Field::Size | Field::BSize => SIZE_COLUMN,
            Field::Type | Field::Mark | Field::Dot => 1,
            Field::Mtime | Field::Atime | Field::Ctime => MTIME_COLUMN,
            Field::Perm => MODE_COLUMN,
            Field::Mode => 6,
            Field::Nlink => 2,
            Field::Inode | Field::Nuid | Field::Ngid => 5,
            Field::Owner | Field::Group => 8,
        }
    }

    /// `expands` з `panel_fields`: імена розтягуються на вільне місце.
    pub(crate) fn expands(self) -> bool {
        matches!(
            self,
            Field::Unsorted | Field::Name | Field::Version | Field::Extension
        )
    }

    /// Типове вирівнювання (`default_just`).
    pub(crate) fn just(self) -> Just {
        match self {
            Field::Size
            | Field::BSize
            | Field::Mtime
            | Field::Atime
            | Field::Ctime
            | Field::Mode
            | Field::Nlink
            | Field::Inode
            | Field::Nuid
            | Field::Ngid
            | Field::Mark
            | Field::Dot => Just::Right,
            _ => Just::Left,
        }
    }

    /// Поля `J_*_FIT` ріжуться посередині (I-4.6.1).
    pub(crate) fn fit(self) -> bool {
        matches!(
            self,
            Field::Unsorted
                | Field::Name
                | Field::Version
                | Field::Extension
                | Field::Owner
                | Field::Group
        )
    }

    /// Поле сортування колонки — для кліку по заголовку (`mouse_sort_col`).
    fn sort_field(self) -> Option<mc_panel::SortField> {
        use mc_panel::SortField;
        Some(match self {
            Field::Name => SortField::Name,
            Field::Unsorted => SortField::Unsorted,
            Field::Version => SortField::Version,
            Field::Extension => SortField::Extension,
            Field::Size => SortField::Size,
            Field::Mtime => SortField::MTime,
            Field::Atime => SortField::ATime,
            Field::Ctime => SortField::CTime,
            Field::Inode => SortField::Inode,
            _ => return None,
        })
    }

    fn sorted_by(self, sort: mc_panel::SortField) -> bool {
        use mc_panel::SortField;
        matches!(
            (self, sort),
            (Field::Name, SortField::Name)
                | (Field::Unsorted, SortField::Unsorted)
                | (Field::Version, SortField::Version)
                | (Field::Extension, SortField::Extension)
                | (Field::Size, SortField::Size)
                | (Field::Mtime, SortField::MTime)
                | (Field::Atime, SortField::ATime)
                | (Field::Ctime, SortField::CTime)
                | (Field::Inode, SortField::Inode)
        )
    }
}

/// Комірка розкладки: поле заданої ширини, колонка під вертикальний
/// роздільник або пробіл між полями.
#[derive(Clone, Debug)]
pub(crate) enum Cell {
    /// Поле, його ширина й вирівнювання (типове або задане `<` `=` `>`).
    Field(Field, usize, Just),
    /// Колонка, крізь яку проходить намальована вертикаль.
    Bar,
    Space,
    /// Порожнє місце в кінці останньої групи: вона ширша за формат.
    Pad(usize),
}

impl Cell {
    /// Та сама комірка іншої ширини (`Bar` і `Space` завжди в одне знакомісце).
    pub(crate) fn with_width(&self, width: usize) -> Cell {
        match self {
            Cell::Field(field, _, just) => Cell::Field(*field, width, *just),
            Cell::Bar => Cell::Bar,
            Cell::Space => Cell::Space,
            Cell::Pad(_) => Cell::Pad(width),
        }
    }

    fn width(&self) -> usize {
        match self {
            Cell::Field(_, width, _) | Cell::Pad(width) => *width,
            Cell::Bar | Cell::Space => 1,
        }
    }
}

/// Розкладка списку панелі: одна або кілька груп колонок з однаковим
/// набором полів (`list_cols` MC) і роздільником між групами.
pub(crate) struct Layout {
    /// Поля кожної групи, разом із хвостом `Pad` в останній.
    pub(crate) groups: Vec<Vec<Cell>>,
}

impl Layout {
    /// Усі комірки рядка підряд, з роздільниками між групами.
    fn flat(&self) -> Vec<&Cell> {
        let mut cells = Vec::new();
        for (index, group) in self.groups.iter().enumerate() {
            if index > 0 {
                cells.push(&Cell::Bar);
            }
            cells.extend(group.iter());
        }
        cells
    }

    pub(crate) fn columns(&self) -> usize {
        self.groups.len()
    }
}

/// Літера поля сортування в індикаторі (`panel_fields.hotkey`).
fn sort_letter(sort: mc_panel::SortField) -> &'static str {
    use mc_panel::SortField;
    match sort {
        SortField::Name => "n",
        SortField::Extension => "e",
        SortField::Size => "s",
        SortField::MTime => "m",
        SortField::Unsorted => "u",
        SortField::Version => "v",
        SortField::ATime => "a",
        SortField::CTime => "h",
        SortField::Inode => "i",
    }
}

/// Кладе рядок у полотно з позиції `at`, не виходячи за межі.
fn overlay(canvas: &mut [char], at: usize, text: &str) {
    for (offset, ch) in text.chars().enumerate() {
        let Some(slot) = canvas.get_mut(at + offset) else {
            return;
        };
        *slot = ch;
    }
}

/// Рядок у знакомісцях (`McShell::text`), коли самої оболонки під рукою нема:
/// під час розкладки.
pub(crate) fn text_element(metrics: &mc_text::TextMetrics, s: String, style: Style, width: Option<usize>) -> AnyElement {
    // Три речі, без яких розкладка в знакомісцях не тримається:
    // `flex_none` — флекс не має права стискати комірку, інакше текст у ній
    // переноситься; `whitespace_nowrap` — перенесення заборонене й тоді,
    // коли рядок на частку пікселя ширший за комірку; `overflow_hidden` —
    // цей надлишок обрізається, а не вилазить на сусіда.
    let mut el = div()
        .flex_none()
        .whitespace_nowrap()
        .overflow_hidden()
        .font(metrics.font.clone())
        .text_size(metrics.font_size)
        .line_height(metrics.line_height)
        .text_color(style.fg)
        .bg(style.bg);
    // Без явної ширини — ширина самого тексту в знакомісцях, а не
    // природна ширина гліфів: інакше сусідні шматки накопичують зсув.
    let cols = width.unwrap_or_else(|| mc_text::display_width(&s));
    el = el.w(metrics.width_of(cols));
    el.child(s.clone())
        .child(mc_widget::screen::record_text(s, (style.fg, style.bg)))
        .into_any_element()
}

impl McShell {
    pub(crate) fn text(&self, s: String, style: Style, width: Option<usize>) -> AnyElement {
        text_element(&self.metrics, s, style, width)
    }

    /// Клік мишею (V-7.1, V-7.2). Клік по неактивній панелі спершу робить її
    /// активною (I-11.14).
    pub(crate) fn click_row(
        &mut self,
        side: Side,
        index: usize,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        self.set_active(side, cx);
        self.active_list_mut().move_to(index);
        match event.button {
            MouseButton::Right => {
                // Правий клік перемикає позначку й починає мазок: протягування
                // робить з рештою рядків те саме.
                let list = self.list(self.active);
                let paint = !list.is_marked(list.cursor);
                self.drag_paint = Some(paint);
                self.active_list_mut().set_mark(paint);
            }
            // Подвійний клік — дія Enter над записом (B-001): зайти, виконати чи
            // відкрити пов'язаною програмою. Після поточного оновлення панелі.
            // Командного рядка не чіпає (codeReview261006 #6).
            MouseButton::Left if event.click_count >= 2 => cx.defer(|cx| cx.dispatch_action(&PanelEnterEntry)),
            _ => {}
        }
        cx.notify();
    }

    /// Розкладка колонок формату (`panel_format`, `panel.c:1884`) для панелі
    /// шириною `columns` разом із рамкою. Ширина ділиться як у `set_panel_formats`
    /// (`panel.c:1811`): `(cols - 1) / list_cols` на групу, мінус колонка під
    /// роздільник; остання група забирає залишок.
    pub(crate) fn layout(&self, side: Side, columns: usize) -> Layout {
        let parsed = self.parsed_format(side, false);
        let list_cols = parsed.list_cols.max(1);
        // `use_display_format`: панель ділиться на `list_cols` рівних колонок.
        let base = columns.saturating_sub(1) / list_cols;
        let usable = base.saturating_sub(1);
        let widths = crate::listing::widths(&parsed.cells, usable);
        let group: Vec<Cell> = parsed
            .cells
            .iter()
            .zip(&widths)
            .map(|((cell, _, _), &width)| cell.with_width(width))
            .collect();
        let group_width: usize = group.iter().map(Cell::width).sum();

        let groups = (0..list_cols)
            .map(|index| {
                let mut cells: Vec<Cell> = group.clone();
                let offset = base * index;
                let width = if index + 1 == list_cols {
                    columns.saturating_sub(offset + 2)
                } else {
                    base.saturating_sub(1)
                };
                if width > group_width {
                    cells.push(Cell::Pad(width - group_width));
                }
                cells
            })
            .collect();
        Layout { groups }
    }

    /// Знакомісця, посередині яких проходять вертикальні роздільники.
    fn bar_columns(layout: &Layout) -> Vec<usize> {
        let mut columns = Vec::new();
        let mut x = 0;
        for cell in layout.flat() {
            if matches!(cell, Cell::Bar) {
                columns.push(x);
            }
            x += cell.width();
        }
        columns
    }

    /// Напис у рамці. Рамка завтовшки в рядок, тож напис лежить у ній
    /// цілком і розриває штрих своїм тлом — як символ у комірці MC.
    fn caption(&self, text: String, style: Style, column: usize) -> AnyElement {
        let width = mc_text::display_width(&text);
        div()
            .absolute()
            .left(self.metrics.width_of(column))
            .top_0()
            .h(self.metrics.line_height)
            .child(self.text(text, style, Some(width)))
            .into_any_element()
    }

    /// Кнопка верхньої рамки панелі (`panel_event`, `panel.c:4013`): лівий
    /// клік робить панель активною і виконує команду.
    fn frame_button(
        &self,
        text: &str,
        column: usize,
        side: Side,
        cx: &mut Context<Self>,
        action: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> AnyElement {
        let width = mc_text::display_width(text);
        div()
            .absolute()
            .left(self.metrics.width_of(column))
            .top_0()
            .h(self.metrics.line_height)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.set_active(side, cx);
                    action(this, window, cx);
                }),
            )
            .child(self.text(text.to_string(), self.theme.panel, Some(width)))
            .child(mc_widget::screen::record_click())
            .into_any_element()
    }

    /// Де всередині комірки лежить штрих: зсув його **лівого** краю від краю
    /// колонки і **верхнього** краю від верху рядка. Одне правило для всіх
    /// штрихів — тоді кути й стики сходяться без зарубок: горизонталь
    /// починається там, де починається вертикаль, а не з її середини.
    fn stroke_offset(&self) -> (Pixels, Pixels) {
        let m = &self.metrics;
        (
            m.snap((m.cell_width - m.line_thickness) / 2.),
            m.snap((m.line_height - m.line_thickness) / 2.),
        )
    }

    /// Відстань від низу рядка до нижнього краю штриха в ньому. Не дорівнює
    /// верхньому відступу: обидва округлені до пікселя окремо.
    fn stroke_offset_bottom(&self) -> Pixels {
        let m = &self.metrics;
        m.line_height - self.stroke_offset().1 - m.line_thickness
    }

    /// Горизонтальний штрих рамки-рядка від зовнішнього краю лівої вертикалі
    /// до зовнішнього краю правої. Правий кінець рахується тією ж формулою,
    /// що й права вертикаль у `vertical_stroke`, а не від краю батька: інакше
    /// округлення розводять їх на піксель і кут стає `┬`.
    fn horizontal_stroke(&self, columns: usize) -> AnyElement {
        let m = &self.metrics;
        let (x, y) = self.stroke_offset();
        div()
            .absolute()
            .left(x)
            .w(m.snap(m.width_of(columns.saturating_sub(1))) + m.line_thickness)
            .top(y)
            .h(m.line_thickness)
            .bg(self.theme.border.fg)
            .child(mc_widget::screen::record_stroke())
            .into_any_element()
    }

    /// Вертикальний штрих у колонці `column`, від `top` до `bottom` батька.
    fn vertical_stroke(&self, column: usize, top: Pixels, bottom: Pixels) -> AnyElement {
        let m = &self.metrics;
        div()
            .absolute()
            .left(m.snap(m.width_of(column)) + self.stroke_offset().0)
            .top(top)
            .bottom(bottom)
            .w(m.line_thickness)
            .bg(self.theme.border.fg)
            .child(mc_widget::screen::record_stroke())
            .into_any_element()
    }

    /// Рамка-рядок: порожній рядок зі штрихом посередині. Написи кладе
    /// викликач — вони лягають поверх штриха.
    fn border_row(&self, columns: usize) -> Div {
        div()
            .relative()
            .flex_none()
            .h(self.metrics.line_height)
            .child(self.horizontal_stroke(columns))
    }

    /// Рядок заголовків колонок (`panel_print_header`). Індикатор сортування
    /// у Long стоїть перед назвою поля, в решті форматів — у колонці 1.
    fn header_row(&self, side: Side, inner: usize, layout: &Layout, cx: &mut Context<Self>) -> AnyElement {
        let cells = layout.flat();
        let list = self.list(side);
        let long = list.format == mc_panel::ListFormat::Long;
        let indicator = if list.sort.reverse { "'" } else { "." };

        let mut canvas = vec![' '; inner];
        let mut x = 0;
        for cell in &cells {
            if let Cell::Field(field, width, _) = cell {
                let mut title = field.title().to_string();
                if long && field.sorted_by(list.sort.field) {
                    title.insert_str(0, indicator);
                }
                if *field == Field::Name
                    && let Some(filter) = list.filter.as_ref()
                {
                    title.push_str(&format!(" [{}]", filter.text));
                }
                let title = truncate_right(&title, *width);
                // J_CENTER_LEFT: по центру, лишок — ліворуч.
                let pad = (width.saturating_sub(mc_text::display_width(&title))) / 2;
                overlay(&mut canvas, x + pad, &title);
            }
            x += cell.width();
        }
        if !long {
            overlay(
                &mut canvas,
                0,
                &format!("{indicator}{}", sort_letter(list.sort.field)),
            );
        }

        // Клік по заголовку колонки — сортування за нею, повторний — навпаки
        // (`mouse_sort_col`, `panel.c:3913`); по індикатору — навпаки.
        let mut row = div().flex().relative().h(self.metrics.line_height);
        let mut x = 0;
        for cell in &cells {
            let width = cell.width();
            let text: String = canvas.iter().skip(x).take(width).collect();
            let mut element = div().flex_none().child(self.text(text, self.theme.header, Some(width)));
            if let Cell::Field(field, ..) = cell
                && let Some(sort) = field.sort_field()
            {
                element = element.child(mc_widget::screen::record_click()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        this.set_active(side, cx);
                        this.list_mut(side).set_sort_field(sort);
                        cx.notify();
                    }),
                );
            }
            row = row.child(element);
            x += width;
        }
        if !long {
            let width = mc_text::display_width(indicator) + mc_text::display_width(sort_letter(list.sort.field));
            row = row.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .w(self.metrics.width_of(width))
                    .h(self.metrics.line_height)
                    .child(mc_widget::screen::record_click())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.set_active(side, cx);
                            let field = this.list(side).sort.field;
                            this.list_mut(side).set_sort_field(field);
                            cx.notify();
                        }),
                    ),
            );
        }
        row.into_any_element()
    }

    /// Вміст поля для запису (`string_file_*` з `panel.c`), вирівняний
    /// у ширину поля.
    pub(crate) fn field_text(
        &self,
        entry: &mc_panel::FileEntry,
        field: Field,
        width: usize,
        just: Just,
        marked: bool,
    ) -> String {
        let text = match field {
            Field::Type => entry.type_char().to_string(),
            Field::Perm => mc_panel::mode_column(entry),
            Field::Mode => format!("0{:06o}", entry.mode),
            Field::Nlink => entry.nlink.to_string(),
            Field::Inode => entry.inode.to_string(),
            Field::Nuid => entry.uid.to_string(),
            Field::Ngid => entry.gid.to_string(),
            // На сервері — імена з сервера (B-084).
            // Без імені від провайдера: таблиці машини Opsbox — лише там, де
            // номери ті самі (`same_ids`, TR-4.1); на сервері й в архіві —
            // число (R-230).
            Field::Owner => self.owner_names(&entry.path(), entry.uid, entry.gid, entry.user.as_ref(), None).0,
            Field::Group => self.owner_names(&entry.path(), entry.uid, entry.gid, None, entry.group.as_ref()).1,
            Field::Name | Field::Unsorted | Field::Version | Field::Extension => entry.listed_name(),
            Field::Size => size_column(entry, width),
            Field::BSize => mc_panel::size_brief_column(entry, width),
            Field::Mtime => mtime_column(entry),
            Field::Atime => mc_panel::file_date(entry.atime),
            Field::Ctime => mc_panel::file_date(entry.ctime),
            Field::Mark => if marked { "*" } else { " " }.to_string(),
            Field::Dot => ".".to_string(),
        };
        // Поля `J_*_FIT` ріжуться посередині, решта — з краю. Вирівняне
        // праворуч втрачає знаки зліва, по центру — порівну з обох боків
        // (`str_utf8_fit_to_term`, `strutilutf8.c:728–746`): `0100644` у
        // шість знаків — `100644`, як у MC, а не `010064`.
        let text = match just {
            _ if field.fit() => mc_text::truncate_middle(&text, width),
            Just::Left => truncate_right(&text, width),
            Just::Right | Just::Center => clip_columns(&text, width, just == Just::Right),
        };
        match just {
            Just::Left => pad_right(&text, width),
            Just::Right => pad_left(&text, width),
            Just::Center => {
                let free = width.saturating_sub(mc_text::display_width(&text));
                pad_right(&format!("{}{text}", " ".repeat(free / 2)), width)
            }
        }
    }

    /// Рядок списку: по сегменту на групу колонок. У групі `g` на рядку `row`
    /// стоїть запис `top + g * rows + row` (`paint_dir`, `panel.c:958`).
    pub(crate) fn render_row(
        &self,
        side: Side,
        top: usize,
        row: usize,
        rows: usize,
        layout: &Layout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut line = div().flex().h(self.metrics.line_height);
        for (group, cells) in layout.groups.iter().enumerate() {
            if group > 0 {
                line = line.child(self.text(" ".to_string(), self.theme.panel, Some(1)));
            }
            let index = top + group * rows + row;
            line = line.child(self.render_segment(side, index, cells, cx));
        }
        line.into_any_element()
    }

    /// Один запис в одній групі колонок. Колір типу файлу — на весь запис,
    /// як у `format_file` (`panel.c:684`): у MC `file_compute_color` дає
    /// один колір усім полям.
    fn render_segment(
        &self,
        side: Side,
        index: usize,
        cells: &[Cell],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = self.list(side);
        let Some(entry) = list.entries().get(index) else {
            // Порожнє місце за останнім записом: клік робить панель активною,
            // курсор не рухається (`MOUSE_AFTER_LAST_FILE`, `panel.c:4066`, R-61).
            let width: usize = cells.iter().map(Cell::width).sum();
            let blank = self.text(" ".repeat(width), self.theme.panel, Some(width));
            let activate = move |this: &mut Self, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>| {
                if this.active != side && this.mode(side) == crate::navigation::PanelMode::Listing {
                    this.set_active(side, cx);
                    cx.notify();
                }
            };
            return div()
                .on_mouse_down(MouseButton::Left, cx.listener(activate))
                .on_mouse_down(MouseButton::Right, cx.listener(activate))
                .child(blank)
                .into_any_element();
        };
        let is_cursor = index == list.cursor && side == self.active;
        let is_marked = list.is_marked(index);
        let style = match (is_cursor, is_marked) {
            (true, true) => self.theme.marked_cursor,
            (true, false) => self.theme.cursor,
            (false, true) => self.theme.marked,
            // `filetype_mode`: без підсвітки типів — звичайний колір панелі.
            (false, false) if self.conf.config().panel.filetype_mode => {
                Style::new(self.theme.file_color(entry.group(&self.highlight)), self.theme.panel.bg)
            }
            (false, false) => self.theme.panel,
        };
        let mut segment = div()
            .flex()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.click_row(side, index, event, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.click_row(side, index, event, cx)
                }),
            )
            // Протягування з правою кнопкою — та сама «фарба», що в першого
            // рядка (`drag_paint`).
            .on_mouse_move(cx.listener(move |this, event: &gpui::MouseMoveEvent, _window, cx| {
                if event.pressed_button == Some(MouseButton::Right)
                    && let Some(paint) = this.drag_paint
                    && this.active == side
                    && this.list(side).cursor != index
                {
                    // Увесь проміжок, через який миша проскочила, — та сама
                    // фарба, як `mark_if_marking` MC (R-81).
                    let list = this.active_list_mut();
                    let from = list.cursor;
                    let path: Vec<usize> = if index > from { (from + 1..=index).collect() } else { (index..from).rev().collect() };
                    for row in path {
                        list.move_to(row);
                        list.set_mark(paint);
                    }
                    cx.notify();
                }
            }));
        for cell in cells {
            segment = segment.child(match cell {
                // Колонка роздільника фарбується тлом рядка, щоб смуга курсора
                // не розривалася; сама лінія лягає поверх неї.
                Cell::Bar | Cell::Space => self.text(" ".to_string(), style, Some(1)),
                Cell::Pad(width) => self.text(" ".repeat(*width), style, Some(*width)),
                Cell::Field(field @ (Field::Perm | Field::Mode), width, just)
                    if self.conf.config().panel.permission_mode =>
                {
                    // `add_permission_string` (`panel.c:307`): тріада прав, що
                    // стосується тебе, — кольором позначеного.
                    let text: Vec<char> = self.field_text(entry, *field, *width, *just, is_marked).chars().collect();
                    let class = self.host_facts().permission_class(entry.uid, entry.gid);
                    let (from, to) = if *field == Field::Mode {
                        let at = (*width + class).saturating_sub(3);
                        (at, at + 1)
                    } else {
                        (class * 3 + 1, class * 3 + 4)
                    };
                    let (from, to) = (from.min(text.len()), to.min(text.len()));
                    let own = if is_cursor { self.theme.marked_cursor } else { self.theme.marked };
                    let part = |a: usize, b: usize| text[a..b].iter().collect::<String>();
                    div()
                        .flex()
                        .child(self.text(part(0, from), style, Some(from)))
                        .child(self.text(part(from, to), own, Some(to - from)))
                        .child(self.text(part(to, text.len()), style, Some(text.len() - to)))
                        .into_any_element()
                }
                Cell::Field(field @ (Field::Name | Field::Unsorted | Field::Version | Field::Extension), width, just) => {
                    self.text(self.name_text(list, entry, *field, *width, *just), style, Some(*width))
                }
                Cell::Field(field, width, just) => {
                    self.text(self.field_text(entry, *field, *width, *just, is_marked), style, Some(*width))
                }
            });
        }
        segment.child(mc_widget::screen::record_click()).into_any_element()
    }

    /// Колонка імені (`format_file`, `panel.c:722`): довше за колонку ім'я
    /// додає свій надлишок до `max_shift`. Без зсуву — як завжди, тильдою
    /// посередині; зі зсувом (`content_shift`, Alt-( і Alt-)) — з того
    /// знака, обрізане справа, а сховане з боків позначене `{` і `}`
    /// (`filename-scroll-left-char`, `-right-char` скіна MC) на краях поля.
    fn name_text(&self, list: &mc_panel::FileList, entry: &mc_panel::FileEntry, field: Field, width: usize, just: Just) -> String {
        // Усе — у знакомісцях: широкий знак займає два (codeReview260929 WGF #78).
        let name = entry.listed_name();
        let excess = mc_text::display_width(&name).saturating_sub(width);
        list.max_shift.set(list.max_shift.get().max(excess));
        let shift = list.content_shift.min(excess);
        if excess == 0 || shift == 0 || width < 2 {
            return self.field_text(entry, field, width, just, false);
        }
        // Пропустити знаки, поки не сховано `shift` знакомісць.
        let mut skipped = 0;
        let rest: String = name
            .chars()
            .skip_while(|c| {
                let skip = skipped < shift;
                if skip {
                    skipped += mc_text::char_width(*c);
                }
                skip
            })
            .collect();
        let shown = pad_right(&truncate_right(&rest, width), width);
        // Позначки `{` і `}` — на крайніх знакомісцях; широкий знак під ними
        // стає позначкою й пробілом, щоб ширина не змінилась.
        let mark = |c: char, mark: char| if mc_text::char_width(c) == 2 { format!("{mark} ") } else { mark.to_string() };
        let mut chars = shown.chars();
        let first = chars.next().map_or_else(String::new, |c| mark(c, '{'));
        let mut middle: Vec<char> = chars.collect();
        let last = if mc_text::display_width(&rest) > width {
            middle.pop().map_or_else(String::new, |c| if mc_text::char_width(c) == 2 { " }".to_string() } else { "}".to_string() })
        } else {
            String::new()
        };
        format!("{first}{}{last}", middle.into_iter().collect::<String>())
    }

    /// Рядок вільного тексту всередині панелі (Info, Quick view, порожнеча).
    fn plain_row(&self, line: String, inner: usize) -> AnyElement {
        div()
            .flex()
            .h(self.metrics.line_height)
            .child(self.text(
                pad_right(&truncate_right(&line, inner), inner),
                self.theme.panel,
                Some(inner),
            ))
            .into_any_element()
    }

    /// Запис у форматі mini-status (`repaint_file` зі `isstatus`): поля на
    /// всю ширину панелі без поділу на колонки, `|` — знак лінії.
    fn status_line(&self, side: Side, entry: &mc_panel::FileEntry, inner: usize) -> String {
        let parsed = self.parsed_format(side, true);
        let widths = crate::listing::widths(&parsed.cells, inner);
        let list = self.list(side);
        let marked = list.is_marked(list.cursor);
        let mut line = String::new();
        for ((cell, _, _), &width) in parsed.cells.iter().zip(&widths) {
            match cell {
                Cell::Field(field, _, just) => {
                    line.push_str(&self.field_text(entry, *field, width, *just, marked))
                }
                Cell::Bar => line.push('│'),
                Cell::Space | Cell::Pad(_) => line.push_str(&" ".repeat(width)),
            }
        }
        line
    }

    /// Вміст mini-status (`display_mini_info`).
    fn mini_status(&self, side: Side, inner: usize) -> AnyElement {
        let list = self.list(side);
        let searching = self.panels[side.index()].quick_search.is_some();
        let text = match self.panels[side.index()].quick_search.as_ref() {
            Some(pattern) => format!("/{pattern}"),
            _ => match list.selected() {
                None => String::new(),
                Some(entry) if entry.is_parent => "UP--DIR".to_string(),
                Some(entry) => match &entry.link_target {
                    Some(target) => format!(
                        "-> {}",
                        mc_text::truncate_middle(&target.to_string_lossy(), inner.saturating_sub(3))
                    ),
                    // `repaint_status`: рядок за форматом mini-status.
                    None => self.status_line(side, entry, inner),
                },
            },
        };
        let style = if searching {
            self.theme.input
        } else {
            self.theme.panel
        };
        div()
            .flex()
            .h(self.metrics.line_height)
            .child(self.text(
                pad_right(&truncate_right(&text, inner), inner),
                style,
                Some(inner),
            ))
            .into_any_element()
    }

    /// Шлях або назва режиму у верхній рамці.
    fn panel_caption(&self, side: Side, inner: usize) -> (String, Style) {
        // Info і Quick view мають власні заголовки (`info.c`), а не шлях.
        let caption = match self.mode(side) {
            PanelMode::Info => "Information".to_string(),
            PanelMode::QuickView => "Quick view".to_string(),
            PanelMode::Listing => self.list(side).display_path(&self.host_facts()),
        };
        let style = if side == self.active {
            self.theme.reverse
        } else {
            self.theme.panel
        };
        (
            // `show_dir`: `str_term_trim (tmp, cols - 12)` — три крапки зліва.
            format!(" {} ", mc_text::trim_left(&caption, inner.saturating_sub(10))),
            style,
        )
    }

    /// Вільне місце на ФС панелі (`show_free_space`).
    fn free_space_caption(&self, side: Side) -> Option<String> {
        self.list(side).free_space.map(|(avail, total)| {
            let percent = if total == 0 {
                0
            } else {
                (100 * avail as u128 / total as u128) as u64
            };
            format!(
                " {} / {} ({percent}%) ",
                // `show_free_space`: statfs у кілобайтах, `units = 1`.
                mc_panel::size_trunc_len(avail / 1024, 5, 1),
                mc_panel::size_trunc_len(total / 1024, 5, 1)
            )
        })
    }

    /// Підсумок позначених (`display_total_marked_size`).
    fn marked_caption(&self, side: Side) -> Option<String> {
        let (bytes, count) = self.list(side).marked_totals();
        (count > 0).then(|| {
            format!(
                " {} in {count} {} ",
                mc_panel::size_sep(bytes),
                if count == 1 { "file" } else { "files" }
            )
        })
    }

    /// Режим Quick view: своя коробка з заголовком ` Quick view ` по центру
    /// (I-10.16d), усередині — початок файла під курсором активної панелі
    /// чи картинка (R-208).
    fn render_quick_view_panel(&self, side: Side, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let columns = self.panel_columns(side, window);
        let inner = columns.saturating_sub(2);
        let rows = self.panel_rect(side, window).3.saturating_sub(2);
        let m = &self.metrics;
        let mut body = div().flex().flex_col().flex_1().min_h_0().overflow_hidden().pl(m.cell_width).pr(m.cell_width);
        match self.quick_view(rows, inner, cx) {
            crate::navigation::QuickView::Image(image) => {
                body = body.child(div().flex_1().min_h_0().child(gpui::img(image).size_full().object_fit(gpui::ObjectFit::Contain)));
            }
            crate::navigation::QuickView::Lines(lines) => {
                for line in lines.into_iter().take(rows) {
                    body = body.child(self.plain_row(line, inner));
                }
            }
        }
        let title = " Quick view ".to_string();
        let column = columns.saturating_sub(mc_text::display_width(&title)) / 2;
        let panel = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(self.theme.panel.bg)
            .child(mc_widget::screen::record_fill(Some((self.theme.panel.fg, self.theme.panel.bg))))
            .child(self.border_row(columns).child(self.caption(title, self.theme.panel, column)))
            .child(body)
            .child(self.border_row(columns));
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(self.panel_width(side, window))
            .child(panel)
            .child(self.vertical_stroke(0, self.stroke_offset().1, self.stroke_offset_bottom()))
            .child(self.vertical_stroke(columns - 1, self.stroke_offset().1, self.stroke_offset_bottom()))
            .into_any_element()
    }

    /// Режим Info (`info_box`, `info_show_info`): своя коробка без
    /// mini-status і вільного місця; заголовок ` Information ` по центру
    /// верхньої рамки, у рядку 1 — назва й версія, у рядку 2 — роздільник,
    /// далі — дані запису під курсором активної панелі.
    fn render_info_panel(&self, side: Side, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let columns = self.panel_columns(side, window);
        let inner = columns.saturating_sub(2);
        let m = &self.metrics;
        let padded = |row: AnyElement| div().pl(m.cell_width).pr(m.cell_width).child(row);
        let version = format!("  ZMC {}", crate::VERSION);
        let mut lines = div().flex().flex_col().flex_1().min_h_0().overflow_hidden();
        // Рядків під дані — висота коробки без рамок, рядка версії й
        // роздільника (I-10.12): `truncate` ріже тут, а не обрізання
        // контейнером, тож сітка екрана не пише рядків, яких не видно (R-294).
        let rows = self.panel_rect(side, window).3.saturating_sub(4);
        for line in self.info_lines(rows, inner, cx) {
            lines = lines.child(padded(self.plain_row(line, inner)));
        }
        let title = " Information ".to_string();
        let column = columns.saturating_sub(mc_text::display_width(&title)) / 2;
        let panel = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(self.theme.panel.bg)
            .child(mc_widget::screen::record_fill(Some((self.theme.panel.fg, self.theme.panel.bg))))
            .child(self.border_row(columns).child(self.caption(title, self.theme.panel, column)))
            .child(padded(div().flex().h(m.line_height).child(self.text(pad_right(&truncate_right(&version, inner), inner), self.theme.marked, Some(inner))).into_any_element()))
            .child(self.border_row(columns))
            .child(lines)
            .child(self.border_row(columns));
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(self.panel_width(side, window))
            .child(panel)
            .child(self.vertical_stroke(0, self.stroke_offset().1, self.stroke_offset_bottom()))
            .child(self.vertical_stroke(columns - 1, self.stroke_offset().1, self.stroke_offset_bottom()))
            .into_any_element()
    }

    pub(crate) fn render_panel(
        &self,
        side: Side,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = self.list(side);
        // `paint_dir`: надлишок імен рахується наново для показаних рядків.
        list.max_shift.set(0);
        let columns = self.panel_columns(side, window);
        // Рамка — це рядок згори й знизу і колонка ліворуч і праворуч.
        // Під текст лишається на дві колонки менше, як і в MC.
        let inner = columns.saturating_sub(2);
        let rows = self.panel_lines(side, window);
        let layout = self.layout(side, columns);
        let mode = self.mode(side);
        let listing = mode == PanelMode::Listing;
        let m = &self.metrics;

        // Вікно списку тримає сама модель (`top`, як у MC); рядків малюємо
        // стільки, скільки займають записи від `top`.
        let top = list.top;
        let shown = list.entries().len().saturating_sub(top).min(rows * layout.columns());
        let row_count = shown.min(rows);

        let mut items = div().flex().flex_col().flex_1().min_h_0().overflow_hidden();
        match mode {
            PanelMode::Listing => {
                for row in 0..row_count {
                    items = items.child(self.render_row(side, top, row, rows, &layout, cx));
                }
            }
            PanelMode::Info => return self.render_info_panel(side, window, cx),
            // Власна коробка, як у MC (`display.c:340`): заголовок по центру,
            // без кнопок рамки, роздільника, mini-status і вільного місця
            // прихованого списку (R-208).
            PanelMode::QuickView => return self.render_quick_view_panel(side, window, cx),
        }

        // Рамка-рядок над mini-status; по центру — підсумок позначених.
        // Колонки тут і в решті рамкових рядків рахуються від істинного лівого
        // краю панелі (0..columns), а не від внутрішньої ширини списку
        // (0..inner): бордер-рядок не має власного відступу і займає всю
        // ширину панелі, тоді як список і mini-status відступають на одне
        // знакомісце з кожного боку під бічні рамки.
        let mut separator = self.border_row(columns);
        // Колонки під підсумком: напис MC кладе після стиків, і `┴` там нема.
        let mut caption_span = 0..0;
        if let Some(total) = self.marked_caption(side) {
            let width = mc_text::display_width(&total);
            let column = columns.saturating_sub(width) / 2;
            caption_span = column..column + width;
            separator = separator.child(self.caption(total, self.theme.marked, column));
        }

        // Заголовки й список — одна коробка з відступом на бічні рамки.
        let mut list_stack = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .pl(m.cell_width)
            .pr(m.cell_width);
        if listing {
            list_stack = list_stack.child(self.header_row(side, inner, &layout, cx));
        }
        list_stack = list_stack.child(items);

        // Заголовки, список і рамка-рядок під ними — одна коробка: вертикальні
        // роздільники перетинають її від верхньої рамки до цієї. Коробка на
        // всю ширину панелі (без відступу), щоб рамка-рядок під нею була
        // такою самою, як верхня й нижня; відступ під список — власний,
        // усередині `list_stack`, тому колонки роздільників зсунуті на 1.
        // Без mini-status (`show_mini_status`) — ні лінії над ним, ні його
        // рядка: два рядки йдуть списку, як рахує `panel_list_rows` (R-207).
        let mini = self.conf.config().panel.mini_status;
        let mut content = div().relative().flex().flex_col().flex_1().min_h_0();
        content = content.child(list_stack);
        if mini {
            content = content.child(separator);
        }
        if listing {
            // Від верхнього краю верхньої горизонталі до нижнього краю лінії
            // над mini-status: вертикаль перекриває обидві горизонталі на всю
            // товщину, і стики `┬` `┴` сходяться без зазору.
            let top = -(m.line_height - self.stroke_offset().1);
            let bottom = self.stroke_offset_bottom();
            for column in Self::bar_columns(&layout) {
                let bottom = if caption_span.contains(&(column + 1)) {
                    m.line_height
                } else {
                    bottom
                };
                content = content.child(self.vertical_stroke(column + 1, top, bottom));
            }
        }

        let (caption, caption_style) = self.panel_caption(side, inner);
        let mut panel = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .bg(self.theme.panel.bg)
            // Тло панелі закриває все під нею — у Long і сусідню панель.
            .child(mc_widget::screen::record_fill(Some((self.theme.panel.fg, self.theme.panel.bg))))
            // V-7.6, `panel_mouse_callback`: колесо крутить лише активну
            // панель — сторінкою з `mouse_move_pages` (поки є куди), інакше
            // рядком.
            .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, window, cx| {
                let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                if lines == 0. || this.active != side {
                    return;
                }
                // Крок — на кожне набране клацання колеса (3 рядки GPUI), як
                // одна подія колеса в MC; дрібні події тачпада складаються, а
                // не дають кожна по кроку (R-78).
                this.panel_wheel += lines / WHEEL_CLICK;
                let steps = this.panel_wheel.trunc();
                this.panel_wheel -= steps;
                if steps == 0. {
                    return;
                }
                let up = steps > 0.;
                let (items, rows, scroll) = this.step_params(window);
                let pages = this.conf.config().panel.mouse_move_pages;
                let list = this.active_list_mut();
                for _ in 0..steps.abs() as usize {
                    let more = if up { list.top > 0 } else { list.top + items < list.entries().len() };
                    if pages && more {
                        list.page(!up, items);
                    } else {
                        list.step(!up, items, rows, scroll);
                    }
                }
                cx.notify();
            }))
            // Верхня рамка: «назад по історії», шлях, а праворуч — індикатор
            // прихованих, список історії і «вперед».
            .child(self.border_row(columns))
            .child(content);
        if mini {
            panel = panel.child(div().pl(m.cell_width).pr(m.cell_width).child(self.mini_status(side, inner)));
        }
        let mut panel = panel;

        // Нижня рамка: вільне місце справа.
        let mut bottom = self.border_row(columns);
        // Без mini-status — у нижній рамці розмір позначених (кольором
        // позначених, з колонки 2) чи, без позначок, розмір поточного
        // звичайного файла (з колонки 4), як `show_dir` MC (`panel.c:1276`,
        // R-152): інакше людина не бачила б ні того, ні того.
        if !mini {
            let list = self.list(side);
            let (bytes, count) = list.marked_totals();
            if count > 0 {
                bottom = bottom.child(self.caption(format!(" {} ", mc_panel::size_sep(bytes)), self.theme.marked, 2));
            } else if let Some(entry) = list.selected().filter(|entry| !entry.is_parent && entry.mode & libc::S_IFMT == libc::S_IFREG) {
                bottom = bottom.child(self.caption(format!(" {} ", mc_panel::size_sep(entry.size)), self.theme.panel, 4));
            }
        }
        if let Some(free) = self
            .free_space_caption(side)
            .filter(|_| self.conf.config().layout.free_space)
        {
            // `show_free_space`: `cols - 2 - strlen`.
            let column = columns.saturating_sub(mc_text::display_width(&free) + 2);
            bottom = bottom.child(self.caption(free, self.theme.panel, column));
        }
        panel = panel.child(bottom);
        // Написи верхньої рамки — окремим шаром після вмісту: вертикалі
        // колонок доходять до верхньої рамки (стик `┬`) і інакше лягли б
        // поверх довгого шляху. Колонки 0 і `columns-1` — рамка, написи туди
        // не заходять: `<` у колонці 1, шлях із колонки 3, `.[^]>` з
        // `columns-6` (`show_dir`, `mc/src/filemanager/panel.c`).
        panel = panel.child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(m.line_height)
                .child(self.frame_button("<", 1, side, cx, |this, window, cx| this.history_prev(&HistoryPrev, window, cx)))
                // `show_dir` друкує шлях після `.[^]>`: задовгий заголовок
                // панелізованої панелі лягає поверх них.
                .when(columns >= 6, |row| {
                    row.child(self.frame_button(".", columns - 6, side, cx, |this, window, cx| this.show_hidden(&ShowHidden, window, cx)))
                        .child(self.frame_button("[^]", columns - 5, side, cx, |this, window, cx| this.history(&History, window, cx)))
                        .child(self.frame_button(">", columns - 2, side, cx, |this, window, cx| this.history_next(&HistoryNext, window, cx)))
                })
                .when(self.list(side).panelized && self.mode(side) == PanelMode::Listing, |row| {
                    // « Panelize » звичайним кольором, шлях — за ним.
                    row.child(self.caption(" Panelize ".into(), self.theme.panel, 3))
                        .child(self.caption(caption.clone(), caption_style, 13))
                })
                .when(!self.list(side).panelized || self.mode(side) != PanelMode::Listing, |row| {
                    row.child(self.caption(caption.clone(), caption_style, 3))
                }),
        );

        // Бічні рамки — колонки, у яких лежить вертикальний штрих. Вони
        // проходять від середини верхньої рамки до середини нижньої.
        // Обгортка тримає бічні рамки: вони йдуть від середини верхнього
        // рядка рамки до середини нижнього, тобто на всю висоту панелі.
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(self.panel_width(side, window))
            .child(panel)
            .child(self.vertical_stroke(0, self.stroke_offset().1, self.stroke_offset_bottom()))
            .child(self.vertical_stroke(
                columns - 1,
                self.stroke_offset().1,
                self.stroke_offset_bottom(),
            ))
            .into_any_element()
    }

}

/// Рядок у `width` знакомісць без `~`: зайве зліва (`right`) чи половина
/// зайвого зліва, решта справа (центр, ділення як у C — униз).
fn clip_columns(text: &str, width: usize, right: bool) -> String {
    let over = mc_text::display_width(text).saturating_sub(width);
    if over == 0 {
        return text.to_string();
    }
    let skip = if right { over } else { over / 2 };
    let mut skipped = 0;
    let mut used = 0;
    let mut out = String::new();
    for ch in text.chars() {
        let w = mc_text::char_width(ch);
        if skipped < skip {
            skipped += w;
            continue;
        }
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::clip_columns;

    #[test]
    fn поле_праворуч_ріжеться_зліва() {
        assert_eq!(clip_columns("0100644", 6, true), "100644");
        assert_eq!(clip_columns("12345", 3, false), "234");
        assert_eq!(clip_columns("1234", 3, false), "123");
        assert_eq!(clip_columns("12", 3, true), "12");
    }
}
