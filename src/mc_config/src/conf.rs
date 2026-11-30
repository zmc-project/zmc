//! Налаштування як конф-файли (PRD §6.13, SPEC §22, DR-055).
//!
//! Кожен файл — форма діалогу, тільки у файлі: блоки `[Section]`, над кожною
//! опцією коментар і рядок `Values:`. Файл — сховище стану: ZMC завжди пише
//! його цілком у цьому форматі (`render`), тож стороннє там не зберігається.
//! Розбір (`parse`) застосовує значення поверх наявних і збирає порядкові
//! помилки: погане значення лишає те, що було, невідомий ключ і нерозібраний
//! рядок пропускаються. Файл із помилками ZMC не переписує, доки його не
//! виправлять: інакше набране зникло б разом із помилкою.

use std::fmt;
use std::path::Path;

use crate::Config;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Text(String),
    List(Vec<String>),
}

#[derive(Clone, Copy)]
pub enum Kind {
    Bool,
    Int { min: i64, max: i64 },
    /// Одне з імен; значення — ім'я.
    Choice(&'static [&'static str]),
    Text,
    /// Через кому.
    List,
}

pub struct Opt {
    /// Блок `[Section]`; порожній — без блоку.
    pub section: &'static str,
    pub key: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    pub get: fn(&Config) -> Value,
    pub set: fn(&mut Config, Value),
}

pub enum Body {
    Options(Vec<Opt>),
    /// Рядки `мітка = команда` (External panelize).
    Pairs {
        help: &'static str,
        get: fn(&Config) -> Vec<(String, String)>,
        set: fn(&mut Config, Vec<(String, String)>),
    },
}

pub struct ConfFile {
    pub name: &'static str,
    pub title: &'static str,
    pub body: Body,
}

/// Помилка в рядку файла.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfError {
    pub file: String,
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ConfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}: {}", self.file, self.message)
        } else {
            write!(f, "{}:{}: {}", self.file, self.line, self.message)
        }
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn values_line(kind: Kind) -> Option<String> {
    Some(match kind {
        Kind::Bool => "yes | no".into(),
        Kind::Int { min, max } => format!("{min}..{max}"),
        Kind::Choice(names) => names.join(" | "),
        Kind::Text => return None,
        Kind::List => "comma-separated list".into(),
    })
}

fn show(value: &Value) -> String {
    match value {
        Value::Bool(b) => yes_no(*b).into(),
        Value::Int(n) => n.to_string(),
        Value::Text(s) => s.clone(),
        Value::List(items) => items.join(", "),
    }
}

/// Розбір значення за видом; `Err` — текст «expected …».
fn read(kind: Kind, raw: &str) -> Result<Value, String> {
    match kind {
        Kind::Bool => match raw.to_ascii_lowercase().as_str() {
            "yes" | "true" | "on" | "1" => Ok(Value::Bool(true)),
            "no" | "false" | "off" | "0" => Ok(Value::Bool(false)),
            _ => Err("yes | no".into()),
        },
        Kind::Int { min, max } => match raw.parse::<i64>() {
            Ok(n) if (min..=max).contains(&n) => Ok(Value::Int(n)),
            _ => Err(format!("a number {min}..{max}")),
        },
        Kind::Choice(names) => names
            .iter()
            .find(|name| name.eq_ignore_ascii_case(raw))
            .map(|name| Value::Text((*name).into()))
            .ok_or_else(|| names.join(" | ")),
        Kind::Text => Ok(Value::Text(raw.into())),
        Kind::List => Ok(Value::List(
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
        )),
    }
}

/// Файл у своєму форматі.
pub fn render(file: &ConfFile, config: &Config) -> String {
    let mut out = format!(
        "# ZMC — {}.\n# Edit values, save the file — changes apply immediately.\n",
        file.title
    );
    match &file.body {
        Body::Options(options) => {
            let mut section = "";
            for opt in options {
                if opt.section != section {
                    section = opt.section;
                    out.push_str(&format!("\n[{section}]\n"));
                }
                out.push('\n');
                for line in opt.help.lines() {
                    out.push_str(&format!("# {line}\n"));
                }
                if let Some(values) = values_line(opt.kind) {
                    out.push_str(&format!("# Values: {values}\n"));
                }
                out.push_str(&format!("{} = {}\n", opt.key, show(&(opt.get)(config))));
            }
        }
        Body::Pairs { help, get, .. } => {
            out.push('\n');
            for line in help.lines() {
                out.push_str(&format!("# {line}\n"));
            }
            out.push('\n');
            for (label, command) in get(config) {
                out.push_str(&format!("{} = {command}\n", quote_label(&label)));
            }
        }
    }
    out
}

/// Застосовує файл поверх `config`; повертає помилки по рядках.
pub fn parse(file: &ConfFile, text: &str, config: &mut Config) -> Vec<ConfError> {
    parse_marking(file, text, config, &mut Vec::new())
}

