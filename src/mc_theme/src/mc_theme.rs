//! Палітра і тема (§5 специфікації).
//!
//! Формат теми наш власний; сумісності зі скінами MC немає і не планується.
//! Критерій один — на екрані має читатися як MC (G2).

pub mod colors;
pub mod markdown;
pub mod radix;

use gpui::{Hsla, rgb};

/// Шістнадцять іменованих кольорів у порядку ANSI (V-4.3).
///
/// MC кольорів не обирає — він їх називає, а який саме відтінок стоїть за
/// іменем «blue», вирішує палітра термінала. Тому палітра тут окремий об'єкт:
/// зміна палітри міняє весь вигляд, не чіпаючи розкладки кольорів по елементах.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub black: Hsla,
    pub red: Hsla,
    pub green: Hsla,
    pub brown: Hsla,
    pub blue: Hsla,
    pub magenta: Hsla,
    pub cyan: Hsla,
    pub lightgray: Hsla,
    pub gray: Hsla,
    pub brightred: Hsla,
    pub brightgreen: Hsla,
    pub yellow: Hsla,
    pub brightblue: Hsla,
    pub brightmagenta: Hsla,
    pub brightcyan: Hsla,
    pub white: Hsla,
    /// Колір тексту й тла самого термінала — те, що MC називає `default`.
    /// Командний рядок у MC фарбується саме ним, тому в GNOME Terminal він
    /// чорний по білому, а в DOS був світло-сірий по чорному.
    pub default_fg: Hsla,
    pub default_bg: Hsla,
}

impl Default for Palette {
    fn default() -> Self {
        Self::gnome()
    }
}

impl Palette {
    /// Стандартна палітра GNOME Terminal — те, як MC виглядає в ньому.
    /// Значення зняті піксель у піксель зі знімка `doc/gnome-terminal-colors.png`
    /// (`script/terminal-colors.sh`).
    pub fn gnome() -> Self {
        Self::from_table(&colors::GNOME)
    }

    /// Класична палітра IBM VGA — те, як MC виглядав у DOS.
    pub fn vga() -> Self {
        Self::from_table(&colors::VGA)
    }

    /// Палітра з таблиці `colors`: 16 ANSI, текст і тло термінала.
    fn from_table(table: &[u32; 18]) -> Self {
        let ansi: [u32; 16] = std::array::from_fn(|i| table[i]);
        Self {
            default_fg: rgb(table[16]).into(),
            default_bg: rgb(table[17]).into(),
            ..Self::from_ansi(ansi)
        }
    }

    /// Палітра за іменем; невідоме ім'я дає `None`.
    pub fn by_theme_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "gnome" => Some(Self::gnome()),
            "vga" | "dos" => Some(Self::vga()),
            _ => None,
        }
    }

    fn from_ansi(values: [u32; 16]) -> Self {
        let c = |index: usize| rgb(values[index]).into();
        Self {
            black: c(0),
            red: c(1),
            green: c(2),
            brown: c(3),
            blue: c(4),
            magenta: c(5),
            cyan: c(6),
            lightgray: c(7),
            gray: c(8),
            brightred: c(9),
            brightgreen: c(10),
            yellow: c(11),
            brightblue: c(12),
            brightmagenta: c(13),
            brightcyan: c(14),
            white: c(15),
            default_fg: c(7),
            default_bg: c(0),
        }
    }

    /// Шістнадцять базових у порядку ANSI — для термінала і 256-палітри.
    pub fn ansi(&self) -> [Hsla; 16] {
        [
            self.black,
            self.red,
            self.green,
            self.brown,
            self.blue,
            self.magenta,
            self.cyan,
            self.lightgray,
            self.gray,
            self.brightred,
            self.brightgreen,
            self.yellow,
            self.brightblue,
            self.brightmagenta,
            self.brightcyan,
            self.white,
        ]
    }

    /// Колір за іменем MC (V-4.3).
    pub fn by_name(&self, name: &str) -> Option<Hsla> {
        Some(match name {
            "black" => self.black,
            "blue" => self.blue,
            "green" => self.green,
            "cyan" => self.cyan,
            "red" => self.red,
            "magenta" => self.magenta,
            "brown" => self.brown,
            "lightgray" | "lightgrey" => self.lightgray,
            "gray" | "grey" => self.gray,
            "brightblue" => self.brightblue,
            "brightgreen" => self.brightgreen,
            "brightcyan" => self.brightcyan,
            "brightred" => self.brightred,
            "brightmagenta" => self.brightmagenta,
            "yellow" => self.yellow,
            "white" => self.white,
            _ => return None,
        })
    }

    /// 256-колірна палітра: 16 базових, 216 кубів, 24 відтінки сірого.
    pub fn indexed(&self, index: u16) -> Hsla {
        if index < 16 {
            return self.ansi()[index as usize];
        }
        let component = |v: u32| if v == 0 { 0u32 } else { 55 + v * 40 };
        let value = (index.min(255) - 16) as u32;
        let (r, g, b) = if value < 216 {
            (
                component(value / 36),
                component((value / 6) % 6),
                component(value % 6),
            )
        } else {
            let grey = 8 + (value - 216) * 10;
            (grey, grey, grey)
        };
        rgb((r << 16) | (g << 8) | b).into()
    }
}

