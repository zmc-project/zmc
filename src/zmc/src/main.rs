//! Точка входу ZMC (§3.5 специфікації).

use gpui::{App, AppContext as _, Bounds, Focusable as _, KeyBinding, WindowBounds, WindowOptions, px, size};
use mc_shell::{
    Bottom, CdParent, ChangePanel, ConflictAbort, ConflictAll, ConflictAppend, ConflictNo,
    ConflictNone, ConflictOlder, ConflictReget, ConflictSizeDiffers, ConflictSmaller, ConflictYes,
    ConflictZeroGuard, Copy,
    CycleListingFormat, CommandPalette, Delete, DeletePermanent, DialogCancel, DialogOk, DirSize, Down, Enter, Filter, MakeDir,
    ChangeMode, ChangeOwn, DialogNext, DialogPrev, DialogToggle,
    Find, Goto, HexMode, History, HistoryNext, HistoryPrev, HotList, HotListAdd, VfsList, ValiseList, ValiseSave, MoveCamp, SessionList, LanguageExtensions, CodeIndex, Reindex, JumpBack, JumpForward, LspFindSymbol, LspImplementations, LspFileSymbols, AgentNew, ClaudeMention, PanelInfo,
    About, CommandHistory, CommandHistoryNext, CommandHistoryPrev, CommandRun, CompareFiles,
    Complete, PromptKillLine, PromptWordRubout, PromptUndo, PromptHistorySearch, PromptTransposeChars, PromptTransposeWords, PromptUpcaseWord, PromptDowncaseWord, PromptCapitalizeWord, PromptYankLastArg, ClipboardCopy, ClipboardCut, ClipboardPaste, Edit, HunkNext,
    HunkPrev, Link, MergeOther, EditOther, ShowSymbols, ShowNumbers, SplitFull, SplitEqual,
    SplitMore, SplitLess, Tab2, Tab3, Tab4, Tab8, Redo, LeftQuick, RightQuick, Home, Sort, OptionsConfig, CompareDirs, ViewFile,
    ViewFiltered, EditAlternative, UserMenu, CopySingle, MoveSingle, DeleteSingle, ViewRaw, MarkdownStyle, MarkdownFontBigger, MarkdownFontSmaller, CdChild, PanelOtherCd, PanelOtherCdLink, PanelOtherSync, ScrollLeft, ScrollRight, ScrollHome, ScrollEnd, TopOnScreen, MiddleOnScreen, BottomOnScreen, PutOtherTagged, PutCurrentLink, PutOtherLink, QuitQuiet, MenuLastSelected, SortNext, SortPrev, SortReverse, SortByVersion, EditNew, ExternalPanelize, OptionsAppearance, Jobs, ChangeOwnAdvanced, EditorViewerHistory, EditUserMenu, EditFileHighlightFile, EditExtensionsFile, SetupListingFormat, MarkUp, MarkDown,
    SplitVertHoriz, LinkSymbolic, Merge, PutCurrentFullSelected, PutCurrentPath,
    PutCurrentSelected, PutCurrentTagged, PutOtherPath, Save, Shell,
    LinkSymbolicRelative, OptionsConfirm, OptionsLayout, OptionsPanel,
    PanelListing, PanelQuickView, Panelize,
    ScreenClose, ScreenList, ScreenNext, ScreenPrev, SelectCodepage,
    View, WrapMode, NroffMode,
    ErrorIgnoreAll, ErrorRetry, ErrorSkip,
    ChmodClearMarked, ChmodMark, ChmodMarkedAll, ChmodSetAll, ChmodSetMarked, OpSkip, OpSuspend,
    ChownSetAll, ChownSetGroups, ChownSetUsers, Left, Right, FindAgain, FindSuspend,
    HalfPageDown, HalfPageUp,
    Mark, McShell, MenuFirst, MenuLast, MenuLeft, MenuNext,
    MenuPrev, MenuRight, MenuRun, Move, PageDown, PageUp, ShowMenu,
    Quit, Reread, Search, Select, SelectInvert, ShowHidden,
    SortByExt, SortByMTime, SortByName, SortBySize, Swap, Top, Unselect, Up,
};
use mc_text::TextMetrics;


/// `-u НАЗВА` (`--unpack НАЗВА`): валіза вікна (P-13.1); без ключа — `None`,
/// і тоді вікно бере валізу з галочкою (`mc_shell::default_valise`).
fn unpack_from_args() -> Option<String> {
    let mut args = std::env::args().skip(1);
    let mut valise = None;
    while let Some(arg) = args.next() {
        // Версія й довідка — без вікна (B-108).
        match arg.as_str() {
            "-V" | "--version" => {
                println!("zmc {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("usage: zmc [-u VALISE]\n\n  -u, --unpack VALISE  open the valise (or pointer) VALISE\n  -V, --version        print the version\n  -h, --help           print this help\n\nWithout -u: the valise with the check mark, or a window without a valise.");
                std::process::exit(0);
            }
            _ => {}
        }
        match (arg.as_str(), args.next()) {
            ("-u" | "--unpack", Some(name)) if valise.is_none() => valise = Some(name),
            _ => {
                eprintln!("usage: zmc [-u VALISE]");
                std::process::exit(2);
            }
        }
    }
    valise
}

/// Запуск із термінала (P-4.1): вікно — окремий процес, від'єднаний подвійним
/// `fork` і `setsid`, тож термінал вільний одразу, а закритий термінал (SIGHUP)
/// вікна не забирає. Ознака запуску з термінала — stdin; у від'єднаного він
/// уже `/dev/null`, тож удруге той не від'єднується. Вивід, що йшов у
/// термінал, — у `/dev/null`, а у файл (`run-zmc.sh`) лишається. З
/// `RUST_LOG` / `ZED_LOG` процес лишається в терміналі: лог іде туди.
fn detach_from_terminal() {
    use std::io::IsTerminal as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;
    if !std::io::stdin().is_terminal() || std::env::var_os("RUST_LOG").is_some() || std::env::var_os("ZED_LOG").is_some() {
        return;
    }
    let Some(exe) = mc_paths::install::exe() else { return };
    let mut args = std::env::args_os();
    let mut command = std::process::Command::new(exe);
    if let Some(name) = args.next() {
        command.arg0(name);
    }
    command.args(args).stdin(Stdio::null());
    if std::io::stdout().is_terminal() {
        command.stdout(Stdio::null());
    }
    if std::io::stderr().is_terminal() {
        command.stderr(Stdio::null());
    }
    // Не вдалось — вікно відкривається в цьому процесі, як раніше.
    if mc_paths::process::spawn_detached(&mut command).is_ok() {
        std::process::exit(0);
    }
}

/// Журнал Pult (P-4.4a): без `RUST_LOG` / `ZED_LOG` stderr — у
/// `$XDG_STATE_HOME/zmc/pult.log`, спільний для всіх вікон; з ними лог іде,
/// куди й ішов stderr (термінал, `target/zmc.log` у `run-zmc.sh`).
fn journal() {
    if std::env::var_os("RUST_LOG").is_none() && std::env::var_os("ZED_LOG").is_none() {
        let dir = mc_paths::state_dir();
        let path = dir.join("pult.log");
        if std::fs::create_dir_all(&dir).is_ok() && mc_paths::append::redirect_stderr(&path).is_ok() {
            mc_paths::append::keep(path);
        }
    }
    mc_paths::append::install_logger();
}

fn main() {
    // Версія, довідка й помилка в ключах — до шрифтів і рендера (`fc-match`,
    // `xrdb` і `gsettings` для них не потрібні, codeReview261006 WGF #99) і
    // до від'єднання: відповідь і код виходу лишаються в терміналі.
    let unpack = unpack_from_args();
    detach_from_terminal();
    text_rendering_like_vte();
    command_interface_env();
    // Журнал — до першого `ensure`: його stderr успадковується, і відмова
    // підняти Opsbox мусить лягти в `pult.log`, а не в `/dev/null` (R-103).
    journal();
    // З'єднання з Opsbox — до шрифтів, рендера й налаштувань: `ensure`
    // піднімає Opsbox паралельно з рештою старту. Після `command_interface_env`:
    // Opsbox, який він запускає, бере `PATH` із `zmc-cmd`.
    mc_shell::preconnect();
    // Гліфи — FreeType з легким хинтингом, як у gnome-terminal (DR-062).
    let lcd = mc_text::raster::install();

    let valise = unpack.or_else(mc_shell::default_valise);

    // Файли, процеси й SFTP — в Opsbox, тож фонова робота Pult — лише
    // підсвітка, мови й рендер: 4 потоки виконавця GPUI замість одного на
    // ядро і 2 потоки rayon (B-096, DR-134).
    gpui::set_background_thread_limit(4);
    let _ = rayon::ThreadPoolBuilder::new().num_threads(2).build_global();

    // I-1.12: без фіч wayland/x11 на gpui і gpui_platform вікно не з'являється
    // і жодної діагностики не буде. Фічі виставлені в Cargo.toml цього крейта.
    let app = gpui::Application::new_inaccessible(gpui_platform::current_platform(false))
        .with_assets(assets::Assets);

    app.run(move |cx: &mut App| {
        // Згладжування — як у налаштуваннях робочого столу (B-109): сіре чи
        // субпіксельне, обидва через FreeType (DR-062). `ZMC_SWASH=1` — усе
        // як у GPUI.
        if std::env::var_os("ZMC_SWASH").is_none() {
            cx.set_text_rendering_mode(match lcd {
                Some(_) => gpui::TextRenderingMode::Subpixel,
                None => gpui::TextRenderingMode::Grayscale,
            });
        }
        // §1.4: піднімаємо рівно те, без чого успадкований код падає.
        assets::Assets
            .load_fonts(cx)
            .expect("шрифти не завантажились");

        // §1.4: піднімаємо рівно те, без чого успадкований код падає.
        // Сховище налаштувань читає редактор.
        settings::init(cx);
        // Елемент редактора звертається до активної теми Zed при кожному кадрі.
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        // Крейти Zed беруть звідси версію застосунку (`AppVersion`).
        release_channel::init("0.21.0".parse().expect("версія"), cx);

        // Symlink робочого keymap — лише тут, на старті (SPEC key-place
        // KP-3.1); keymap, що не читається разом із `legacy` пакета, — пакет
        // зламаний (I-6.8a).
        let mut keymap_warnings = place_keymap_link();
        match load_keymap() {
            Ok(loaded) => keymap_warnings.extend(bind_keymap(cx, loaded)),
            Err(err) => panic!("{err}"),
        }
        cx.set_global(mc_shell::KeymapReload(bind_all_keys));
        cx.set_global(mc_shell::EditorFont(editor_font_settings));

        // Метрики без масштабу — для сесії до вікна; справжні, з масштабом
        // екрана, і з ними мінімум вікна (I-4.9) будуються у вікні нижче.
        let (font, font_size) = mc_shell::configured_font();
        let metrics = TextMetrics::new(font.clone(), mc_config::Appearance::default().font_family, font_size, 1., cx);
        keymap_warnings.extend(metrics.warning.clone());
        let min_size = mc_shell::min_window_size(&metrics);
        let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);

        // Перший кадр — справжній: `McShell` відкриває сесію й читає панелі
        // ще без вікна, а вікно відкривається, коли є що показати — перший
        // стан, питання людині чи межа часу (`McShell::wants_window`).
        editor_font_settings(&metrics, cx);
        let shell = cx.new(|cx| McShell::new(metrics, cx));
        shell.update(cx, |shell, cx| {
            // Shell і Run стартують із сесією, до вікна: розмір екрана — з
            // поля, яким вікно відкриється.
            shell.plan_window(bounds.size);
            shell.set_command_resolver(action_for);
            shell.set_stage_classes(stage_classes());
            for warning in std::mem::take(&mut keymap_warnings) {
                shell.warn(warning, cx);
            }
            shell.open_valise(valise.clone(), cx);
            shell.watch_desktop(cx);
            shell.start_show_limit(cx);
        });
        // Мови зі списку готуються у фоні, поки людина дивиться на панелі.
        let missing = mc_shell::preload_languages(cx);
        cx.background_spawn(async move {
            for name in missing.await {
                log::warn!("preload_languages: мови «{name}» нема серед доступних");
            }
        })
        .detach();
        let opened = std::cell::Cell::new(false);
        // До вікна `McShell` тримає лише цей спостерігач: без сильного
        // посилання він звільнився б разом із цим замиканням.
        let held = shell.clone();
        cx.observe(&shell, move |shell, cx| {
            let _held = &held;
            if opened.get() || !shell.read(cx).wants_window() {
                return;
            }
            opened.set(true);
            let font = font.clone();
            cx.defer(move |cx| open_main_window(shell, font, font_size, min_size, bounds, cx));
        })
        .detach();
    });
}

