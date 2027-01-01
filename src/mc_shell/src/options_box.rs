//! Діалоги меню Options (`boxes.c`, `layout.c`, `editoptions.c`; SPEC §22.3,
//! DR-539): Configure options, Layout, Panel options, Confirmation,
//! Appearance, Editor options, Edit Save Mode.
//!
//! Діалог — форма над конф-файлом: віджет називає опцію (`[розділ]` і ключ),
//! а значення, межі й текст помилки — з її опису в `mc_config::conf`, того
//! самого, за яким читається файл. Людина міняє чернетку налаштувань; OK
//! переносить змінене в налаштування через `conf_update`, і воно діє й
//! пишеться у файл.

use mc_config::{Config, conf};

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, RenderCx};
use crate::dialog_base::{Widget, WidgetId};

/// Опція файла: розділ і ключ.
type Key = (&'static str, &'static str);

/// Рядок форми.
enum Item {
    Check(&'static str, Key),
    /// Пункти: підпис і значення опції, як у файлі.
    Radio(&'static [(&'static str, &'static str)], Key),
    /// Поле вводу; число — вузьке, текст — до краю групи.
    Field(&'static str, Key),
    /// Кнопка з поточним значенням, що відкриває список (`sel_skin_button`).
    Pick { label: &'static str, title: &'static str, names: fn() -> Vec<String>, key: Key },
    /// `&Equal split`: рівність ширин чи висот — за напрямком поділу.
    EqualSplit,
    /// `060[<] = [>]059` (`update_split`).
    SplitSizes,
}

/// Група в рамці; порожня назва — рядки без рамки.
struct Group {
    title: &'static str,
    items: Vec<Item>,
}

/// Діалог: файл, назва, ширина MC (`WRect.cols`) і колонки груп.
struct Form {
    file: &'static str,
    title: &'static str,
    cols: usize,
    columns: Vec<Vec<Group>>,
}

/// Який діалог.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptionsBox {
    /// `configure_box`.
    Config,
    /// `layout_box`.
    Layout,
    /// `panel_options_box`.
    Panel,
    /// `confirm_box`.
    Confirm,
    /// `appearance_box`.
    Appearance,
    /// `edit_options_dialog`.
    Editor,
    /// `edit_save_mode_cmd`.
    SaveMode,
}

/// Кнопки; решта віджетів — за номером рядка у формі.
const LESS: WidgetId = 1000;
const MORE: WidgetId = 1001;
const OK: WidgetId = 1002;
const CANCEL: WidgetId = 1003;

/// Ширина поля числа, найменша ширина поля тексту й значення на кнопці.
const NUMBER: usize = 6;
const TEXT: usize = 16;
/// Ширина рядка розмірів поділу.
const SIZES: usize = 17;
/// Список вибору: рядків і ширина (`SKIN_NAME_DISPLAY_LEN + 2`).
const LIST_ROWS: usize = 11;
const LIST_COLS: usize = 27;

/// Розділ поділу у `layout.conf`.
const P: &str = "Panels";

const SKIN: Key = ("Skin", "skin");
const SHADOWS: Key = ("Skin", "shadows");

fn group(title: &'static str, items: Vec<Item>) -> Group {
    Group { title, items }
}

/// Підписи — дослівно з MC; опції, яких у MC нема, — у тих самих діалогах.
fn form(kind: OptionsBox) -> Form {
    use Item::{Check, EqualSplit, Field, Pick, Radio, SplitSizes};
    match kind {
        OptionsBox::Config => {
            const F: &str = "File operations";
            const O: &str = "Other options";
            Form {
                file: "configuration.conf",
                title: "Configure options",
                cols: 60,
                columns: vec![
                    vec![group(
                        F,
                        vec![
                            Check("&Verbose operation", (F, "verbose")),
                            Check("Compute tota&ls", (F, "compute_totals")),
                            Check("Classic pro&gressbar", (F, "classic_progressbar")),
                            Check("Mkdi&r autoname", (F, "mkdir_autoname")),
                            Check("&Preallocate space", (F, "preallocate_space")),
                            Check("Use COW file cloning", (F, "file_cloning")),
                        ],
                    )],
                    vec![group(
                        O,
                        vec![
                            Check("A&sk new file name", (O, "ask_new_file_name")),
                            Check("Auto m&enus", (O, "auto_menus")),
                            Check("&Drop down menus", (O, "drop_down_menus")),
                            Check("S&hell patterns", (O, "shell_patterns")),
                            Check("Co&mplete: show all", (O, "complete_show_all")),
                            Check("Cd follows lin&ks", (O, "cd_follows_links")),
                            Check("Sa&fe delete", (O, "safe_delete")),
                            Check("Safe overwrite", (O, "safe_overwrite")),
                        ],
                    )],
                ],
            }
        }
        OptionsBox::Layout => Form {
            file: "layout.conf",
            title: "Layout",
            cols: 0,
            columns: vec![
                vec![group(
                    "Panel split",
                    vec![Radio(&[("&Vertical", "yes"), ("&Horizontal", "no")], (P, "vertical_split")), EqualSplit, SplitSizes],
                )],
                vec![group(
                    "Other options",
                    vec![
                        Check("Command &prompt", ("Other options", "command_prompt")),
                        Check("&Show free space", ("Other options", "free_space")),
                    ],
                )],
            ],
        },
        OptionsBox::Panel => {
            const M: &str = "Main";
            const N: &str = "Navigation";
            const H: &str = "File highlight";
            Form {
                file: "panels.conf",
                title: "Panel options",
                cols: 60,
                columns: vec![
                    vec![group(
                        "Main options",
                        vec![
                            Check("Show mi&ni-status", (M, "show_mini_status")),
                            Check("Use SI si&ze units", (M, "si_size_units")),
                            Check("Mi&x all files", (M, "mix_all_files")),
                            Check("Show &backup files", (M, "show_backup_files")),
                            Check("Show &hidden files", (M, "show_hidden_files")),
                            Check("Ma&rk moves down", (M, "mark_moves_down")),
                            Check("Re&verse files only", (M, "reverse_files_only")),
                            Check("Simple s&wap", (M, "simple_swap")),
                        ],
                    )],
                    vec![
                        group(
                            N,
                            vec![
                                Check("L&ynx-like motion", (N, "lynx_like_motion")),
                                Check("Pa&ge scrolling", (N, "page_scrolling")),
                                Check("Center &scrolling", (N, "center_scrolling")),
                                Check("&Mouse page scrolling", (N, "mouse_page_scrolling")),
                            ],
                        ),
                        group(H, vec![Check("File &types", (H, "file_types")), Check("&Permissions", (H, "permissions"))]),
                        group(
                            "Quick search",
                            vec![Radio(
                                &[
                                    ("Case &insensitive", "case_insensitive"),
                                    ("Cas&e sensitive", "case_sensitive"),
                                    ("Use panel sort mo&de", "panel_sort"),
                                ],
                                ("Quick search", "mode"),
                            )],
                        ),
                    ],
                ],
            }
        }
        OptionsBox::Confirm => Form {
            file: "confirmation.conf",
            title: "Confirmation",
            cols: 46,
            columns: vec![vec![group(
                "",
                vec![
                    Check("&Delete", ("", "delete")),
                    Check("O&verwrite", ("", "overwrite")),
                    Check("&Execute", ("", "execute")),
                    Check("E&xit", ("", "exit")),
                    Check("Di&rectory hotlist delete", ("", "hotlist_delete")),
                    Check("&History cleanup", ("", "history_cleanup")),
                ],
            )]],
        },
        OptionsBox::Appearance => {
            const F: &str = "Font";
            const M: &str = "Markdown";
            const S: &str = "Scrolling";
            Form {
                file: "appearance.conf",
                title: "Appearance",
                cols: 72,
                columns: vec![
                    vec![
                        group("Skin", vec![Pick { label: "Skin:", title: "Skins", names: skin_names, key: SKIN }, Check("&Shadows", SHADOWS)]),
                        group("Font (after restart)", vec![Field("&Font:", (F, "font")), Field("Si&ze:", (F, "font_size"))]),
                        group(
                            M,
                            vec![
                                Pick { label: "Theme:", title: "Markdown themes", names: markdown_names, key: (M, "theme") },
                                Field("Switch &between:", (M, "themes")),
                                Field("S&ize:", (M, "font_size")),
                            ],
                        ),
                    ],
                    vec![group(
                        "Scrolling, ms",
                        vec![
                            Field("&Wheel start:", (S, "wheel_start")),
                            Field("Wheel fade:", (S, "wheel_fade")),
                            Field("&Line start:", (S, "line_start")),
                            Field("Line fade:", (S, "line_fade")),
                            Field("&Page start:", (S, "page_start")),
                            Field("Page fade:", (S, "page_fade")),
                            Field("Pages a second:", (S, "page_speed")),
                        ],
                    )],
                ],
            }
        }
        OptionsBox::Editor => {
            const D: &str = "Display";
            const O: &str = "Other options";
            Form {
                file: "editor.conf",
                title: "Editor options",
                cols: 74,
                columns: vec![
                    vec![
                        group(
                            D,
                            vec![
                                Check("&Wrap long lines", (D, "wrap")),
                                Check("&Line numbers", (D, "line_numbers")),
                                Check("Full file &name", (D, "full_file_name")),
                            ],
                        ),
                        group("Tabulation", vec![Check("&Fake half tabs", ("Tabs", "fake_half_tabs")), Field("Tab spacing:", ("Tabs", "tab_spacing"))]),
                        group("Languages", vec![Field("&Preload:", ("Languages", "preload_languages"))]),
                        group("Code index", vec![Field("&Reindex after:", ("Code index", "reindex_after"))]),
                    ],
                    vec![group(
                        O,
                        vec![
                            Check("Synta&x highlighting", (D, "syntax_highlighting")),
                            Check("C&ursor after inserted block", (O, "cursor_after_inserted_block")),
                            Field("Word wrap line length:", (O, "word_wrap_line_length")),
                            Field("Large file &size:", (O, "filesize_threshold")),
                            Pick { label: "Fallback codepage:", title: "Choose codepage", names: codepage_names, key: (O, "fallback_codepage") },
                        ],
                    )],
                ],
            }
        }
        OptionsBox::SaveMode => {
            const S: &str = "Save mode";
            Form {
                file: "editor.conf",
                title: "Edit Save Mode",
                cols: 46,
                columns: vec![vec![group(
                    "",
                    vec![Check("Check &POSIX new line", (S, "check_posix_newline")), Field("&Backup file name:", (S, "backup_name"))],
                )]],
            }
        }
    }
}

/// Імена `<ім'я>.toml` у каталозі `dir` конфігу і вбудовані, за абеткою.
fn toml_names(dir: &str, builtin: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = builtin.iter().map(|name| (*name).to_string()).collect();
    for entry in std::fs::read_dir(McShell::config_dir().join(dir).fs_path()).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "toml")
            && let Some(stem) = path.file_stem()
        {
            names.push(stem.to_string_lossy().into_owned());
        }
    }
    names.sort();
    names.dedup();
    names
}