/// Пара «передній план / фон».
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub fg: Hsla,
    pub bg: Hsla,
}

impl Style {
    pub const fn new(fg: Hsla, bg: Hsla) -> Self {
        Self { fg, bg }
    }
}

/// Шістнадцять груп підсвітки за типом файлу (F-1.22, I-5.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileGroup {
    Directory,
    Executable,
    Symlink,
    StaleLink,
    Device,
    Special,
    Core,
    Temp,
    Archive,
    Doc,
    Source,
    Media,
    Graph,
    Database,
    Hardlink,
    Normal,
}

impl FileGroup {
    /// Група за іменем секції `filehighlight.ini`: колір у скіні MC береться
    /// за тим самим іменем (`mc_skin_color_get ("filehighlight", group)`).
    /// Невідома секція — колір панелі.
    pub fn from_name(name: &str) -> Self {
        use FileGroup::*;
        match name {
            "directory" => Directory,
            "executable" => Executable,
            "symlink" => Symlink,
            "stalelink" => StaleLink,
            "device" => Device,
            "special" => Special,
            "core" => Core,
            "temp" => Temp,
            "archive" => Archive,
            "doc" => Doc,
            "source" => Source,
            "media" => Media,
            "graph" => Graph,
            "database" => Database,
            "hardlink" => Hardlink,
            _ => Normal,
        }
    }
}

/// Тема: еталонна палітра `default` із §8.5 PRD.
#[derive(Clone, Debug)]
pub struct Theme {
    /// Шістнадцять базових кольорів, з яких зібрані всі стилі нижче.
    pub palette: Palette,
    /// Кольори груп файлів із секції `[filehighlight]` теми (I-5.2); `None` —
    /// колір за замовчуванням (codeReview261006 WGF #99).
    pub file_colors: [Option<Hsla>; 16],
    pub panel: Style,
    pub cursor: Style,
    pub marked: Style,
    pub marked_cursor: Style,
    /// Виділення в редакторі (`editor.editmarked` у скіні MC).
    pub editor_marked: Style,
    /// Відтінок виділення Sht (PRIMARY, I-4.17): його тло підмішується до
    /// інверсії клітинок, щоб відрізнити від протягнутого без Sht
    /// (`core.primarysel`, свій елемент ZMC; береться лише тло).
    pub primary_selection: Style,
    pub panel_title: Style,
    pub panel_title_inactive: Style,
    pub border: Style,
    /// Заголовки колонок панелі (`header` у скіні MC).
    pub header: Style,
    /// Інверсія: шлях активної панелі в рамці (`reverse` у скіні MC).
    pub reverse: Style,
    pub status_bar: Style,
    pub dialog: Style,
    pub dialog_focus: Style,
    pub dialog_hotkey: Style,
    /// Гаряча літера у віджеті з фокусом (`dialog.dhotfocus`).
    pub dialog_hotkey_focus: Style,
    /// Заголовок діалогу на верхньому штриху рамки (`dtitle` у скіні MC).
    pub dialog_title: Style,
    /// Заголовок діалогу помилки (`errdtitle`).
    pub error_title: Style,
    /// Тінь діалогу (`shadow`): жорсткий темний прямокутник, не розмиття;
    /// непрозорий колір малюється напівпрозорим (`mc_widget::shadow_fill`).
    pub shadow: Style,
    pub error: Style,
    pub menubar: Style,
    pub menubar_selected: Style,
    /// Гаряча літера пункту меню (`menu.menuhot`) і вибраного (`menuhotsel`).
    pub menu_hot: Style,
    pub menu_hot_selected: Style,
    /// Рамка випадного меню (`menu.menuframe`).
    pub menu_frame: Style,
    pub input: Style,
    /// Поле, якого ще не чіпали (`core.inputunchanged`).
    pub input_unchanged: Style,
    /// Недоступний віджет (`core.disabled`).
    pub disabled: Style,
    /// Виділений рядок списку у фокусі (`dialog.dselfocus`).
    pub listbox_focus: Style,
    /// Командний рядок. У MC це `default;default`, тобто кольори самого
    /// термінала; ми беремо їх із палітри, а не з чужого налаштування.
    pub commandline: Style,
    /// Заповнена частина шкали прогресу (`core.gauge` у скіні MC).
    pub gauge: Style,
    /// Переглядач різниць (`[diffviewer]` скіна): рядок лише з одного боку,
    /// змінений рядок, змінені в ньому знаки, заповнювач зміни і вилучення.
    pub diff_added: Style,
    pub diff_changed_line: Style,
    pub diff_changed_new: Style,
    pub diff_changed: Style,
    pub diff_removed: Style,
    /// Списки-вікна (`[popupmenu]` скіна): тло, вибраний, заголовок, рамка.
    pub popup: Style,
    pub popup_selected: Style,
    pub popup_title: Style,
    pub popup_frame: Style,
    /// Переглядач у режимі Format (`[viewer]` скіна): жирний, підкреслений,
    /// жирний підкреслений із послідовностей nroff.
    pub viewer_bold: Style,
    pub viewer_underline: Style,
    pub viewer_bold_underline: Style,
    /// Закладка редактора й закладка «Find all» (`editor.bookmark`,
    /// `editor.bookmarkfound`).
    pub editor_bookmark: Style,
    pub editor_bookmark_found: Style,
    /// Те саме слово всюди на екрані, поки тримають Alt (`editor.sameword`,
    /// свій елемент ZMC).
    pub editor_same_word: Style,
}