/// `parse`, що ще й відмічає в `named` номери опцій, чиї ключі є у файлі —
/// хай і з поганим значенням.
fn parse_marking(file: &ConfFile, text: &str, config: &mut Config, named: &mut Vec<usize>) -> Vec<ConfError> {
    let mut errors = Vec::new();
    let error = |line: usize, message: String| ConfError {
        file: file.name.into(),
        line,
        message,
    };
    match &file.body {
        Body::Options(options) => {
            let mut section = String::new();
            for (index, raw) in text.lines().enumerate() {
                let line = index + 1;
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some(name) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                    section = name.trim().to_string();
                    if !options.iter().any(|o| o.section == section)
                        && !OBSOLETE.iter().any(|&(f, s, _)| f == file.name && s == section)
                    {
                        errors.push(error(line, format!("unknown section [{section}] — ignored")));
                    }
                    continue;
                }
                let Some((key, value)) = trimmed.split_once('=') else {
                    errors.push(error(line, "cannot parse line — ignored".into()));
                    continue;
                };
                let (key, value) = (key.trim(), value.trim());
                let found = options
                    .iter()
                    .position(|o| o.key == key && o.section == section)
                    .or_else(|| options.iter().position(|o| o.key == key && section.is_empty()));
                let Some(opt) = found.map(|index| {
                    named.push(index);
                    &options[index]
                }) else {
                    // Прибраний ключ (DR-092) у старому файлі — не помилка:
                    // інакше файл став би «зламаним» і не переписувався.
                    if OBSOLETE.contains(&(file.name, section.as_str(), key)) {
                        continue;
                    }
                    let place = if section.is_empty() { String::new() } else { format!(" in [{section}]") };
                    errors.push(error(line, format!("unknown key '{key}'{place} — ignored")));
                    continue;
                };
                match read(opt.kind, value) {
                    Ok(parsed) => (opt.set)(config, parsed),
                    Err(expected) => errors.push(error(
                        line,
                        format!(
                            "{key}: expected {expected}, got '{value}' — using '{}'",
                            show(&(opt.get)(config))
                        ),
                    )),
                }
            }
        }
        Body::Pairs { set, .. } => {
            let mut pairs = Vec::new();
            for (index, raw) in text.lines().enumerate() {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                match split_pair(trimmed) {
                    Some((label, command)) if !label.is_empty() => pairs.push((label, command)),
                    _ => errors.push(error(index + 1, "cannot parse line — ignored".into())),
                }
            }
            set(config, pairs);
        }
    }
    errors
}

/// Налаштування з каталогу: типові, поверх них — кожен файл. Якщо файлів ще
/// нема, а є старий `config.toml`, його значення переносяться в файли, а сам
/// він стає `config.toml.old`.
pub fn load_all(dir: &Path) -> (Config, Vec<ConfError>) {
    let files = files();
    let any = files.iter().any(|f| dir.join(f.name).exists());
    let old = dir.join("config.toml");
    if !any && old.exists() {
        let (config, parse_error) = crate::load_checked(&old);
        // Помилка розбору старого файла — людині, а не лише в журнал
        // (codeReview260927 WGF #80).
        let mut errors: Vec<ConfError> =
            parse_error.into_iter().map(|message| ConfError { file: "config.toml".into(), line: 0, message }).collect();
        if let Err(err) = save_all(dir, &config, &[]) {
            errors.push(ConfError {
                file: "config.toml".into(),
                line: 0,
                message: format!("cannot migrate to .conf files: {err}"),
            });
        } else if let Err(err) = std::fs::rename(&old, dir.join("config.toml.old")) {
            log::warn!("config.toml: {err}");
        }
        return (config, errors);
    }
    let mut config = Config::default();
    let mut errors = Vec::new();
    for file in &files {
        if let Ok(text) = std::fs::read_to_string(dir.join(file.name)) {
            errors.extend(parse(file, &text, &mut config));
        }
    }
    (config, errors)
}

/// Перечитує один файл: написане застосовується, ключ, якого у файлі нема,
/// стає типовим, погане значення лишає те, що було. Решта `config` — без
/// змін. Файла нема — нічого не змінюється.
pub fn reload_one(dir: &Path, name: &str, config: &mut Config) -> Vec<ConfError> {
    let Some(file) = files().into_iter().find(|f| f.name == name) else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(dir.join(name)) else {
        return Vec::new();
    };
    let mut named = Vec::new();
    let errors = parse_marking(&file, &text, config, &mut named);
    if let Body::Options(options) = &file.body {
        let defaults = Config::default();
        for (index, opt) in options.iter().enumerate() {
            if !named.contains(&index) {
                (opt.set)(config, (opt.get)(&defaults));
            }
        }
    }
    errors
}