/// `mc_skin_list`, «default» першим.
fn skin_names() -> Vec<String> {
    let mut names = toml_names("themes", &["gnome", "vga"]);
    names.retain(|name| name != "default");
    names.insert(0, "default".into());
    names
}

fn markdown_names() -> Vec<String> {
    toml_names("markdown", &mc_theme::markdown::BUILTIN.map(|(name, _)| name))
}

/// Сторінки для файла не в UTF-8 — усі, крім неї самої.
fn codepage_names() -> Vec<String> {
    mc_viewer::CODEPAGES.iter().map(|(name, _)| *name).filter(|name| *name != "UTF-8").map(String::from).collect()
}

/// `skin_name_to_label`.
fn name_label(key: Key, name: &str) -> String {
    if key == SKIN && name == "default" { "< Default >".into() } else { name.into() }
}

fn label_width(label: &str) -> usize {
    mc_text::display_width(&mc_text::strip_hotkey(label))
}

impl Item {
    /// Підпис ліворуч від поля чи кнопки.
    fn side_label(&self) -> Option<&'static str> {
        match self {
            Item::Field(label, _) | Item::Pick { label, .. } => Some(label),
            _ => None,
        }
    }

    fn rows(&self) -> usize {
        match self {
            Item::Radio(items, _) => items.len(),
            _ => 1,
        }
    }
}