/// Кольори закладок редактора для рядкової підсвітки Zed: вона бере колір
/// функцією від `App`, тож тема кладе їх сюди (`apply_to_zed`).
#[derive(Clone, Copy)]
pub struct BookmarkColors {
    pub user: Style,
    pub found: Style,
}

impl gpui::Global for BookmarkColors {}

impl Default for Theme {
    fn default() -> Self {
        Self::mc_default()
    }
}

impl Theme {
    /// I-5.10: розкладка кольорів по елементах — дослівно таблиця §8.5 PRD.
    /// Самі відтінки бере палітра.
    pub fn from_palette(p: Palette) -> Self {
        Self {
            palette: p,
            file_colors: [None; 16],
            panel: Style::new(p.lightgray, p.blue),
            cursor: Style::new(p.black, p.cyan),
            marked: Style::new(p.yellow, p.blue),
            marked_cursor: Style::new(p.yellow, p.cyan),
            editor_marked: Style::new(p.black, p.cyan),
            primary_selection: Style::new(p.black, p.magenta),
            panel_title: Style::new(p.yellow, p.blue),
            panel_title_inactive: Style::new(p.lightgray, p.blue),
            border: Style::new(p.lightgray, p.blue),
            header: Style::new(p.yellow, p.blue),
            reverse: Style::new(p.black, p.lightgray),
            status_bar: Style::new(p.black, p.cyan),
            dialog: Style::new(p.black, p.lightgray),
            dialog_focus: Style::new(p.black, p.cyan),
            dialog_hotkey: Style::new(p.blue, p.lightgray),
            dialog_hotkey_focus: Style::new(p.blue, p.cyan),
            dialog_title: Style::new(p.blue, p.lightgray),
            error_title: Style::new(p.yellow, p.red),
            shadow: Style::new(p.gray, p.black),
            error: Style::new(p.white, p.red),
            menubar: Style::new(p.white, p.cyan),
            menubar_selected: Style::new(p.white, p.black),
            menu_hot: Style::new(p.yellow, p.cyan),
            menu_hot_selected: Style::new(p.yellow, p.black),
            menu_frame: Style::new(p.white, p.cyan),
            input: Style::new(p.black, p.cyan),
            disabled: Style::new(p.gray, p.lightgray),
            input_unchanged: Style::new(p.gray, p.cyan),
            listbox_focus: Style::new(p.blue, p.cyan),
            gauge: Style::new(p.white, p.black),
            diff_added: Style::new(p.white, p.green),
            diff_changed_line: Style::new(p.blue, p.cyan),
            diff_changed_new: Style::new(p.red, p.cyan),
            diff_changed: Style::new(p.white, p.cyan),
            diff_removed: Style::new(p.white, p.red),
            popup: Style::new(p.white, p.cyan),
            popup_selected: Style::new(p.yellow, p.black),
            popup_title: Style::new(p.yellow, p.cyan),
            popup_frame: Style::new(p.white, p.cyan),
            viewer_bold: Style::new(p.yellow, p.blue),
            viewer_underline: Style::new(p.brightred, p.blue),
            viewer_bold_underline: Style::new(p.yellow, p.blue),
            editor_bookmark: Style::new(p.white, p.red),
            editor_bookmark_found: Style::new(p.black, p.green),
            editor_same_word: Style::new(p.white, p.gray),
            commandline: Style::new(p.default_fg, p.default_bg),
        }
    }