/// Пише файли, чий вміст відрізняється від записаного, крім `skip` (файли з
/// помилками). Повертає імена записаних.
pub fn save_all(dir: &Path, config: &Config, skip: &[&str]) -> std::io::Result<Vec<&'static str>> {
    std::fs::create_dir_all(dir)?;
    let mut written = Vec::new();
    for file in files().into_iter().filter(|f| !skip.contains(&f.name)) {
        let text = render(&file, config);
        let path = dir.join(file.name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            mc_paths::atomic::write_atomic(&path, text.as_bytes())?;
            written.push(file.name);
        }
    }
    Ok(written)
}

// --- Таблиці опцій --------------------------------------------------------

fn b(v: Value) -> bool {
    matches!(v, Value::Bool(true))
}
fn i(v: Value) -> i64 {
    if let Value::Int(n) = v { n } else { 0 }
}
fn t(v: Value) -> String {
    match v {
        Value::Text(s) => s,
        _ => String::new(),
    }
}

/// Булева опція: `$section`, `$key`, поле `$($field).+`.
macro_rules! flag {
    ($section:expr, $key:expr, $help:expr, $($field:ident).+) => {
        Opt {
            section: $section,
            key: $key,
            help: $help,
            kind: Kind::Bool,
            get: |c| Value::Bool(c.$($field).+),
            set: |c, v| c.$($field).+ = b(v),
        }
    };
}

/// Мітка пари `мітка = команда`: зі `=`, з `#` на початку, з пробілами по
/// краях чи з лапкою на початку — у лапках, `"` і `\` у ній екрануються
/// (codeReview260927 WGF #83). Інакше як є.
fn quote_label(label: &str) -> String {
    let plain = !label.contains('=') && !label.starts_with(['#', '"']) && label.trim() == label;
    if plain {
        return label.to_string();
    }
    let mut out = String::from("\"");
    for c in label.chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// `мітка = команда`; мітка в лапках — як пише `quote_label`.
fn split_pair(line: &str) -> Option<(String, String)> {
    let Some(rest) = line.strip_prefix('"') else {
        let (label, command) = line.split_once('=')?;
        return Some((label.trim().to_string(), command.trim().to_string()));
    };
    let mut label = String::new();
    let mut chars = rest.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => label.push(chars.next()?.1),
            '"' => {
                let command = rest.get(at + 1..)?.trim_start().strip_prefix('=')?;
                return Some((label, command.trim().to_string()));
            }
            c => label.push(c),
        }
    }
    None
}

/// Ключі, прибрані як безглузді у вікні (DR-092): Esc mode, пауза після
/// команди, крутилка, швидке перечитування каталогів. У старих файлах
/// мовчки пропускаються, а при записі зникають — лише на своєму місці:
/// файл, розділ, ключ. Те саме ім'я деінде — невідомий ключ, як і будь-який
/// інший (codeReview260929 WGF #97).
const OBSOLETE: &[(&str, &str, &str)] = &[
    // Поріг один — `filesize_threshold` (SPEC instant-open FO-10.3).
    ("editor.conf", "Languages", "syntax_size_limit"),
    // Мовний сервер один — lscode, простою нема (SPEC lscode LC-7.2).
    ("editor.conf", "Language servers", "idle_minutes"),
    ("configuration.conf", "Esc key mode", "single_press"),
    ("configuration.conf", "Esc key mode", "timeout"),
    ("configuration.conf", "Pause after run", "pause"),
    ("configuration.conf", "Other options", "rotating_dash"),
    ("panels.conf", "Main", "fast_dir_reload"),
    ("panels.conf", "Main", "fast_dir_reload_warned"),
    // `[Markdown] style` — тепер `theme` і `themes`.
    ("appearance.conf", "Markdown", "style"),
    // Режим збереження один — на місці (SPEC §45.2, DR-194).
    ("editor.conf", "Save mode", "save_mode"),
    ("editor.conf", "Save mode", "backup_extension"),
    // Заголовок вікна — валіза й хост табору (bigjob pult-opsbox P-13.1).
    ("layout.conf", "Other options", "window_title"),
    // Валіза завжди пам'ятає, де людина зупинилась (bigjob project PJ-1.6a).
    ("panels.conf", "Main", "auto_save_panels"),
    // Run завжди в терміналі (bigjob shell-layer SL-11.1).
    ("shell.conf", "Runner", "terminal_programs"),
];

/// Усі ключі, що будь-коли були у файлах ZMC: `файл [розділ] ключ`. Прибрати
/// опцію можна, лише внісши її ключ в `OBSOLETE`, — інакше старий файл людини
/// на старті дає «unknown key» і більше не переписується. Тест
/// `кожен_колишній_ключ_відомий` тримає обидва переліки в згоді.
#[cfg(test)]
const KNOWN_KEYS: &str = include_str!("known_keys.txt");
const QSEARCH: &[&str] = &["case_insensitive", "case_sensitive", "panel_sort"];