impl Group {
    /// Ширина колонки підписів: поля групи стоять рівно.
    fn labels(&self) -> usize {
        self.items.iter().filter_map(Item::side_label).map(label_width).max().unwrap_or(0)
    }

    fn rows(&self) -> usize {
        self.items.iter().map(Item::rows).sum::<usize>() + if self.title.is_empty() { 0 } else { 2 }
    }

    /// Знакомісця, які бере рамка: лінії й поля по боках.
    fn frame(&self) -> usize {
        if self.title.is_empty() { 0 } else { 4 }
    }
}

pub(crate) struct OptionsDialog {
    form: Form,
    options: Vec<conf::Opt>,
    /// Налаштування, з якими діалог відкрито, і чернетка людини.
    before: Config,
    draft: Config,
    inputs: Vec<(WidgetId, Input)>,
    /// Розмір поля панелей — для розмірів поділу.
    area: (usize, usize),
    apply: bool,
}

impl OptionsDialog {
    fn new(kind: OptionsBox, config: &Config, area: (usize, usize)) -> Self {
        let mut dialog = Self {
            form: form(kind),
            options: conf::options(form(kind).file),
            before: config.clone(),
            draft: config.clone(),
            inputs: Vec::new(),
            area,
            apply: false,
        };
        let mut inputs = Vec::new();
        let mut id = 0;
        for group in dialog.form.columns.iter().flatten() {
            for item in &group.items {
                if let Item::Field(_, key) = item {
                    inputs.push((id, Input::new(dialog.value(*key), dialog.field_width(group, *key))));
                }
                id += 1;
            }
        }
        dialog.inputs = inputs;
        dialog
    }

