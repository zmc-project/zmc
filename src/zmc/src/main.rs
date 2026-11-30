//! Точка входу ZMC (§3.5 специфікації).

use gpui::{App, AppContext as _, Bounds, Focusable as _, KeyBinding, WindowBounds, WindowOptions, px, size};
use mc_shell::{
    Bottom, CdParent, ChangePanel, ConflictAbort, ConflictAll, ConflictAppend, ConflictNo,
    ConflictNone, ConflictOlder, ConflictReget, ConflictSizeDiffers, ConflictSmaller, ConflictYes,
    ConflictZeroGuard, Copy,
    CycleListingFormat, Delete, DialogCancel, DialogOk, DirSize, Down, Enter, Filter, MakeDir,
    CdQuick, ChangeMode, ChangeOwn, DialogNext, DialogPrev, DialogToggle,
    Find, Goto, HexMode, History, HistoryNext, HistoryPrev, HotList, HotListAdd, VfsList, ValiseList, ValiseSave, MoveCamp, SessionList, LanguageExtensions, CodeIndex, Reindex, LspFindSymbol, LspImplementations, LspFileSymbols, AgentNew, ClaudeMention, ProjectList, PanelInfo,
    About, CommandHistory, CommandHistoryNext, CommandHistoryPrev, CommandRun, CompareFiles,
    Complete, PromptKillLine, PromptHistorySearch, PromptTransposeChars, PromptTransposeWords, PromptUpcaseWord, PromptDowncaseWord, PromptCapitalizeWord, PromptYankLastArg, ClipboardCopy, ClipboardCut, ClipboardPaste, Edit, HunkNext,
    HunkPrev, Link, MergeOther, EditOther, ShowSymbols, ShowNumbers, SplitFull, SplitEqual,
    SplitMore, SplitLess, Tab2, Tab3, Tab4, Tab8, Redo, LeftQuick, RightQuick, Home, Sort, OptionsConfig, CompareDirs, ViewFile,
    ViewFiltered, EditSymlink, UserMenu, CopySingle, MoveSingle, DeleteSingle, ViewRaw, MarkdownStyle, MarkdownFontBigger, MarkdownFontSmaller, CdChild, PanelOtherCd, PanelOtherCdLink, PanelOtherSync, ScrollLeft, ScrollRight, ScrollHome, ScrollEnd, TopOnScreen, MiddleOnScreen, BottomOnScreen, PutOtherTagged, PutCurrentLink, PutOtherLink, QuitQuiet, MenuLastSelected, SortNext, SortPrev, SortReverse, SortByVersion, EditNew, ExternalPanelize, OptionsAppearance, Jobs, ChangeOwnAdvanced, EditorViewerHistory, EditUserMenu, EditFileHighlightFile, EditExtensionsFile, SetupListingFormat, MarkUp, MarkDown,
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
    let Ok(exe) = std::env::current_exe() else { return };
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

fn main() {
    // Версія, довідка й помилка в ключах — до шрифтів і рендера (`fc-match`,
    // `xrdb` і `gsettings` для них не потрібні, codeReview261006 WGF #99) і
    // до від'єднання: відповідь і код виходу лишаються в терміналі.
    let unpack = unpack_from_args();
    detach_from_terminal();
    text_rendering_like_vte();
    command_interface_env();
    // З'єднання з Opsbox — до шрифтів, рендера й налаштувань: `attach`
    // піднімає Opsbox паралельно з рештою старту. Після `command_interface_env`:
    // Opsbox, який він запускає, бере `PATH` із `zmc-cmd`.
    mc_shell::preconnect();
    // Гліфи — FreeType з легким хинтингом, як у gnome-terminal (DR-062).
    let lcd = mc_text::raster::install();
    zlog::init();
    // Діагностика: з `RUST_LOG` / `ZED_LOG` лог іде в stderr (`run-zmc.sh`
    // кладе його в target/zmc.log). Без них — тиша, як і було.
    if std::env::var_os("RUST_LOG").is_some() || std::env::var_os("ZED_LOG").is_some() {
        zlog::init_output_stderr();
    }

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
        release_channel::init("0.19.0".parse().expect("версія"), cx);

        let mut keymap_warnings = bind_all_keys(cx);
        cx.set_global(mc_shell::KeymapReload(|cx| {
            cx.clear_key_bindings();
            bind_all_keys(cx)
        }));
        cx.set_global(mc_shell::MenuShortcuts(|| [menu_shortcuts(), editor_menu_shortcuts()]));

        // Метрики рахуються без масштабу лише заради мінімального розміру
        // вікна; справжні, з масштабом екрана, будуються у вікні нижче.
        let (font, font_size) = mc_shell::configured_font();
        let metrics = TextMetrics::new(font.clone(), font_size, 1., cx);
        // I-4.9: мінімум 80x24 знакомісця при поточному кеглі.
        let min_size = size(metrics.width_of(80), mc_shell::line_height(&metrics) * 24.);
        let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);

        // Перший кадр — справжній: `McShell` відкриває сесію й читає панелі
        // ще без вікна, а вікно відкривається, коли є що показати — перший
        // стан, питання людині чи межа часу (`McShell::wants_window`).
        editor_font_settings(&metrics, cx);
        let shell = cx.new(|cx| McShell::new(metrics, cx));
        shell.update(cx, |shell, cx| {
            // Shell і Run стартують із сесією, до вікна: розмір екрана — з
            // поля, яким вікно відкриється.
            shell.plan_window(bounds.size, cx);
            shell.set_menu_shortcuts(menu_shortcuts());
            shell.set_editor_menu_shortcuts(editor_menu_shortcuts());
            shell.set_command_resolver(action_for);
            shell.set_screen_commands(screen_commands(), context_action);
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
            let metrics = TextMetrics::new(font, font_size, window.scale_factor(), cx);
            editor_font_settings(&metrics, cx);
            shell.update(cx, |shell, cx| {
                shell.set_metrics(metrics);
                shell.attach_window(window, cx);
                shell.start_command_server(window, cx);
                shell.startup_menus(window, cx);
            });
            window.focus(&shell.focus_handle(cx), cx);
            // Кнопка закриття вікна й Alt+F4 — та сама команда Quit, що й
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
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
    else {
        return;
    };
    if !dir.join("zmc-cmd").is_file() {
        return;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&path).any(|p| p == dir) {
        return;
    }
    let joined = mc_paths::searchpath::prepend(&[dir], Some(&path));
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
/// ширині. Курсор — блок, як у mcedit. Смуга номерів рядків — сталої ширини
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

/// Дефолтний keymap — вбудований ресурс (I-6.8). Користувацький накладається
/// зверху; поки що його читання — робота §22.
const DEFAULT_KEYMAP: &str = include_str!("../assets/default.keymap");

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

        #[cfg(test)]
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
        "CdQuick" => CdQuick,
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
        "FindSymbol" => LspFindSymbol,
        "FindImplementations" => LspImplementations,
        "FileSymbols" => LspFileSymbols,
        "ProjectList" => ProjectList,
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
        "TerminalPageUp" => mc_shell::TerminalPageUp,
        "TerminalPageDown" => mc_shell::TerminalPageDown,
        "FreshPrompt" => mc_shell::FreshPrompt,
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
        "LinkSymbolicEdit" => EditSymlink,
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

/// Розділ переходів між шарами (SPEC §35.3): F11, Ctrl+O, Alt+` діють і
/// в панелях, і в редакторі — меню показує їх теж.
const LAYERS_CONTEXT: &str = "code || shell";

/// Прив'язки розділу `context`, а за ним — розділу переходів. Keymap людини
/// — першим: меню показує її клавіші (codeReview260927 WGF #92).
fn bindings_with_layers(context: &str) -> Vec<mc_keymap::Binding> {
    let user = std::fs::read_to_string(mc_config::config_dir().join("keymap").fs_path()).unwrap_or_default();
    let mut bindings = mc_keymap::parse(&user);
    bindings.extend(mc_keymap::parse(DEFAULT_KEYMAP));
    let (own, layers): (Vec<_>, Vec<_>) = bindings
        .into_iter()
        .filter(|binding| binding.context == context || binding.context == LAYERS_CONTEXT)
        .partition(|binding| binding.context == context);
    own.into_iter().chain(layers).collect()
}

/// Перша клавіша кожної команди файлового менеджера — для правої колонки
/// меню (`menu_arrange` бере її з keymap).
fn menu_shortcuts() -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    // Команди Prompt живуть у [prompt] (SL-5.10), а меню їх показує теж.
    let mut bindings = bindings_with_layers("filemanager");
    bindings.extend(bindings_with_layers("prompt"));
    for binding in bindings {
        if let Some(first) = binding.keystrokes.first() {
            // Меню шукає за іменем дії, а команда keymap може зватися
            // інакше (`LinkSymbolicEdit` → `EditSymlink`).
            if let Some(action) = action_for(&binding.command)
                && let Some(name) = action.name().rsplit("::").next()
            {
                map.entry(name.to_string()).or_insert_with(|| first.clone());
            }
            map.entry(binding.command).or_insert_with(|| first.clone());
        }
    }
    map
}

/// Клавіші для меню редактора: за іменем дії, яку дає `editor_action`.
fn editor_menu_shortcuts() -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for binding in bindings_with_layers("editor") {
        if let Some(first) = binding.keystrokes.first()
            && let Some(action) = editor_action(&binding.command).or_else(|| action_for(&binding.command))
            && let Some(name) = action.name().rsplit("::").next()
        {
            map.entry(name.to_string()).or_insert_with(|| first.clone());
        }
    }
    // «Save» у меню — F2, хоч F2 і `SaveModified`: незмінений файл F2 веде в
    // shell, змінений — зберігає (SPEC §35.2).
    if let Some(key) = map.get("SaveModified").cloned() {
        map.entry("Save".to_string()).or_insert(key);
    }
    map
}

/// Команди секції `[editor]` MC — дії редактора Zed. `editor::init` ми не
/// викликаємо (відокремлення від Zed, SPEC §1.4), тож клавіш редактора Zed немає зовсім:
/// їх дає цей переклад keymap MC. Блоки, пошук і файлові команди MC — наші
/// дії `mc_shell`; решту, що без відповідника, пропущено.
fn editor_action(command: &str) -> Option<Box<dyn gpui::Action>> {
    use editor::actions as e;
    use mc_shell::{MarkKind as K, Motion as M};
    let mark = |kind, motion| -> Box<dyn gpui::Action> { Box::new(mc_shell::MarkMove { kind, motion }) };
    Some(match command {
        // Діалогу Save mode нема: секція [Save mode] editor.conf (DR-055, B-031).
        "OptionsSaveMode" => Box::new(mc_shell::OptionsEditor),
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
        "PageUp" => Box::new(e::MovePageUp::default()),
        "PageDown" => Box::new(e::MovePageDown::default()),
        // Перший і останній рядок екрана (`mc.default.keymap:284–285`, R-34).
        "TopOnScreen" => Box::new(mc_shell::EditorMove { motion: M::PageTop }),
        "BottomOnScreen" => Box::new(mc_shell::EditorMove { motion: M::PageBottom }),
        // Доповнення слова (`mc.default.keymap:343`) — доповнення lscode
        // (SPEC lscode LC-5.6).
        "Complete" => Box::new(mc_shell::LspComplete),
        // По екранному рядку, коли рядки переносяться (DR-051).
        "Home" => Box::new(e::MoveToBeginningOfLine {
            stop_at_soft_wraps: true,
            stop_at_indent: false,
        }),
        "End" => Box::new(e::MoveToEndOfLine {
            stop_at_soft_wraps: true,
        }),
        "Tab" => Box::new(e::Tab),
        // Історія документа — в Opsbox (bigjob doc-journal DJ-3.1).
        "Undo" => Box::new(mc_shell::EditUndo),
        "Redo" => Box::new(mc_shell::EditRedo),
        "Top" => Box::new(e::MoveToBeginning),
        "Bottom" => Box::new(e::MoveToEnd),
        "ScrollUp" => Box::new(e::LineUp),
        "ScrollDown" => Box::new(e::LineDown),
        "DeleteToWordBegin" => Box::new(e::DeleteToPreviousWordStart::default()),
        "DeleteToWordEnd" => Box::new(e::DeleteToNextWordEnd::default()),
        "DeleteLine" => Box::new(e::DeleteLine),
        "DeleteToEnd" => Box::new(e::DeleteToEndOfLine),
        "Store" => Box::new(mc_shell::BlockStore),
        "Paste" => Box::new(mc_shell::BlockPaste),
        "Cut" => Box::new(mc_shell::BlockCut),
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
        // «Back from / Forward to declaration» MC; без переходів — сусідній
        // Code screen (bigjob language-servers).
        "FilePrev" => Box::new(mc_shell::LspBack),
        "FileNext" => Box::new(mc_shell::LspForward),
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
        _ => return None,
    })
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
        // Виділене мишею в переглядачі-редакторі — у кліпборд.
        "Store" => Box::new(mc_shell::BlockStore),
        _ => return None,
    })
}