    /// Тема за замовчуванням: палітра GNOME Terminal, у якому MC і знімався.
    pub fn mc_default() -> Self {
        Self::from_palette(Palette::gnome())
    }

    /// Класичний DOS-вигляд.
    pub fn vga() -> Self {
        Self::from_palette(Palette::vga())
    }

    /// Та сама тема, але діалогові кольори замінені на кольори помилки
    /// (секція `[error]` у скіні MC). Віджети діалогу беруть колір із теми,
    /// тож підміни теми досить, щоб червоним став увесь діалог, а не лише
    /// його тло.
    pub fn for_error(&self) -> Self {
        let p = &self.palette;
        Self {
            dialog: self.error,
            dialog_focus: Style::new(p.black, p.lightgray),
            dialog_hotkey: Style::new(p.yellow, p.red),
            dialog_hotkey_focus: Style::new(p.yellow, p.lightgray),
            dialog_title: self.error_title,
            input: Style::new(p.black, p.lightgray),
            ..self.clone()
        }
    }

    /// Колір імені файлу за групою (§8.5 PRD, «Підсвітка типів файлів»).
    pub fn file_color(&self, group: FileGroup) -> Hsla {
        use FileGroup::*;
        if let Some(color) = self.file_colors[group as usize] {
            return color;
        }
        let p = &self.palette;
        match group {
            Directory => p.white,
            Executable => p.brightgreen,
            Symlink => p.lightgray,
            StaleLink => p.brightred,
            Device => p.brightmagenta,
            Special => p.black,
            Core => p.red,
            Temp => p.gray,
            Archive => p.brightmagenta,
            Doc => p.brown,
            Source => p.cyan,
            Media => p.green,
            Graph => p.brightcyan,
            Database => p.brightred,
            Hardlink => p.lightgray,
            Normal => self.panel.fg,
        }
    }
}

/// Розбирає колір (V-4.3, V-4.4, V-4.5). Три форми: іменований MC,
/// індекс 256-палітри `colorN`, truecolor `#RRGGBB` або `rgb:RRGGBB`.
pub fn parse_color(palette: &Palette, text: &str) -> Option<Hsla> {
    let text = text.trim().to_ascii_lowercase();
    if let Some(hex) = text
        .strip_prefix('#')
        .or_else(|| text.strip_prefix("rgb:"))
    {
        let value = u32::from_str_radix(hex, 16).ok()?;
        if hex.len() != 6 {
            return None;
        }
        return Some(rgb(value).into());
    }
    // `color16…color255` (I-5.6): номер понад 255 — невідомий колір, а не
    // мовчки `color255` (R-76).
    if let Some(index) = text.strip_prefix("color") {
        let index: u16 = index.parse().ok()?;
        return (index <= 255).then(|| palette.indexed(index));
    }
    // `default` кольору не дає: його бере елемент зі свого стилю (I-5.7).
    palette.by_name(&text)
}

/// Чи частина стилю — правильна: порожня, `default` (колір елемента за
/// замовчуванням, I-5.7, R-75) чи колір.
fn color_ok(palette: &Palette, part: &str) -> bool {
    let part = part.trim();
    part.is_empty() || part.eq_ignore_ascii_case("default") || parse_color(palette, part).is_some()
}

/// Розбирає пару `передній;фон[;атрибути]` (V-4.2). Порожня або невідома
/// частина бере колір із `fallback`.
pub fn parse_style(palette: &Palette, text: &str, fallback: Style) -> Style {
    let mut parts = text.split(';');
    let fg = parts
        .next()
        .and_then(|part| parse_color(palette, part))
        .unwrap_or(fallback.fg);
    let bg = parts
        .next()
        .and_then(|part| parse_color(palette, part))
        .unwrap_or(fallback.bg);
    Style::new(fg, bg)
}

impl Theme {
    /// Читає тему з TOML (V-4.1). Невідомий елемент — попередження і дефолт,
    /// а не падіння (N-2.4).
    pub fn from_toml(text: &str) -> Self {
        Self::from_toml_checked(text).0
    }