/// Вікно Pult над уже готовим `McShell`.
fn open_main_window(shell: gpui::Entity<McShell>, font: String, font_size: gpui::Pixels, min_size: gpui::Size<gpui::Pixels>, bounds: Bounds<gpui::Pixels>, cx: &mut App) {
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(min_size),
            app_id: Some("zmc".into()),
            ..Default::default()
        },
        |window, cx| {
            // Товщина й положення ліній квантуються до пристроєвих пікселів,
            // тому метрикам потрібен масштаб саме цього вікна.
            let metrics = TextMetrics::new(font, mc_config::Appearance::default().font_family, font_size, window.scale_factor(), cx);
            // Мінімум — з метрик цього вікна: знакомісце за масштабом 2 ширше,
            // ніж за масштабом 1 (WM-1.1, R-70).
            window.set_window_min_size(mc_shell::min_window_size(&metrics));
            editor_font_settings(&metrics, cx);
            shell.update(cx, |shell, cx| {
                shell.set_metrics(metrics);
                shell.attach_window(window, cx);
                shell.start_command_server(window, cx);
                shell.startup_menus(window, cx);
            });
            window.focus(&shell.focus_handle(cx), cx);
            // Закриття вікна — та сама команда Quit, що й
            // F10, з тими самими питаннями.
            let closing = shell.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                closing
                    .update(cx, |shell, cx| shell.window_should_close(window, cx))
                    .unwrap_or(true)
            });
            shell
        },
    )
    .expect("вікно не відкрилось");
    cx.activate(true);
}

/// Командний інтерфейс (CMD-SPEC CI-3.5): `zmc-cmd`, що лежить поруч із
/// бінарником (збірка з дерева), — першим у `PATH`. Сокет сесії
/// (`ZMC_SOCKET`) ставить shells сесії Opsbox (bigjob pult-opsbox P-6.7).
fn command_interface_env() {
    // Правило діє завжди (RE-6.1): і без нового каталогу — порожні
    // елементи `PATH` людини до дочірніх процесів не доходять (R-181).
    let dir = mc_paths::install::sibling("zmc-cmd").and_then(|cmd| cmd.parent().map(std::path::Path::to_path_buf));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let joined = mc_paths::searchpath::prepend(dir.as_slice(), Some(&path));
    // SAFETY: початок `main`, інших потоків ще нема.
    unsafe { std::env::set_var("PATH", joined) };
}

/// Текст як у gnome-terminal (cairo/FreeType): без гама-корекції й посилення
/// контрасту, які GPUI вмикає типово (гама 1,8) — з ними штрихи помітно
/// товщі (DR-049). Задане людиною в оточенні лишається.
fn text_rendering_like_vte() {
    for (name, value) in [
        ("ZED_FONTS_GAMMA", "1.0"),
        ("ZED_FONTS_GRAYSCALE_ENHANCED_CONTRAST", "0"),
        ("ZED_FONTS_SUBPIXEL_ENHANCED_CONTRAST", "0"),
    ] {
        if std::env::var_os(name).is_none() {
            // SAFETY: початок `main`, інших потоків ще нема.
            unsafe { std::env::set_var(name, value) };
        }
    }
}

/// Редактор Zed бере шрифт зі своїх налаштувань, і без них — типовий кегль 15
/// з «просторим» рядком: текст у редакторі більший і рідший, ніж у панелях
/// і переглядачі. Подаємо йому ті самі шрифт, кегль і висоту рядка, що в
/// сітки ZMC, і так само без лігатур (I-4.3).
///
/// Знакомісце редактора Zed — дробовий advance шрифта (при 125 dpi — 11,46 px),
/// а сітки, як у VTE, — цілий (11 px). Кегль редактора масштабується так, щоб
/// його знакомісце стало рівно сітковим: рядки редактора й mc однакові по
/// ширині. Курсор — блок, як у mcedit. Середню кнопку Zed не бере: PRIMARY
/// вставляє в каретку оболонка (B-189). Смуга номерів рядків — сталої ширини
/// на 7 цифр, як у MC (`LINE_STATE_WIDTH`, SPEC instant-open FO-7.6): ширина
/// не залежить від числа рядків, і вікно першого етапу F4 та репліка
/// переносяться на ту саму ширину. Запасу прокрутки нема, як у MC: каретка
/// може стояти на краю екрана, і правка там екран не зсуває.
fn editor_font_settings(metrics: &TextMetrics, cx: &mut App) {
    let size = f32::from(metrics.font_size) * f32::from(metrics.cell_width) / f32::from(metrics.advance);
    let settings = format!(
        r#"{{
            "buffer_font_family": "{family}",
            "buffer_font_size": {size},
            "buffer_font_features": {{ "calt": false }},
            "buffer_line_height": {{ "custom": {height} }},
            "cursor_shape": "block",
            "middle_click_paste": false,
            "vertical_scroll_margin": 0,
            "completions": {{ "words": "disabled" }},
            "show_completions_on_input": false,
            "gutter": {{ "min_line_number_digits": 7 }}
        }}"#,
        family = metrics.font.family,
        height = f32::from(metrics.line_height) / size,
    );
    gpui::BorrowAppContext::update_global::<settings::SettingsStore, _>(cx, |store, cx| {
        let result = store.set_user_settings(&settings, cx);
        if let settings::ParseStatus::Failed { error } = result.parse_status {
            log::error!("налаштування шрифту редактора: {error}");
        }
    });
}

/// Keymap `legacy` з даних пакета (I-6.8): `/usr/share/zmc/keymaps/` чи
/// сирці, коли ZMC запущено з `target/`. У бінарник keymap не вшито.
fn legacy_keymap_path() -> std::path::PathBuf {
    mc_paths::install::data("keymaps/legacy.keymap", concat!(env!("CARGO_MANIFEST_DIR"), "/assets/keymaps/legacy.keymap"))
}

/// Робочий keymap (I-6.8a): `~/.config/zmc/keymap`, зазвичай symlink на один
/// з файлів keymap; він цілий, інший під ним не лежить.
fn working_keymap_path() -> std::path::PathBuf {
    mc_config::config_dir().join("keymap").fs_path().to_path_buf()
}

/// Нема нічого з іменем робочого keymap — ZMC ставить symlink на `legacy`
/// пакета, тож у налаштуваннях видно, який keymap діє. Лише на старті (SPEC
/// key-place KP-3.1): перечитування посеред правки людини symlink не ставить.
fn place_keymap_link() -> Vec<String> {
    let path = working_keymap_path();
    let legacy = legacy_keymap_path();
    if std::fs::symlink_metadata(&path).is_ok() || !legacy.exists() {
        return Vec::new();
    }
    let placed = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::os::unix::fs::symlink(&legacy, &path));
    placed.err().map(|err| format!("{}: {err}", path.display())).into_iter().collect()
}

/// Робочий keymap. Файл є, а не читається (битий symlink — вибір людини,
/// його не перезаписуємо), чи його нема — `legacy` пакета на цей раз;
/// нема й його — помилка (на старті — panic, I-6.8a; при перечитуванні —
/// попередження, KP-3.2). Розділи — контексти інтерфейсу (I-6.9). Повертає
/// keymap, ім'я для попереджень і попередження.
fn load_keymap() -> Result<(mc_keymap::Keymap, String, Vec<String>), String> {
    let path = working_keymap_path();
    let legacy = legacy_keymap_path();
    let mut warnings = Vec::new();
    let (text, label) = match std::fs::read_to_string(&path) {
        Ok(text) => (text, path.display().to_string()),
        Err(err) => {
            // Файл є, а не читається — людина має знати, що її клавіші не діють.
            if std::fs::symlink_metadata(&path).is_ok() {
                warnings.push(format!("{}: {err}", path.display()));
            }
            // Без `legacy` пакет зламаний (DR-449).
            let text = std::fs::read_to_string(&legacy).map_err(|err| format!("keymap legacy of the package {}: {err}", legacy.display()))?;
            (text, legacy.display().to_string())
        }
    };
    let (mut keymap, parse_warnings) = mc_keymap::parse_with_warnings(&text);
    warnings.extend(parse_warnings.into_iter().map(|warning| format!("{label}: {warning}")));
    keymap.bindings = keymap_sections(keymap.bindings, &label, &mut warnings);
    Ok((keymap, label, warnings))
}