    /// Рядки форми з номерами віджетів — у порядку обходу.
    fn items(&self) -> impl Iterator<Item = (WidgetId, &Item)> {
        self.form.columns.iter().flatten().flat_map(|group| &group.items).enumerate()
    }

    fn item(&self, id: WidgetId) -> Option<&Item> {
        self.items().find(|(item, _)| *item == id).map(|(_, item)| item)
    }

    fn option(&self, (section, key): Key) -> &conf::Opt {
        self.options.iter().find(|opt| opt.section == section && opt.key == key).expect("опції форм — з конф-файлів (тест)")
    }

    /// Значення опції в чернетці, як у файлі.
    fn value(&self, key: Key) -> String {
        self.option(key).text(&self.draft)
    }

    /// Значення `text` — у чернетку; `Err` — що очікувалось.
    fn set(&mut self, key: Key, text: &str) -> Result<(), String> {
        let opt = self.option(key);
        let (value, set) = (opt.parse(text)?, opt.set);
        set(&mut self.draft, value);
        Ok(())
    }

    fn checked(&self, key: Key) -> bool {
        (self.option(key).get)(&self.draft) == conf::Value::Bool(true)
    }

    /// Поле групи `Panel split`, що каже про рівний поділ у цьому напрямку.
    fn equal_key(&self) -> Key {
        (P, if self.draft.layout.vertical_split { "equal_width" } else { "equal_height" })
    }

    /// Розміри першої й другої панелі за чернеткою.
    fn split_sizes(&self) -> (usize, usize) {
        let (cols, lines) = self.area;
        let size = |side| {
            let (_, _, width, height) = crate::navigation::panel_rect_for(&self.draft.layout, false, side, cols, lines);
            if self.draft.layout.vertical_split { width } else { height }
        };
        (size(Side::Left), size(Side::Right))
    }

    fn set_first_size(&mut self, size: usize) {
        let layout = &mut self.draft.layout;
        if layout.vertical_split {
            layout.left_panel_size = size;
        } else {
            layout.top_panel_size = size;
        }
    }

    /// Тема й тіні видно одразу (`appearance_box_callback`, `sel_skin_button`).
    fn preview(&self, key: Key, cx: &mut DialogCx) {
        if key == SKIN || key == SHADOWS {
            let (theme, shadows) = (self.draft.appearance.theme.clone(), self.draft.appearance.shadows);
            cx.after(move |shell, _, cx| shell.apply_theme(&theme, shadows, cx));
        }
    }