    /// `from_toml` і що в темі не так — людині: тема з помилкою інакше
    /// мовчки ставала б типовою (codeReview260927 WGF #84).
    pub fn from_toml_checked(text: &str) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let parsed: toml::Value = match text.parse() {
            Ok(value) => value,
            Err(err) => {
                log::warn!("тема: {err}");
                return (Theme::mc_default(), vec![format!("cannot read the skin: {err}")]);
            }
        };
        let Some(table) = parsed.as_table() else {
            return (Theme::mc_default(), warnings);
        };
        // `core.palette` обирає базову палітру, решта ключів її перекриває.
        let palette_name = table
            .get("core")
            .and_then(toml::Value::as_table)
            .and_then(|core| core.get("palette"))
            .and_then(toml::Value::as_str);
        if let Some(name) = palette_name.filter(|name| Palette::by_theme_name(name).is_none()) {
            warnings.push(format!("unknown core.palette '{name}' — using the default"));
        }
        let mut theme = palette_name
            .and_then(Palette::by_theme_name)
            .map_or_else(Theme::mc_default, Theme::from_palette);
        let palette = theme.palette;
        // Невідоме й зіпсоване — людині, одним рядком на кожен вид (R-126):
        // тема зі скіна MC може мати десятки елементів, яких тут нема.
        let mut unknown: Vec<String> = Vec::new();
        let mut broken: Vec<String> = Vec::new();
        for (section, values) in table {
            // Ключ кореня (`palette = "vga"` до першого розділу) — теж
            // невідомий елемент, а не мовчання (N-2.4, R-70).
            let Some(values) = values.as_table() else {
                unknown.push(section.clone());
                continue;
            };
            for (key, value) in values {
                let name = format!("{section}.{key}");
                let Some(text) = value.as_str() else {
                    broken.push(name);
                    continue;
                };
                // Назва палітри — не колір (I-5.1c, R-74).
                if name == "core.palette" {
                    continue;
                }
                if !text.split(';').take(2).all(|part| color_ok(&palette, part)) {
                    broken.push(format!("{name} = \"{text}\""));
                }
                // `[filehighlight] archive = "brightmagenta"` — колір імені групи.
                if let Some(group) = name.strip_prefix("filehighlight.") {
                    let group_of = FileGroup::from_name(group);
                    if group_of == FileGroup::Normal {
                        warnings.push(format!("unknown file group {group} in the skin"));
                    } else {
                        // Колір групи — лише справжній колір; `default`,
                        // порожнє й зіпсоване лишають типовий колір групи
                        // (I-5.7, N-2.4, R-68), а не колір тексту панелі.
                        if let Some(color) = text.split(';').next().and_then(|part| parse_color(&palette, part)) {
                            theme.file_colors[group_of as usize] = Some(color);
                        }
                    }
                    continue;
                }
                let slot: Option<&mut Style> = match name.as_str() {
                    // `_default_` — ім'я цього елемента в скінах MC (`[core]`).
                    "core.panel" | "core._default_" => Some(&mut theme.panel),
                    "core.selected" => Some(&mut theme.cursor),
                    "core.marked" => Some(&mut theme.marked),
                    "core.markselect" => Some(&mut theme.marked_cursor),
                    "editor.editmarked" => Some(&mut theme.editor_marked),
                    "core.primarysel" => Some(&mut theme.primary_selection),
                    "core.title" => Some(&mut theme.panel_title),
                    "core.title_inactive" => Some(&mut theme.panel_title_inactive),
                    "core.border" => Some(&mut theme.border),
                    "core.header" => Some(&mut theme.header),
                    "core.reverse" => Some(&mut theme.reverse),
                    "core.statusbar" => Some(&mut theme.status_bar),
                    "dialog.normal" => Some(&mut theme.dialog),
                    "dialog.focus" => Some(&mut theme.dialog_focus),
                    "dialog.hotkey" => Some(&mut theme.dialog_hotkey),
                    "dialog.dhotfocus" => Some(&mut theme.dialog_hotkey_focus),
                    "dialog.title" => Some(&mut theme.dialog_title),
                    "dialog.shadow" => Some(&mut theme.shadow),
                    "error.title" => Some(&mut theme.error_title),
                    "dialog.input" => Some(&mut theme.input),
                    "core.disabled" => Some(&mut theme.disabled),
                    "core.inputunchanged" => Some(&mut theme.input_unchanged),
                    "dialog.dselfocus" => Some(&mut theme.listbox_focus),
                    "error.normal" => Some(&mut theme.error),
                    "menu.normal" => Some(&mut theme.menubar),
                    "menu.selected" => Some(&mut theme.menubar_selected),
                    "menu.menuhot" => Some(&mut theme.menu_hot),
                    "menu.menuhotsel" => Some(&mut theme.menu_hot_selected),
                    "menu.menuframe" => Some(&mut theme.menu_frame),
                    "core.commandline" => Some(&mut theme.commandline),
                    "core.gauge" => Some(&mut theme.gauge),
                    "diffviewer.added" => Some(&mut theme.diff_added),
                    "diffviewer.changedline" => Some(&mut theme.diff_changed_line),
                    "diffviewer.changednew" => Some(&mut theme.diff_changed_new),
                    "diffviewer.changed" => Some(&mut theme.diff_changed),
                    "diffviewer.removed" => Some(&mut theme.diff_removed),
                    "popupmenu._default_" => Some(&mut theme.popup),
                    "popupmenu.menusel" => Some(&mut theme.popup_selected),
                    "popupmenu.menutitle" => Some(&mut theme.popup_title),
                    "popupmenu.menuframe" => Some(&mut theme.popup_frame),
                    "viewer.viewbold" => Some(&mut theme.viewer_bold),
                    "viewer.viewunderline" => Some(&mut theme.viewer_underline),
                    "viewer.viewboldunderline" => Some(&mut theme.viewer_bold_underline),
                    "editor.bookmark" => Some(&mut theme.editor_bookmark),
                    "editor.bookmarkfound" => Some(&mut theme.editor_bookmark_found),
                    "editor.sameword" => Some(&mut theme.editor_same_word),
                    _ => None,
                };
                match slot {
                    Some(slot) => *slot = parse_style(&palette, text, *slot),
                    None => unknown.push(name),
                }
            }
        }
        if !unknown.is_empty() {
            warnings.push(format!("unknown elements in the skin: {}", unknown.join(", ")));
        }
        if !broken.is_empty() {
            warnings.push(format!("bad colors in the skin, defaults are used: {}", broken.join(", ")));
        }
        (theme, warnings)
    }

    /// Читає тему з файлу; відсутній або зіпсований файл дає `default`.
    pub fn load(path: &std::path::Path) -> Self {
        Self::load_checked(path).0
    }

    /// `load` і попередження: файла скіна нема чи в ньому помилка.
    pub fn load_checked(path: &std::path::Path) -> (Self, Vec<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => Theme::from_toml_checked(&text),
            Err(_) => (Theme::mc_default(), vec![format!("skin {} not found — using the default", path.display())]),
        }
    }
}