fn configuration() -> Vec<Opt> {
    const F: &str = "File operations";
    const O: &str = "Other options";
    vec![
        flag!(F, "verbose", "Show the total size, file count and time in the progress window.", options.verbose),
        flag!(F, "compute_totals", "Count files and bytes before copying or moving (for the progress bar).", options.compute_totals),
        flag!(F, "classic_progressbar", "Progress bars fill from the left; otherwise from the right\nwhen the right panel is active.", options.classic_progressbar),
        flag!(F, "mkdir_autoname", "Suggest the name under the cursor in Make directory.", options.mkdir_autoname),
        flag!(F, "preallocate_space", "Preallocate space for the target file before copying.", options.preallocate_space),
        flag!(F, "file_cloning", "Clone files (copy-on-write) where the filesystem supports it.", options.file_cloning),
        flag!(O, "ask_new_file_name", "Ask for a file name before editing a new file.", options.ask_filename),
        flag!(O, "auto_menus", "Show the user menu right after start.", options.auto_menus),
        flag!(O, "drop_down_menus", "Menus drop down as soon as the menu bar is activated.", options.drop_menus),
        flag!(O, "shell_patterns", "Masks are shell patterns; otherwise regular expressions.", options.shell_patterns),
        flag!(O, "complete_show_all", "Show all completions at once.", options.complete_show_all),
        flag!(O, "cd_follows_links", "cd follows symbolic links.", options.cd_symlinks),
        flag!(O, "safe_delete", "The delete question starts on No.", options.safe_delete),
        flag!(O, "safe_overwrite", "The 'File exists' question starts on No.", options.safe_overwrite),
        flag!("Keyboard", "swap_ctrl_alt", "Swap Ctrl and Alt modifiers (I-6.13).", keyboard.swap_ctrl_alt),
        flag!("Keyboard", "swap_fresh_prompt", "Swap F12 and Shift+F12: new shell vs Runs (shell-layer SL-12.3).", keyboard.swap_fresh_prompt),
    ]
}

fn layout() -> Vec<Opt> {
    const P: &str = "Panels";
    const O: &str = "Other options";
    vec![
        flag!(P, "vertical_split", "Panels side by side; otherwise one above the other.", layout.vertical_split),
        flag!(P, "equal_width", "Side-by-side panels of equal width.", layout.vertical_equal),
        flag!(P, "equal_height", "Stacked panels of equal height.", layout.horizontal_equal),
        Opt {
            section: P,
            key: "left_panel_width",
            help: "Width of the left panel in columns when not equal; 0 — half the window.",
            kind: Kind::Int { min: 0, max: 10_000 },
            get: |c| Value::Int(c.layout.left_panel_size as i64),
            set: |c, v| c.layout.left_panel_size = i(v) as usize,
        },
        Opt {
            section: P,
            key: "top_panel_height",
            help: "Height of the top panel in rows when not equal; 0 — half the window.",
            kind: Kind::Int { min: 0, max: 10_000 },
            get: |c| Value::Int(c.layout.top_panel_size as i64),
            set: |c, v| c.layout.top_panel_size = i(v) as usize,
        },
        flag!(O, "command_prompt", "Show the command line under the panels.", layout.command_prompt),
        flag!(O, "free_space", "Show free space on the bottom frame of a panel.", layout.free_space),
    ]
}

fn panels() -> Vec<Opt> {
    const M: &str = "Main";
    const N: &str = "Navigation";
    const H: &str = "File highlight";
    const Q: &str = "Quick search";
    vec![
        flag!(M, "show_mini_status", "Show the mini status line at the bottom of a panel.", panel.mini_status),
        flag!(M, "si_size_units", "Sizes in SI units (1k = 1000).", panel.kilobyte_si),
        flag!(M, "mix_all_files", "Do not group directories before files.", panel.mix_all_files),
        flag!(M, "show_backup_files", "Show backup files (names ending with ~).", panel.show_backup),
        flag!(M, "show_hidden_files", "Show files and directories whose names start with a dot.", panel.show_hidden),
        flag!(M, "mark_moves_down", "Marking a file moves the cursor down.", panel.mark_moves_down),
        flag!(M, "reverse_files_only", "Invert selection affects files only.", panel.reverse_files_only),
        flag!(M, "simple_swap", "Swap panels without swapping their listing modes.", panel.simple_swap),
        flag!(N, "lynx_like_motion", "Left/Right arrows on an empty command line go up / into a directory.", panel.navigate_with_arrows),
        flag!(N, "page_scrolling", "Scroll by pages when the cursor leaves the panel.", panel.scroll_pages),
        flag!(N, "center_scrolling", "Keep the cursor in the middle of the panel when scrolling.", panel.scroll_center),
        flag!(N, "mouse_page_scrolling", "The mouse wheel scrolls by pages.", panel.mouse_move_pages),
        flag!(H, "file_types", "Highlight files by type.", panel.filetype_mode),
        flag!(H, "permissions", "Highlight the permission triplet that applies to you\nin the perm and mode columns.", panel.permission_mode),
        Opt {
            section: Q,
            key: "mode",
            help: "Letter case in quick search.",
            kind: Kind::Choice(QSEARCH),
            get: |c| Value::Text(QSEARCH[(c.panel.qsearch_mode as usize).min(2)].into()),
            set: |c, v| {
                let name = t(v);
                c.panel.qsearch_mode = QSEARCH.iter().position(|q| *q == name).unwrap_or(0) as u8
            },
        },
    ]
}