    /// Список значень кнопки `id` — діалогом поверх.
    fn pick(&self, id: WidgetId, cx: &mut DialogCx) {
        let Some(Item::Pick { title, names, key, .. }) = self.item(id) else { return };
        let (title, key, names) = (*title, *key, names());
        let current = self.value(key);
        let selected = names.iter().position(|name| *name == current).unwrap_or(0);
        let labels: Vec<String> = names.iter().map(|name| name_label(key, name)).collect();
        let (ticket, rows) = (cx.ticket, names.len().clamp(1, LIST_ROWS));
        cx.after(move |shell, _, cx| {
            let list = crate::chooser::ChooserDialog::new(title, labels, move |shell, end, window, cx| {
                let crate::chooser::ChooserEnd::Chosen(index) = end else { return };
                shell.with_dialog(ticket, window, cx, move |dialog, dcx| {
                    if let Some(dialog) = dialog.as_any_mut().downcast_mut::<OptionsDialog>()
                        && let Some(name) = names.get(index)
                        && dialog.set(key, name).is_ok()
                    {
                        dialog.preview(key, dcx);
                    }
                    DialogKey::Taken
                });
            });
            shell.modals.show(list.selected(selected).window(rows, LIST_COLS).boxed());
            cx.notify();
        });
    }

    /// Набране в полях — у чернетку; `Err` — поле й що в ньому не так, тими
    /// самими словами, що й про рядок файла.
    fn take_fields(&mut self) -> Result<(), (WidgetId, String)> {
        let fields: Vec<(WidgetId, &'static str, Key)> = self
            .items()
            .filter_map(|(id, item)| match item {
                Item::Field(label, key) => Some((id, *label, *key)),
                _ => None,
            })
            .collect();
        for (id, label, key) in fields {
            let text = self.inputs.iter().find(|(field, _)| *field == id).map(|(_, input)| input.value().trim().to_string()).unwrap_or_default();
            // Не чіпали — лишається як є.
            if text == self.value(key) {
                continue;
            }
            if let Err(expected) = self.set(key, &text) {
                return Err((id, format!("{} expected {expected}, got '{text}'", mc_text::strip_hotkey(label))));
            }
        }
        Ok(())
    }

    /// Змінені людиною опції — у `config`: решта його за цей час могла
    /// змінитись із файла.
    fn apply_to(&self, config: &mut Config) {
        for opt in &self.options {
            let value = (opt.get)(&self.draft);
            if value != (opt.get)(&self.before) {
                (opt.set)(config, value);
            }
        }
    }

    /// Ширина колонки (`quick_dialog`): за найширшим рядком, а діалог — не
    /// вужчий, ніж у MC.
    fn column(&self) -> usize {
        let count = self.form.columns.len();
        let widest = self
            .form
            .columns
            .iter()
            .flatten()
            .flat_map(|group| {
                let labels = group.labels();
                group.items.iter().map(move |item| {
                    let width = match item {
                        Item::Check(label, _) => 4 + label_width(label),
                        Item::Radio(items, _) => 4 + items.iter().map(|(label, _)| label_width(label)).max().unwrap_or(0),
                        Item::Field(..) | Item::Pick { .. } => labels + 1 + TEXT,
                        Item::EqualSplit | Item::SplitSizes => SIZES,
                    };
                    width + group.frame()
                })
            })
            .max()
            .unwrap_or(0);
        widest.max((self.form.cols.saturating_sub(6 + count - 1)) / count)
    }

    /// Місце праворуч від підпису в групі `group`.
    fn beside(&self, group: &Group) -> usize {
        self.column().saturating_sub(group.frame() + group.labels() + 1)
    }

    /// Ширина поля: число — вузьке, текст — до краю групи.
    fn field_width(&self, group: &Group, key: Key) -> usize {
        if matches!(self.option(key).kind, conf::Kind::Int { .. }) { NUMBER } else { self.beside(group) }
    }

    /// Рядки одного `item` групи `group`.
    fn item_rows(&self, id: WidgetId, item: &Item, group: &Group, rcx: &RenderCx, theme: &Theme) -> Vec<AnyElement> {
        let m = rcx.metrics();
        let beside = |label: &str, control: AnyElement| {
            let tail = " ".repeat((group.labels() + 1).saturating_sub(label_width(label)));
            div().flex().child(mc_widget::hotkey_text("", label, &tail, theme.dialog, theme.dialog_hotkey, m)).child(control).into_any_element()
        };
        match item {
            Item::Check(_, key) => vec![rcx.checkbox(id, self.checked(*key), theme)],
            Item::EqualSplit => vec![rcx.checkbox(id, self.checked(self.equal_key()), theme)],
            Item::Radio(items, _) => {
                let width = 4 + items.iter().map(|(label, _)| label_width(label)).max().unwrap_or(0);
                (0..items.len()).map(|item| rcx.radio_item(id, item, width, theme)).collect()
            }
            Item::Field(label, key) => {
                let Some((_, input)) = self.inputs.iter().find(|(field, _)| *field == id) else { return Vec::new() };
                vec![beside(label, rcx.field(id, input, self.field_width(group, *key), theme))]
            }
            Item::Pick { label, .. } => vec![beside(label, rcx.button(id, theme))],
            Item::SplitSizes => {
                let (first, second) = self.split_sizes();
                let style = if self.checked(self.equal_key()) { theme.disabled } else { theme.dialog };
                vec![
                    div()
                        .flex()
                        .child(rcx.text(format!("{first:03}"), style, None))
                        .child(rcx.narrow_button(LESS, theme))
                        .child(rcx.text(" = ".into(), style, None))
                        .child(rcx.narrow_button(MORE, theme))
                        .child(rcx.text(format!("{second:03}"), style, None))
                        .into_any_element(),
                ]
            }
        }
    }
}

impl Dialog for OptionsDialog {
    fn context(&self) -> &'static str {
        "quick"
    }