/// Міст у тему Zed (I-5.3). Успадковані компоненти — редактор і термінал —
/// беруть кольори з активної теми Zed, а не з нашої. Тому при старті і при
/// кожній зміні теми ми перебудовуємо її з нашої палітри.
///
/// Міст односторонній: наша палітра — джерело, тема Zed — похідна (I-5.4).
/// `syntax` — підсвітка синтаксису ввімкнена; вимкнена — порожня синтаксична
/// тема: мова буфера лишається (мовні сервери, відступи), кольорів нема.
pub fn apply_to_zed(theme: &Theme, syntax: bool, cx: &mut gpui::App) {
    use theme::ActiveTheme as _;

    cx.set_global(BookmarkColors {
        user: theme.editor_bookmark,
        found: theme.editor_bookmark_found,
    });
    let mut zed = (**cx.theme()).clone();
    let colors = &mut zed.styles.colors;

    colors.background = theme.panel.bg;
    colors.editor_background = theme.panel.bg;
    colors.editor_gutter_background = theme.panel.bg;
    colors.editor_foreground = theme.panel.fg;
    colors.text_accent = theme.panel_title.fg;
    colors.border_focused = theme.header.fg;
    colors.element_background = theme.dialog.bg;
    colors.element_selected = theme.cursor.bg;
    colors.element_hover = theme.cursor.bg;
    colors.surface_background = theme.panel.bg;
    // Спливні вікна редактора (доповнення, підказка Alt-h) пишуть текстом і
    // підсвіткою редактора — тож і тло в них редактора, а від тексту їх
    // відділяє рамка.
    colors.elevated_surface_background = theme.panel.bg;
    colors.status_bar_background = theme.status_bar.bg;
    // Курсор і виділення в редакторі — кольори курсора панелі, щоб екран
    // редактора не виглядав як чужий застосунок.
    colors.editor_line_number = theme.panel.fg;
    colors.editor_active_line_number = theme.panel_title.fg;
    // Поточний рядок редактор MC не підсвічує.
    colors.editor_active_line_background = theme.panel.bg;
    // Кольори «інтерфейсу» Zed (текст, другорядне, рамки й тло таблиць) у ZMC
    // видно лише у спливних вікнах редактора: вони — з його ж кольорів.
    colors.text = theme.panel.fg;
    colors.text_muted = theme.panel.fg.opacity(0.7);
    colors.border = theme.panel.fg.opacity(0.4);
    colors.border_variant = theme.panel.fg.opacity(0.4);
    colors.panel_background = theme.panel.bg;
    colors.title_bar_background = theme.panel.bg;
    zed.styles.syntax = std::sync::Arc::new(if syntax { syntax_theme(&theme.palette) } else { theme::SyntaxTheme::default() });
    // Курсор редактора — блок кольору тексту, як курсор gnome-terminal над
    // mcedit, а не синій курсор «гравця» Zed.
    // Виділення Zed не видно: виділення редактора одне — блок MC, його
    // малює `McEditor::sync_block` (SPEC I-19.8).
    if let Some(local) = zed.styles.player.0.first_mut() {
        local.cursor = theme.panel.fg;
        local.selection = gpui::transparent_black();
    }

    theme::GlobalTheme::update_theme(cx, std::sync::Arc::new(zed));
}