fn confirmation() -> Vec<Opt> {
    const C: &str = "";
    vec![
        flag!(C, "delete", "Ask before deleting.", confirm.delete),
        flag!(C, "overwrite", "Ask before overwriting a file.", confirm.overwrite),
        flag!(C, "execute", "Ask before executing a file with Enter.", confirm.execute),
        flag!(C, "exit", "Ask before quitting ZMC.", confirm.exit),
        flag!(C, "hotlist_delete", "Ask before deleting a directory hotlist entry.", confirm.hotlist_delete),
        flag!(C, "history_cleanup", "Ask before clearing a history.", confirm.history_cleanup),
    ]
}


fn appearance() -> Vec<Opt> {
    const S: &str = "Skin";
    const F: &str = "Font";
    const M: &str = "Markdown";
    vec![
        Opt {
            section: S,
            key: "skin",
            help: "Skin (color scheme) name.",
            kind: Kind::Text,
            get: |c| Value::Text(c.appearance.theme.clone()),
            set: |c, v| c.appearance.theme = t(v),
        },
        flag!(S, "shadows", "Dialogs and menus cast a shadow.", appearance.shadows),
        Opt {
            section: F,
            key: "font",
            help: "Font of the whole of ZMC: panels, dialogs, viewer, editor, terminal.\nApplies after restart.",
            kind: Kind::Text,
            get: |c| Value::Text(c.appearance.font_family.clone()),
            set: |c, v| c.appearance.font_family = t(v),
        },
        Opt {
            section: F,
            key: "font_size",
            help: "Font size, in points (like gnome-terminal).\nApplies after restart.",
            kind: Kind::Int { min: 6, max: 72 },
            get: |c| Value::Int(c.appearance.font_size.round() as i64),
            set: |c, v| c.appearance.font_size = i(v) as f32,
        },
        Opt {
            section: M,
            key: "theme",
            help: "Theme of rendered Markdown: a file <name>.toml in ~/.config/zmc/markdown/\nor a built-in one (midnight, light). The format is in doc/MarkdownRender.md.",
            kind: Kind::Text,
            get: |c| Value::Text(c.appearance.markdown_theme.clone()),
            set: |c, v| c.appearance.markdown_theme = t(v),
        },
        Opt {
            section: M,
            key: "themes",
            help: "Themes Alt+M in the viewer switches between, in this order.",
            kind: Kind::List,
            get: |c| Value::List(c.appearance.markdown_themes.clone()),
            set: |c, v| {
                if let Value::List(items) = v {
                    c.appearance.markdown_themes = items
                }
            },
        },
        Opt {
            section: M,
            key: "font_size",
            help: "Size of rendered Markdown text, in points; code and headings follow it.\nCtrl+= and Ctrl+- in the viewer change it.",
            kind: Kind::Int { min: 6, max: 48 },
            get: |c| Value::Int(c.appearance.markdown_font_size.round() as i64),
            set: |c, v| c.appearance.markdown_font_size = i(v) as f32,
        },
    ]
}

/// Runner і Runs (SPEC §37).
fn shell() -> Vec<Opt> {
    const R: &str = "Runner";
    vec![
        Opt {
            section: R,
            key: "log_exceptions",
            help: "Programs with their own chat and history: Runs keeps only their command line.",
            kind: Kind::List,
            get: |c| Value::List(c.shell.log_exceptions.clone()),
            set: |c, v| {
                if let Value::List(items) = v {
                    c.shell.log_exceptions = items
                }
            },
        },
        Opt {
            section: R,
            key: "log_size",
            help: "Output of commands the session keeps, in MiB; the oldest go first.",
            kind: Kind::Int { min: 1, max: 4096 },
            get: |c| Value::Int(c.shell.log_size as i64),
            set: |c, v| c.shell.log_size = i(v) as usize,
        },
    ]
}