    fn widgets(&self) -> Vec<Widget> {
        let mut widgets = Vec::new();
        let mut id = 0;
        for group in self.form.columns.iter().flatten() {
            let name_width = self.beside(group).saturating_sub(4);
            for item in &group.items {
                match item {
                    Item::Check(label, _) => widgets.push(Widget::check(id, *label)),
                    Item::EqualSplit => widgets.push(Widget::check(id, "&Equal split")),
                    Item::Radio(items, key) => {
                        let value = self.value(*key);
                        let selected = items.iter().position(|(_, name)| *name == value).unwrap_or(0);
                        widgets.push(Widget::radio(id, items.iter().map(|(label, _)| *label), selected));
                    }
                    Item::Field(label, _) => widgets.push(Widget::labeled_field(id, *label)),
                    Item::Pick { key, .. } => {
                        let name = name_label(*key, &self.value(*key));
                        widgets.push(Widget::button(id, pad_right(&mc_text::truncate_middle(&name, name_width), name_width)).stays());
                    }
                    Item::SplitSizes => {
                        let split = !self.checked(self.equal_key());
                        widgets.extend([
                            Widget::button(LESS, "&<").stays().enabled(split),
                            Widget::button(MORE, "&>").stays().enabled(split),
                        ]);
                    }
                }
                id += 1;
            }
        }
        widgets.extend([Widget::button(OK, "&OK").default(), Widget::button(CANCEL, "&Cancel").cancel()]);
        widgets
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        self.inputs.iter_mut().find(|(field, _)| *field == id).map(|(_, input)| input)
    }

    fn toggled(&mut self, id: WidgetId, cx: &mut DialogCx) {
        let key = match self.item(id) {
            Some(Item::Check(_, key)) => *key,
            Some(Item::EqualSplit) => {
                // Без рівності поділ починається з того, що є зараз.
                self.set_first_size(self.split_sizes().0);
                self.equal_key()
            }
            _ => return,
        };
        let value = conf::Value::Bool(!self.checked(key));
        let set = self.option(key).set;
        set(&mut self.draft, value);
        self.preview(key, cx);
    }

    fn chosen(&mut self, id: WidgetId, item: usize, _: &mut DialogCx) {
        if let Some(Item::Radio(items, key)) = self.item(id)
            && let (key, Some((_, value))) = (*key, items.get(item))
        {
            // Значення — з опису форми, його звіряє тест.
            self.set(key, value).ok();
        }
    }

    fn pressed(&mut self, id: WidgetId, cx: &mut DialogCx) -> DialogKey {
        match id {
            LESS | MORE => {
                let step = if id == MORE { 1 } else { -1 };
                self.set_first_size(self.split_sizes().0.saturating_add_signed(step));
                // Не далі, ніж дозволяє вікно (`check_split`).
                self.set_first_size(self.split_sizes().0);
            }
            OK => match self.take_fields() {
                Ok(()) => self.apply = true,
                Err((field, text)) => {
                    let ticket = cx.ticket;
                    cx.after(move |shell, window, cx| {
                        shell.with_dialog(ticket, window, cx, |_, dcx| {
                            dcx.set_focus(field);
                            DialogKey::Taken
                        });
                        shell.modals.show(crate::messages::error(text));
                    });
                    return DialogKey::Taken;
                }
            },
            CANCEL => {}
            id => self.pick(id, cx),
        }
        DialogKey::Pass
    }

