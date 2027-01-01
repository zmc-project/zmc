//! Конфіг (§22 специфікації).
//!
//! Conf-файли MC (DR-055; TOML — лише для міграції старого `config.toml`); файл
//! налаштувань Zed не читається ніколи (I-22.6).
//! Зіпсований конфіг не блокує запуск (I-22.5, N-2.4).

use std::path::{Path, PathBuf};

pub mod conf;
pub mod hotlist;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub layout: Layout,
    pub panel: Panel,
    pub confirm: Confirm,
    pub appearance: Appearance,
    /// Опції Find File, що запам'ятовуються між пошуками (`[FindFile]` MC).
    #[serde(default)]
    pub find: Find,
    /// Формати списку лівої й правої панелі («Listing format»).
    #[serde(default)]
    pub panel_formats: [PanelFormat; 2],
    /// «Configure options» (`configure_box`).
    #[serde(default)]
    pub options: Options,
    /// Команди «External panelize» (`[Panelize]` MC): мітка й команда.
    #[serde(default = "default_panelize")]
    pub panelize: Vec<(String, String)>,
    /// Вбудований редактор.
    #[serde(default)]
    pub editor: Editor,
    /// Runner і Runs (§37, §55.10).
    #[serde(default)]
    pub shell: Shell,
}

/// Секція `[shell]`: Runner і Runs (SPEC §37 SH-4.8, SH-9.4).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Shell {
    /// Програми зі своїм чатом і історією: від них у Runs лише рядок запуску.
    pub log_exceptions: Vec<String>,
    /// Скільки МіБ виводу Runs тримає сесія.
    pub log_size: usize,
}

impl Default for Shell {
    fn default() -> Self {
        let list = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        Self {
            log_exceptions: list(&["claude"]),
            log_size: 64,
        }
    }
}

/// Секція `[editor]`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Editor {
    /// Мови, що готуються у фоні одразу після старту: файл такої мови
    /// відкривається без очікування. Решта готується, коли вперше знадобилась.
    /// Ім'я — назва мови (без огляду на регістр) або розширення файла.
    pub preload_languages: Vec<String>,
    /// У рядку стану — повний шлях файла, а не лише ім'я
    /// (`editor_state_full_filename` MC; типово, як у MC, вимкнено).
    pub state_full_filename: bool,
    /// Перенос рядків по колонці (Ctl-w; DR-051). Типово вимкнено, як у
    /// mcedit, де переносу нема.
    pub wrap: bool,
    /// Після вставки блоку (F5, F6, Sht-Ins, Insert file) курсор — за
    /// вставленим (`cursor_after_inserted_block` MC; типово, як у MC, — ні).
    pub cursor_after_inserted_block: bool,
    /// Fake half tabs: у відступі стрілки, Backspace і Delete ходять кроком
    /// відступу (`fake_half_tabs` MC; типово, як у MC, увімкнено).
    pub fake_half_tabs: bool,
    /// Крок відступу й ширина табуляції там, де їх не знає ні файл, ні його
    /// мова (`editor_tab_spacing` MC, де типово 8, а крок — половина).
    pub tab_spacing: u32,
    /// Кодова сторінка файлів, що не читаються як UTF-8 (ім'я iconv). Інше —
    /// Alt-e у редакторі.
    pub fallback_codepage: String,
    /// Ім'я копії Backup file (SPEC §45.5): `{name}`, `{n}`, `{date}`,
    /// `{time}`.
    pub backup_name: String,
    /// «Check POSIX new line» (`check_nl_at_eof`): попередити про файл без
    /// переводу рядка в кінці.
    pub check_posix_newline: bool,
    /// Підсвітка синтаксису в редакторі (`editor_syntax_highlighting` MC;
    /// Ctl-s перемикає для всіх редакторів).
    pub syntax_highlighting: bool,
    /// Номери рядків у редакторі (`editor_line_state` MC; Alt-n перемикає
    /// для всіх редакторів; типово, як у MC, вимкнено).
    pub line_numbers: bool,
    /// Поріг «File is too large» (`editor_filesize_threshold` MC, SPEC
    /// instant-open FO-10.1): число з суфіксом, як `parse_integer` MC.
    pub filesize_threshold: String,
    /// Ширина рядка для Format paragraph (`word_wrap_line_length` MC, 72).
    pub word_wrap_line_length: u32,
    /// Коли індекс коду оновлюється сам: змінені рядки × хвилини від
    /// індексації (SPEC §33, LC-4.5); 0 — лише рукою.
    pub reindex_after: u32,
}