fn editor() -> Vec<Opt> {
    const L: &str = "Languages";
    const D: &str = "Display";
    const O: &str = "Other options";
    const T: &str = "Tabs";
    const M: &str = "Save mode";
    vec![
        Opt {
            section: M,
            key: "backup_name",
            help: "Name of the copy made by Backup file, next to the file: {name} — the file name,\n{n} — the next free number, {date} and {time} — when the copy is made. Without\n{n}, {date} and {time} there is one copy, overwritten after a question.",
            kind: Kind::Text,
            get: |c| Value::Text(c.editor.backup_name.clone()),
            set: |c, v| c.editor.backup_name = t(v),
        },
        flag!(M, "check_posix_newline", "Warn when a file being saved does not end with a newline.", editor.check_posix_newline),
        Opt {
            section: L,
            key: "preload_languages",
            help: "Languages prepared in the background right after start: files in them open\nwithout waiting. Others are prepared when first needed. A name is a language\nname or a file extension.",
            kind: Kind::List,
            get: |c| Value::List(c.editor.preload_languages.clone()),
            set: |c, v| {
                if let Value::List(items) = v {
                    c.editor.preload_languages = items
                }
            },
        },
        Opt {
            section: O,
            key: "filesize_threshold",
            help: "Edit asks \"File is too large. Open it anyway?\" for a bigger file\n(editor_filesize_threshold of MC): 64M, 512K, 1G. Compare files and\n\"Download it to open?\" use the same value.",
            kind: Kind::Text,
            get: |c| Value::Text(c.editor.filesize_threshold.clone()),
            set: |c, v| c.editor.filesize_threshold = t(v),
        },
        flag!(D, "wrap", "Wrap long lines at the last column (Ctrl+W toggles).", editor.wrap),
        flag!(D, "syntax_highlighting", "Colour the text by its language (Ctrl+S toggles).", editor.syntax_highlighting),
        flag!(D, "line_numbers", "Show line numbers in the editor (Alt+N toggles).", editor.line_numbers),
        flag!(D, "full_file_name", "Show the full path of the file in the status line.", editor.state_full_filename),
        flag!(
            T,
            "fake_half_tabs",
            "In the indent of a line, arrows, Backspace and Delete move over and delete\nspaces a whole indent step at a time.",
            editor.fake_half_tabs
        ),
        Opt {
            section: O,
            key: "word_wrap_line_length",
            help: "Line width for Format paragraph (Alt+P).",
            kind: Kind::Int { min: 2, max: 1000 },
            get: |c| Value::Int(i64::from(c.editor.word_wrap_line_length)),
            set: |c, v| c.editor.word_wrap_line_length = i(v) as u32,
        },
        Opt {
            section: O,
            key: "fallback_codepage",
            help: "Codepage of files that are not valid UTF-8: KOI8-R, CP1251, CP866…\nAlt+E in the editor picks another one for the open file.",
            kind: Kind::Text,
            get: |c| Value::Text(c.editor.fallback_codepage.clone()),
            set: |c, v| c.editor.fallback_codepage = t(v),
        },
        flag!(
            O,
            "cursor_after_inserted_block",
            "After a block is inserted (copy, move, paste, insert file), the cursor\nstands after it; otherwise before it.",
            editor.cursor_after_inserted_block
        ),
    ]
}

fn find() -> Vec<Opt> {
    const N: &str = "File name";
    const C: &str = "Content";
    const S: &str = "Search";
    vec![
        flag!(N, "shell_patterns", "The file name is a shell pattern; otherwise a regular expression.", find.shell_patterns),
        flag!(N, "case_sensitive", "Match file names case-sensitively.", find.name_case_sensitive),
        flag!(S, "recursive", "Search subdirectories.", find.recursive),
        flag!(S, "follow_symlinks", "Follow symbolic links to directories.", find.follow_symlinks),
        flag!(S, "skip_hidden", "Skip hidden files and directories.", find.skip_hidden),
        flag!(S, "ignore_dirs_enabled", "Skip the directories listed in ignore_dirs.", find.ignore_dirs_enable),
        Opt {
            section: S,
            key: "ignore_dirs",
            help: "Directories to skip, separated by ':'.",
            kind: Kind::Text,
            get: |c| Value::Text(c.find.ignore_dirs.clone()),
            set: |c, v| c.find.ignore_dirs = t(v),
        },
        flag!(C, "regular_expression", "The content is a regular expression.", find.content_regex),
        flag!(C, "case_sensitive", "Match content case-sensitively.", find.content_case_sensitive),
        flag!(C, "whole_words", "Match whole words only.", find.whole_words),
        flag!(C, "first_hit", "Stop at the first match in a file.", find.first_hit),
    ]
}

