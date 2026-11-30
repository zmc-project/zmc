//! Формати списку панелі (`panel.c`): розбір рядка формату
//! (`parse_display_format`), ширини полів (`use_display_format`), вибір
//! формату для списку й mini-status (`panel_format`, `mini_status_format`).

use super::*;
use crate::dialog::DialogKey;
use crate::dialog_base::{Widget, WidgetId};
use crate::panelview::{Cell, Field, Just};

/// Розібраний формат: `full` чи `half`, скільки колонок списку і комірки з
/// запитаною шириною та прапорцем розтягування.
#[derive(Debug)]
pub(crate) struct Parsed {
    pub full: bool,
    pub list_cols: usize,
    pub cells: Vec<(Cell, usize, bool)>,
}

/// `skip_separators` (`lib/util.c`): пропуски, табуляції й коми.
fn skip_separators(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', ','])
}

/// `parse_display_format` з `parse_panel_size`. Помилка — текст MC.
pub(crate) fn parse(format: &str, isstatus: bool) -> Result<Parsed, String> {
    let mut rest = skip_separators(format);
    let mut full = false;
    if let Some(r) = rest.strip_prefix("full") {
        full = true;
        rest = r;
    } else if let Some(r) = rest.strip_prefix("half") {
        rest = r;
    }
    rest = skip_separators(rest);
    let mut list_cols = 1;
    if let Some(digit) = rest.chars().next().and_then(|c| c.to_digit(10)) {
        if !isstatus {
            list_cols = (digit as usize).max(1);
        }
        rest = rest.get(1..).unwrap_or_default();
    }
    rest = skip_separators(rest);
    let mut cells = Vec::new();
    while !rest.is_empty() {
        rest = skip_separators(rest);
        if rest.is_empty() {
            break;
        }
        let mut just = None;
        if let Some(c) = rest.chars().next() {
            just = match c {
                '<' => Some(Just::Left),
                '=' => Some(Just::Center),
                '>' => Some(Just::Right),
                _ => None,
            };
            if just.is_some() {
                rest = skip_separators(rest.get(1..).unwrap_or_default());
            }
        }
        let Some(&(key, field)) = Field::TABLE.iter().find(|(key, _)| rest.starts_with(key)) else {
            let tag: String = rest.chars().take(8).collect();
            return Err(format!("Unknown tag on display format: {tag}"));
        };
        rest = rest.strip_prefix(key).unwrap_or(rest);
        let (cell, mut width, mut expand) = match field {
            Some(field) => (
                Cell::Field(field, 0, just.unwrap_or(field.just())),
                field.width(),
                field.expands(),
            ),
            None if key == "|" => (Cell::Bar, 1, false),
            None => (Cell::Space, 1, false),
        };
        rest = skip_separators(rest);
        // Розмір `:N`, а з `+` — ще й розтягування.
        if let Some(r) = rest.strip_prefix(':') {
            expand = false;
            let digits = r.chars().take_while(char::is_ascii_digit).count();
            let (number, after) = r.split_at_checked(digits).unwrap_or(("", r));
            width = number.parse().unwrap_or(0);
            rest = after;
            if let Some(r) = rest.strip_prefix('+') {
                expand = true;
                rest = r;
            }
        }
        cells.push((cell, width, expand));
    }
    Ok(Parsed {
        full,
        list_cols,
        cells,
    })
}

/// `use_display_format`: запитані ширини; забагато — з кожного поля ширшого
/// за 1 по знакомісцю, поки не влізе; замало — вільне місце порівну між
/// першими чотирма полями, що розтягуються, лишок — першому.
pub(crate) fn widths(cells: &[(Cell, usize, bool)], usable: usize) -> Vec<usize> {
    const MAX_EXPAND: usize = 4;
    let mut widths: Vec<usize> = cells.iter().map(|(_, w, _)| *w).collect();
    let expand_top = cells.iter().filter(|(_, _, e)| *e).count().min(MAX_EXPAND);
    let mut total: usize = widths.iter().sum();
    if total > usable {
        let mut dif = total - usable;
        let mut pdif = 0;
        while dif != 0 && pdif != dif {
            pdif = dif;
            for width in widths.iter_mut() {
                if dif != 0 && *width != 1 {
                    *width -= 1;
                    dif -= 1;
                }
            }
        }
        total = usable;
    }
    if usable > total && expand_top != 0 {
        let spaces = (usable - total) / expand_top;
        let mut i = 0;
        for (index, (_, _, expand)) in cells.iter().enumerate() {
            if i >= expand_top {
                break;
            }
            if *expand {
                widths[index] += spaces;
                if i == 0 {
                    widths[index] += (usable - total) % expand_top;
                }
                i += 1;
            }
        }
    }
    widths
}

impl McShell {
    /// `panel_format`: рядок формату для поточного формату списку.
    pub(crate) fn panel_format(&self, side: Side) -> String {
        let pf = self.formats(side);
        match self.list(side).format {
            mc_panel::ListFormat::Long => {
                "full perm space nlink space owner space group space size space mtime space name".into()
            }
            mc_panel::ListFormat::Brief => {
                format!("half {} type name", pf.brief_cols.clamp(1, 9))
            }
            mc_panel::ListFormat::User => pf.user_format.clone(),
            mc_panel::ListFormat::Full => "half type name | size | mtime".into(),
        }
    }