impl Editor {
    /// Поріг у байтах; не розібрався — типовий, 64M (`edit.c:338`).
    pub fn filesize_threshold(&self) -> u64 {
        parse_size(&self.filesize_threshold).unwrap_or(64 << 20)
    }
}

/// Число з суфіксом розміру, як `parse_integer` MC (`xstrtoumax` з
/// `bcEGkKMPTwYZ0`): `k`/`K`, `M`, `G`… — степені 1024, з `B` — 1000, з
/// `iB` — 1024; `b` — 512, `c` — 1, `w` — 2.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let (number, suffix) = text.split_at(digits);
    let n: u64 = number.parse().ok()?;
    let mut chars = suffix.chars();
    let Some(unit) = chars.next() else { return Some(n) };
    let rest: String = chars.collect();
    let base: u64 = match rest.as_str() {
        "" | "iB" => 1024,
        "B" => 1000,
        _ => return None,
    };
    let power = match unit {
        'b' if rest.is_empty() => return n.checked_mul(512),
        'c' if rest.is_empty() => return Some(n),
        'w' if rest.is_empty() => return n.checked_mul(2),
        'k' | 'K' => 1,
        'M' => 2,
        'G' => 3,
        'T' => 4,
        'P' => 5,
        'E' => 6,
        _ => return None,
    };
    n.checked_mul(base.checked_pow(power)?)
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            preload_languages: ["markdown", "bash", "cpp", "rust", "javascript", "html", "dart"]
                .into_iter()
                .map(String::from)
                .collect(),
            state_full_filename: false,
            wrap: false,
            cursor_after_inserted_block: false,
            fake_half_tabs: true,
            tab_spacing: 4,
            fallback_codepage: "ISO-8859-1".into(),
            backup_name: "{name}.{n}.bak".into(),
            check_posix_newline: false,
            syntax_highlighting: true,
            line_numbers: false,
            filesize_threshold: "64M".into(),
            word_wrap_line_length: 72,
            reindex_after: 3000,
        }
    }
}

/// `external_panelize_load` без збережених команд.
pub fn default_panelize() -> Vec<(String, String)> {
    [
        ("Modified git files", "git ls-files --modified"),
        ("Find rejects after patching", "find . -name \\*.rej -print"),
        ("Find *.orig after patching", "find . -name \\*.orig -print"),
        (
            "Find SUID and SGID programs",
            "find . \\( \\( -perm -04000 -a -perm /011 \\) -o \\( -perm -02000 -a -perm /01 \\) \\) -print",
        ),
    ]
    .into_iter()
    .map(|(l, c)| (l.to_string(), c.to_string()))
    .collect()
}

/// Опції «Configure options» MC; типові — з `setup.c` і `global.c`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Options {
    pub verbose: bool,
    pub compute_totals: bool,
    pub classic_progressbar: bool,
    pub mkdir_autoname: bool,
    pub preallocate_space: bool,
    pub file_cloning: bool,
    pub ask_filename: bool,
    pub auto_menus: bool,
    pub drop_menus: bool,
    /// `easy_patterns`: у масках типово shell-патерни.
    pub shell_patterns: bool,
    /// `show_all_if_ambiguous`: список доповнень з першого Alt-Tab.
    pub complete_show_all: bool,
    pub cd_symlinks: bool,
    /// Запитання про видалення стоїть на No.
    pub safe_delete: bool,
    /// «File exists» стоїть на No.
    pub safe_overwrite: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            verbose: true,
            compute_totals: true,
            classic_progressbar: true,
            mkdir_autoname: true,
            preallocate_space: false,
            file_cloning: true,
            ask_filename: false,
            auto_menus: false,
            drop_menus: false,
            shell_patterns: true,
            complete_show_all: false,
            cd_symlinks: true,
            safe_delete: false,
            safe_overwrite: false,
        }
    }
}