/// Опції «Listing format» однієї панелі (`[Left]` / `[Right]`).
macro_rules! listing {
    ($section:expr, $side:literal) => {
        vec![
            Opt {
                section: $section,
                key: "brief_columns",
                help: "Columns in the Brief listing.",
                kind: Kind::Int { min: 1, max: 9 },
                get: |c| Value::Int(c.panel_formats[$side].brief_cols as i64),
                set: |c, v| c.panel_formats[$side].brief_cols = i(v) as usize,
            },
            Opt {
                section: $section,
                key: "user_format",
                help: "The User defined listing format.",
                kind: Kind::Text,
                get: |c| Value::Text(c.panel_formats[$side].user_format.clone()),
                set: |c, v| c.panel_formats[$side].user_format = t(v),
            },
            Opt {
                section: $section,
                key: "user_mini_status",
                help: "Use the formats below for the mini status line.",
                kind: Kind::Bool,
                get: |c| Value::Bool(c.panel_formats[$side].user_mini_status),
                set: |c, v| c.panel_formats[$side].user_mini_status = b(v),
            },
            Opt {
                section: $section,
                key: "status_full",
                help: "Mini status format for the Full listing.",
                kind: Kind::Text,
                get: |c| Value::Text(c.panel_formats[$side].user_status_format[0].clone()),
                set: |c, v| c.panel_formats[$side].user_status_format[0] = t(v),
            },
            Opt {
                section: $section,
                key: "status_brief",
                help: "Mini status format for the Brief listing.",
                kind: Kind::Text,
                get: |c| Value::Text(c.panel_formats[$side].user_status_format[1].clone()),
                set: |c, v| c.panel_formats[$side].user_status_format[1] = t(v),
            },
            Opt {
                section: $section,
                key: "status_long",
                help: "Mini status format for the Long listing.",
                kind: Kind::Text,
                get: |c| Value::Text(c.panel_formats[$side].user_status_format[2].clone()),
                set: |c, v| c.panel_formats[$side].user_status_format[2] = t(v),
            },
            Opt {
                section: $section,
                key: "status_user",
                help: "Mini status format for the User defined listing.",
                kind: Kind::Text,
                get: |c| Value::Text(c.panel_formats[$side].user_status_format[3].clone()),
                set: |c, v| c.panel_formats[$side].user_status_format[3] = t(v),
            },
        ]
    };
}

fn listing() -> Vec<Opt> {
    let mut options: Vec<Opt> = listing!("Left", 0);
    options.extend(listing!("Right", 1));
    options
}

/// Усі файли. Перші шість відкриваються з меню Options; `shell.conf` —
/// налаштування Prompt і Runs без пункту меню (SPEC SH-13.6); решта — стан
/// діалогів, яких у меню Options нема (Find file, Listing format, External
/// panelize).
pub fn files() -> Vec<ConfFile> {
    vec![
        ConfFile { name: "configuration.conf", title: "Configuration", body: Body::Options(configuration()) },
        ConfFile { name: "layout.conf", title: "Layout", body: Body::Options(layout()) },
        ConfFile { name: "panels.conf", title: "Panel options", body: Body::Options(panels()) },
        ConfFile { name: "confirmation.conf", title: "Confirmation", body: Body::Options(confirmation()) },
        ConfFile { name: "appearance.conf", title: "Appearance", body: Body::Options(appearance()) },
        ConfFile { name: "editor.conf", title: "Editor", body: Body::Options(editor()) },
        ConfFile { name: "shell.conf", title: "Shell", body: Body::Options(shell()) },
        ConfFile { name: "find.conf", title: "Find file", body: Body::Options(find()) },
        ConfFile { name: "listing.conf", title: "Listing format", body: Body::Options(listing()) },
        ConfFile {
            name: "panelize.conf",
            title: "External panelize",
            body: Body::Pairs {
                help: "Commands of External panelize (Ctrl+X !), one per line:\nlabel = command",
                get: |c| c.panelize.clone(),
                set: |c, pairs| c.panelize = pairs,
            },
        },
    ]
}