macro_rules! action_table {
    ($($name:literal => $action:expr),* $(,)?) => {
        /// Зіставляє іменовану команду MC з дією GPUI (I-6.1). Невідоме ім'я — це
        /// попередження і пропуск рядка, а не падіння (I-6.5).
        fn action_for(command: &str) -> Option<Box<dyn gpui::Action>> {
            match command {
                $($name => Some(Box::new($action) as Box<dyn gpui::Action>),)*
                _ => None,
            }
        }

        fn action_names() -> &'static [&'static str] {
            &[$($name),*]
        }
    };
}

action_table! {
        "Up" => Up,
        "Down" => Down,
        "PageUp" => PageUp,
        "PageDown" => PageDown,
        "Top" => Top,
        "Bottom" => Bottom,
        "Enter" => Enter,
        "CdParent" => CdParent,
        "ChangePanel" => ChangePanel,
        "Mark" => Mark,
        "ShowHidden" => ShowHidden,
        "Search" => Search,
        "Select" => Select,
        "Unselect" => Unselect,
        "SelectInvert" => SelectInvert,
        "CycleListingFormat" => CycleListingFormat,
        "DirSize" => DirSize,
        "Reread" => Reread,
        "Swap" => Swap,
        "SortByName" => SortByName,
        "SortByExt" => SortByExt,
        "SortByMTime" => SortByMTime,
        "SortBySize" => SortBySize,
        "Filter" => Filter::default(),
        "ChangeMode" => ChangeMode,
        "ChangeOwn" => ChangeOwn,
        "HistoryPrev" => HistoryPrev,
        "HistoryNext" => HistoryNext,
        "History" => History,
        "HotList" => HotList,
        "VfsList" => VfsList,
        "ValiseList" => ValiseList,
        "ValiseSave" => ValiseSave,
        "AgentNew" => AgentNew,
        "ClaudeMention" => ClaudeMention,
        "SessionList" => SessionList,
        "LanguageExtensions" => LanguageExtensions,
        "CodeIndex" => CodeIndex,
        "Reindex" => Reindex,
        "JumpBack" => JumpBack,
        "JumpForward" => JumpForward,
        "FindSymbol" => LspFindSymbol,
        "FindImplementations" => LspImplementations,
        "FileSymbols" => LspFileSymbols,
        "MoveCamp" => MoveCamp,
        "HotListAdd" => HotListAdd,
        "Find" => Find,
        "Panelize" => Panelize::default(),
        "PanelInfo" => PanelInfo::default(),
        "PanelQuickView" => PanelQuickView::default(),
        "PanelListing" => PanelListing::default(),
        "OptionsPanel" => OptionsPanel,
        "OptionsConfirm" => OptionsConfirm,
        "OptionsLayout" => OptionsLayout,
        "CommandRun" => CommandRun,
        "RunToPanels" => mc_shell::RunToPanels,
        "TerminalInterrupt" => mc_shell::TerminalInterrupt,
        "TerminalSuspend" => mc_shell::TerminalSuspend,
        "TerminalPageUp" => mc_shell::TerminalPageUp,
        "TerminalPageDown" => mc_shell::TerminalPageDown,
        "PromptPageUp" => mc_shell::PromptPageUp,
        "PromptPageDown" => mc_shell::PromptPageDown,
        "FreshPrompt" => mc_shell::FreshPrompt,
        // Стара назва — синонім для keymap людини (SH-11.5, R-348).
        "CommandRunNewShell" => mc_shell::FreshPrompt,
        "SuperFreshPrompt" => mc_shell::SuperFreshPrompt,
        "RunsPrev" => mc_shell::RunsPrev,
        "MainLogPrev" => mc_shell::RunsPrev,
        "RunsNext" => mc_shell::RunsNext,
        "MainLogNext" => mc_shell::RunsNext,
        "RunsView" => mc_shell::RunsView,
        "MainLogView" => mc_shell::RunsView,
        "RunsSearch" => mc_shell::RunsSearch,
        "MainLogSearch" => mc_shell::RunsSearch,
        "AnswerQuestion" => mc_shell::AnswerQuestion,
        "DismissQuestion" => mc_shell::DismissQuestion,
        "QuestionLeft" => mc_shell::QuestionLeft,
        "QuestionRight" => mc_shell::QuestionRight,
        "QuestionHome" => mc_shell::QuestionHome,
        "QuestionEnd" => mc_shell::QuestionEnd,
        "PromptLeft" => mc_shell::PromptLeft,
        "PromptRight" => mc_shell::PromptRight,
        "PromptHome" => mc_shell::PromptHome,
        "PromptEnd" => mc_shell::PromptEnd,
        "Shell" => Shell,
        "ShowShell" => mc_shell::ShowShell,
        "ViewLast" => mc_shell::ViewLast,
        "EditLast" => mc_shell::EditLast,
        "SaveModified" => mc_shell::SaveModified,
        "CommandHistoryPrev" => CommandHistoryPrev,
        "CommandHistoryNext" => CommandHistoryNext,
        "Link" => Link,
        "LinkSymbolic" => LinkSymbolic,
        "LinkSymbolicRelative" => LinkSymbolicRelative,
        "View" => View,
        "Edit" => Edit,
        "CompareFiles" => CompareFiles,
        "BackupFile" => mc_shell::BackupFile,
        "HunkNext" => HunkNext,
        "HunkPrev" => HunkPrev,
        "Merge" => Merge,
        "MergeOther" => MergeOther,
        "EditOther" => EditOther,
        "ShowSymbols" => ShowSymbols,
        "ShowNumbers" => ShowNumbers,
        "SplitFull" => SplitFull,
        "SplitEqual" => SplitEqual,
        "SplitMore" => SplitMore,
        "SplitLess" => SplitLess,
        "Tab2" => Tab2,
        "Tab3" => Tab3,
        "Tab4" => Tab4,
        "Tab8" => Tab8,
        "Redo" => Redo,
        "LeftQuick" => LeftQuick,
        "RightQuick" => RightQuick,
        "Home" => Home,
        "Sort" => Sort::default(),
        "Options" => OptionsConfig,
        "CompareDirs" => CompareDirs,
        "ViewFile" => ViewFile,
        "ViewFiltered" => ViewFiltered,
        "UserMenu" => UserMenu,
        "CopySingle" => CopySingle,
        "MoveSingle" => MoveSingle,
        "DeleteSingle" => DeleteSingle,
        "ViewRaw" => ViewRaw,
        "MarkdownStyle" => MarkdownStyle,
        "MarkdownFontBigger" => MarkdownFontBigger,
        "MarkdownFontSmaller" => MarkdownFontSmaller,
        "CdChild" => CdChild,
        "PanelOtherCd" => PanelOtherCd,
        "PanelOtherCdLink" => PanelOtherCdLink,
        "PanelOtherSync" => PanelOtherSync,
        "ScrollLeft" => ScrollLeft,
        "ScrollRight" => ScrollRight,
        "ScrollHome" => ScrollHome,
        "ScrollEnd" => ScrollEnd,
        "TopOnScreen" => TopOnScreen,
        "MiddleOnScreen" => MiddleOnScreen,
        "BottomOnScreen" => BottomOnScreen,
        "PutOtherTagged" => PutOtherTagged,
        "PutCurrentLink" => PutCurrentLink,
        "PutOtherLink" => PutOtherLink,
        "QuitQuiet" => QuitQuiet,
        "MenuLastSelected" => MenuLastSelected,
        "SortNext" => SortNext,
        "SortPrev" => SortPrev,
        "SortReverse" => SortReverse,
        "SortByVersion" => SortByVersion,
        "EditNew" => EditNew,
        "ExternalPanelize" => ExternalPanelize,
        "OptionsAppearance" => OptionsAppearance,
        "Jobs" => Jobs,
        "ChangeOwnAdvanced" => ChangeOwnAdvanced,
        "EditorViewerHistory" => EditorViewerHistory,
        "EditUserMenu" => EditUserMenu,
        "EditFileHighlightFile" => EditFileHighlightFile,
        "EditExtensionsFile" => EditExtensionsFile,
        "EditAlternative" => EditAlternative,
        "SetupListingFormat" => SetupListingFormat::default(),
        "MarkUp" => MarkUp,
        "MarkDown" => MarkDown,
        "SplitVertHoriz" => SplitVertHoriz,
        "Save" => Save,
        "PutCurrentSelected" => PutCurrentSelected,
        "PutCurrentFullSelected" => PutCurrentFullSelected,
        "PutCurrentPath" => PutCurrentPath,
        "PutOtherPath" => PutOtherPath,
        "PutCurrentTagged" => PutCurrentTagged,
        "Complete" => Complete,
        "PromptKillLine" => PromptKillLine,
        "PromptWordRubout" => PromptWordRubout,
        "PromptUndo" => PromptUndo,
        "PromptHistorySearch" => PromptHistorySearch,
        "PromptTransposeChars" => PromptTransposeChars,
        "PromptTransposeWords" => PromptTransposeWords,
        "PromptUpcaseWord" => PromptUpcaseWord,
        "PromptDowncaseWord" => PromptDowncaseWord,
        "PromptCapitalizeWord" => PromptCapitalizeWord,
        "PromptYankLastArg" => PromptYankLastArg,
        "CommandHistory" => CommandHistory,
        "About" => About,
        "ShowPanels" => mc_shell::ShowPanels,
        "ScreenNext" => ScreenNext,
        "ScreenPrev" => ScreenPrev,
        "ScreenList" => ScreenList,
        "SelectCodepage" => SelectCodepage,
        "ConnectSftp" => mc_shell::ConnectSftp::default(),
        "ClipboardCopy" => ClipboardCopy,
        "ClipboardCut" => ClipboardCut,
        "ClipboardPaste" => ClipboardPaste,
        "HexMode" => HexMode,
        "WrapMode" => WrapMode,
        "NroffMode" => NroffMode,
        "Goto" => Goto,
        "ScreenClose" => ScreenClose,
        "Copy" => Copy,
        "Move" => Move,
        "MakeDir" => MakeDir,
        "Delete" => Delete,
        "DeletePermanent" => DeletePermanent,
        "CommandPalette" => CommandPalette,
        "ShowMenu" => ShowMenu,
        "Quit" => Quit,
        "DialogOk" => DialogOk,
        "DialogCancel" => DialogCancel,
        "DialogNext" => DialogNext,
        "DialogPrev" => DialogPrev,
        "DialogToggle" => DialogToggle,
        "ConflictYes" => ConflictYes,
        "ConflictNo" => ConflictNo,
        "ConflictAll" => ConflictAll,
        "ConflictNone" => ConflictNone,
        "ConflictAppend" => ConflictAppend,
        "ConflictReget" => ConflictReget,
        "ConflictOlder" => ConflictOlder,
        "ConflictSmaller" => ConflictSmaller,
        "ConflictSizeDiffers" => ConflictSizeDiffers,
        "ConflictAbort" => ConflictAbort,
        "ConflictZeroGuard" => ConflictZeroGuard,
        "ErrorRetry" => ErrorRetry,
        "ErrorSkip" => ErrorSkip,
        "ErrorIgnoreAll" => ErrorIgnoreAll,
        "OpSkip" => OpSkip,
        "OpSuspend" => OpSuspend,
        "ChmodMark" => ChmodMark,
        "ChmodSetAll" => ChmodSetAll,
        "ChmodMarkedAll" => ChmodMarkedAll,
        "ChmodSetMarked" => ChmodSetMarked,
        "ChmodClearMarked" => ChmodClearMarked,
        "Left" => Left,
        "HalfPageDown" => HalfPageDown,
        "HalfPageUp" => HalfPageUp,
        "FindAgain" => FindAgain,
        "FindSuspend" => FindSuspend,
        "Right" => Right,
        "ChownSetAll" => ChownSetAll,
        "ChownSetGroups" => ChownSetGroups,
        "ChownSetUsers" => ChownSetUsers,
        "MenuNext" => MenuNext,
        "MenuPrev" => MenuPrev,
        "MenuFirst" => MenuFirst,
        "MenuLast" => MenuLast,
        "MenuRight" => MenuRight,
        "MenuLeft" => MenuLeft,
        "MenuRun" => MenuRun,
        "FullScreen" => mc_shell::FullScreen,
}