    /// Розкладка `quick_dialog`: групи колонками, остання група коротшої
    /// колонки — до низу довшої.
    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let column = self.column();
        let count = self.form.columns.len();
        let width = column * count + count - 1;
        let heights: Vec<usize> = self.form.columns.iter().map(|groups| groups.iter().map(Group::rows).sum()).collect();
        let tallest = heights.iter().copied().max().unwrap_or(0);
        let mut id = 0;
        let mut columns = div().flex();
        for (index, groups) in self.form.columns.iter().enumerate() {
            let mut stack = div().flex().flex_col().flex_none();
            for (place, group) in groups.iter().enumerate() {
                let mut body = div().flex().flex_col();
                for item in &group.items {
                    for row in self.item_rows(id, item, group, rcx, &theme) {
                        let indent = if group.title.is_empty() { px(0.) } else { m.cell_width };
                        body = body.child(div().flex().h(m.line_height).child(div().flex_none().w(indent)).child(row));
                    }
                    id += 1;
                }
                if place + 1 == groups.len() {
                    body = body.child(div().h(m.line_height * (tallest - heights[index]) as f32));
                }
                let body = body.into_any_element();
                stack = stack.child(if group.title.is_empty() { body } else { mc_widget::groupbox(group.title, column, theme.dialog, theme.dialog_title, m, body) });
            }
            if index > 0 {
                columns = columns.child(div().flex_none().w(m.cell_width));
            }
            columns = columns.child(stack);
        }
        let body = div()
            .flex()
            .flex_col()
            .child(columns)
            .child(separator(width, theme.dialog, m))
            .child(rcx.button_row(&[OK, CANCEL], width, &theme))
            .into_any_element();
        DialogView::new(self.form.title, width, body)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        if end == DialogEnd::Done && self.apply {
            shell.conf_update(|config| self.apply_to(config), cx);
        } else if self.draft.appearance != self.before.appearance {
            // Показана тема — назад (`skin_apply (NULL)`).
            let appearance = &shell.conf.config().appearance;
            let (theme, shadows) = (appearance.theme.clone(), appearance.shadows);
            shell.apply_theme(&theme, shadows, cx);
        }
    }

    crate::dialog::dialog_any!();
}

impl McShell {
    fn open_options(&mut self, kind: OptionsBox, window: &Window, cx: &mut Context<Self>) {
        let area = (self.window_columns(window), self.code_screen_height(window));
        let dialog = OptionsDialog::new(kind, self.conf.config(), area);
        self.show_dialog(dialog);
        cx.notify();
    }

    pub(crate) fn options_config(&mut self, _: &OptionsConfig, window: &mut Window, cx: &mut Context<Self>) {
        self.open_options(OptionsBox::Config, window, cx);
    }

    pub(crate) fn options_layout(&mut self, _: &OptionsLayout, window: &mut Window, cx: &mut Context<Self>) {
        self.open_options(OptionsBox::Layout, window, cx);
    }

    pub(crate) fn options_panel(&mut self, _: &OptionsPanel, window: &mut Window, cx: &mut Context<Self>) {
        self.open_options(OptionsBox::Panel, window, cx);
    }

    pub(crate) fn options_confirm(&mut self, _: &OptionsConfirm, window: &mut Window, cx: &mut Context<Self>) {
        self.open_options(OptionsBox::Confirm, window, cx);
    }

    pub(crate) fn options_appearance(&mut self, _: &OptionsAppearance, window: &mut Window, cx: &mut Context<Self>) {
        self.open_options(OptionsBox::Appearance, window, cx);
    }

    pub(crate) fn options_editor(&mut self, _: &OptionsEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.open_options(OptionsBox::Editor, window, cx);
    }