/// Чи це один із наших конф-файлів.
pub fn is_conf_file(name: &str) -> bool {
    files().iter().any(|f| f.name == name)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    /// Ключі, які ZMC пише зараз: `файл [розділ] ключ`.
    fn current_keys() -> Vec<String> {
        let mut out = Vec::new();
        for file in files() {
            if let Body::Options(options) = &file.body {
                out.extend(options.iter().map(|o| format!("{} [{}] {}", file.name, o.section, o.key)));
            }
        }
        out
    }

    /// Кожен ключ, що колись був у файлах ZMC, — або опція, або в
    /// `OBSOLETE`; кожна опція — у знімку `known_keys.txt`. Нова опція —
    /// рядок у знімок; прибрана — її ключ в `OBSOLETE`, рядок у знімку
    /// лишається: старі файли людей його ще мають.
    #[test]
    fn кожен_колишній_ключ_відомий() {
        let current = current_keys();
        let known: Vec<&str> = KNOWN_KEYS.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        for key in &current {
            assert!(known.contains(&key.as_str()), "нова опція `{key}` — допиши рядок у src/mc_config/src/known_keys.txt");
        }
        let obsolete: Vec<String> = OBSOLETE.iter().map(|(f, s, k)| format!("{f} [{s}] {k}")).collect();
        for key in &known {
            assert!(
                current.iter().any(|c| c == key) || obsolete.iter().any(|o| o == key),
                "опцію `{key}` прибрано, а ключа нема в OBSOLETE — старий файл людини дасть «unknown key» на старті"
            );
        }
        // І навпаки: старий файл з усіма колишніми ключами читається без помилок.
        for file in files() {
            let mut text = String::new();
            let mut section = "";
            for key in &known {
                let mut parts = key.splitn(2, ' ');
                let (Some(name), Some(rest)) = (parts.next(), parts.next()) else { continue };
                if name != file.name {
                    continue;
                }
                let Some((sec, key)) = rest.strip_prefix('[').and_then(|r| r.split_once("] ")) else { continue };
                if sec != section {
                    text.push_str(&format!("[{sec}]\n"));
                    section = sec;
                }
                // Значення — те, що опція пише сама; для прибраної — будь-яке.
                let value = match &file.body {
                    Body::Options(options) => options
                        .iter()
                        .find(|o| o.section == sec && o.key == key)
                        .map_or_else(|| "yes".to_string(), |o| show(&(o.get)(&Config::default()))),
                    Body::Pairs { .. } => continue,
                };
                text.push_str(&format!("{key} = {value}\n"));
            }
            let errors = parse(&file, &text, &mut Config::default());
            assert!(errors.is_empty(), "{}: {errors:?}", file.name);
        }
    }

    #[test]
    fn прибрані_ключі_не_ламають_старий_файл() {
        let old = [
            ("panels.conf", "[Main]\nfast_dir_reload = yes\nfast_dir_reload_warned = no\nauto_save_panels = yes\n"),
            (
                "configuration.conf",
                "[Esc key mode]\nsingle_press = yes\ntimeout = 1000000\n[Pause after run]\npause = dumb\n\
                 [Other options]\nrotating_dash = yes\n",
            ),
            ("layout.conf", "[Other options]\nwindow_title = yes\n"),
            // SPEC instant-open FO-10.3: поріг підсвітки замінив `filesize_threshold`.
            ("editor.conf", "[Languages]\nsyntax_size_limit = 8M\n"),
        ];
        for (name, text) in old {
            let file = files().into_iter().find(|f| f.name == name).unwrap();
            let errors = parse(&file, text, &mut Config::default());
            assert!(errors.is_empty(), "{name}: {errors:?}");
        }
    }

    #[test]
    fn типові_значення_переживають_запис_і_розбір() {
        let defaults = Config::default();
        for file in files() {
            let text = render(&file, &defaults);
            let mut config = Config::default();
            // Зіпсуємо стан, щоб розбір мав що відновлювати.
            config.panel.show_hidden = !defaults.panel.show_hidden;
            config.panelize.clear();
            let errors = parse(&file, &text, &mut config);
            assert!(errors.is_empty(), "{}: {errors:?}", file.name);
        }
        let (mut round, mut text) = (Config::default(), String::new());
        for file in files() {
            text = render(&file, &defaults);
            parse(&file, &text, &mut round);
        }
        assert!(!text.is_empty());
        assert_eq!(round, defaults);
    }

    /// Мітки зі `=` і `#` переживають запис і розбір; застарілий ключ
    /// пропускається лише на своєму місці.
    #[test]
    fn мітки_й_застарілі_ключі() {
        let file = files().into_iter().find(|f| f.name == "panelize.conf").unwrap();
        let mut config = Config::default();
        config.panelize = vec![("a = b".into(), "ls".into()), ("#tag".into(), "find .".into()), ("\"q\\".into(), "x".into())];
        let text = render(&file, &config);
        let mut back = Config::default();
        assert!(parse(&file, &text, &mut back).is_empty());
        assert_eq!(back.panelize, config.panelize);
        let panels = files().into_iter().find(|f| f.name == "panels.conf").unwrap();
        let errors = parse(&panels, "[Main]\nstyle = x\n", &mut Config::default());
        assert_eq!(errors.len(), 1, "style не на своєму місці — невідомий ключ");
    }

    #[test]
    fn помилки_порядкові() {
        let file = files().into_iter().find(|f| f.name == "panels.conf").unwrap();
        let mut config = Config::default();
        let text = "[Main]\nshow_hidden_files = maybe\nsort_orde = 1\njust text\n[Nope]\n";
        let errors = parse(&file, text, &mut config);
        let lines: Vec<_> = errors.iter().map(|e| e.line).collect();
        assert_eq!(lines, vec![2, 3, 4, 5]);
        assert!(errors[0].to_string().starts_with("panels.conf:2: show_hidden_files: expected yes | no, got 'maybe'"));
        assert_eq!(config.panel.show_hidden, Config::default().panel.show_hidden);
    }

    #[test]
    fn перечитування_лишає_попереднє_при_помилці_і_типове_без_ключа() {
        let dir = std::env::temp_dir().join(format!("zmc-conf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = "[Main]\nshow_hidden_files = maybe\n";
        std::fs::write(dir.join("panels.conf"), text).unwrap();
        let defaults = Config::default();
        let mut config = Config::default();
        config.panel.show_hidden = !defaults.panel.show_hidden;
        config.panel.show_backup = !defaults.panel.show_backup;
        let errors = reload_one(&dir, "panels.conf", &mut config);
        assert_eq!(errors.len(), 1);
        assert_eq!(config.panel.show_hidden, !defaults.panel.show_hidden);
        assert_eq!(config.panel.show_backup, defaults.panel.show_backup);
        // Файл із помилками не переписується.
        let written = save_all(&dir, &config, &["panels.conf"]).unwrap();
        assert!(!written.contains(&"panels.conf"));
        assert_eq!(std::fs::read_to_string(dir.join("panels.conf")).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