/// Команди секції `[editor]` MC — дії редактора Zed. `editor::init` ми не
/// викликаємо (відокремлення від Zed, SPEC §1.4), тож клавіш редактора Zed немає зовсім:
/// їх дає цей переклад keymap MC. Блоки, пошук і файлові команди MC — наші
/// дії `mc_shell`; решту, що без відповідника, пропущено.
macro_rules! editor_table {
    ($($($name:literal)|+ => $action:expr),* $(,)?) => {
        fn editor_action(command: &str) -> Option<Box<dyn gpui::Action>> {
            use editor::actions as e;
            use mc_shell::{MarkKind as K, Motion as M};
            // Функція, а не замикання: ім'я з тіла макроса видно в
            // аргументах лише як item (гігієна `macro_rules`).
            fn mark(kind: K, motion: M) -> Box<dyn gpui::Action> {
                Box::new(mc_shell::MarkMove { kind, motion })
            }
            Some(match command {
                $($($name)|+ => $action,)*
                _ => return None,
            })
        }

        /// Імена команд редактора — для класів першого етапу F4 (SPEC
        /// first-stage-edit FS-2.2).
        fn editor_commands() -> &'static [&'static str] {
            &[$($($name),+),*]
        }
    };
}

editor_table! {
        "Options" => Box::new(mc_shell::OptionsEditor),
        "OptionsSaveMode" => Box::new(mc_shell::OptionsSaveMode),
        "Up" => Box::new(zed_actions::editor::MoveUp),
        "Down" => Box::new(zed_actions::editor::MoveDown),
        // ←, →, Backspace, Delete — через fake half tabs (`McEditor::half_tab`).
        "Left" => Box::new(mc_shell::EditorLeft),
        "Right" => Box::new(mc_shell::EditorRight),
        "WordLeft" => Box::new(e::MoveToPreviousWordStart),
        "WordRight" => Box::new(e::MoveToNextWordEnd),
        "Enter" | "Return" => Box::new(e::Newline),
        "BackSpace" => Box::new(mc_shell::EditorBackspace),
        "Delete" => Box::new(mc_shell::EditorDelete),
        // Через вікно: екран доїжджає за кареткою, а не стрибає (SPEC §64).
        "PageUp" => Box::new(mc_shell::EditorMove { motion: M::PageUp }),
        "PageDown" => Box::new(mc_shell::EditorMove { motion: M::PageDown }),
        // Перший і останній рядок екрана (`mc.default.keymap:284–285`, R-34).
        "TopOnScreen" => Box::new(mc_shell::EditorMove { motion: M::PageTop }),
        "BottomOnScreen" => Box::new(mc_shell::EditorMove { motion: M::PageBottom }),
        // Доповнення слова (`mc.default.keymap:343`) — доповнення lscode
        // (SPEC lscode LC-5.6).
        "Complete" => Box::new(mc_shell::LspComplete),
        // По екранному рядку, коли рядки переносяться (DR-051). Через нашу
        // дію: на першому етапі F4 рядок, розрізаний межею вікна, — до
        // справжнього краю (SPEC instant-open FO-4.2).
        "Home" => Box::new(mc_shell::EditorMove { motion: M::Home }),
        "End" => Box::new(mc_shell::EditorMove { motion: M::End }),
        "Tab" => Box::new(e::Tab),
        // Історія документа — в Opsbox (bigjob doc-journal DJ-3.1).
        "Undo" => Box::new(mc_shell::EditUndo),
        "Redo" => Box::new(mc_shell::EditRedo),
        // Через нашу дію: на першому етапі F4 — краї файла, а не вікна
        // (SPEC first-stage-edit FS-4.2).
        "Top" => Box::new(mc_shell::EditorMove { motion: M::Top }),
        "Bottom" => Box::new(mc_shell::EditorMove { motion: M::Bottom }),
        "ScrollUp" => Box::new(mc_shell::EditorMove { motion: M::ScrollUp }),
        "ScrollDown" => Box::new(mc_shell::EditorMove { motion: M::ScrollDown }),
        "DeleteToWordBegin" => Box::new(e::DeleteToPreviousWordStart::default()),
        "DeleteToWordEnd" => Box::new(e::DeleteToNextWordEnd::default()),
        "DeleteLine" => Box::new(e::DeleteLine),
        "DeleteToEnd" => Box::new(e::DeleteToEndOfLine),
        // Буфер обміну — три команди вікна на всі назви MC (MK-2.1).
        "Store" => Box::new(mc_shell::ClipboardCopy),
        "Paste" => Box::new(mc_shell::ClipboardPaste),
        "Cut" => Box::new(mc_shell::ClipboardCut),
        // Виділення одне — блок MC; виділення Zed — лише курсор
        // (SPEC I-19.8).
        "Mark" => Box::new(mc_shell::BlockMark),
        "MarkColumn" => Box::new(mc_shell::BlockMarkColumn),
        "DeleteBlock" => Box::new(mc_shell::BlockDelete),
        "SelectInvert" => Box::new(mc_shell::BlockInvert),
        "MarkWord" => Box::new(mc_shell::BlockMarkWord),
        "MarkLine" => Box::new(mc_shell::BlockMarkLine),
        "MarkAll" => Box::new(mc_shell::BlockMarkAll),
        "Unmark" => Box::new(mc_shell::BlockUnmark),
        "Refresh" => Box::new(mc_shell::Refresh),
        "ParagraphUp" => Box::new(e::MoveToStartOfParagraph),
        "ParagraphDown" => Box::new(e::MoveToEndOfParagraph),
        "MarkParagraphUp" => mark(K::Stream, M::ParagraphUp),
        "MarkParagraphDown" => mark(K::Stream, M::ParagraphDown),
        "MarkToPageBegin" => mark(K::Stream, M::PageTop),
        "MarkToPageEnd" => mark(K::Stream, M::PageBottom),
        "MarkScrollUp" => mark(K::Stream, M::ScrollUp),
        "MarkScrollDown" => mark(K::Stream, M::ScrollDown),
        "InsertOverwrite" => Box::new(mc_shell::EditorInsertOverwrite),
        "Bookmark" => Box::new(mc_shell::EditorBookmark),
        "BookmarkFlush" => Box::new(mc_shell::EditorBookmarkFlush),
        "BookmarkNext" => Box::new(mc_shell::EditorBookmarkNext),
        "BookmarkPrev" => Box::new(mc_shell::EditorBookmarkPrev),
        "BlockShiftLeft" => Box::new(e::Outdent),
        "BlockShiftRight" => Box::new(e::Indent),
        "DeleteToHome" => Box::new(e::DeleteToBeginningOfLine::default()),
        "Copy" => Box::new(mc_shell::BlockCopy),
        "Move" => Box::new(mc_shell::BlockMove),
        "Remove" => Box::new(mc_shell::BlockRemove),
        // У редакторі History — переглянуті й редаговані файли.
        "History" => Box::new(mc_shell::EditorViewerHistory),
        "ShowNumbers" => Box::new(mc_shell::EditorShowNumbers),
        "WrapMode" => Box::new(mc_shell::EditorWrap),
        "Goto" => Box::new(mc_shell::EditorGoto),
        "SaveAs" => Box::new(mc_shell::EditorSaveAs),
        "InsertFile" => Box::new(mc_shell::EditorInsertFile),
        "BlockSave" => Box::new(mc_shell::EditorBlockSave),
        "CompareWithDisk" => Box::new(mc_shell::EditorCompareDisk),
        "SyntaxChoose" => Box::new(mc_shell::EditorSyntaxChoose),
        "SyntaxOnOff" => Box::new(mc_shell::EditorSyntaxOnOff),
        "InsertLiteral" => Box::new(mc_shell::EditorInsertLiteral),
        "Date" => Box::new(mc_shell::EditorDate),
        "ParagraphFormat" => Box::new(mc_shell::EditorParagraphFormat),
        "Sort" => Box::new(mc_shell::EditorSort),
        "ExternalCommand" => Box::new(mc_shell::EditorExternalCommand),
        // Назви mcedit («Back from / Forward to declaration») для тієї самої
        // історії, що в переглядачі (SPEC §65).
        "FilePrev" => Box::new(mc_shell::JumpBack),
        "FileNext" => Box::new(mc_shell::JumpForward),
        "Find" => Box::new(mc_shell::LspDefinition),
        "FindUsages" => Box::new(mc_shell::LspUsages),
        "TypeInfo" => Box::new(mc_shell::LspHover),
        "Search" => Box::new(mc_shell::EditorSearch),
        "SearchContinue" => Box::new(mc_shell::EditorSearchContinue),
        "Replace" => Box::new(mc_shell::EditorReplace),
        "ReplaceContinue" => Box::new(mc_shell::EditorReplaceContinue),
        "MarkLeft" => mark(K::Stream, M::Left),
        "MarkRight" => mark(K::Stream, M::Right),
        "MarkUp" => mark(K::Stream, M::Up),
        "MarkDown" => mark(K::Stream, M::Down),
        "MarkToWordBegin" => mark(K::Stream, M::WordLeft),
        "MarkToWordEnd" => mark(K::Stream, M::WordRight),
        "MarkToHome" => mark(K::Stream, M::Home),
        "MarkToEnd" => mark(K::Stream, M::End),
        "MarkToFileBegin" => mark(K::Stream, M::Top),
        "MarkToFileEnd" => mark(K::Stream, M::Bottom),
        "MarkPageUp" => mark(K::Stream, M::PageUp),
        "MarkPageDown" => mark(K::Stream, M::PageDown),
        "MarkColumnLeft" => mark(K::Column, M::Left),
        "MarkColumnRight" => mark(K::Column, M::Right),
        "MarkColumnUp" => mark(K::Column, M::Up),
        "MarkColumnDown" => mark(K::Column, M::Down),
        "MarkColumnPageUp" => mark(K::Column, M::PageUp),
        "MarkColumnPageDown" => mark(K::Column, M::PageDown),
        "MatchBracket" => Box::new(e::MoveToEnclosingBracket),
        "BlockOpenBracket" => Box::new(mc_shell::EditorBlockOpen),
        "BlockCloseBracket" => Box::new(mc_shell::EditorBlockClose),
}