    /// `mini_status_format`.
    pub(crate) fn status_format(&self, side: Side) -> String {
        let pf = self.formats(side);
        let format = self.list(side).format;
        if pf.user_mini_status {
            return pf.user_status_format[format_index(format)].clone();
        }
        match format {
            mc_panel::ListFormat::Long => {
                "full perm space nlink space owner space group space size space mtime space name".into()
            }
            mc_panel::ListFormat::Brief => "half type name space bsize space perm space".into(),
            mc_panel::ListFormat::Full => "half type name".into(),
            mc_panel::ListFormat::User => pf.user_format.clone(),
        }
    }

    /// Розібраний формат панелі; зіпсований формат користувача MC замінює
    /// типовим (`set_panel_formats`).
    pub(crate) fn parsed_format(&self, side: Side, isstatus: bool) -> Parsed {
        let format = if isstatus {
            self.status_format(side)
        } else {
            self.panel_format(side)
        };
        parse(&format, isstatus).unwrap_or_else(|_| {
            parse(mc_config::DEFAULT_USER_FORMAT, isstatus).expect("типовий формат розбирається")
        })
    }
}

/// Номер формату списку в `user_status_format` і радіо «Listing format».
pub(crate) fn format_index(format: mc_panel::ListFormat) -> usize {
    match format {
        mc_panel::ListFormat::Full => 0,
        mc_panel::ListFormat::Brief => 1,
        mc_panel::ListFormat::Long => 2,
        mc_panel::ListFormat::User => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(p: &Parsed) -> Vec<String> {
        p.cells
            .iter()
            .map(|(c, w, e)| match c {
                Cell::Field(f, _, j) => format!("{f:?}:{w}{}{j:?}", if *e { "+" } else { "" }),
                Cell::Bar => "|".into(),
                Cell::Space => "_".into(),
                Cell::Pad(_) => "pad".into(),
            })
            .collect()
    }

    #[test]
    fn розбір_формату_mc() {
        let p = parse("half 2 type name", false).unwrap();
        assert!(!p.full);
        assert_eq!(p.list_cols, 2);
        assert_eq!(ids(&p), ["Type:1Left", "Name:12+Left"]);
        let p = parse("full perm space >name:20+ | mtime", false).unwrap();
        assert!(p.full);
        assert_eq!(ids(&p), ["Perm:10Left", "_", "Name:20+Right", "|", "Mtime:12Right"]);
        assert!(parse("half bogus", false).unwrap_err().starts_with("Unknown tag on display format: bogus"));
    }

    #[test]
    fn ширини_як_use_display_format() {
        let p = parse("half type name | size | mtime", false).unwrap();
        // Панель 59 знакомісць: `usable = 59 - 1 - 1`.
        assert_eq!(widths(&p.cells, 57), [1, 35, 1, 7, 1, 12]);
    }
}

/// Пункти радіо `panel_listing_box`.
const LIST_FORMATS: [&str; 4] = [
    "&Full file list",
    "&Brief file list:",
    "&Long file list",
    "&User defined:",
];

/// Віджети «Listing format» у порядку `panel_listing_box`.
const L_FORMAT: WidgetId = 0;
const L_COLS: WidgetId = 1;
const L_USER: WidgetId = 2;
const L_MINI: WidgetId = 3;
const L_MINI_FORMAT: WidgetId = 4;
const L_OK: WidgetId = 5;
const L_CANCEL: WidgetId = 6;

/// Стан діалогу «Listing format».
pub(crate) struct ListingDialog {
    pub side: Side,
    pub format: usize,
    pub cols: Input,
    pub user: Input,
    pub mini: bool,
    pub mini_format: Input,
    /// Формати mini-status (`user_status_format`): поле показує той, що
    /// відповідає вибору.
    pub status_formats: [String; 4],
    apply: bool,
}

impl ListingDialog {
    /// Вибір формату (`panel_listing_callback`): поле mini-status показує
    /// формат цього списку, якщо свій не ввімкнено.
    fn select(&mut self, format: usize) {
        self.format = format;
        if !self.mini {
            self.mini_format.set_value(self.status_formats[format].clone());
        }
    }

    /// `User mini status`: з ним поле активне й бере формат User, без нього —
    /// формат вибраного списку.
    fn toggle_mini(&mut self) {
        self.mini = !self.mini;
        let source = if self.mini { 3 } else { self.format };
        self.mini_format.set_value(self.status_formats[source].clone());
    }
}

impl McShell {
    /// «Listing format» (`listing_cmd`): для панелі меню або активної.
    pub(crate) fn setup_listing_format(&mut self, action: &SetupListingFormat, _w: &mut Window, cx: &mut Context<Self>) {
        let side = action.side.unwrap_or(self.active);
        let pf = self.formats(side).clone();
        let format = format_index(self.list(side).format);
        // Поле mini-status — `user_status_format` поточного формату.
        let mini_text = pf.user_status_format[format].clone();
        self.show_dialog(*Box::new(ListingDialog {
            side,
            format,
            cols: Input::new(pf.brief_cols.to_string(), 12),
            user: Input::new(pf.user_format.clone(), 42),
            mini: pf.user_mini_status,
            mini_format: Input::new(mini_text, 42),
            status_formats: pf.user_status_format.clone(),
            apply: false,
        }));
        cx.notify();
    }

    /// OK — `configure_panel_listing`; зіпсований формат — попередження
    /// й типовий формат (`set_panel_formats`).
    fn listing_apply(&mut self, dialog: ListingDialog, cx: &mut Context<Self>) {
        let side = dialog.side;
        let format = [
            mc_panel::ListFormat::Full,
            mc_panel::ListFormat::Brief,
            mc_panel::ListFormat::Long,
            mc_panel::ListFormat::User,
        ][dialog.format];
        let index = side.index();
        {
            let pf = &mut self.panels[index].formats;
            pf.user_mini_status = dialog.mini;
            if format == mc_panel::ListFormat::Brief {
                pf.brief_cols = dialog.cols.value().trim().parse().unwrap_or(pf.brief_cols);
            }
            if format == mc_panel::ListFormat::User || dialog.mini {
                pf.user_format = dialog.user.value().to_string();
                pf.user_status_format[dialog.format] = dialog.mini_format.value().to_string();
            }
        }
        self.list_mut(side).set_format(format);
        self.set_mode(side, PanelMode::Listing);
        let bad_list = parse(&self.panel_format(side), false).is_err();
        let bad_status = parse(&self.status_format(side), true).is_err();
        if bad_list || bad_status {
            let pf = &mut self.panels[index].formats;
            if bad_list {
                pf.user_format = mc_config::DEFAULT_USER_FORMAT.into();
            }
            if bad_status {
                pf.user_status_format[dialog.format] = mc_config::DEFAULT_USER_FORMAT.into();
            }
            self.modals.warning("User supplied format looks invalid, reverting to default.");
        }
        // Формат — поле боку (TS-15): `conf_update` бере його в конфіг сам.
        self.conf_update(|_| {}, cx);
    }
}

impl crate::dialog::Dialog for ListingDialog {
    fn context(&self) -> &'static str {
        "listing"
    }

    /// Поля колонок і свого формату доступні лише з їхнім форматом, поле
    /// mini-status — з прапорцем (`widget_disable`).
    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::radio(L_FORMAT, LIST_FORMATS, self.format),
            Widget::field(L_COLS).enabled(self.format == 1),
            Widget::field(L_USER).enabled(self.format == 3),
            Widget::check(L_MINI, "User &mini status"),
            Widget::field(L_MINI_FORMAT).enabled(self.mini),
            Widget::button(L_OK, "&OK").default(),
            Widget::button(L_CANCEL, "&Cancel").cancel(),
        ]
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        match id {
            L_COLS => Some(&mut self.cols),
            L_USER => Some(&mut self.user),
            L_MINI_FORMAT => Some(&mut self.mini_format),
            _ => None,
        }
    }

    fn chosen(&mut self, _: WidgetId, item: usize, _: &mut crate::dialog::DialogCx) {
        self.select(item);
    }

    fn toggled(&mut self, _: WidgetId, _: &mut crate::dialog::DialogCx) {
        self.toggle_mini();
    }

    fn pressed(&mut self, id: WidgetId, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.apply = id == L_OK;
        DialogKey::Pass
    }

    /// Тіло діалогу за розкладкою `quick_dialog`: радіо, праворуч поле
    /// колонок, нижче формат користувача, лінія, свій mini-status.
    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        // `panel_listing_box`: `r.cols = 48`.
        let width = (48 - 6usize).min(rcx.columns.saturating_sub(6)).max(20);
        let mut radio = div().flex().flex_col().w(m.width_of(21));
        for i in 0..LIST_FORMATS.len() {
            radio = radio.child(rcx.radio_item(L_FORMAT, i, 20, &theme));
        }
        let cols_enabled = self.format == 1;
        let columns = div()
            .flex()
            .flex_col()
            .child(div().h(m.line_height))
            .child(div().flex().child(rcx.field(L_COLS, &self.cols, 12, &theme)).child(rcx.text(" columns".to_string(), if cols_enabled { theme.dialog } else { theme.disabled }, None)));
        let body = div()
            .flex()
            .flex_col()
            .child(div().flex().child(radio).child(columns))
            .child(rcx.field(L_USER, &self.user, width, &theme))
            .child(separator(width, theme.dialog, m))
            .child(rcx.checkbox(L_MINI, self.mini, &theme))
            .child(rcx.field(L_MINI_FORMAT, &self.mini_format, width, &theme))
            .child(separator(width, theme.dialog, m))
            .child(rcx.button_row(&[L_OK, L_CANCEL], width, &theme))
            .into_any_element();
        crate::dialog::DialogView::new("Listing format", width, body)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end == crate::dialog::DialogEnd::Done && self.apply {
            shell.listing_apply(*self, cx);
        }
    }

    crate::dialog::dialog_any!();
}