/// Команди термінала, що звуться так само, як команди панелей.
fn terminal_action(command: &str) -> Option<Box<dyn gpui::Action>> {
    Some(match command {
        "Paste" => Box::new(mc_shell::TerminalPaste),
        "Copy" => Box::new(mc_shell::TerminalCopy),
        _ => return None,
    })
}

/// Команди редактора, переглядача й diff для командного інтерфейсу
/// (CX-2.1, B-106): кожна команда їхніх розділів keymap, що має дію, з її
/// клавішами.
fn screen_commands() -> Vec<mc_shell::ScreenCommand> {
    let mut commands: Vec<mc_shell::ScreenCommand> = Vec::new();
    for binding in mc_keymap::parse(DEFAULT_KEYMAP) {
        let Some(context) = ["editor", "viewer", "diffviewer"].into_iter().find(|c| *c == binding.context) else { continue };
        if binding.command == "None" || context_action(context, &binding.command).is_none() {
            continue;
        }
        let keys = binding.keystrokes.join("; ");
        match commands.iter_mut().find(|c| c.context == context && c.name == binding.command) {
            Some(known) => {
                known.keys.push_str("; ");
                known.keys.push_str(&keys);
            }
            None => commands.push(mc_shell::ScreenCommand { context, name: binding.command, keys }),
        }
    }
    commands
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

/// Усі клавіші: keymap ZMC, Ctrl+F11, keymap людини поверх, клавіші
/// Markdown. Повертає попередження keymap людини. Так і при старті, і коли
/// людина змінила свій keymap (B-050).
fn bind_all_keys(cx: &mut App) -> Vec<String> {
    bind_keys(cx);
    // На весь екран — на будь-якому екрані й поверх діалогів, тож без
    // контексту keymap; keymap користувача може її перекрити.
    cx.bind_keys([KeyBinding::new("ctrl-f11", mc_shell::FullScreen, None)]);
    let warnings = bind_user_keys(cx);
    mc_shell::bind_markdown_keys(cx);
    warnings
}

fn bind_keys(cx: &mut App) {
    let bindings = key_bindings(mc_keymap::parse(DEFAULT_KEYMAP), |binding| {
        let action = context_action(&binding.context, &binding.command);
        if action.is_none() {
            log::warn!("keymap: невідома команда «{}»", binding.command);
        }
        action
    });
    cx.bind_keys(bindings);
}

/// Keymap користувача (`~/.config/zmc/keymap`, формат MC, K-2) — поверх
/// дефолтного: його клавіші перекривають дефолтні. Крім команд реєстру —
/// користувацькі команди (CMD CM-5.2); невідоме ім'я — попередження й
/// пропуск рядка (CI-6.9).
fn bind_user_keys(cx: &mut App) -> Vec<String> {
    let path = mc_config::config_dir().join("keymap").fs_path().to_path_buf();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    let dirs = [
        mc_paths::package_commands_dir(mc_cmd::SOURCE_COMMANDS).fs_path().to_path_buf(),
        mc_paths::SYSTEM_COMMANDS.into(),
        mc_paths::user_commands_dir().fs_path().to_path_buf(),
    ];
    let commands = mc_cmd::usercmd::scan(&dirs, &mut Vec::new());
    let mut parsed = user_sections(mc_keymap::parse(&text), &path, &mut warnings);
    // `None` — першим: пізніша прив'язка GPUI перекриває ранішу, і інакше
    // `ShowShell = f2` вище за `None = f2` клавішу вбивав би, а нижче — ні.
    parsed.sort_by_key(|binding| binding.command != "None");
    let bindings = key_bindings(parsed, |binding| {
        let command = binding.command.as_str();
        let known_user = commands.iter().any(|c| c.name == command);
        let action = if known_user {
            Some(Box::new(mc_shell::RunUserCommand { name: command.to_string() }) as Box<dyn gpui::Action>)
        } else {
            context_action(&binding.context, command)
        };
        if action.is_none() {
            warnings.push(format!("{}: unknown command \"{command}\"", path.display()));
        }
        action
    });
    cx.bind_keys(bindings);
    warnings
}


/// Розділи keymap MC — на контексти інтерфейсу: панелі живуть у
/// `filemanager`, hex-перегляд — у `viewer`, `[X:xmap]` — клавіші після
/// Ctrl+X у контексті X (`ExtendedKeyMap`). Розділ без відповідника —
/// попередження, а не прив'язки, що мовчки ніколи не спрацюють.
fn user_sections(
    parsed: Vec<mc_keymap::Binding>,
    path: &std::path::Path,
    warnings: &mut Vec<String>,
) -> Vec<mc_keymap::Binding> {
    let mut unknown: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(parsed.len());
    for mut binding in parsed {
        let (context, prefix) = match binding.context.as_str() {
            "panel" | "main" => ("filemanager", false),
            "viewer:hex" => ("viewer", false),
            section => match section.strip_suffix(":xmap") {
                Some(base) => (base, true),
                None => (section, false),
            },
        };
        // Предикат шарів (`[code || shell]`) з типового keymap — теж розділ.
        // Контексти — з таблиці інтерфейсу (OP-6.5); `rawkey` прив'язок не має.
        let known = |part: &str| part != "rawkey" && mc_shell::KEY_CONTEXTS.iter().any(|known| known.name == part);
        if !context.split("||").all(|part| known(part.trim())) {
            if !unknown.contains(&binding.context) {
                unknown.push(binding.context.clone());
            }
            continue;
        }
        binding.context = context.to_string();
        if prefix {
            for keystroke in &mut binding.keystrokes {
                *keystroke = format!("ctrl-x {keystroke}");
            }
        }
        out.push(binding);
    }
    for section in unknown {
        warnings.push(format!("{}: section [{section}] is not supported — ignored", path.display()));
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
            if let Ok(key) = KeyBinding::load(
                keystroke,
                action.boxed_clone(),
                Some(predicate.clone()),
                false,
                None,
                &gpui::DummyKeyboardMapper,
            ) {
                bindings.push(key);
            }
        }
    }
    bindings
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let bindings = key_bindings(mc_keymap::parse(source), |binding| context_action(&binding.context, &binding.command));
        let keymap = gpui::Keymap::new(bindings);
        let contexts: Vec<gpui::KeyContext> = stack.iter().map(|name| gpui::KeyContext::parse(name).unwrap()).collect();
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        let (bindings, _) = keymap.bindings_for_input(&[keystroke], &contexts);
        bindings.iter().map(|binding| binding.action().name().to_string()).collect()
    }

    /// SL-5.10, SL-17.1, R-100: хто бере Enter, Tab і Esc, вирішує
    /// вкладеність контекстів (питання глибше за Prompt, Prompt глибше за
    /// господаря місця), а не порядок розділів keymap: перестановка розділів
    /// нічого не міняє.
    #[test]
    fn ланцюг_клавіш_не_залежить_від_порядку_розділів() {
        let reversed = reversed_sections(DEFAULT_KEYMAP);
        let cases: &[(&[&str], &str, &[&str])] = &[
            (&["zmc", "code", "filemanager", "prompt"], "enter", &["CommandRun", "Enter"]),
            (&["zmc", "code", "filemanager", "prompt", "question"], "enter", &["AnswerQuestion", "CommandRun", "Enter"]),
            (&["zmc", "code", "filemanager", "prompt"], "tab", &["Complete", "ChangePanel"]),
            (&["zmc", "shell", "runs", "prompt"], "enter", &["CommandRun"]),
            (&["zmc", "code", "filemanager", "prompt", "quicksearch"], "escape", &["DialogCancel"]),
        ];
        for source in [DEFAULT_KEYMAP, reversed.as_str()] {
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

    /// Кожна команда реєстру, що має форму клавіші, має й дію: виклик через
    /// протокол без аргументів іде тим самим шляхом, що клавіша (CM-1.4).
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
        let mut context = String::new();
        let mut missing = Vec::new();
        for line in DEFAULT_KEYMAP.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                context = name.to_string();
                continue;
            }
            if context != "filemanager" {
                continue;
            }
            if let Some((command, _)) = line.split_once('=')
                && !names.contains(command.trim())
            {
                missing.push(command.trim().to_string());
            }
        }
        assert!(missing.is_empty(), "{missing:?}");
    }

    /// Кожна клавіша вбудованого keymap перекладається і розбирається GPUI:
    /// інакше прив'язка мовчки відпадає (так було з `ctrl-\\` для hotlist).
    #[test]
    fn усі_клавіші_keymap_розбираються() {
        let mut bad = Vec::new();
        let mut context = String::new();
        for line in DEFAULT_KEYMAP.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                context = name.to_string();
                continue;
            }
            let Some((command, keys)) = line.split_once('=') else {
                continue;
            };
            for key in keys.split(';').map(str::trim).filter(|k| !k.is_empty()) {
                let parsed = mc_keymap::translate(key).filter(|k| {
                    k.split_whitespace()
                        .all(|chord| gpui::Keystroke::parse(chord).is_ok())
                });
                if parsed.is_none() {
                    bad.push(format!("[{context}] {} = {key}", command.trim()));
                }
            }
            let known = context_action(&context, command.trim()).is_some();
            if !known {
                bad.push(format!("[{context}] невідома команда {}", command.trim()));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// I-23.7: кожна команда з таблиці `action_for` має прив'язку в
    /// дефолтному keymap або свідомо без неї.
    #[test]
    fn кожна_дія_має_бінд() {
        let keymap_commands: std::collections::HashSet<&str> = {
            let mut set = std::collections::HashSet::new();
            for line in DEFAULT_KEYMAP.lines() {
                let line = line.split('#').next().unwrap_or("").trim();
                if line.is_empty() || line.starts_with('[') {
                    continue;
                }
                if let Some((cmd, _)) = line.split_once('=') {
                    set.insert(cmd.trim());
                }
            }
            set
        };

        // Дії, що свідомо не мають клавіші в дефолтному keymap: діалоги
        // конфліктів і помилок (гарячі літери кнопок), Chmod/Chown кнопки,
        // підменю Options, дії лише з меню, стара назва клавіші.
        const EXEMPT: &[&str] = &[
            "About",
            "MainLogPrev",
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
            .filter(|name| !keymap_commands.contains(name) && !EXEMPT.contains(name))
            .collect();
        assert!(
            missing.is_empty(),
            "дії без бінда в default.keymap і без EXEMPT: {missing:?}"
        );
    }
}