/// Налаштування «Listing format» однієї панелі (`panel_listing_box`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PanelFormat {
    /// Колонок у Brief (`brief_cols`).
    pub brief_cols: usize,
    /// Формат «User defined» (`user_format`).
    pub user_format: String,
    /// Свій формат mini-status (`user_mini_status`).
    pub user_mini_status: bool,
    /// Формати mini-status для Full, Brief, Long, User
    /// (`user_status_format`).
    pub user_status_format: [String; 4],
}

/// `DEFAULT_USER_FORMAT` (`panel.c:98`).
pub const DEFAULT_USER_FORMAT: &str = "half type name | size | perm";

impl Default for PanelFormat {
    fn default() -> Self {
        Self {
            brief_cols: 2,
            user_format: DEFAULT_USER_FORMAT.into(),
            user_mini_status: false,
            user_status_format: std::array::from_fn(|_| DEFAULT_USER_FORMAT.to_string()),
        }
    }
}

/// Прапорці діалогу Find File. Значення за замовчуванням — з
/// `find_load_options` MC (`find.c:283`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Find {
    pub recursive: bool,
    pub follow_symlinks: bool,
    pub shell_patterns: bool,
    pub name_case_sensitive: bool,
    pub skip_hidden: bool,
    pub ignore_dirs_enable: bool,
    /// Каталоги через `:`, як у MC.
    pub ignore_dirs: String,
    pub content_regex: bool,
    pub content_case_sensitive: bool,
    pub whole_words: bool,
    pub first_hit: bool,
}