/// Команди `[viewer]`, що в переглядачі значать інше, ніж у панелях.
fn viewer_action(command: &str) -> Option<Box<dyn gpui::Action>> {
    Some(match command {
        "Search" => Box::new(mc_shell::ViewerSearchDialog),
        "SearchForward" => Box::new(mc_shell::ViewerSearchForward),
        "SearchBackward" => Box::new(mc_shell::ViewerSearchBackward),
        "SearchContinue" => Box::new(mc_shell::ViewerSearchContinue),
        "SearchForwardContinue" => Box::new(mc_shell::ViewerSearchForwardContinue),
        "SearchBackwardContinue" => Box::new(mc_shell::ViewerSearchBackwardContinue),
        "SearchOppositeContinue" => Box::new(mc_shell::ViewerSearchOppositeContinue),
        "Left" => Box::new(mc_shell::ViewerLeft),
        "Right" => Box::new(mc_shell::ViewerRight),
        "LeftQuick" => Box::new(mc_shell::ViewerLeftQuick),
        "RightQuick" => Box::new(mc_shell::ViewerRightQuick),
        "Home" => Box::new(mc_shell::ViewerLineStart),
        "End" => Box::new(mc_shell::ViewerLineEnd),
        "FileNext" => Box::new(mc_shell::ViewerFileNext),
        "FilePrev" => Box::new(mc_shell::ViewerFilePrev),
        // У переглядачі History — переглянуті й редаговані файли.
        "History" => Box::new(mc_shell::EditorViewerHistory),
        // Позначене — у буфер обміну командою вікна (MK-2.1).
        "Store" => Box::new(mc_shell::ClipboardCopy),
        _ => return None,
    })
}

/// Команди термінала, що звуться так само, як команди панелей.
fn terminal_action(command: &str) -> Option<Box<dyn gpui::Action>> {
    Some(match command {
        "Paste" => Box::new(mc_shell::ClipboardPaste),
        "Copy" => Box::new(mc_shell::ClipboardCopy),
        _ => return None,
    })
}

/// Класи дій першого етапу F4 (SPEC first-stage-edit FS-2.3, action-scope
/// AS-2.1): пари (дія, клас) з реєстру — редактора, який над редактором
/// перекриває спільний, і спільного. Шукаються рівністю дій, тож перший
/// запис дії — її клас.
fn stage_classes() -> mc_shell::StageClasses {
    let mut classes: Vec<(Box<dyn gpui::Action>, mc_shell::StageClass)> = Vec::new();
    for command in editor_commands() {
        if let (Some(action), Some(class)) = (editor_action(command), mc_shell::editor_command_class(command)) {
            classes.push((action, class));
        }
    }
    for command in action_names() {
        if let Some(action) = action_for(command) {
            classes.push((action, mc_shell::global_command_class(command)));
        }
    }
    mc_shell::StageClasses::new(classes)
}

/// Дія команди keymap у контексті: команди редактора й переглядача мають
/// свої значення, решта — спільні.
fn context_action(context: &str, command: &str) -> Option<Box<dyn gpui::Action>> {
    // `None = клавіша` — скасувати прив'язку в контексті (SPEC §35.2).
    if command == "None" {
        return Some(Box::new(gpui::NoAction));
    }
    match context {
        "terminal" | "shellterm" => terminal_action(command).or_else(|| action_for(command)),
        "editor" => editor_action(command).or_else(|| action_for(command)),
        "viewer" => viewer_action(command).or_else(|| action_for(command)),
        _ => action_for(command),
    }
}

/// Перечитати робочий keymap і перев'язати всі клавіші (B-050). Keymap, що
/// не прочитався, старих прив'язок не знімає (SPEC key-place KP-3.2).
fn bind_all_keys(cx: &mut App) -> Vec<String> {
    match load_keymap() {
        Ok(loaded) => bind_keymap(cx, loaded),
        Err(err) => vec![format!("{err}: the keys stay as they were")],
    }
}

/// Дія імені команди в розділі — одне правило для прив'язок і шпаргалки:
/// крім команд реєстру — користувацькі команди (CMD CM-5.2), і ще не
/// покладені теж: каталоги читаються в мить натискання (CI-6.8), і скрипт,
/// покладений після старту, діє без перезапуску; нема його й тоді —
/// повідомлення при натисканні (CI-6.9, R-144).
fn command_action(context: &str, command: &str, known_user: bool) -> Option<Box<dyn gpui::Action>> {
    let user = || Some(Box::new(mc_shell::RunUserCommand { name: command.to_string() }) as Box<dyn gpui::Action>);
    if known_user {
        return user();
    }
    context_action(context, command).or_else(|| mc_cmd::usercmd::valid_name(command).then(user).flatten())
}

/// Робочий keymap (I-6.8a) — у `KeyPlace` (SPEC key-place KP-1.5): Ctl-F11
/// і прив'язки keymap поверх, таблиця `[input]`, шпаргалка.
/// Невідоме ім'я — попередження й пропуск рядка (CI-6.9).
fn bind_keymap(cx: &mut App, (keymap, label, mut warnings): (mc_keymap::Keymap, String, Vec<String>)) -> Vec<String> {
    let dirs = [
        mc_paths::package_commands_dir(mc_cmd::SOURCE_COMMANDS).fs_path().to_path_buf(),
        mc_paths::SYSTEM_COMMANDS.into(),
        mc_paths::user_commands_dir().fs_path().to_path_buf(),
    ];
    let commands = mc_cmd::usercmd::scan(&dirs, &mut Vec::new());
    let known_user = |command: &str| commands.iter().any(|c| c.name == command);
    let hints = hint_blocks(keymap.hints, &known_user, &label, &mut warnings);
    cx.set_global(mc_shell::KeyHintList(hints));
    // `[input]` — команди правки полів вводу й Prompt (I-6.17): не прив'язки
    // GPUI, а таблиця поля, бо поле бере клавішу з `on_key_down`.
    let (input, parsed): (Vec<_>, Vec<_>) = keymap.bindings.into_iter().partition(|binding| binding.context == "input");
    let mut input_keys = Vec::new();
    for binding in input {
        match mc_shell::InputCommand::from_name(&binding.command) {
            Some(command) => input_keys.extend(binding.keystrokes.iter().map(|key| (key.clone(), command))),
            None => warnings.push(format!("{label}: [input] unknown command \"{}\"", binding.command)),
        }
    }
    mc_shell::set_input_keys(input_keys);
    let (rows, bindings) = gpui_bindings(parsed, &known_user, &label, &mut warnings);
    mc_shell::keyplace::bind(cx, rows, bindings, context_action);
    warnings
}

/// Прив'язки GPUI з рядків keymap (без `[input]`): Ctl-F11 і рядки поверх.
/// Повертає рядки в порядку прив'язок і самі прив'язки.
fn gpui_bindings(mut rows: Vec<mc_keymap::Binding>, known_user: &dyn Fn(&str) -> bool, label: &str, warnings: &mut Vec<String>) -> (Vec<mc_keymap::Binding>, Vec<KeyBinding>) {
    // `None` — першим: пізніша прив'язка GPUI перекриває ранішу, і інакше
    // `ShowShell = F2` вище за `None = F2` клавішу вбивав би, а нижче — ні.
    rows.sort_by_key(|binding| binding.command != "None");
    // На весь екран — на будь-якому екрані й поверх діалогів, тож без
    // контексту keymap; keymap може її перекрити.
    let mut bindings = vec![KeyBinding::new("ctrl-f11", mc_shell::FullScreen, None)];
    bindings.extend(key_bindings(rows.clone(), |binding| {
        let action = command_action(&binding.context, &binding.command, known_user(&binding.command));
        if action.is_none() {
            warnings.push(format!("{label}: unknown command \"{}\"", binding.command));
        }
        action
    }));
    (rows, bindings)
}

/// Шпаргалка оверлея підказок (KH-3.4): команди — в дії за тим самим
/// правилом імені, що й прив'язки (`command_action`, SPEC key-place KP-2.6).
/// Те саме ім'я в редакторі, переглядачі й терміналі буває різною дією, тож
/// команда несе всі свої дії, а оверлей бере ту, що діє там, де фокус; у полі
/// вводу — ще й команду `[input]`. Невідомий блок чи команда — попередження й
/// пропуск, як для прив'язок.
fn hint_blocks(
    hints: Option<Vec<mc_keymap::HintBlock>>,
    known_user: &dyn Fn(&str) -> bool,
    label: &str,
    warnings: &mut Vec<String>,
) -> Option<Vec<(String, Vec<mc_shell::HintCommand>)>> {
    let mut out = Vec::new();
    for hint in hints? {
        if !mc_shell::HINT_BLOCKS.contains(&hint.block.as_str()) {
            warnings.push(format!("{label}: [hints] unknown block \"{}\"", hint.block));
            continue;
        }
        let mut commands = Vec::new();
        for name in hint.commands {
            let mut actions: Vec<Box<dyn gpui::Action>> = Vec::new();
            if name != "None" {
                for context in ["filemanager", "editor", "viewer", "terminal"] {
                    if let Some(action) = command_action(context, &name, known_user(&name))
                        && !actions.iter().any(|known| known.partial_eq(action.as_ref()))
                    {
                        actions.push(action);
                    }
                }
            }
            let input = mc_shell::InputCommand::from_name(&name);
            if actions.is_empty() && input.is_none() {
                warnings.push(format!("{label}: [hints] unknown command \"{name}\""));
                continue;
            }
            commands.push(mc_shell::HintCommand { name, actions, input });
        }
        out.push((hint.block, commands));
    }
    Some(out)
}