/// Підсвітка синтаксису в кольорах MC. Теги — з запитів tree-sitter Zed
/// (`grammars/*/highlights.scm`); тег без точного збігу бере найдовший
/// префікс (`keyword.control` → `keyword`). Кольори — зі спільного в
/// синтаксис-файлах MC (`misc/syntax/rust.syntax`, `c.syntax`,
/// `markdown.syntax`): ключові слова жовті, типи яскраво-блакитні, константи й
/// числа яскраво-зелені, рядки зелені, коментарі коричневі, атрибути білі.
/// Імена змінних і функцій MC не фарбує — вони лишаються кольором тексту.
pub fn syntax_theme(p: &Palette) -> theme::SyntaxTheme {
    build_syntax(syntax_colors(p))
}

/// Кольори тегів для синього тла MC.
fn syntax_colors(p: &Palette) -> Vec<(&'static str, Hsla)> {
    vec![
        ("keyword", p.yellow),
        ("operator", p.yellow),
        ("type", p.brightcyan),
        ("constructor", p.brightcyan),
        ("enum", p.brightcyan),
        ("variant", p.brightgreen),
        ("constant", p.brightgreen),
        ("boolean", p.brightgreen),
        ("number", p.brightgreen),
        ("variable.special", p.brightgreen),
        ("string", p.green),
        ("string.escape", p.brightgreen),
        ("string.special", p.brightgreen),
        ("string.regex", p.green),
        ("comment", p.brown),
        ("attribute", p.white),
        ("preproc", p.brightred),
        ("keyword.preproc", p.brightred),
        ("keyword.directive", p.brightred),
        ("function.special", p.brightmagenta),
        ("punctuation.bracket", p.brightcyan),
        ("punctuation.delimiter", p.brightcyan),
        ("punctuation.special", p.brightmagenta),
        ("label", p.cyan),
        ("lifetime", p.cyan),
        ("tag", p.brightcyan),
        // Markdown: заголовки, код, виділення (`markdown.syntax`). Лише колір:
        // у текстовому редакторі жирного й курсиву нема, як і в MC.
        ("title", p.brightred),
        ("text.literal", p.cyan),
        // Виділення: лише маркери (`keyword \*\* white`, `keyword \* yellow`),
        // текст між ними — звичайним кольором.
        ("punctuation.markup.strong", p.white),
        ("punctuation.markup.emphasis", p.yellow),
        ("link_uri", p.cyan),
        ("diff.plus", p.brightgreen),
        ("diff.minus", p.brightred),
    ]
}

/// Підсвітка коду з кольорами тегів теми Markdown; тег без свого кольору —
/// `default`. Теги ті самі й у тому самому порядку, що в `syntax_theme`: мова
/// одна на редактор і переглядач, її номери тегів прив'язані до порядку в темі
/// реєстру — інша лише палітра.
pub fn syntax_theme_tags(default: Hsla, tags: &std::collections::HashMap<String, Hsla>) -> theme::SyntaxTheme {
    build_syntax(
        syntax_colors(&Palette::gnome())
            .into_iter()
            .map(|(key, _)| (key, tags.get(key).copied().unwrap_or(default)))
            .collect(),
    )
}