impl Default for Find {
    fn default() -> Self {
        Self {
            recursive: true,
            follow_symlinks: false,
            shell_patterns: true,
            name_case_sensitive: true,
            skip_hidden: false,
            ignore_dirs_enable: true,
            ignore_dirs: String::new(),
            content_regex: false,
            content_case_sensitive: true,
            whole_words: false,
            first_hit: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Layout {
    /// Вертикальний спліт: панелі поруч. Інакше — одна над одною.
    pub vertical_split: bool,
    // Решта — `panels_layout` і опції «Layout» MC (`layout.c`).
    /// Панелі порівну (`vertical_equal`, `horizontal_equal`).
    pub vertical_equal: bool,
    pub horizontal_equal: bool,
    /// Ширина лівої панелі й висота верхньої, коли поділ нерівний; 0 —
    /// половина екрана.
    pub left_panel_size: usize,
    pub top_panel_size: usize,
    /// Командний рядок видно (`command_prompt`).
    pub command_prompt: bool,
    /// Вільне місце на нижній рамці панелі (`free_space`).
    pub free_space: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Panel {
    pub show_hidden: bool,
    pub show_backup: bool,
    /// Позначення зсуває курсор униз (F-2.9).
    pub mark_moves_down: bool,
    pub mini_status: bool,
    // Решта — `panels_options` MC (`setup.c:130`), діалог «Panel options».
    /// Розміри в одиницях SI (k = 1000).
    pub kilobyte_si: bool,
    /// Каталоги не збираються згори списку.
    pub mix_all_files: bool,
    /// Інверсія позначення лише для файлів.
    pub reverse_files_only: bool,
    pub simple_swap: bool,
    /// Lynx-like motion: стрілки ліворуч/праворуч при порожньому рядку —
    /// вгору / в каталог.
    pub navigate_with_arrows: bool,
    /// Прокрутка сторінками, коли курсор виходить за край.
    pub scroll_pages: bool,
    pub scroll_center: bool,
    pub mouse_move_pages: bool,
    /// Підсвітка файлів за типом.
    pub filetype_mode: bool,
    pub permission_mode: bool,
    /// Швидкий пошук: 0 — без регістру, 1 — з регістром, 2 — як сортування.
    pub qsearch_mode: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Confirm {
    pub delete: bool,
    pub overwrite: bool,
    pub execute: bool,
    pub exit: bool,
    /// `confirm_directory_hotlist_delete`: у MC типово вимкнено.
    pub hotlist_delete: bool,
    /// `confirm_history_cleanup`: у MC типово ввімкнено.
    pub history_cleanup: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Appearance {
    pub theme: String,
    /// Тіні діалогів (`shadows`).
    pub shadows: bool,
    /// Шрифт усього ZMC: панелей, діалогів, переглядача, редактора, термінала.
    pub font_family: String,
    /// Кегль у пунктах, як у gnome-terminal (`Monospace 11`).
    pub font_size: f32,
    /// Тема відрендереного Markdown — ім'я файла теми (`doc/MarkdownRender.md`).
    pub markdown_theme: String,
    /// Теми, між якими перемикає Alt-m.
    pub markdown_themes: Vec<String>,
    /// Кегль тексту відрендереного Markdown, у пунктах.
    pub markdown_font_size: f32,
    /// Характер прокрутки.
    #[serde(default)]
    pub scrolling: Scrolling,
}

/// Характер прокрутки (SPEC GL-6.1): як м'яко аркуш рушає (`start`) і
/// як довго завмирає (`fade`), у мілісекундах, — окремо для колеса, стрілок і
/// сторінки.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scrolling {
    pub wheel_start: u32,
    pub wheel_fade: u32,
    pub line_start: u32,
    pub line_fade: u32,
    pub page_start: u32,
    pub page_fade: u32,
    /// Скільки екранів за секунду гортає утримана клавіша сторінки.
    pub page_speed: u32,
}

impl Default for Scrolling {
    fn default() -> Self {
        Self { wheel_start: 15, wheel_fade: 40, line_start: 15, line_fade: 40, page_start: 30, page_fade: 80, page_speed: 3 }
    }
}

/// Кегль тексту Markdown за замовчуванням, у пунктах.
pub const DEFAULT_MARKDOWN_FONT_SIZE: f32 = 12.;

impl Default for Config {
    fn default() -> Self {
        Self {
            layout: Layout::default(),
            panel: Panel::default(),
            confirm: Confirm::default(),
            appearance: Appearance::default(),
            find: Find::default(),
            panel_formats: Default::default(),
            options: Options::default(),
            panelize: default_panelize(),
            editor: Editor::default(),
            shell: Shell::default(),
        }
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            vertical_split: true,
            vertical_equal: true,
            horizontal_equal: true,
            left_panel_size: 0,
            top_panel_size: 0,
            command_prompt: true,
            free_space: true,
        }
    }
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            // Як у MC: `show_dot_files = TRUE` (`setup.c:132`).
            show_hidden: true,
            show_backup: true,
            mark_moves_down: true,
            mini_status: true,
            kilobyte_si: false,
            mix_all_files: false,
            reverse_files_only: true,
            simple_swap: false,
            navigate_with_arrows: false,
            scroll_pages: true,
            scroll_center: false,
            mouse_move_pages: true,
            filetype_mode: true,
            permission_mode: false,
            qsearch_mode: 2,
        }
    }
}

impl Default for Confirm {
    fn default() -> Self {
        // Safe delete: підтвердження ввімкнене (F-3.11).
        Self {
            delete: true,
            overwrite: true,
            execute: false,
            exit: false,
            hotlist_delete: false,
            history_cleanup: true,
        }
    }
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: "default".into(),
            // Оператор: тінь — «понти для приїжджих»; вмикається в Appearance.
            shadows: false,
            // Як у gnome-terminal: системний `Monospace 11`, який
            // fontconfig віддає Noto Sans Mono — він пристойно показує кирилицю.
            font_family: "Noto Sans Mono".into(),
            font_size: 11.,
            markdown_theme: "midnight".into(),
            markdown_themes: vec!["midnight".into(), "light".into()],
            markdown_font_size: DEFAULT_MARKDOWN_FONT_SIZE,
            scrolling: Scrolling::default(),
        }
    }
}