/// Розділи keymap — контексти інтерфейсу (I-6.9) чи їх предикат
/// (`[code || shell]`). Розділів MC (`[panel]`, `[X:xmap]`) нема: сумісності з
/// keymap MC нема (K-2). Розділ без відповідника — попередження, а не
/// прив'язки, що мовчки ніколи не спрацюють.
fn keymap_sections(parsed: Vec<mc_keymap::Binding>, label: &str, warnings: &mut Vec<String>) -> Vec<mc_keymap::Binding> {
    let mut unknown: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(parsed.len());
    for binding in parsed {
        // Контексти — з таблиці інтерфейсу (OP-6.5); `rawkey` прив'язок не має.
        // `[input]` — не контекст, а команди правки полів (I-6.17).
        let known = |part: &str| part == "input" || (part != "rawkey" && mc_shell::KEY_CONTEXTS.iter().any(|known| known.name == part));
        if !binding.context.split("||").all(|part| known(part.trim())) {
            if !unknown.contains(&binding.context) {
                unknown.push(binding.context.clone());
            }
            continue;
        }
        out.push(binding);
    }
    for section in unknown {
        warnings.push(format!("{label}: section [{section}] is not supported — ignored"));
    }
    out
}

/// Прив'язки GPUI з рядків keymap; `action` — дія команди рядка.
fn key_bindings(
    parsed: Vec<mc_keymap::Binding>,
    mut action: impl FnMut(&mc_keymap::Binding) -> Option<Box<dyn gpui::Action>>,
) -> Vec<KeyBinding> {
    let mut bindings = Vec::new();
    for binding in parsed {
        let Some(action) = action(&binding) else {
            continue;
        };
        // Розділ keymap — контекст GPUI (`[menu]` MC — `mcmenu`, `gpui_context`).
        let context = binding.context.split("||").map(|part| mc_shell::gpui_context(part.trim())).collect::<Vec<_>>().join(" || ");
        let Ok(predicate) = gpui::KeyBindingContextPredicate::parse(&context) else {
            log::warn!("keymap: контекст «{}»", binding.context);
            continue;
        };
        let predicate: std::rc::Rc<gpui::KeyBindingContextPredicate> = predicate.into();
        for keystroke in &binding.keystrokes {
            // KeyBinding::new панікує на нерозібраній клавіші, тому спершу
            // перевіряємо кожен акорд окремо (N-2.4).
            if let Some(bad) = keystroke
                .split_whitespace()
                .find(|chord| gpui::Keystroke::parse(chord).is_err())
            {
                log::warn!("keymap: GPUI не розуміє клавішу «{bad}»");
                continue;
            }
            // Фізичні F13–F20 — близнюки Sht-F3…F10, одразу за оригіналом:
            // напис бере перший (I-6.12, SPEC key-place KP-4.1).
            for keys in std::iter::once(keystroke.clone()).chain(mc_keymap::f13_twin(keystroke)) {
                if let Ok(key) = KeyBinding::load(&keys, action.boxed_clone(), Some(predicate.clone()), false, None, &gpui::DummyKeyboardMapper) {
                    bindings.push(key);
                }
            }
        }
    }
    bindings
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keymap `legacy` із сирців: тести перевіряють файли, що постачаються.
    const LEGACY_KEYMAP: &str = include_str!("../assets/keymaps/legacy.keymap");

    /// Обидва keymap, що постачаються (I-6.8): кожна перевірка — на обох.
    const KEYMAPS: [(&str, &str); 2] =
        [("legacy", LEGACY_KEYMAP), ("zmcergo", include_str!("../assets/keymaps/zmcergo.keymap"))];

    /// Прив'язки keymap із розділами, як їх бере вікно.
    fn keymap_bindings(source: &str) -> Vec<mc_keymap::Binding> {
        let (keymap, warnings) = mc_keymap::parse_with_warnings(source);
        assert!(warnings.is_empty(), "{warnings:?}");
        let mut warnings = Vec::new();
        let bindings = keymap_sections(keymap.bindings, "keymap", &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        bindings
    }

    /// `zmcergo` відрізняється від `legacy` лише тим, що перелічує
    /// `doc/zmcergo.md`: кожна розбіжність — рядком `ERGO_KEYS` (порожні
    /// клавіші — команда без клавіші), решта збігається. Нова команда в
    /// `legacy` без рядка тут — і в `zmcergo` з тією самою клавішею.
    #[test]
    fn keymap_легасі_й_ерго() {
        let [(_, legacy), (_, ergo)] = KEYMAPS;
        let (legacy, ergo) = (mc_keymap::parse(legacy), mc_keymap::parse(ergo));
        let keys = |keymap: &mc_keymap::Keymap| -> std::collections::BTreeMap<(String, String), Vec<String>> {
            keymap.bindings.iter().map(|b| ((b.context.clone(), b.command.clone()), b.keystrokes.clone())).collect()
        };
        let (legacy, ergo) = (keys(&legacy), keys(&ergo));
        let gpui = |key: &str| mc_keymap::parse(&format!("[editor]\nX = {key}\n")).bindings[0].keystrokes.clone();
        // Контекст, команда, клавіші в `zmcergo` (порожньо — клавіші нема): ліва
        // зона, клавіші видалення, без Emacs і readline на Ctl, без Ctl-x, без
        // Alt-< і Alt->, ряд Alt+F, сигнали термінала (DR-519…DR-527).
        const ERGO_KEYS: &[(&str, &str, &str)] = &[
            ("editor", "BackSpace", "BkSp"),
            ("editor", "Bottom", "Ctl-End"),
            ("editor", "Delete", "Del"),
            ("editor", "DeleteBlock", ""),
            ("editor", "DeleteLine", "Ctl-Sht-BkSp; Ctl-Sht-Del"),
            ("editor", "DeleteToEnd", "Ctl-Del"),
            ("editor", "DeleteToHome", "Ctl-BkSp"),
            ("editor", "DeleteToWordEnd", "Alt-Del"),
            ("editor", "Mark", ""),
            ("editor", "MarkColumn", ""),
            ("editor", "Top", "Ctl-Home"),
            ("editor", "Undo", "Ctl-z; Alt-z; Ctl-u"),
            ("editor", "WordRight", "Ctl-Right"),
            ("filemanager", "Bottom", "End"),
            ("filemanager", "BottomOnScreen", ""),
            ("filemanager", "ChangeMode", ""),
            ("filemanager", "ChangeOwn", ""),
            ("filemanager", "ChangePanel", "Tab"),
            ("filemanager", "ClaudeMention", ""),
            ("filemanager", "CompareDirs", ""),
            ("filemanager", "CompareFiles", ""),
            ("filemanager", "Down", "Down"),
            ("filemanager", "ExternalPanelize", ""),
            ("filemanager", "Find", "Alt-F7"),
            ("filemanager", "History", "F1; Alt-\\"),
            ("filemanager", "HistoryNext", ""),
            ("filemanager", "HistoryPrev", ""),
            ("filemanager", "HotListAdd", ""),
            ("filemanager", "Jobs", ""),
            ("filemanager", "Link", ""),
            ("filemanager", "LinkSymbolic", "Alt-F5"),
            ("filemanager", "LinkSymbolicRelative", ""),
            ("filemanager", "Mark", "Ins"),
            ("filemanager", "MiddleOnScreen", ""),
            ("filemanager", "PageUp", "PgUp"),
            ("filemanager", "PanelInfo", ""),
            ("filemanager", "PanelQuickView", ""),
            ("filemanager", "PutCurrentLink", ""),
            ("filemanager", "PutOtherLink", ""),
            ("filemanager", "PutOtherTagged", ""),
            ("filemanager", "Top", "Home"),
            ("filemanager", "TopOnScreen", ""),
            ("filemanager", "Up", "Up"),
            ("filemanager", "VfsList", ""),
            ("input", "Backspace", ""),
            ("input", "Delete", ""),
            ("input", "DeleteLine", "Ctl-Sht-BkSp; Ctl-Sht-Del"),
            ("input", "DeleteToEnd", "Ctl-Del"),
            ("input", "DeleteToHome", "Ctl-BkSp"),
            ("input", "DeleteToWordEnd", "Alt-Del"),
            ("input", "End", ""),
            ("input", "Home", ""),
            ("input", "Left", ""),
            ("input", "Right", ""),
            ("input", "WordLeft", ""),
            ("input", "WordRight", ""),
            ("input", "Yank", ""),
            ("menu", "DialogCancel", "Esc; F9; F10"),
            ("menu", "MenuFirst", "Home"),
            ("menu", "MenuLast", "End"),
            ("menu", "MenuLeft", "Left"),
            ("menu", "MenuNext", "Down"),
            ("menu", "MenuPrev", "Up"),
            ("menu", "MenuRight", "Right"),
            ("prompt", "PromptCapitalizeWord", ""),
            ("prompt", "PromptDowncaseWord", ""),
            ("prompt", "PromptKillLine", ""),
            ("prompt", "PromptTransposeChars", ""),
            ("prompt", "PromptTransposeWords", ""),
            ("prompt", "PromptUndo", "Ctl-z; Alt-z"),
            ("prompt", "PromptUpcaseWord", ""),
            ("prompt", "PromptWordRubout", ""),
            ("prompt", "PutCurrentPath", "Alt-a"),
            ("prompt", "PutCurrentTagged", ""),
            ("prompt", "PutOtherPath", "Alt-A"),
            ("shellterm", "TerminalInterrupt", "Alt-c"),
            ("shellterm", "TerminalSuspend", "Alt-z"),
            ("terminal", "TerminalInterrupt", "Alt-c"),
            ("terminal", "TerminalSuspend", "Alt-z"),
            ("viewer", "Bottom", "End; Ctl-End; Ctl-PgDn; G"),
            ("viewer", "ClaudeMention", ""),
            ("viewer", "Down", "j; e; Del; Down; Enter"),
            ("viewer", "End", ""),
            ("viewer", "Home", ""),
            ("viewer", "PageDown", "f; Space; PgDn"),
            ("viewer", "PageUp", "b; PgUp; BkSp"),
            ("viewer", "Top", "Home; Ctl-Home; Ctl-PgUp; g"),
            ("viewer", "Up", "k; y; Ins; Up"),
            ("zmc", "ClipboardCopy", "Ctl-Ins; Alt-c"),
            ("zmc", "ClipboardCut", "Sht-Del; Alt-x"),
            ("zmc", "ClipboardPaste", "Sht-Ins; Alt-v"),
        ];
        let mut expected = legacy.clone();
        for (context, command, key) in ERGO_KEYS {
            let slot = (context.to_string(), command.to_string());
            if key.is_empty() {
                assert!(legacy.contains_key(&slot), "прибрано, чого нема в legacy: {slot:?}");
                expected.remove(&slot);
            } else {
                expected.insert(slot, gpui(key));
            }
        }
        for slot in expected.keys().chain(ergo.keys()) {
            assert_eq!(ergo.get(slot), expected.get(slot), "{slot:?}");
        }
        // Команди `[input]` обох keymap — відомі полю вводу.
        for (context, command) in ergo.keys().chain(legacy.keys()) {
            if context == "input" {
                assert!(mc_shell::InputCommand::from_name(command).is_some(), "{command}");
            }
        }
    }

    /// Шпаргалка постачених keymap (KH-3.4): усі блоки й команди відомі.
    #[test]
    fn шпаргалка_keymap() {
        for (name, source) in KEYMAPS {
            let mut warnings = Vec::new();
            let hints = hint_blocks(mc_keymap::parse(source).hints, &|_| false, name, &mut warnings);
            assert_eq!(warnings, Vec::<String>::new());
            assert_eq!(hints.map(|blocks| blocks.len()), Some(mc_shell::HINT_BLOCKS.len()), "{name}");
        }
        let mut warnings = Vec::new();
        let hints = hint_blocks(mc_keymap::parse("[hints]\nPanel = Copy\nFile = Copy; Nope\n").hints, &|_| false, "t", &mut warnings);
        assert_eq!(warnings, vec!["t: [hints] unknown block \"Panel\"", "t: [hints] unknown command \"Nope\""]);
        assert_eq!(hints.map(|blocks| blocks.len()), Some(1));
        assert_eq!(hint_blocks(None, &|_| false, "t", &mut warnings).map(|blocks| blocks.len()), None);
    }

    /// Розділи keymap у зворотному порядку: той самий текст, інше
    /// розташування розділів.
    fn reversed_sections(source: &str) -> String {
        let mut sections: Vec<String> = Vec::new();
        for line in source.lines() {
            if line.trim_start().starts_with('[') || sections.is_empty() {
                sections.push(String::new());
            }
            let last = sections.last_mut().expect("розділ є");
            last.push_str(line);
            last.push('\n');
        }
        sections.reverse();
        sections.concat()
    }

    /// Дії клавіші `key` у ланцюгу контекстів `stack`, у порядку спроб GPUI.
    fn chain_actions(source: &str, stack: &[&str], key: &str) -> Vec<String> {
        let bindings = key_bindings(mc_keymap::parse(source).bindings, |binding| context_action(&binding.context, &binding.command));
        let keymap = gpui::Keymap::new(bindings);
        let contexts: Vec<gpui::KeyContext> = stack.iter().map(|name| gpui::KeyContext::parse(name).unwrap()).collect();
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        let (bindings, _) = keymap.bindings_for_input(&[keystroke], &contexts);
        bindings.iter().map(|binding| binding.action().name().to_string()).collect()
    }

    /// Keymap GPUI з keymap пакета, як його ставить `bind_keymap`.
    fn gpui_keymap(source: &str) -> gpui::Keymap {
        let rows: Vec<_> = keymap_bindings(source).into_iter().filter(|binding| binding.context != "input").collect();
        let mut warnings = Vec::new();
        let (_, bindings) = gpui_bindings(rows, &|_| false, "keymap", &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        gpui::Keymap::new(bindings)
    }

    fn place(section: &str) -> mc_shell::keyplace::Place {
        mc_shell::keyplace::Place::section(section)
    }

    /// SPEC key-place KP-2.1, R-08: що клавіша робить у місці повернення
    /// паузи вирішує keymap цього місця — F2 у редакторі зберігає, у
    /// порівнянні — теж, на панелях веде в shell.
    #[test]
    fn клавіша_в_місці() {
        for (name, source) in KEYMAPS {
            let keymap = gpui_keymap(source);
            let f2 = gpui::Keystroke::parse("f2").unwrap();
            let command = |section: &str| mc_shell::keyplace::command_name_in(&keymap, &f2, &place(section));
            assert_eq!(command("editor").as_deref(), Some("SaveModified"), "{name}");
            assert_eq!(command("diffviewer").as_deref(), Some("Save"), "{name}");
            assert_eq!(command("filemanager").as_deref(), Some("ShowShell"), "{name}");
            let ctrl_o = gpui::Keystroke::parse("ctrl-o").unwrap();
            assert_eq!(mc_shell::keyplace::command_name_in(&keymap, &ctrl_o, &place("editor")).as_deref(), Some("Shell"), "{name}");
        }
    }

    /// SPEC key-place KP-1.3, R-49: клавіша команди в місці — перша з рядка
    /// keymap, яку тут ніхто не затулив, однаково для меню, оверлея й
    /// `zmc-cmd`.
    #[test]
    fn клавіша_команди_в_місці() {
        let keymap = gpui_keymap(LEGACY_KEYMAP);
        let key = |action: &dyn gpui::Action, section: &str| mc_shell::keyplace::key_in(&keymap, action, &place(section));
        assert_eq!(key(&mc_shell::ClipboardCopy, "filemanager").as_deref(), Some("Ctl-Ins"));
        assert_eq!(key(&mc_shell::Search, "filemanager").as_deref(), Some("Ctl-s"));
        assert_eq!(key(&mc_shell::History, "filemanager").as_deref(), Some("F1"));
        assert_eq!(key(&mc_shell::Mark, "filemanager").as_deref(), Some("Ins"));
        assert_eq!(key(&mc_shell::Mark, "prompt").as_deref(), Some("Ins"));
        assert_eq!(key(&mc_shell::FreshPrompt, "filemanager").as_deref(), Some("F12"));
        assert_eq!(key(&mc_shell::SaveModified, "editor").as_deref(), Some("F2"));
        assert_eq!(key(&mc_shell::ShowShell, "editor"), None, "F2 у редакторі — SaveModified");
        assert_eq!(key(&mc_shell::RunsView, "runs").as_deref(), Some("F3"));
    }

    /// SPEC key-place KP-2.2, R-410, R-476: рядок, що пізніше забрав
    /// клавішу, прибирає її з напису; розділ переходів, записаний інакше, дає
    /// ті самі написи.
    #[test]
    fn напис_не_бере_затуленої_клавіші() {
        let keymap = gpui_keymap("[filemanager]\nCopy = F5; Ctl-x c\nSwap = F5\n");
        let key = |action: &dyn gpui::Action| mc_shell::keyplace::key_in(&keymap, action, &place("filemanager"));
        assert_eq!(key(&mc_shell::Copy).as_deref(), Some("Ctl-x c"));
        assert_eq!(key(&mc_shell::Swap).as_deref(), Some("F5"));
        for section in ["code || shell", "shell || code", "code||shell"] {
            let keymap = gpui_keymap(&format!("[{section}]\nShowShell = F2\n[editor]\nNone = F2\n"));
            let key = |place: &str| mc_shell::keyplace::key_in(&keymap, &mc_shell::ShowShell, &mc_shell::keyplace::Place::section(place));
            assert_eq!(key("filemanager").as_deref(), Some("F2"), "{section}");
            assert_eq!(key("editor"), None, "{section}");
        }
    }

    /// SPEC key-place KP-2.4, R-47, R-253: команди екранів `zmc-cmd` — з
    /// поточних рядків keymap, з однією клавішею, як у меню.
    #[test]
    fn команди_екранів_з_поточного_keymap() {
        let rows: Vec<_> = keymap_bindings(LEGACY_KEYMAP).into_iter().filter(|binding| binding.context != "input").collect();
        let keymap = gpui_keymap(LEGACY_KEYMAP);
        let commands = mc_shell::keyplace::screen_commands_in(&keymap, &rows, context_action);
        let find = |context: &str, name: &str| commands.iter().find(|c| c.context == context && c.name == name);
        assert!(find("editor", "DeleteToHome").is_none(), "legacy не прив'язує DeleteToHome");
        let up = find("viewer", "Up").expect("viewer Up");
        assert!(up.key.as_deref().is_some_and(|key| !key.contains(';')), "{:?}", up.key);
        let source = "[editor]\nDeleteToHome = Ctl-Sht-BkSp\n";
        let rows = keymap_bindings(source);
        let commands = mc_shell::keyplace::screen_commands_in(&gpui_keymap(source), &rows, context_action);
        assert_eq!(commands.iter().map(|c| (c.name.as_str(), c.key.as_deref())).collect::<Vec<_>>(), vec![("DeleteToHome", Some("Ctl-Sht-BkSp"))]);
    }

    /// SPEC key-place KP-4.1, R-69: фізична F13 — та сама команда, що
    /// Sht-F3, а напис — Sht-F3.
    #[test]
    fn f13_як_sht_f3() {
        let keymap = gpui_keymap(LEGACY_KEYMAP);
        for (physical, written) in [("f13", "shift-f3"), ("f16", "shift-f6"), ("f20", "shift-f10")] {
            let name = |key: &str| mc_shell::keyplace::command_name_in(&keymap, &gpui::Keystroke::parse(key).unwrap(), &place("filemanager"));
            assert_eq!(name(physical), name(written), "{physical}");
            assert!(name(physical).is_some(), "{physical}");
        }
        assert_eq!(mc_shell::keyplace::key_in(&keymap, &mc_shell::ViewRaw, &place("filemanager")).as_deref(), Some("Sht-F3"));
    }

    /// MK-2.4: у кожному місці вікна Ctl-Ins, Sht-Del і Sht-Ins першими
    /// ведуть у три команди буфера обміну, хоч би якою назвою MC їх
    /// прив'язано; Ctl-c програмі в терміналі — сигнал, а не копіювання
    /// (DR-451), а в Prompt — копіювання.
    #[test]
    fn буфер_обміну_в_кожному_місці() {
        let stacks: &[&[&str]] = &[
            &["zmc", "code", "filemanager", "prompt"],
            &["zmc", "code", "filemanager", "prompt", "question"],
            &["zmc", "code", "filemanager"],
            &["zmc", "shell", "runs", "prompt"],
            &["zmc", "shell", "shellterm", "prompt"],
            &["zmc", "shell", "shellterm"],
            &["zmc", "shell", "terminal"],
            &["zmc", "code", "editor"],
            &["zmc", "code", "viewer"],
            &["zmc", "code", "diffviewer"],
            &["zmc", "dialog"],
            &["zmc", "mcmenu"],
        ];
        let short = |name: &String| name.rsplit("::").next().unwrap_or(name).to_string();
        for (keymap, source) in KEYMAPS {
            for stack in stacks {
                for (key, want) in [("ctrl-insert", "ClipboardCopy"), ("shift-delete", "ClipboardCut"), ("shift-insert", "ClipboardPaste")] {
                    let first = chain_actions(source, stack, key).first().map(short);
                    assert_eq!(first.as_deref(), Some(want), "{keymap} {stack:?} {key}");
                }
            }
            for stack in [&["zmc", "shell", "terminal"][..], &["zmc", "shell", "shellterm"]] {
                assert!(!chain_actions(source, stack, "ctrl-c").iter().any(|name| short(name) == "ClipboardCopy"), "{keymap} {stack:?}");
            }
            for stack in [&["zmc", "shell", "runs", "prompt"][..], &["zmc", "shell", "shellterm", "prompt"]] {
                assert_eq!(chain_actions(source, stack, "ctrl-c").first().map(short).as_deref(), Some("ClipboardCopy"), "{keymap} {stack:?}");
            }
        }
    }

    /// SL-5.10, SL-17.1, R-100: хто бере Enter, Tab і Esc, вирішує
    /// вкладеність контекстів (питання глибше за Prompt, Prompt глибше за
    /// господаря місця), а не порядок розділів keymap: перестановка розділів
    /// нічого не міняє.
    #[test]
    fn ланцюг_клавіш_не_залежить_від_порядку_розділів() {
        let reversed = reversed_sections(LEGACY_KEYMAP);
        let cases: &[(&[&str], &str, &[&str])] = &[
            (&["zmc", "code", "filemanager", "prompt"], "enter", &["CommandRun", "Enter"]),
            (&["zmc", "code", "filemanager", "prompt", "question"], "enter", &["AnswerQuestion", "CommandRun", "Enter"]),
            (&["zmc", "code", "filemanager", "prompt"], "tab", &["Complete", "ChangePanel"]),
            (&["zmc", "shell", "runs", "prompt"], "enter", &["CommandRun"]),
            (&["zmc", "code", "filemanager", "prompt", "quicksearch"], "escape", &["DialogCancel"]),
        ];
        for source in [LEGACY_KEYMAP, reversed.as_str()] {
            for (stack, key, expected) in cases {
                let actions = chain_actions(source, stack, key);
                let names: Vec<&str> = actions.iter().map(|name| name.rsplit("::").next().unwrap_or(name)).collect();
                // Першою — перша очікувана, решта — далі в тому самому порядку.
                assert_eq!(names.first(), expected.first(), "{stack:?} {key}: {names:?}");
                let mut rest = names.iter();
                for want in expected.iter() {
                    assert!(rest.any(|name| name == want), "{stack:?} {key}: {want} не в ланцюгу {names:?}");
                }
            }
        }
    }

    /// SPEC first-stage-edit FS-2.2: команда редактора без класу валить
    /// тест, а не мовчки стає правкою; одна дія GPUI — один клас. Дія — з
    /// даними: різні рухи `MarkMove` — різні дії й можуть мати різні класи
    /// (action-scope AS-2.1).
    #[test]
    fn команди_реєстру_мають_клас_першого_етапу() {
        let mut seen: Vec<(Box<dyn gpui::Action>, mc_shell::StageClass, String)> = Vec::new();
        let mut check = |command: &str, action: Option<Box<dyn gpui::Action>>, class: Option<mc_shell::StageClass>| {
            let Some(action) = action else { return };
            let Some(class) = class else { panic!("{command}: нема класу першого етапу (FS-2.2)") };
            if let Some((_, known, by)) = seen.iter().find(|(known, _, _)| known.partial_eq(action.as_ref()))
                && *known != class
            {
                panic!("{} — {command}: {class:?}, а {by}: {known:?}", action.name());
            }
            seen.push((action, class, command.to_string()));
        };
        for command in action_names() {
            check(command, action_for(command), Some(mc_shell::global_command_class(command)));
        }
        for command in editor_commands() {
            check(command, editor_action(command), mc_shell::editor_command_class(command));
        }
        let classes = stage_classes();
        let down = editor_action("MarkDown").unwrap();
        let end = editor_action("MarkToFileEnd").unwrap();
        assert_eq!(down.name(), end.name());
        assert_eq!(classes.of(down.as_ref()), mc_shell::StageClass::Move(mc_shell::Scope::Piece));
        assert_eq!(classes.of(end.as_ref()), mc_shell::StageClass::Whole);
    }

    /// Дія, що доходить до редактора першого етапу з меню чи з клавіші
    /// keymap пакета, є в таблиці класів, а не падає в типовий клас
    /// (action-scope AS-2.3, R-96, R-392): пункт меню не несе дії повз
    /// реєстр.
    #[test]
    fn дії_редактора_мають_клас_з_таблиці() {
        let classes = stage_classes();
        for action in mc_shell::editor_menu_actions() {
            assert!(classes.known(action.as_ref()).is_some(), "пункт меню: {} {action:?}", action.name());
        }
        for keymap in [include_str!("../assets/keymaps/legacy.keymap"), include_str!("../assets/keymaps/zmcergo.keymap")] {
            let mut layers = 0;
            for binding in mc_keymap::parse(keymap).bindings {
                if binding.context != "editor" && binding.context != "code || shell" || binding.command == "None" {
                    continue;
                }
                layers += usize::from(binding.context == "code || shell");
                let Some(action) = context_action("editor", &binding.command) else { continue };
                assert!(classes.known(action.as_ref()).is_some(), "[{}] {}: {}", binding.context, binding.command, action.name());
            }
            assert!(layers > 0, "розділ переходів не знайдено");
        }
    }

    #[test]
    fn команди_реєстру_мають_дію() {
        let missing: Vec<String> = mc_cmd::registry::builtin()
            .into_iter()
            .filter(|spec| spec.bare && action_for(&spec.name).is_none())
            .map(|spec| spec.name)
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    /// Зворотний бік: кожна команда файлового менеджера з вбудованого
    /// keymap є в реєстрі — інакше нова команда мовчки випадає з протоколу.
    #[test]
    fn команди_keymap_є_в_реєстрі() {
        let names: std::collections::HashSet<String> =
            mc_cmd::registry::builtin().into_iter().map(|spec| spec.name).collect();
        let mut missing = Vec::new();
        for (_, source) in KEYMAPS {
            for binding in keymap_bindings(source) {
                if binding.context == "filemanager" && !names.contains(&binding.command) && !missing.contains(&binding.command) {
                    missing.push(binding.command);
                }
            }
        }
        assert!(missing.is_empty(), "{missing:?}");
    }

    /// Кожна клавіша обох keymap записана правильно (PRD §7.4) і розбирається
    /// GPUI, а кожна команда має дію: інакше прив'язка мовчки відпадає (так
    /// було з `ctrl-\\` для hotlist).
    #[test]
    fn усі_клавіші_keymap_розбираються() {
        let mut bad = Vec::new();
        for (name, source) in KEYMAPS {
            // Попередження розбору — неправильний запис клавіші чи рядок.
            let (keymap, warnings) = mc_keymap::parse_with_warnings(source);
            bad.extend(warnings.into_iter().map(|warning| format!("{name}: {warning}")));
            for binding in keymap.bindings {
                for key in &binding.keystrokes {
                    if !key.split_whitespace().all(|chord| gpui::Keystroke::parse(chord).is_ok()) {
                        bad.push(format!("{name} [{}] {} = {key}", binding.context, binding.command));
                    }
                    // Напис — той самий запис, що в keymap (K-13).
                    if mc_keymap::translate(&mc_keymap::display(key)).as_deref() != Some(key.as_str()) {
                        bad.push(format!("{name} [{}] {}: напис {} не вертається в {key}", binding.context, binding.command, mc_keymap::display(key)));
                    }
                }
                // `[input]` — команди поля вводу, не дії GPUI (I-6.17).
                let known = if binding.context == "input" {
                    mc_shell::InputCommand::from_name(&binding.command).is_some()
                } else {
                    context_action(&binding.context, &binding.command).is_some()
                };
                if !known {
                    bad.push(format!("{name} [{}] невідома команда {}", binding.context, binding.command));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// I-23.7: кожна команда з таблиці `action_for` має прив'язку в
    /// дефолтному keymap або свідомо без неї.
    #[test]
    fn кожна_дія_має_бінд() {
        let keymap_commands: std::collections::HashSet<String> =
            keymap_bindings(LEGACY_KEYMAP).into_iter().map(|binding| binding.command).collect();

        // Дії, що свідомо не мають клавіші в дефолтному keymap: діалоги
        // конфліктів і помилок (гарячі літери кнопок), Chmod/Chown кнопки,
        // підменю Options, дії лише з меню, стара назва клавіші.
        const EXEMPT: &[&str] = &[
            "About",
            "MainLogPrev",
            "CommandRunNewShell",
            "MainLogNext",
            "MainLogView",
            "MainLogSearch",
            "BackupFile",
            "ChangeOwnAdvanced",
            "ChmodSetAll",
            "ChmodMarkedAll",
            "ChmodSetMarked",
            "ChmodClearMarked",
            "ChownSetAll",
            "ChownSetGroups",
            "ChownSetUsers",
            "ConflictYes",
            "ConflictNo",
            "ConflictAll",
            "ConflictNone",
            "ConflictAppend",
            "ConflictReget",
            "ConflictOlder",
            "ConflictSmaller",
            "ConflictSizeDiffers",
            "ConflictAbort",
            "ConflictZeroGuard",
            "ConnectSftp",
            "EditExtensionsFile",
            "EditFileHighlightFile",
            "EditUserMenu",
            "ErrorRetry",
            "ErrorSkip",
            "ErrorIgnoreAll",
            "Filter",
            "FindAgain",
            "FindSuspend",
            "FullScreen",
            "LanguageExtensions",
            "CodeIndex",
            "Reindex",
            "OpSkip",
            "OpSuspend",
            "Options",
            "OptionsAppearance",
            "OptionsConfirm",
            "OptionsLayout",
            "OptionsPanel",
            "PanelListing",
            "ScrollHome",
            "ScrollEnd",
            // Покинута сесія — аварійний стан: список з'являється сам (DR-518).
            "SessionList",
            // Ctl-z на Run — програмі; на панелі ведуть F1 і Ctl-o (DR-524).
            "RunToPanels",
            // У legacy ^C і ^Z програмі дають самі Ctl-c і Ctl-z (DR-525).
            "TerminalInterrupt",
            "TerminalSuspend",
            "SetupListingFormat",
            "SortByVersion",
            "SortNext",
            "SortPrev",
            "SortReverse",
            "ValiseSave",
            "ViewFile",
        ];

        let missing: Vec<&str> = action_names()
            .iter()
            .copied()
            .filter(|name| !keymap_commands.contains(*name) && !EXEMPT.contains(name))
            .collect();
        assert!(
            missing.is_empty(),
            "дії без бінда в keymap legacy і без EXEMPT: {missing:?}"
        );
    }
}