    pub(crate) fn options_save_mode(&mut self, _: &OptionsSaveMode, window: &mut Window, cx: &mut Context<Self>) {
        self.open_options(OptionsBox::SaveMode, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [OptionsBox; 7] = [
        OptionsBox::Config,
        OptionsBox::Layout,
        OptionsBox::Panel,
        OptionsBox::Confirm,
        OptionsBox::Appearance,
        OptionsBox::Editor,
        OptionsBox::SaveMode,
    ];

    fn dialog(kind: OptionsBox) -> OptionsDialog {
        OptionsDialog::new(kind, &Config::default(), (120, 40))
    }

    fn keys(kind: OptionsBox) -> Vec<Key> {
        form(kind)
            .columns
            .iter()
            .flatten()
            .flat_map(|group| &group.items)
            .flat_map(|item| match item {
                Item::Check(_, key) | Item::Radio(_, key) | Item::Field(_, key) | Item::Pick { key, .. } => vec![*key],
                Item::EqualSplit => vec![(P, "equal_width"), (P, "equal_height")],
                Item::SplitSizes => vec![(P, "left_panel_width"), (P, "top_panel_height")],
            })
            .collect()
    }

    /// Кожна опція файлів меню Options є в діалозі, і рівно раз; кожен рядок
    /// форми називає справжню опцію.
    #[test]
    fn діалоги_мають_усі_опції_файлів() {
        for file in ALL.map(|kind| form(kind).file) {
            let mut shown: Vec<Key> = ALL.into_iter().filter(|kind| form(*kind).file == file).flat_map(keys).collect();
            let mut known: Vec<Key> = conf::options(file).iter().map(|opt| (opt.section, opt.key)).collect();
            shown.sort_unstable();
            known.sort_unstable();
            assert_eq!(shown, known, "{file}");
        }
    }

    #[test]
    fn значення_радіо_читаються() {
        for kind in ALL {
            let mut dialog = dialog(kind);
            let radios: Vec<(Key, &'static str)> = form(kind)
                .columns
                .iter()
                .flatten()
                .flat_map(|group| &group.items)
                .flat_map(|item| match item {
                    Item::Radio(items, key) => items.iter().map(|(_, value)| (*key, *value)).collect(),
                    _ => Vec::new(),
                })
                .collect();
            for (key, value) in radios {
                assert_eq!(dialog.set(key, value), Ok(()));
                assert_eq!(dialog.value(key), value);
            }
        }
    }

    #[test]
    fn гарячі_літери_не_збігаються() {
        for kind in ALL {
            let mut seen = Vec::new();
            for widget in dialog(kind).widgets() {
                let labels = match &widget.kind {
                    crate::dialog_base::WidgetKind::Radio { items, .. } => items.clone(),
                    _ => vec![widget.label.clone()],
                };
                for label in labels {
                    let Some((_, after)) = label.split_once('&') else { continue };
                    if label.as_ref() == "&Cancel" {
                        continue;
                    }
                    let letter = after.chars().next().map(|c| c.to_ascii_lowercase());
                    assert!(!seen.contains(&letter), "{kind:?}: {label}");
                    seen.push(letter);
                }
            }
        }
    }

    /// Погане число лишає чернетку, як є, і каже словами файла; добре —
    /// переноситься, а опції, яких людина не міняла, у налаштуваннях лишаються
    /// такими, якими стали за цей час.
    #[test]
    fn поля_перевіряються_описом_опції() {
        let mut dialog = dialog(OptionsBox::Editor);
        let (id, _) = dialog.items().find(|(_, item)| matches!(item, Item::Field(_, (_, "word_wrap_line_length")))).unwrap();
        dialog.field(id).unwrap().set_value("1");
        let (field, text) = dialog.take_fields().unwrap_err();
        assert_eq!((field, text.as_str()), (id, "Word wrap line length: expected a number 2..1000, got '1'"));
        dialog.field(id).unwrap().set_value("100");
        assert_eq!(dialog.take_fields(), Ok(()));
        let mut config = Config::default();
        config.editor.wrap = !config.editor.wrap;
        let wrap = config.editor.wrap;
        dialog.apply_to(&mut config);
        assert_eq!((config.editor.word_wrap_line_length, config.editor.wrap), (100, wrap));
    }

    #[test]
    fn розміри_поділу() {
        let mut dialog = dialog(OptionsBox::Layout);
        dialog.draft.layout.vertical_split = true;
        dialog.draft.layout.vertical_equal = false;
        dialog.set_first_size(70);
        assert_eq!(dialog.split_sizes(), (70, 50));
        dialog.draft.layout.vertical_equal = true;
        assert_eq!(dialog.split_sizes(), (60, 60));
        assert!(dialog.widgets().iter().filter(|widget| matches!(widget.id, LESS | MORE)).all(|widget| !widget.enabled));
    }
}