/// Шлях конфігу: `$XDG_CONFIG_HOME/zmc/config.toml`, інакше `~/.config/...`.
pub fn config_path() -> PathBuf {
    // Порожня змінна — як її нема (XDG): інакше конфіг ліг би в поточний
    // каталог (codeReview260927 WGF #82).
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".config")
        });
    base.join("zmc").join("config.toml")
}

/// Каталог налаштувань: `$XDG_CONFIG_HOME/zmc`, інакше `~/.config/zmc`.
pub fn config_dir() -> mc_paths::PultPath {
    mc_paths::PultPath::new(config_path().parent().map(Path::to_path_buf).unwrap_or_default())
}

/// Читає старий `config.toml` (до конф-файлів, DR-055) — лише для переходу.
/// Будь-яка помилка — попередження і дефолти (I-22.5).
pub fn load(path: &Path) -> Config {
    load_checked(path).0
}

/// `load` і помилка розбору — для людини (`conf::load_all`).
pub fn load_checked(path: &Path) -> (Config, Option<String>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return (Config::default(), None);
    };
    match toml::from_str::<Config>(&text) {
        Ok(mut config) => {
            // «Save setup» записував і шрифт, хоч він тоді ні на що не
            // впливав: `Lilex` 14 у файлі — старий дефолт (тоді ще в пікселях),
            // а не вибір людини. Читається як «не задано».
            if config.appearance.font_family == "Lilex" && config.appearance.font_size == 14. {
                let fresh = Appearance::default();
                config.appearance.font_family = fresh.font_family;
                config.appearance.font_size = fresh.font_size;
            }
            (config, None)
        }
        Err(err) => {
            log::warn!("конфіг {}: {err}", path.display());
            (Config::default(), Some(format!("cannot read the old settings: {err}")))
        }
    }
}


#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    #[test]
    fn цикл_запису_і_читання() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut config = Config::default();
        config.panel.show_hidden = false;
        config.layout.left_panel_size = 40;
        std::fs::write(&path, toml::to_string_pretty(&config).unwrap()).unwrap();
        assert_eq!(load(&path), config);
    }

    #[test]
    fn зіпсований_конфіг_дає_дефолти() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "це не toml = = =").unwrap();
        assert_eq!(load(&path), Config::default());
    }

    #[test]
    fn старий_дефолтний_шрифт_замінюється_новим() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[appearance]\nfont_family = \"Lilex\"\nfont_size = 14.0\n").unwrap();
        assert_eq!(load(&path).appearance, Appearance::default());
        std::fs::write(&path, "[appearance]\nfont_family = \"Lilex\"\nfont_size = 12.0\n").unwrap();
        assert_eq!(load(&path).appearance.font_family, "Lilex", "свій вибір лишається");
    }

    #[test]
    fn відсутні_поля_беруться_з_дефолтів() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[panel]\nshow_hidden = true\n").unwrap();
        let config = load(&path);
        assert!(config.panel.show_hidden);
        assert!(config.panel.mark_moves_down, "решта — дефолти");
        assert_eq!(config.appearance.font_size, 11.);
    }
}

#[cfg(test)]
mod size_tests {
    use super::parse_size;

    /// SPEC instant-open FO-10.1: суфікси, як `parse_integer` MC.
    #[test]
    fn поріг_із_суфіксом() {
        assert_eq!(parse_size("64M"), Some(64 << 20));
        assert_eq!(parse_size("512K"), Some(512 << 10));
        assert_eq!(parse_size("1G"), Some(1 << 30));
        assert_eq!(parse_size("2MB"), Some(2_000_000));
        assert_eq!(parse_size("1000"), Some(1000));
        assert_eq!(parse_size("x"), None);
    }
}