fn build_syntax(colors: Vec<(&'static str, Hsla)>) -> theme::SyntaxTheme {
    theme::SyntaxTheme::new(colors.into_iter().map(|(name, color)| {
        (
            name.to_string(),
            gpui::HighlightStyle {
                color: Some(color),
                ..Default::default()
            },
        )
    }))
}

/// Колір фону вікна поза панелями.
pub fn app_background(theme: &Theme) -> Hsla {
    theme.panel.bg
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 261006 WGF #99: колір групи файлів — із `[filehighlight]` теми.
    #[test]
    fn колір_групи_з_теми() {
        let (theme, warnings) = Theme::from_toml_checked("[filehighlight]\narchive = \"brightred\"\n\"буль\" = \"red\"\n");
        assert_eq!(theme.file_color(FileGroup::Archive), theme.palette.brightred);
        assert_eq!(theme.file_color(FileGroup::Doc), Theme::from_toml("").file_color(FileGroup::Doc));
        assert_eq!(warnings.len(), 1);
    }

    /// R-68: зіпсований, порожній чи `default` колір групи — типовий колір
    /// групи з попередженням, а не колір тексту панелі. R-70: ключ кореня —
    /// невідомий елемент.
    #[test]
    fn зіпсований_колір_групи_і_ключ_кореня() {
        let typical = Theme::from_toml("").file_color(FileGroup::Archive);
        for text in ["brightmagneta", ";blue", "default"] {
            let (theme, _) = Theme::from_toml_checked(&format!("[filehighlight]\narchive = \"{text}\"\n"));
            assert_eq!(theme.file_color(FileGroup::Archive), typical, "{text}");
        }
        let (_, warnings) = Theme::from_toml_checked("palette = \"vga\"\n[core]\nselected = \"black;cyan\"\n");
        assert!(warnings.iter().any(|w| w.contains("unknown elements") && w.contains("palette")), "{warnings:?}");
    }

    /// Палітра, `default` і `color255` — правильні; `color300` — ні
    /// (R-74, R-75, R-76).
    #[test]
    fn сповіщення_лише_про_зіпсовані_кольори() {
        let (_, warnings) = Theme::from_toml_checked("[core]\npalette = \"vga\"\ncommandline = \"default;default\"\nselected = \"color255;blue\"\n");
        assert!(warnings.is_empty(), "{warnings:?}");
        let (_, warnings) = Theme::from_toml_checked("[core]\nselected = \"color300;blue\"\n");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("color300"), "{warnings:?}");
    }

    #[test]
    fn приклад_теми_зі_специфікації() {
        // SPEC I-5.5: `[core] _default_` — ім'я панелі в скінах MC.
        let theme = Theme::from_toml("[core]\n_default_ = \"lightgray;blue\"\n");
        let p = Palette::gnome();
        assert_eq!(theme.panel.fg, p.lightgray);
    }

    #[test]
    fn іменовані_кольори_mc() {
        let p = Palette::gnome();
        assert_eq!(parse_color(&p, "yellow"), Some(p.yellow));
        assert_eq!(parse_color(&p, "LightGray"), Some(p.lightgray));
        assert_eq!(parse_color(&p, "немає"), None);
    }

    #[test]
    fn truecolor_обома_формами() {
        let p = Palette::gnome();
        let expected: Hsla = gpui::rgb(0x1a2b3c).into();
        assert_eq!(parse_color(&p, "#1a2b3c"), Some(expected));
        assert_eq!(parse_color(&p, "rgb:1A2B3C"), Some(expected));
        assert_eq!(
            parse_color(&p, "#12345"),
            None,
            "неповний hex не приймається"
        );
    }

    #[test]
    fn індекси_256_палітри() {
        let p = Palette::gnome();
        assert_eq!(parse_color(&p, "color1"), Some(p.red));
        assert!(parse_color(&p, "color231").is_some());
        assert!(parse_color(&p, "color255").is_some());
    }

    #[test]
    fn пара_кольорів_і_дефолти() {
        let p = Palette::gnome();
        let fallback = Style::new(p.white, p.black);
        let style = parse_style(&p, "yellow;blue", fallback);
        assert_eq!(style.fg, p.yellow);
        assert_eq!(style.bg, p.blue);

        // `default` лишає колір із fallback.
        let style = parse_style(&p, "default;blue", fallback);
        assert_eq!(style.fg, p.white);
    }

    #[test]
    fn тема_з_toml_перекриває_лише_вказане() {
        let p = Palette::gnome();
        let theme = Theme::from_toml("[core]\npanel = \"white;black\"\n");
        assert_eq!(theme.panel.fg, p.white);
        assert_eq!(theme.panel.bg, p.black);
        // Решта лишається еталонною.
        assert_eq!(theme.cursor.bg, p.cyan);
    }

    #[test]
    fn зіпсована_тема_дає_еталонну() {
        let theme = Theme::from_toml("це = = не toml");
        assert_eq!(theme.panel.bg, Palette::gnome().blue);
    }

    #[test]
    fn палітра_обирається_з_теми() {
        let theme = Theme::from_toml("[core]\npalette = \"vga\"\n");
        assert_eq!(theme.panel.bg, Palette::vga().blue);
        assert_eq!(theme.palette, Palette::vga());

        // Класичний синій темніший за gnome-івський.
        assert_ne!(Palette::vga().blue, Palette::gnome().blue);
    }

    #[test]
    fn палітра_перекривається_окремими_ключами() {
        let theme = Theme::from_toml("[core]\npalette = \"vga\"\npanel = \"white;red\"\n");
        let p = Palette::vga();
        assert_eq!(theme.panel.fg, p.white);
        assert_eq!(theme.panel.bg, p.red, "імена кольорів беруться з обраної палітри");
    }
}
