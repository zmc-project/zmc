//! Каркас: вікно, дві панелі, нижній рядок (§3, §10 специфікації).

use gpui::{
    AnyElement, App, Context, Div, FocusHandle, Focusable, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Pixels, Render, ScrollWheelEvent, Styled, Window,
    actions, div, px,
};

/// Версія, яку бачить людина: з build-номером, коли це збірка між релізами
/// (`script/version.rs`, DR-550). Протокол живе за `mc_proto::BUILD`.
pub const VERSION: &str = env!("ZMC_VERSION");

mod agents;
mod projects;
mod camp;
mod debts;
mod desktop;
pub use input::{ContextKind, KEY_CONTEXTS, KeyContext, gpui_context};
/// Команди правки полів з `[input]` keymap (I-6.17): їх ставить завантажувач keymap.
pub use mc_widget::{InputCommand, set_input_keys};
mod session_view;
mod palette;
mod gate;
mod prompt;
mod promptrows;
mod modal;
// Меню й модалки — частини шару вводу: їхній сирий стан видно лише в ньому
// (codeReview261018 R-51).
use input::{menubar, modals};
mod targets;
mod open;
mod backup;
mod input;
mod paths;
mod dialog;
mod dialog_base;
mod messages;
mod query;
mod input_dialog;
mod field_dialogs;
mod chooser;
mod op_dialogs;
mod copy_dialog;
mod attr_dialogs;
mod dialogs;
mod find_dialog;
mod menu;
mod navigation;
mod panel;
mod operations;
mod panelview;
mod screens;
mod screen_write;
mod diff_view;
mod hotlist;
mod valise;
mod binding;
mod valise_origin;
mod valises;
mod options;
mod options_box;
mod listing;
mod usermenu;
mod cmd_server;
pub use cmd_server::{CommandResolver, ScreenCommand};
pub mod keyplace;
pub use keyhints::key_hints_warnings;
pub use open::stages::{Scope, StageClass, StageClasses, editor_command_class, global_command_class};
pub use camp::preconnect;

/// Валіза за замовчуванням (SPEC pult-opsbox P-10.6): її відкриває запуск без ключа.
/// Перший старт — валіз нема жодної — створює валізу `default` і робить її
/// типовою (PRD O-8.2a, P-12.5): hotlist, user menu й проєкти працюють одразу.
/// Валізи є, а типової нема — людина зняла її сама, і вікно без валізи.
pub fn default_valise() -> Option<String> {
    let mut list = mc_valise::ValiseList::load();
    if let Some(name) = list.default_valise() {
        return Some(name.to_string());
    }
    let dir = mc_valise::valises_dir().fs_path().to_path_buf();
    if !mc_valise::list_in(&dir).is_empty() {
        return None;
    }
    const FIRST: &str = "default";
    if let Err(err) = mc_valise::create_in(&dir, FIRST, "", &[]) {
        log::warn!("first valise {FIRST} was not created: {err}");
        return None;
    }
    list.set_default(Some(FIRST));
    if let Err(err) = list.save() {
        log::warn!("first valise {FIRST}: the check mark was not saved: {err}");
    }
    log::info!("first start: valise {FIRST} created and checked");
    Some(FIRST.to_string())
}
mod config_files;
mod ext;
mod achown;
mod editsearch;
mod appearance;
mod panelize;
mod editfile;
mod editformat;
mod viewersearch;
mod panelcmds;
mod jobs;
mod selection;
mod moves;
mod markdown;
mod conf_sync;
mod views;
mod panelload;
mod mouse;
mod clipboard;
mod sftp;
mod link;
mod call;
mod startup;
mod fsop;
mod goto;
mod trail;
mod pickup;
mod fieldhistory;
mod langext;
mod langservers;
mod codeindex;

/// Блокувальна робота окремим потоком, а не на фоновому виконавці GPUI: у
/// нього чотири потоки (DR-134), і хвилинний `curl` чи завислий сокет
/// зупинив би підсвітку й відкриття файлів (codeReview261002 #8).
/// `None` — потік упав.
pub(crate) fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> impl std::future::Future<Output = Option<T>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    async move { rx.await.ok() }
}
mod waits;
mod runs;
mod shells;
mod shelllayer;
mod strip;
mod termselect;
mod runscroll;
mod scrolling;
mod keypress;
mod keysflow;
mod runs_screen;
mod viewerlink;
mod doclink;
mod keyhints;
mod sameword;

use gpui::AppContext as _;
use gpui::prelude::FluentBuilder as _;

use menu::{Item, Menu};
use navigation::PanelMode;
use screens::Screen;
use diff_view::{DiffCmd, DiffState};
use mc_panel::{FileList, mtime_column, size_column};
use mc_text::{TextMetrics, pad_left, pad_right, truncate_right};
use mc_theme::{Style, Theme};
use mc_widget::{Input, centered_line, dialog, hline_with_text, separator};

actions!(
    mc,
    [
        /// Курсор угору.
        Up,
        /// Курсор униз.
        Down,
        /// Ліворуч: у багатоколонковому форматі — на колонку назад, інакше
        /// курсор командного рядка (`move_left`, `panel.c:2214`).
        Left,
        /// Праворуч: на колонку вперед або курсор командного рядка.
        Right,
        /// Сторінка вгору.
        PageUp,
        /// Сторінка вниз.
        PageDown,
        /// На перший запис.
        Top,
        /// На останній запис.
        Bottom,
        /// Увійти в каталог.
        Enter,
        /// До батьківського каталогу.
        CdParent,
        /// Перемкнути активну панель.
        ChangePanel,
        /// Позначити запис.
        Mark,
        /// Показати або сховати приховані файли.
        ShowHidden,
        /// Створити каталог.
        MakeDir,
        /// Видалити позначене або запис під курсором — у кошик хоста, де він є
        /// (B-213, DR-521).
        Delete,
        /// Alt-F8: видалити назовсім, повз кошик (B-213, DR-521).
        DeletePermanent,
        /// Ctl-F9: палітра команд — дерево всіх команд із фільтром (B-215, DR-522).
        CommandPalette,
        /// Копіювати в іншу панель.
        Copy,
        /// Перемістити в іншу панель.
        Move,
        /// Конфлікт: перезаписати.
        ConflictYes,
        /// Конфлікт: пропустити.
        ConflictNo,
        /// Конфлікт: перезаписувати всі.
        ConflictAll,
        /// Конфлікт: не перезаписувати жодного.
        ConflictNone,
        /// Конфлікт: дописати джерело в кінець наявного.
        ConflictAppend,
        /// Конфлікт: докачати обірване.
        ConflictReget,
        /// Конфлікт: перезаписувати старіші.
        ConflictOlder,
        /// Конфлікт: перезаписувати менші.
        ConflictSmaller,
        /// Конфлікт: перезаписувати ті, що відрізняються розміром.
        ConflictSizeDiffers,
        /// Конфлікт: перервати операцію.
        ConflictAbort,
        /// Конфлікт: не перезаписувати порожнім файлом.
        ConflictZeroGuard,
        /// Помилка: повторити.
        ErrorRetry,
        /// Помилка: пропустити.
        ErrorSkip,
        /// Помилка: пропускати всі.
        ErrorIgnoreAll,
        /// Chmod: позначити прапорець зірочкою (`T` або Insert у MC).
        ChmodMark,
        /// Chmod: застосувати весь режим до всіх позначених.
        ChmodSetAll,
        /// Chmod: застосувати позначені зірочкою біти до всіх позначених.
        ChmodMarkedAll,
        /// Chmod: увімкнути позначені зірочкою біти на всіх позначених.
        ChmodSetMarked,
        /// Chmod: зняти позначені зірочкою біти на всіх позначених.
        ChmodClearMarked,
        /// Chown: застосувати власника і групу до всіх позначених.
        ChownSetAll,
        /// Chown: застосувати тільки групу до всіх позначених.
        ChownSetGroups,
        /// Chown: застосувати тільки власника до всіх позначених.
        ChownSetUsers,
        /// Історія файлів: забути всі (`CK_Clear` списку, `listbox.c:322`).
        Clear,
        /// Діалог chats: прибрати старі знімки екрана з chat (CS-5.7).
        RemoveScreenshots,
        /// Результати пошуку: знову відкрити діалог пошуку (`Again`).
        FindAgain,
        /// Результати пошуку: призупинити або продовжити (`Suspend`).
        FindSuspend,
        /// Переглядач: пів сторінки вниз.
        HalfPageDown,
        /// Переглядач: пів сторінки вгору.
        HalfPageUp,
        /// «Configure options» (`CK_Options`).
        OptionsConfig,
        /// Порівняти каталоги (F-3.26, `CK_CompareDirs`).
        CompareDirs,
        /// «View file» (`CK_ViewFile`).
        ViewFile,
        /// Меню користувача: пункти — користувацькі команди (F11,
        /// `user-menu-commands.md`).
        UserMenu,
        /// «Appearance» (`CK_OptionsAppearance`).
        OptionsAppearance,
        /// «Editor options» (`edit_options_dialog`).
        OptionsEditor,
        /// «Edit Save Mode» (`CK_OptionsSaveMode`).
        OptionsSaveMode,
        /// «External panelize» (`CK_ExternalPanelize`).
        ExternalPanelize,
        /// «Background jobs» (`CK_Jobs`).
        Jobs,
        /// Виділення редактора (SPEC I-19.8): Sht-F3 `Mark` і
        /// Alt-F3 `MarkColumn` — режим позначки без Sht; F5 `Copy`, F6
        /// `Move`, F8 `Remove`, Ctl-Ins `Store`, Sht-Del `Cut`,
        /// Alt-Del `DeleteBlock` (без кліпборда), Alt-\* `SelectInvert`.
        /// F1 у редакторі й переглядачі: панелі зверху (SPEC I-3.3b).
        ShowPanels,
        BlockMark,
        BlockMarkColumn,
        /// Sht-Ins: текст кліпборда в курсор як є.
        BlockDelete,
        BlockInvert,
        BlockCopy,
        /// Редактор: вставка чи заміна (Insert).
        EditorInsertOverwrite,
        /// Редактор: ← і → (у відступі — кроком fake half tabs).
        EditorLeft,
        EditorRight,
        /// Редактор: Backspace і Delete (у відступі — кроком fake half tabs).
        EditorBackspace,
        EditorDelete,
        /// Редактор: поставити чи зняти закладку (Alt-k).
        EditorBookmark,
        /// Редактор: зняти всі закладки (Alt-o).
        EditorBookmarkFlush,
        /// Редактор: наступна закладка (Alt-j).
        EditorBookmarkNext,
        /// Alt-[ / Alt-] редактора: до дужок блоку, що охоплює каретку
        /// (B-118).
        EditorBlockOpen,
        EditorBlockClose,
        /// Редактор: попередня закладка (Alt-i).
        EditorBookmarkPrev,
        BlockMove,
        BlockRemove,
        /// Редактор: Undo і Redo історії документа в Opsbox (bigjob
        /// doc-journal DJ-3.1): Ctl-z і Ctl-u, Ctl-Z і Alt-r.
        EditUndo,
        EditRedo,
        /// `MarkWord`, `MarkLine`, `MarkAll`, `Unmark` редактора.
        BlockMarkWord,
        BlockMarkLine,
        BlockMarkAll,
        BlockUnmark,
        /// Ctl-l: у переглядачі — перечитати файл, деінде — перемалювати
        /// (`CK_Refresh`).
        Refresh,
        /// Пошук і заміна редактора: F7, Sht-F7, F4, Sht-F4.
        EditorSearch,
        EditorSearchContinue,
        EditorReplace,
        EditorReplaceContinue,
        /// Alt-n редактора (`ShowNumbers`), Alt-l (`Goto`).
        EditorShowNumbers,
        /// Ctl-w: перенос рядків по колонці (DR-051).
        EditorWrap,
        EditorGoto,
        /// Ctl-F2, Sht-F5, Ctl-f редактора.
        EditorSaveAs,
        /// Backup file (SPEC §45.5): резервна копія поруч за шаблоном імені.
        BackupFile,
        EditorInsertFile,
        EditorBlockSave,
        /// «Compare with disk»: різниця буфера з файлом на диску (B-079).
        EditorCompareDisk,
        /// «Syntax highlighting...» (`SyntaxChoose`): мова підсвітки вручну.
        EditorSyntaxChoose,
        /// Ctl-s редактора (`SyntaxOnOff`): підсвітка для всіх редакторів.
        EditorSyntaxOnOff,
        /// Меню Format редактора: Ctl-q, дата, Alt-p, Alt-t, Alt-u.
        EditorInsertLiteral,
        EditorDate,
        EditorParagraphFormat,
        EditorSort,
        EditorExternalCommand,
        /// Пошук і горизонтальна прокрутка переглядача.
        ViewerSearchDialog,
        ViewerSearchForward,
        ViewerSearchBackward,
        ViewerSearchContinue,
        ViewerSearchForwardContinue,
        ViewerSearchBackwardContinue,
        ViewerSearchOppositeContinue,
        ViewerLeft,
        ViewerRight,
        ViewerLeftQuick,
        ViewerRightQuick,
        ViewerLineStart,
        ViewerLineEnd,
        ViewerFileNext,
        ViewerFilePrev,
        /// Подвійний клік по запису панелі: дія над записом, командного
        /// рядка не чіпає (`do_enter`, `panel.c:4089`).
        PanelEnterEntry,
        /// Команди `[panel]` і `[filemanager:xmap]` MC.
        CopySingle,
        MoveSingle,
        DeleteSingle,
        ViewRaw,
        /// Вид відрендереного Markdown: наступна тема зі списку `[Markdown] themes` (DR-096).
        MarkdownStyle,
        /// Більший кегль відрендереного Markdown.
        MarkdownFontBigger,
        /// Менший кегль відрендереного Markdown.
        MarkdownFontSmaller,
        CdChild,
        PanelOtherCd,
        PanelOtherCdLink,
        PanelOtherSync,
        /// Зсув довгих імен у колонці (`panel_content_scroll_*`, B-014).
        ScrollLeft,
        ScrollRight,
        ScrollHome,
        ScrollEnd,
        TopOnScreen,
        MiddleOnScreen,
        BottomOnScreen,
        PutOtherTagged,
        PutCurrentLink,
        PutOtherLink,
        QuitQuiet,
        MenuLastSelected,
        SortNext,
        SortPrev,
        SortReverse,
        SortByVersion,
        /// Новий файл у редакторі (`CK_EditNew`).
        EditNew,
        /// «Advanced chown» (`CK_ChangeOwnAdvanced`).
        ChangeOwnAdvanced,
        /// «Viewed/edited files history» (`CK_EditorViewerHistory`).
        EditorViewerHistory,
        /// «Edit menu file» (`CK_EditUserMenu`).
        EditUserMenu,
        /// «Edit highlighting group file» (`CK_EditFileHighlightFile`).
        EditFileHighlightFile,
        /// «Edit extension file» (`CK_EditExtensionsFile`).
        EditExtensionsFile,
        /// Шпаргалка оверлея клавіш (KH-3.4) — своє, у MC нема.
        EditKeyHintsFile,
        /// «Filtered view» (`CK_ViewFiltered`, F-8.15).
        ViewFiltered,
        /// Alt-F4, альтернативне редагування (B-212, DR-520): на символьному
        /// посиланні — саме посилання («Edit symlink» MC), на решті — дія
        /// `Edit` з `mc.ext.ini`, нема дії — нічого.
        EditAlternative,
        /// Позначити й крок угору / вниз.
        MarkUp,
        MarkDown,
        /// Поділ панелей: вертикальний ↔ горизонтальний.
        SplitVertHoriz,
        /// Переглядач різниць: колонка символів стану.
        ShowSymbols,
        /// Переглядач різниць: колонка номерів рядків.
        ShowNumbers,
        /// Переглядач різниць: одна половина на весь екран.
        SplitFull,
        /// Переглядач різниць: половини порівну.
        SplitEqual,
        /// Переглядач різниць: ліва половина ширша.
        SplitMore,
        /// Переглядач різниць: ліва половина вужча.
        SplitLess,
        /// Табуляція на 2, 3, 4, 8 знакомісць.
        Tab2,
        Tab3,
        Tab4,
        Tab8,
        /// Переглядач різниць: перечитати файли.
        Redo,
        /// Злиття в протилежний бік (F15).
        MergeOther,
        /// Редагувати файл другої половини (F14).
        EditOther,
        /// Переглядач різниць: на вісім знакомісць ліворуч.
        LeftQuick,
        /// Переглядач різниць: на вісім знакомісць праворуч.
        RightQuick,
        /// Переглядач різниць: на початок рядків.
        Home,
        /// Операція: пропустити поточний файл.
        OpSkip,
        /// Операція: призупинити або продовжити.
        OpSuspend,
        /// Почати швидкий пошук.
        Search,
        /// Позначити групу за маскою.
        Select,
        /// Зняти позначення за маскою.
        Unselect,
        /// Інвертувати позначення.
        SelectInvert,
        /// Наступний формат списку.
        CycleListingFormat,
        /// Порахувати розмір каталогів.
        DirSize,
        /// Сортувати за іменем.
        SortByName,
        /// Сортувати за розширенням.
        SortByExt,
        /// Сортувати за розміром.
        SortBySize,
        /// Сортувати за часом зміни.
        SortByMTime,
        /// Перечитати каталог.
        Reread,
        /// Обміняти панелі місцями.
        Swap,
        /// Змінити права.
        ChangeMode,
        /// Змінити власника.
        ChangeOwn,
        /// Назад по історії каталогів.
        HistoryPrev,
        /// Вперед по історії каталогів.
        HistoryNext,
        /// Список історії каталогів.
        History,
        /// Список каталогів (hotlist).
        HotList,
        /// Активні VFS: архіви в кеші й сервери SFTP (B-045).
        VfsList,
        /// Вікно валіз і проєктів (P-13.2, A-7.2).
        ValiseList,
        /// Кеш валізи за поінтером — в оригінал (doc/SPEC-zmc.md §30.17 V-6.3).
        ValiseSave,
        /// Переїзд вікна в табір іншого хоста (P-13.5).
        MoveCamp,
        /// Новий chat Claude Code у каталозі панелі (bigjob claude-code-acp).
        ChatList,
        /// Позначені файли — згадками `@шлях` у chat Claude Code їхнього
        /// проєкту (bigjob claude-code-support CS-11.2).
        ClaudeMention,
        SessionList,
        LanguageExtensions,
        LspDefinition,
        /// Туди, звідки стрибнули, і знову вперед (SPEC §65).
        JumpBack,
        JumpForward,
        LspUsages,
        LspHover,
        /// lscode (bigjob lscode): реалізації, символи, доповнення, опис і
        /// індексація проєкту.
        LspImplementations,
        /// Перейменувати символ під курсором у проєкті (LC-5.9).
        LspRename,
        LspFindSymbol,
        LspFileSymbols,
        LspComplete,
        Reindex,
        /// Додати поточний каталог до hotlist.
        HotListAdd,
        /// Переглянути файл (F3).
        View,
        /// Переглядач: режим HEX.
        HexMode,
        /// Переглядач: перенос рядків.
        WrapMode,
        /// Переглядач: Format/Unform — послідовності nroff (F9).
        NroffMode,
        /// Переглядач: перехід.
        Goto,
        /// Повернутися з екрана.
        ScreenClose,
        /// Пошук файлів (F-4.1).
        Find,
        /// Налаштування панелі.
        OptionsPanel,
        /// Налаштування підтверджень.
        OptionsConfirm,
        /// Налаштування розкладки.
        OptionsLayout,
        /// Зберегти налаштування.
        /// Створити жорстке посилання (F-3.21).
        Link,
        /// Створити символічне посилання.
        LinkSymbolic,
        /// Створити відносне символічне посилання.
        LinkSymbolicRelative,
        /// Виконати команду з командного рядка.
        CommandRun,
        /// Попередня команда з історії.
        CommandHistoryPrev,
        /// Наступна команда з історії.
        CommandHistoryNext,
        /// Панелі ↔ повноекранний термінал (F-6.5).
        Shell,
        /// Переходи (SPEC §35.3): F2 — останній shell, F3 / F4 — останній
        /// файл у Viewer / Editor, F2 в Editor — зберегти, якщо є що.
        ShowShell,
        ViewLast,
        EditLast,
        SaveModified,
        /// З Run screen на Panels, Run працює далі (SH-8.6); клавіші нема
        /// (DR-524).
        RunToPanels,
        /// `^C` і `^Z` програмі термінала (Run чи Shell) — сигналом, як ці
        /// клавіші (PT-2.39); у `zmcergo` — `Alt-c` і `Alt-z` (DR-525).
        TerminalInterrupt,
        TerminalSuspend,
        /// Прокрутка термінала (Run чи Shell) на сторінку назад / вперед
        /// (Sht-PgUp / Sht-PgDn).
        TerminalPageUp,
        TerminalPageDown,
        /// PageUp / PageDown на Prompt: на screen вільного Shell — прокрутка
        /// назад, як Sht-PgUp; деінде клавіша йде господареві місця
        /// (B-188, SL-5.10).
        PromptPageUp,
        PromptPageDown,
        /// Новий Shell у current dir (F12, shell-layer SL-12.1).
        FreshPrompt,
        /// Відкрити Runs і дати Prompt Parent shell (Sht-F12, SL-12.1).
        SuperFreshPrompt,
        /// Main log: позначка на попередній і наступний запис, вивід у
        /// Viewer, пошук (SH-9.6, SH-9.7).
        RunsPrev,
        RunsNext,
        RunsView,
        RunsSearch,
        /// Питання програми на місці Prompt (SH-8.8): відповісти чи
        /// відкласти до звичайного Prompt.
        AnswerQuestion,
        DismissQuestion,
        /// Редагування відповіді на питання програми (DC-3.3): клавіші шару
        /// питання, а не панелі.
        QuestionLeft,
        QuestionRight,
        QuestionHome,
        QuestionEnd,
        /// Вставка й копіювання в терміналі (SPEC §35.2).
        /// Редагувати файл (F4).
        Edit,
        /// Порівняти два позначені файли (F-10.15).
        CompareFiles,
        /// Наступний ханк.
        HunkNext,
        /// Попередній ханк.
        HunkPrev,
        /// Перенести ханк ліворуч → праворуч.
        Merge,
        /// Зберегти змінений бік.
        Save,
        /// Вставити ім'я файлу в командний рядок (F-6.7).
        PutCurrentSelected,
        /// Вставити повний шлях до файлу.
        PutCurrentFullSelected,
        /// Вставити шлях поточної панелі.
        PutCurrentPath,
        /// Вставити шлях іншої панелі.
        PutOtherPath,
        /// Вставити всі позначені.
        PutCurrentTagged,
        /// Автодоповнення в командному рядку (F-6.8).
        Complete,
        /// Клавіші readline у Prompt під Panels, зайняті командами MC
        /// (B-120): діють, лише коли в рядку щось набрано.
        PromptKillLine,
        /// Ctl-w (`unix-word-rubout`) і Ctl-_ (`undo`) readline (DR-527).
        PromptWordRubout,
        PromptUndo,
        PromptHistorySearch,
        PromptTransposeChars,
        PromptTransposeWords,
        PromptUpcaseWord,
        PromptDowncaseWord,
        PromptCapitalizeWord,
        PromptYankLastArg,
        /// ←, →, Home, End у Prompt (SL-5.10, SL-7.3): курсор рядка; під
        /// Panels на порожньому рядку — відмова, і клавіша йде панелям.
        PromptLeft,
        PromptRight,
        PromptHome,
        PromptEnd,
        /// ↑, ↓ у тексті Prompt із переводами рядка: курсор рядком екрана; на
        /// крайньому — відмова, і клавіша йде історії чи панелі (SH-7.13).
        PromptUp,
        PromptDown,
        /// Історія команд списком.
        CommandHistory,
        /// Про програму.
        About,
        /// Наступний екран (F-12.2).
        ScreenNext,
        /// Попередній екран.
        ScreenPrev,
        /// Список екранів.
        ScreenList,
        /// Вибір кодування (F-8.12).
        SelectCodepage,
        /// Позначені файли — у буфер обміну (B-071).
        ClipboardCopy,
        /// Позначені файли — у буфер обміну вирізаними.
        ClipboardCut,
        /// Файли з буфера обміну — на панель, текст — у командний рядок.
        ClipboardPaste,
        /// Наступний віджет діалогу (Tab).
        DialogNext,
        /// Попередній віджет діалогу (Sht-Tab).
        DialogPrev,
        /// Перемкнути поле діалогу.
        DialogToggle,
        /// Показати меню.
        ShowMenu,
        /// Меню: наступний пункт.
        MenuNext,
        /// Меню: попередній пункт.
        MenuPrev,
        /// Меню: перший пункт.
        MenuFirst,
        /// Меню: останній пункт.
        MenuLast,
        /// Меню: наступне меню.
        MenuRight,
        /// Меню: попереднє меню.
        MenuLeft,
        /// Меню: виконати пункт.
        MenuRun,
        /// Підтвердити діалог.
        DialogOk,
        /// Скасувати діалог.
        DialogCancel,
        /// Вийти.
        Quit,
        /// Вікно на весь екран і назад (Ctl-F11, на всіх екранах).
        FullScreen,
    ]
);

pub use mc_editor::{MarkKind, Motion};

/// Дії панелі, які можуть стосуватися не тієї панелі, що бере клавіатура
/// (EN-13.4): меню Left / Right ставить у них свій бік (`MENU_PANEL_IDX`);
/// keymap, палітра й `zmc-cmd` кличуть їх без боку — тоді як з клавіатури.
macro_rules! side_actions {
    ($($(#[doc = $doc:literal])* $name:ident),* $(,)?) => {
        $(
            $(#[doc = $doc])*
            #[derive(Clone, PartialEq, Default, gpui::Action)]
            #[action(namespace = mc, no_json)]
            pub struct $name {
                pub side: Option<Side>,
            }
        )*
    };
}

side_actions!(
    /// Діалог «Sort order» (`CK_Sort`).
    Sort,
    /// Панель: підключити сервер SFTP (`CK_ConnectSftp`).
    ConnectSftp,
    /// Діалог «Listing format» (`CK_SetupListingFormat`).
    SetupListingFormat,
    /// Фільтр показу.
    Filter,
    /// Панелізувати результати пошуку (F-4.8).
    Panelize,
    /// Режим Info (F-1.18).
    PanelInfo,
    /// Режим швидкого перегляду (F-1.19).
    PanelQuickView,
    /// Звичайний список.
    PanelListing,
);

/// Sht-рух / Alt-рух редактора (`CK_Mark*`, `CK_MarkColumn*`): курсор
/// рухається, виділення росте за ним.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = mc_shell, no_json)]
pub struct MarkMove {
    pub kind: mc_editor::MarkKind,
    pub motion: mc_editor::Motion,
}

/// Рух курсора редактора без позначки (`TopOnScreen`, `BottomOnScreen`).
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = mc_shell, no_json)]
pub struct EditorMove {
    pub motion: mc_editor::Motion,
}

/// Користувацька команда, прив'язана до клавіші в keymap (CMD CM-5.2).
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = mc_shell, no_json)]
pub struct RunUserCommand {
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    /// Номер боку в масивах вікна й конфігу: лівий — 0, правий — 1.
    pub(crate) fn index(self) -> usize {
        match self {
            Side::Left => 0,
            Side::Right => 1,
        }
    }

    fn other(self) -> Self {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

/// Виміряні висоти діалогів за ключем (заголовок, ширина, розмір вмісту):
/// діалог, що повертається згори (hotlist після «Add to hotlist»), стає на
/// місце з першого кадру, а не зникає на кадр до нового заміру (B-081).
type DialogRows = std::rc::Rc<std::cell::RefCell<std::collections::HashMap<u64, usize>>>;

type QuickViewKey = (
    std::path::PathBuf,
    Option<u64>,
    Option<std::time::SystemTime>,
    usize,
    usize,
);

pub struct McShell {
    /// Старт: вікно — коли є що показати (`startup`).
    startup: startup::Startup,
    /// Набір наперед відкриття файла (SPEC instant-open FO-6).
    pub(crate) file_typeahead: std::rc::Rc<std::cell::RefCell<crate::open::FileTypeahead>>,
    /// Стан, що живе, поки живе сесія Opsbox (OP-6.1).
    session: crate::session_view::SessionView,
    /// Усі відкриті екрани (F-12.1) з номерами, активний і траса (OP-4.1).
    /// Нульовий — файловий менеджер, він не закривається (F-12.3).
    screens: screens::Screens,
    /// Кадр для аркуша, що їде, замовлено.
    scroll_frame: bool,
    /// Рука на колесі й клавішах сторінки.
    hand: scrolling::Hand,
    /// Виділення термінала, поки його тягнуть.
    terminal_drag: Option<runscroll::TerminalDrag>,
    /// Prompt під панелями й у Main log (SPEC §37 SH-7, EN-11).
    pub(crate) prompt: crate::prompt::Prompt,
    /// Налаштування й їхня синхронізація з конф-файлами (DR-055, SO-3.1):
    /// читання — `conf.config()`, зміна — лише `conf_update`.
    conf: crate::conf_sync::ConfSync,
    /// Сповіщення (помилки в конф-файлах тощо).
    notices: Vec<crate::conf_sync::Notice>,
    /// Очікування, на які дивиться людина (B-115).
    waits: crate::waits::Waits,
    notice_id: usize,
    /// Дії за типом файлу (§17).
    ext: mc_ext::ExtIni,
    /// Групи підсвітки імен (`filehighlight.ini`).
    highlight: mc_panel::Highlight,
    /// Закладки каталогів (F-2.12). Поки в пам'яті; збереження — разом із §22.
    /// Дерево hotlist (`hotlist.c`), файл `hotlist` валізи (P-10.2).
    hotlist: Vec<mc_config::hotlist::Node>,
    /// Файл розібрався з помилкою — MC його не перезаписує.
    hotlist_readonly: bool,
    /// Смуга меню (SO-2.1).
    menubar: menubar::MenuBar,
    /// Модальний шар: стек діалогів із квитками (SPEC §36.1).
    pub(crate) modals: modals::Modals,
    /// Копії для програм робочого столу («Open with», EN-4.4): файл тримає
    /// вікно, а не сесія; вихід прибирає їх явно.
    pub(crate) desktop_copies: Vec<std::rc::Rc<crate::navigation::DesktopCopy>>,
    /// Виділення тексту мишею (B-189): з Sht чи без.
    selection: Option<selection::ScreenSelection>,
    /// Натиснута без Sht ліва кнопка, притримана до відпускання: клік чи
    /// протягування (I-4.17e).
    selection_press: Option<selection::Press>,
    /// Притримане натискання повторюється як клік: шар миші його пропускає.
    mouse_replay: bool,
    /// Кнопка й клітинка останнього натискання без Sht: відпускання там
    /// само — клік, і він знімає паузу (MK-3.3).
    pause_click: Option<(gpui::MouseButton, (usize, usize))>,
    /// Прокрутка редактора, поки миша протягування за його краєм.
    drag_scroll: Option<gpui::Task<()>>,
    /// Гасіння PriSel за секунду після відпускання (DR-454).
    primary_fade: Option<gpui::Task<()>>,
    /// Останній поставлений заголовок вікна.
    window_title: String,
    /// Попередження команд і меню, уже показані.
    shown_warnings: std::collections::HashSet<String>,
    /// Слабке посилання на себе — для слухачів елементів, що будуються без
    /// `Context` (меню, кнопки й списки діалогів).
    this: gpui::WeakEntity<McShell>,
    /// «Фарба» Sht-↑↓: позначати (`true`) чи знімати, поки тримається Sht.
    paint: Option<bool>,
    /// Видимий екран минулого кадру: екран Shell layer і активний екран Code
    /// layer під ним (`visible_changed`).
    visible: Option<(Option<crate::runs::ShellScreen>, u64)>,
    /// «Фарба» протягування правою кнопкою, поки кнопка натиснута.
    drag_paint: Option<bool>,
    /// Оверлей підказок клавіш на Ctl-Alt (B-002, KH-1).
    key_hints: crate::keyhints::KeyHints,
    same_word: crate::sameword::SameWord,
    /// Клавіші, набрані, поки каталог читається у фоні.
    typeahead: std::rc::Rc<std::cell::RefCell<crate::panelload::Typeahead>>,
    /// Старт вікна, поки перший Shell не відкрився (SL-5.8b): з цієї миті.
    pub(crate) startup_shell: Option<std::time::Instant>,
    /// Chat screen, показ якого вже зробив свій проєкт поточним (PJ-1.3 п. 3):
    /// `settle` застосовує правило й до показу, що настав сам (екран закрито,
    /// показ — попередній у трасі, R-193).
    pub(crate) shown_chat: Option<u64>,
    /// Іде прямий виклик дії протоколом (`invoke_shell_action`): рух курсора
    /// — панелі, не переглядачу на виду (CI-2.5, R-164).
    pub(crate) protocol_action: bool,
    /// Людина вже відповіла «так» на «Changes to it will not be saved» для
    /// дії `mc.ext.ini`, що зараз запускається (R-269).
    pub(crate) ext_unsaved_ok: bool,
    typeahead_subscription: Option<gpui::Subscription>,
    /// Команда, виконана клавішею, закінчує швидкий пошук.
    /// Спостерігач клавіш, що гасить швидкий пошук на командах.
    search_stopper: Option<gpui::Subscription>,
    /// Кінець ходу людини в журналі ходів (`moves::key_end`).
    selection_keys: Option<gpui::Subscription>,
    /// Тема відрендереного Markdown (`doc/MarkdownRender.md`).
    pub(crate) markdown_theme: std::rc::Rc<mc_theme::markdown::MarkdownTheme>,
    /// Вікно — для повтору набраних наперед клавіш з фонового завдання.
    window_handle: Option<gpui::AnyWindowHandle>,
    /// Список розширень з мовами на екрані (B-036).
    /// Мовні сервери вікна (bigjob language-servers).
    lsp: crate::langservers::LspRegistry,
    /// Місця, з яких людина стрибнула (SPEC §65).
    trail: crate::trail::Trail,
    /// Дії за іменами команд — для викликів через протокол.
    command_resolver: Option<CommandResolver>,
    /// Відповідь команди протоколу, чия дія саме виконується
    /// (`with_command_reply`): переходи, початі дією, беруть її частини.
    command_reply: Option<crate::cmd_server::CommandReply>,
    /// Класи дій першого етапу F4 за самою дією (FS-2.3, action-scope AS-2.1).
    stage_classes: crate::open::stages::StageClasses,
    /// Клавіші, що прийшли між підміною першого етапу реплікою й
    /// програванням черги (FS-3.1): `Some` — програвання чекає кадру.
    stage_replay: Option<Vec<gpui::Keystroke>>,
    /// Проєкти валізи (bigjob claude-code-acp розділ 7); без валізи — у
    /// пам'яті вікна.
    projects: Vec<mc_valise::agents::Project>,
    /// Недобране клацання колеса над панеллю (R-78).
    pub(crate) panel_wheel: f32,
    /// Назва поточного проєкту вікна (bigjob project PJ-1.1): поточний, лише
    /// поки є серед `projects` — питати через `current_project`.
    project: Option<String>,
    /// Іде вихід чи переїзд (OP-4.5): екрани, що ще чекають рішення, і
    /// переїзд після закриття сесії (`dialog_switch_shutdown`, P-13.3).
    quit: Option<crate::dialogs::Quitting>,
    /// Справи, які вихід мусить дочекатись (bigjob quit-debts QD-1).
    debts: crate::debts::Debts,
    /// Каталоги проєктів, про чиї git remotes людину вже питали: до наступного
    /// запуску ZMC питання не повторюється (A-7.4).
    pub(crate) remotes_asked: std::collections::HashSet<String>,
    /// Ширина вікна, з якою перенесено показане (R-68).
    viewport_width: std::cell::Cell<gpui::Pixels>,
    /// Сесія робочого столу закінчується (bigjob screen-cache EK-4.7):
    /// закриття вікна — не вихід, а як падіння Pult.
    pub(crate) desktop_ending: bool,
    /// Пошук переглядача (`mcview_search_options`).
    viewer_search: crate::editsearch::SearchState,
    /// Переноси рядків «Save As» (`cur_lb`).
    editor_save_as_lb: usize,
    /// Пошук і заміна редактора (`edit_search_options`, останні рядки).
    edit_search: crate::editsearch::SearchState,
    /// Зв'язок із сесією в Opsbox (SPEC §38.6, SO-1.1): усе, що потребує
    /// хоста, — через `require` чи `quiet`.
    link: crate::link::SessionLink,
    /// Останній номер зв'язку екрана з документом Opsbox.
    next_doc_link: u64,
    /// Табір вікна: адреса й маршрут до Opsbox (bigjob entities EN-6).
    camp: crate::camp::Camp,
    /// Прив'язка вікна (bigjob window-binding WB-1): валіза вікна (розділи
    /// 10–12) і її фаза — чи стартувала з нею сесія.
    binding: crate::binding::Binding,
    /// Хости Move camp (P-13.5).
    camp_history: Vec<String>,
    /// Історії полів діалогів (B-019): з файла `history` валізи.
    field_histories: mc_valise::History,
    /// Остання відповідь «SFTP to machine» (`INPUT_LAST_TEXT`).
    sftp_last: String,
    /// Прапорці виділення за маскою (`panels_options.select_flags`).
    select_flags: mc_panel::MaskFlags,
    /// Прапорці останнього фільтра панелі.
    filter_flags: mc_panel::MaskFlags,
    /// Останні маски Select, Unselect, Filter — замість історії полів
    /// (`INPUT_LAST_TEXT`).
    last_mask: [String; 3],
    /// Виміряна висота відкритого діалогу в рядках — щоб ставити його на
    /// сітку знакомісць, як MC (0 — ще не виміряна).
    modal_rows: DialogRows,
    /// Верхній рядок останнього поставленого на сітку діалогу: повідомлення
    /// поверх нього стає на два рядки нижче (`query_default_callback`).
    dialog_top: std::cell::Cell<usize>,
    /// Панелі вікна, ліва й права: бік і вміст на ньому (EN-13). Режим
    /// кожної свій; обидві можуть бути в одному режимі (F-1.24).
    panels: [crate::panel::PanelSide; 2],
    active: Side,
    theme: Theme,
    metrics: TextMetrics,
    focus: FocusHandle,
    /// Ціль, якій `focus_active` востаннє віддав фокус (RH-2.1): `settle`
    /// переводить фокус, коли показане змінилось.
    focused: Option<screens::FocusTarget>,

}

impl McShell {
    /// Каталог нашого конфігу (`~/.config/zmc`).
    pub(crate) fn config_dir() -> mc_paths::PultPath {
        mc_config::config_dir()
    }
}

impl McShell {
    pub fn new(metrics: TextMetrics, cx: &mut Context<Self>) -> Self {
        // Логічний шлях, як у shell (`$PWD`): домівка за симлінком лишається
        // такою, як її бачить людина.
        let cwd = mc_panel::logical_cwd();
        let (config, conf_errors) = mc_config::conf::load_all(mc_config::config_dir().fs_path());
        crate::conf_sync::apply_globals(&config, cx);
        // Перенос рядків редактора — по колонці сітки (DR-051).
        mc_editor::LineAxer::install(metrics.cell_width);
        let (left, right) = (
            Self::panel_list(cwd.clone(), &config),
            // Без збереженого стану MC відкриває обидві панелі в поточному
            // каталозі (DR-026).
            Self::panel_list(cwd.clone(), &config),
        );
        // Hotlist — валізи (P-10.2): приходить, коли валізу прочитано.
        let (hotlist, hotlist_readonly) = (Vec::new(), false);
        let (theme, skin_warnings) = crate::appearance::build_theme(&config.appearance.theme, config.appearance.shadows);
        // I-5.3: успадковані компоненти читають тему Zed, тому будуємо її
        // з нашої палітри.
        mc_theme::markdown::install_builtin();
        let (markdown_theme, markdown_error) =
            Self::load_markdown_theme(&config.appearance.markdown_theme, Self::config_dir().fs_path());
        mc_theme::apply_to_zed(&theme, config.editor.syntax_highlighting, cx);
        let ext = mc_ext::ExtIni::load(Self::config_dir().fs_path());
        let highlight = mc_panel::Highlight::load(Self::config_dir().fs_path());
        let (key_hints, hint_warnings) = crate::keyhints::KeyHints::load();
        let mut this = Self {
            startup: Default::default(),
            file_typeahead: Default::default(),
            session: Default::default(),
            highlight,
            screens: screens::Screens::default(),
            scroll_frame: false,
            hand: Default::default(),
            terminal_drag: None,
            prompt: Default::default(),
            conf: crate::conf_sync::ConfSync::new(mc_config::config_dir(), &conf_errors, config),
            notices: Vec::new(),
            waits: Default::default(),
            notice_id: 0,
            ext,
            hotlist,
            hotlist_readonly,
            menubar: Default::default(),
            modals: modals::Modals::default(),
            desktop_copies: Vec::new(),
            selection: None,
            selection_press: None,
            mouse_replay: false,
            pause_click: None,
            drag_scroll: None,
            primary_fade: None,
            window_title: String::new(),
            shown_warnings: Default::default(),
            command_resolver: None,
            command_reply: None,
            stage_classes: Default::default(),
            stage_replay: None,
            paint: None,
            visible: None,
            this: gpui::WeakEntity::new_invalid(),
            drag_paint: None,
            key_hints,
            same_word: Default::default(),
            typeahead: Default::default(),
            startup_shell: Some(std::time::Instant::now()),
            shown_chat: None,
            protocol_action: false,
            ext_unsaved_ok: false,
            typeahead_subscription: None,
            search_stopper: None,
            selection_keys: None,
            markdown_theme,
            window_handle: None,
            lsp: Default::default(),
            trail: Default::default(),
            edit_search: Default::default(),
            projects: Vec::new(),
            panel_wheel: 0.,
            project: None,
            quit: None,
            debts: crate::debts::Debts::default(),
            remotes_asked: Default::default(),
            viewport_width: std::cell::Cell::new(gpui::Pixels::ZERO),
            desktop_ending: false,
            editor_save_as_lb: 0,
            viewer_search: Default::default(),
            link: Default::default(),
            next_doc_link: 0,
            camp: crate::camp::Camp::Pult,
            binding: Default::default(),
            camp_history: Vec::new(),
            field_histories: Default::default(),
            sftp_last: String::new(),
            select_flags: mc_panel::MaskFlags::SELECT,
            filter_flags: mc_panel::MaskFlags::FILTER,
            last_mask: Default::default(),
            modal_rows: Default::default(),
            dialog_top: Default::default(),
            panels: [crate::panel::PanelSide::new(left, 1), crate::panel::PanelSide::new(right, 2)],
            active: Side::Left,
            theme,
            metrics,
            focus: cx.focus_handle(),
            focused: None,
        };
        // Блок очікування відповіді Opsbox — з обліку запитів (O-1.4).
        Self::watch_asked(cx);
        for error in conf_errors {
            this.notice(error.to_string(), cx);
        }
        if let Some(error) = markdown_error {
            this.notice(error, cx);
        }
        for warning in skin_warnings.into_iter().chain(hint_warnings) {
            this.notice(warning, cx);
        }
        this.start_conf_sync(cx);
        this.watch_typeahead(cx);
        this.formats_from_config();
        this.stop_search_on_commands(cx);
        this.install_click_handlers(cx);
        this.selection_keys = Some(cx.observe_keystrokes(|_, event, _, _| {
            moves::key_end(&event.keystroke, event.action.as_deref().map(|action| action.name()));
        }));
        this.start_session_tick(cx);
        this
    }

    /// Список панелі з налаштуваннями показу з конфігу.
    fn panel_list(dir: std::path::PathBuf, config: &mc_config::Config) -> FileList {
        let mut list = FileList::new(dir);
        if list.show_hidden != config.panel.show_hidden {
            list.toggle_hidden();
        }
        list.set_show_backup(config.panel.show_backup);
        // `mix_all_files`: каталоги не збираються згори.
        if list.sort.dirs_first == config.panel.mix_all_files {
            list.sort.dirs_first = !config.panel.mix_all_files;
            list.resort();
        }
        list
    }

}

impl Focusable for McShell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl McShell {
    /// Вікно цього `McShell` (OP-4.2): фокус вікна міняє фокус shell
    /// (CS-9.1), розмір і будь-яка зміна стану — `settle`. Кличе той, хто
    /// створює вікно.
    pub fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Вікно відоме до першої дії вікна: старт із валізою (`open_valise`)
        // уже продовжує в нього.
        self.window_handle = Some(window.window_handle());
        // Вікно без фокуса не бачить, як людина відпускає Ctl-Alt: оверлей
        // підказок клавіш іде разом із фокусом (KH-1.2).
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                keypress::release();
                this.key_hints_hide(cx);
                this.same_word_hide(cx);
            }
            cx.notify();
        })
        .detach();
        // Інша ширина — новий перенос на показаному екрані файла: блок
        // «Wrapping lines» після наступного кадру (FO-9.3, R-68).
        cx.observe_window_bounds(window, |this, window, cx| {
            // Масштаб екрана змінився — на Wayland дробовий масштаб приходить
            // уже після відкриття вікна, а ще вікно переходить на інший
            // монітор: метрики квантовані до пристроєвих пікселів, тож
            // перебудовуються, інакше рядки GPUI і наша арифметика рядків
            // розходяться на дробову частку пікселя за рядок (B-196).
            if window.scale_factor() != this.metrics.scale {
                this.follow_scale(window, cx);
            }
            let width = window.viewport_size().width;
            if this.viewport_width.replace(width) != width && this.file().is_some() {
                cx.on_next_frame(window, |this, _, cx| this.wrapping_notice(cx));
            }
            cx.notify();
        })
        .detach();
        let this = cx.entity();
        cx.observe_in(&this, window, |this, _, window, cx| this.settle(window, cx)).detach();
        // Паузу після кінця команди знімає перша клавіша (ST-5.3, OP-6.7):
        // гачок рівня застосунку бачить і клавіші з прив'язками, але
        // натискання з усіх вікон — тож лише своє вікно.
        let own = window.window_handle();
        let weak = this.downgrade();
        let file_typeahead = self.file_typeahead.clone();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != own {
                return;
            }
            // Натиснули клавішу чи тримають (I-3.6b); утриману, що тече, веде
            // сама течія, а не автоповтор (GL-3.2).
            if let Ok(place) = weak.read_with(cx, |this, _| this.key_place()) {
                keypress::down(&event.keystroke, place);
            }
            if keypress::is_repeat() && keysflow::runs() {
                cx.stop_propagation();
                return;
            }
            // Будь-яка клавіша прибирає оверлей і відлік, і та, що її забере
            // прив'язка (KH-1.2, SPEC key-place KP-6.1).
            weak.update(cx, |this, cx| {
                this.key_hints_hide(cx);
                this.same_word_hide(cx);
            })
            .ok();
            // Тимчасове виділення знімає будь-яка клавіша (I-4.17b, MK-3.1), і
            // та, що її забере прив'язка.
            weak.update(cx, |this, cx| this.selection_key(&event.keystroke, cx)).ok();
            if let Ok(place) = weak.read_with(cx, |this, _| this.move_place()) {
                moves::key_begin(place);
            }
            // Від F3 чи F4 до першого кадру файла клавіші — йому (FO-6.1);
            // Esc скасовує відкриття (FO-6.2).
            {
                let mut state = file_typeahead.borrow_mut();
                if let crate::open::FileTypeahead::Pending(token, keys) = &mut *state {
                    if event.keystroke.key == "escape" && event.keystroke.modifiers == gpui::Modifiers::none() {
                        *state = crate::open::FileTypeahead::Cancelled(*token);
                    } else {
                        keys.push(event.keystroke.clone());
                    }
                    cx.stop_propagation();
                    return;
                }
            }
            // Меню доповнення lscode відкрите — його клавіші (SPEC lscode LC-5.6).
            if weak.update(cx, |this, cx| this.completion_menu_key(&event.keystroke, window, cx)).unwrap_or(false) {
                cx.stop_propagation();
                return;
            }
            // Перший етап F4 (SPEC instant-open FO-7.2, FO-7.3): готова репліка
            // стає на місце на цю клавішу, дія над буфером до готовності —
            // у чергу правок.
            // Репліку розібрано — кольори шматка знімає дія людини, разом із
            // її наслідком (FO-7.5).
            weak.update(cx, |this, cx| this.chunk_colors_settle(cx)).ok();
            // Вигляд з тексту репліки: готовий двійник — на його місце (FO-8.2).
            let viewed = weak.update(cx, |this, cx| this.view_stage_keystroke(window, cx)).unwrap_or(false);
            if viewed {
                cx.stop_propagation();
                let keystroke = event.keystroke.clone();
                window.on_next_frame(move |window, cx| {
                    keypress::resend(keystroke, window, cx);
                });
                return;
            }
            let staged = weak.update(cx, |this, cx| this.stage_keystroke(&event.keystroke, window, cx)).unwrap_or(crate::open::stages::StageKey::Pass);
            match staged {
                crate::open::stages::StageKey::Pass => {}
                crate::open::stages::StageKey::Queued => {
                    cx.stop_propagation();
                    return;
                }
            }
            // Набір для Prompt, поки його Shell стартує (SL-5.8b): у чергу.
            if weak.update(cx, |this, cx| this.prompt_pending_key(&event.keystroke, cx)).unwrap_or(false) {
                cx.stop_propagation();
                return;
            }
            // Перша клавіша в паузі повертає й діє (ST-5.3, ST-5.4): пауза в
            // strip — клавіша діє одразу; пауза на весь екран і Run screen
            // скінченого Run — людина туди, звідки запускали, а клавіша —
            // новому кадру з його контекстом keymap.
            // Ctl-o і F2 лише повертають, як пауза MC з'їдає клавішу
            // (`mc/src/execute.c:343`): у Code layer вони знову повели б на той
            // самий terminal (ST-5.4).
            // Копіювання паузи не знімає (MK-3.2): людина бере показане, як
            // Sht-протягуванням. Що робить клавіша, каже keymap у місці паузи
            // (SPEC key-place KP-2.1).
            let does = |this: &McShell, keystroke: &gpui::Keystroke, actions: &[&dyn gpui::Action]| {
                keyplace::command(keystroke, &this.key_place()).is_some_and(|found| actions.iter().any(|action| action.partial_eq(found.as_ref())))
            };
            let copies = weak.read_with(cx, |this, _| does(this, &event.keystroke, &[&ClipboardCopy])).unwrap_or(false);
            let moved = !copies && weak.update(cx, |this, cx| this.release_pause(cx)).unwrap_or(false);
            if moved {
                cx.stop_propagation();
                let keystroke = event.keystroke.clone();
                // Чи клавіша — повернення на terminal, каже keymap у місці, куди
                // пауза повернула: вікно вже там, хоч кадру ще нема (R-08).
                let returns = weak.read_with(cx, |this, _| does(this, &keystroke, &[&Shell, &ShowShell])).unwrap_or(false);
                if !returns {
                    window.on_next_frame(move |window, cx| { keypress::resend(keystroke, window, cx); });
                }
            }
        })
        .detach();
        // Дії старту, що чекали вікна (`with_window`).
        self.run_after_window(window, cx);
    }

    /// Похідний стан — услід за зміною, а не в `render` (OP-4.2): після
    /// кожного `notify` і зміни розміру вікна. Те, що тут міняється, вже
    /// намалює кадр, який замовив той `notify`; сам `settle` кличе `notify`
    /// лише там, де показує нове (модалку запиту), і другий виклик нічого
    /// не міняє.
    fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Показ екрана будь-яким шляхом доходить до моделі захоплення Prompt
        // (SL-6.2) і до видимого екрана (I-20.5a): кадр малюється вже з їхнім
        // рішенням, а `render` стану не міняє (PS-1.3, R-178).
        self.unpark_dialogs(cx);
        self.settle_prompt(cx);
        self.visible_changed(cx);
        // Фокус — за показаним (RH-2.1): показ будь-яким шляхом переводить
        // клавіатуру на показане, а чужої цілі фокуса без зміни показаного не
        // перебиває.
        if self.focused != Some(self.focus_target(cx)) {
            self.focus_active(window, cx);
        }
        // Сесію втрачено, а вихід після «No» скасовано (Cancel на «Save before
        // close?»): питання про нову сесію — знову, щойно екран вільний.
        // Вікно без сесії мовчки не зберігає й не запускає нічого.
        // Вікно, що вже закривається (`Closing`), не питає.
        if self.link.gone_asked() && !self.link.is_closing() && !self.link.notice_open() && self.quit.is_none() && self.can_show_modal() {
            self.no_session(cx);
        }
        // Питання фонових операцій чекали вільного екрана.
        self.show_waiting_asks(cx);
        self.settle_shown_chat();
        // Фокус програм на Run screens — за тим, що видно (CS-9.1).
        self.report_run_focus(window);
        // «Modified in the meantime», що прийшло, коли екран був не згори, —
        // тепер, коли людина на ньому (OP-4.4).
        if self.can_show_modal() && self.session.shell.input_terminal().is_none() {
            let screen = self.active_screen();
            if let Some(to) = self.file_mut().and_then(|file| file.pending_question.take()) {
                self.ask_save_modified(crate::screen_write::ScreenWrite { screen, to });
                cx.notify();
            }
        }
        // Поле відповіді — під питання, що зараз на місці Prompt (SH-8.8):
        // питання похідне від фаз Runs, поле — його віджет.
        self.prompt.follow_question(&self.session.shell);
        // Блок, відданий термінальній команді, — коли редактор знову згори.
        if !self.session.ready_blocks.is_empty() && self.session.shell.input_terminal().is_none() {
            self.check_ready_blocks(window, cx);
        }
        // У заголовку вікна — валіза й хост табору (P-13.1): за ними вікна
        // розрізняються при перемиканні.
        let title = self.title_text();
        if self.window_title != title {
            window.set_window_title(&title);
            self.window_title = title;
        }
        self.size_terminals(window.viewport_size());
        // Вікно змінило розмір чи екран Code layer: strip з командою, якому
        // бракує місця, переростає на весь екран (ST-3.6).
        let room = self.strip_room_in(window);
        let go = self.session.shell.window_resized(room);
        self.apply_go(go, cx);
        // Скінчені Runs: полотно після паузи, запис Runs, відпускання — одне
        // місце (RH-1.2).
        self.settle_runs(cx);
        self.step_run_scroll(cx);
        self.keep_gliding(window, cx);
        self.keep_flowing(window, cx);
        self.main_log_prefetch(window, cx);
        // Вікно списку панелей — під курсор і висоту панелі.
        self.adjust_tops(window);
        // Набране для Prompt, поки його Shell стартував (SL-5.8b).
        self.release_prompt_ahead(cx);
    }
}

impl McShell {
    /// Дії вікна (EN-12.3) — один перелік на клавіші (`KeyActions`, з
    /// обгорткою діалогу й екрана) і команди протоколу (`DirectAction`,
    /// обробник напряму, CI-2.5).
    pub(crate) fn shell_actions(actions: &mut impl crate::dialog::ShellActions) {
        actions.add(Self::move_up);
        actions.add(Self::move_down);
        actions.add(Self::move_left);
        actions.add(Self::move_right);
        actions.add(Self::page_up);
        actions.add(Self::page_down);
        actions.add(Self::top);
        actions.add(Self::bottom);
        actions.add(Self::enter);
        actions.add(Self::panel_enter_entry);
        actions.add(Self::cd_parent);
        actions.add(Self::change_panel);
        actions.add(Self::mark);
        actions.add(Self::show_hidden);
        actions.add(Self::make_dir);
        actions.add(Self::delete);
        actions.add(Self::delete_permanent);
        actions.add(Self::command_palette);
        actions.add(Self::copy);
        actions.add(Self::move_);
        actions.add(crate::dialog::dialog_only::<ConflictYes>);
        actions.add(crate::dialog::dialog_only::<ConflictNo>);
        actions.add(crate::dialog::dialog_only::<ConflictAll>);
        actions.add(crate::dialog::dialog_only::<ConflictNone>);
        actions.add(crate::dialog::dialog_only::<ConflictAppend>);
        actions.add(crate::dialog::dialog_only::<ConflictReget>);
        actions.add(crate::dialog::dialog_only::<ConflictOlder>);
        actions.add(crate::dialog::dialog_only::<ConflictSmaller>);
        actions.add(crate::dialog::dialog_only::<ConflictSizeDiffers>);
        actions.add(crate::dialog::dialog_only::<ConflictAbort>);
        actions.add(crate::dialog::dialog_only::<ConflictZeroGuard>);
        actions.add(crate::dialog::dialog_only::<ErrorRetry>);
        actions.add(crate::dialog::dialog_only::<ErrorSkip>);
        actions.add(crate::dialog::dialog_only::<ErrorIgnoreAll>);
        actions.add(crate::dialog::dialog_only::<ChmodMark>);
        actions.add(crate::dialog::dialog_only::<ChmodSetAll>);
        actions.add(crate::dialog::dialog_only::<ChmodMarkedAll>);
        actions.add(crate::dialog::dialog_only::<ChmodSetMarked>);
        actions.add(crate::dialog::dialog_only::<ChmodClearMarked>);
        actions.add(crate::dialog::dialog_only::<ChownSetAll>);
        actions.add(crate::dialog::dialog_only::<ChownSetGroups>);
        actions.add(crate::dialog::dialog_only::<ChownSetUsers>);
        actions.add(crate::dialog::dialog_only::<FindAgain>);
        actions.add(crate::dialog::dialog_only::<FindSuspend>);
        actions.add(crate::dialog::dialog_only::<Clear>);
        actions.add(crate::dialog::dialog_only::<RemoveScreenshots>);
        actions.add(Self::half_page_down);
        actions.add(Self::half_page_up);
        actions.add(crate::dialog::dialog_only::<OpSkip>);
        actions.add(crate::dialog::dialog_only::<OpSuspend>);
        actions.add(Self::search);
        actions.add(Self::select);
        actions.add(Self::unselect);
        actions.add(Self::select_invert);
        actions.add(Self::cycle_format);
        actions.add(Self::dir_size);
        actions.add(Self::filter);
        actions.add(Self::sort_by_name);
        actions.add(Self::sort_by_ext);
        actions.add(Self::sort_by_size);
        actions.add(Self::sort_by_mtime);
        actions.add(Self::reread);
        actions.add(Self::swap);
        actions.add(Self::change_mode);
        actions.add(Self::change_own);
        actions.add(Self::history_prev);
        actions.add(Self::history_next);
        actions.add(Self::history);
        actions.add(Self::hotlist);
        actions.add(Self::vfs_list);
        actions.add(Self::valise_list);
        actions.add(Self::valise_save);
        actions.add(Self::move_camp);
        actions.add(Self::show_chat_list);
        actions.add(Self::claude_mention);
        actions.add(Self::session_list);
        actions.add(Self::language_extensions);
        actions.add(Self::lsp_definition);
        actions.add(Self::jump_back);
        actions.add(Self::jump_forward);
        actions.add(Self::lsp_usages);
        actions.add(Self::lsp_hover);
        actions.add(Self::lsp_implementations);
        actions.add(Self::lsp_rename);
        actions.add(Self::lsp_find_symbol);
        actions.add(Self::lsp_file_symbols);
        actions.add(Self::lsp_complete);
        actions.add(Self::lsp_reindex_action);
        actions.add(Self::hotlist_add);
        actions.add(Self::find);
        actions.add(Self::panel_info);
        actions.add(Self::panel_quick_view);
        actions.add(Self::panel_listing);
        actions.add(Self::options_panel);
        actions.add(Self::options_confirm);
        actions.add(Self::options_layout);
        actions.add(Self::options_editor);
        actions.add(Self::options_save_mode);
        actions.add(Self::link);
        actions.add(Self::link_symbolic);
        actions.add(Self::link_symbolic_relative);
        actions.add(Self::command_run);
        actions.add(Self::command_history_prev);
        actions.add(Self::command_history_next);
        actions.add(Self::shell);
        actions.add(Self::show_shell);
        actions.add(Self::view_last);
        actions.add(Self::edit_last);
        actions.add(Self::save_modified);
        actions.add(Self::run_to_panels);
        actions.add(Self::terminal_interrupt);
        actions.add(Self::terminal_suspend);
        actions.add(Self::terminal_page_up);
        actions.add(Self::terminal_page_down);
        actions.add(Self::prompt_page_up);
        actions.add(Self::prompt_page_down);
        actions.add(Self::fresh_prompt);
        actions.add(Self::super_fresh_prompt);
        actions.add(Self::main_log_prev);
        actions.add(Self::main_log_next);
        actions.add(Self::main_log_view_action);
        actions.add(Self::main_log_search_action);
        actions.add(Self::answer_question_action);
        actions.add(Self::dismiss_question_action);
        actions.add(|this, _: &QuestionLeft, _, cx| this.question_key("left", cx));
        actions.add(|this, _: &QuestionRight, _, cx| this.question_key("right", cx));
        actions.add(|this, _: &QuestionHome, _, cx| this.question_key("home", cx));
        actions.add(|this, _: &QuestionEnd, _, cx| this.question_key("end", cx));
        actions.add(|this, _: &PromptLeft, window, cx| this.prompt_motion("left", window, cx));
        actions.add(|this, _: &PromptRight, window, cx| this.prompt_motion("right", window, cx));
        actions.add(|this, _: &PromptHome, window, cx| this.prompt_motion("home", window, cx));
        actions.add(|this, _: &PromptEnd, window, cx| this.prompt_motion("end", window, cx));
        actions.add(|this, _: &PromptUp, _, cx| this.prompt_step(false, cx));
        actions.add(|this, _: &PromptDown, _, cx| this.prompt_step(true, cx));
        actions.add(Self::edit);
        actions.add(Self::compare_files);
        actions.add(crate::dialog::dialog_only::<HunkNext>);
        actions.add(crate::dialog::dialog_only::<HunkPrev>);
        actions.add(crate::dialog::dialog_only::<Merge>);
        actions.add(Self::sort_order);
        actions.add(Self::options_config);
        actions.add(Self::compare_dirs);
        actions.add(Self::view_file);
        actions.add(Self::user_menu);
        actions.add(Self::run_user_command_action);
        actions.add(Self::options_appearance);
        actions.add(Self::external_panelize);
        actions.add(Self::jobs_box);
        actions.add(Self::block_mark);
        actions.add(Self::block_mark_column);
        actions.add(Self::show_panels);
        actions.add(Self::block_delete);
        actions.add(Self::block_invert);
        actions.add(Self::mark_move);
        actions.add(Self::editor_move);
        actions.add(Self::block_copy);
        actions.add(Self::editor_insert_overwrite);
        actions.add(Self::connect_sftp);
        actions.add(Self::editor_left);
        actions.add(Self::editor_right);
        actions.add(Self::editor_backspace);
        actions.add(Self::editor_delete);
        actions.add(Self::editor_bookmark);
        actions.add(Self::editor_bookmark_flush);
        actions.add(Self::editor_bookmark_next);
        actions.add(Self::editor_block_open);
        actions.add(Self::editor_block_close);
        actions.add(Self::editor_bookmark_prev);
        actions.add(Self::block_move);
        actions.add(Self::block_remove);
        actions.add(Self::edit_undo);
        actions.add(Self::edit_redo);
        actions.add(Self::block_mark_word);
        actions.add(Self::block_mark_line);
        actions.add(Self::block_mark_all);
        actions.add(Self::block_unmark);
        actions.add(Self::refresh);
        actions.add(Self::editor_search);
        actions.add(Self::editor_search_continue);
        actions.add(Self::editor_replace);
        actions.add(Self::editor_replace_continue);
        actions.add(Self::editor_show_numbers);
        actions.add(Self::editor_wrap);
        actions.add(Self::editor_syntax_onoff);
        actions.add(Self::editor_insert_literal);
        actions.add(Self::editor_date);
        actions.add(Self::editor_paragraph_format);
        actions.add(Self::editor_sort);
        actions.add(Self::editor_external_command);
        actions.add(Self::editor_goto);
        actions.add(Self::editor_save_as);
        actions.add(Self::backup_file);
        actions.add(Self::viewer_search);
        actions.add(Self::viewer_search_forward);
        actions.add(Self::viewer_search_backward);
        actions.add(Self::viewer_search_continue);
        actions.add(Self::viewer_search_forward_continue);
        actions.add(Self::viewer_search_backward_continue);
        actions.add(Self::viewer_search_opposite_continue);
        actions.add(Self::viewer_left);
        actions.add(Self::viewer_right);
        actions.add(Self::viewer_left_quick);
        actions.add(Self::viewer_right_quick);
        actions.add(Self::viewer_line_start);
        actions.add(Self::viewer_line_end);
        actions.add(Self::viewer_file_next);
        actions.add(Self::viewer_file_prev);
        actions.add(Self::copy_single);
        actions.add(Self::move_single);
        actions.add(Self::delete_single);
        actions.add(Self::view_raw);
        actions.add(Self::markdown_style);
        actions.add(Self::markdown_font_bigger);
        actions.add(Self::markdown_font_smaller);
        actions.add(Self::cd_child);
        actions.add(Self::panel_other_cd);
        actions.add(Self::panel_other_cd_link);
        actions.add(Self::panel_other_sync);
        actions.add(Self::scroll_left);
        actions.add(Self::scroll_right);
        actions.add(Self::scroll_home);
        actions.add(Self::scroll_end);
        actions.add(Self::top_on_screen);
        actions.add(Self::middle_on_screen);
        actions.add(Self::bottom_on_screen);
        actions.add(Self::put_other_tagged);
        actions.add(Self::put_current_link);
        actions.add(Self::put_other_link);
        actions.add(Self::quit_quiet);
        actions.add(Self::menu_last_selected);
        actions.add(Self::sort_next);
        actions.add(Self::sort_prev);
        actions.add(Self::sort_reverse);
        actions.add(Self::sort_by_version);
        actions.add(Self::edit_new);
        actions.add(Self::editor_insert_file);
        actions.add(Self::editor_block_save);
        actions.add(Self::editor_compare_disk);
        actions.add(Self::editor_syntax_choose);
        actions.add(Self::advanced_chown);
        actions.add(Self::editor_viewer_history);
        actions.add(Self::edit_menu_file);
        actions.add(Self::edit_highlight_file);
        actions.add(Self::edit_extension_file);
        actions.add(Self::edit_key_hints_file);
        actions.add(Self::view_filtered);
        actions.add(Self::edit_alternative);
        actions.add(Self::mark_up);
        actions.add(Self::mark_down);
        actions.add(Self::split_vert_horiz);
        actions.add(Self::setup_listing_format);
        actions.add(crate::dialog::dialog_only::<ShowSymbols>);
        actions.add(crate::dialog::dialog_only::<ShowNumbers>);
        actions.add(crate::dialog::dialog_only::<SplitFull>);
        actions.add(Self::split_equal);
        actions.add(Self::split_more);
        actions.add(Self::split_less);
        actions.add(crate::dialog::dialog_only::<Tab2>);
        actions.add(crate::dialog::dialog_only::<Tab3>);
        actions.add(crate::dialog::dialog_only::<Tab4>);
        actions.add(crate::dialog::dialog_only::<Tab8>);
        actions.add(crate::dialog::dialog_only::<Redo>);
        actions.add(crate::dialog::dialog_only::<MergeOther>);
        actions.add(crate::dialog::dialog_only::<EditOther>);
        actions.add(crate::dialog::dialog_only::<LeftQuick>);
        actions.add(crate::dialog::dialog_only::<RightQuick>);
        actions.add(crate::dialog::dialog_only::<Home>);
        actions.add(Self::save);
        actions.add(Self::put_current_selected);
        actions.add(Self::put_current_full_selected);
        actions.add(Self::put_current_path);
        actions.add(Self::put_other_path);
        actions.add(Self::put_current_tagged);
        actions.add(Self::complete);
        actions.add(Self::prompt_kill_line);
        actions.add(Self::prompt_word_rubout);
        actions.add(Self::prompt_undo);
        actions.add(Self::prompt_history_search);
        actions.add(Self::prompt_transpose_chars);
        actions.add(Self::prompt_transpose_words);
        actions.add(Self::prompt_upcase_word);
        actions.add(Self::prompt_downcase_word);
        actions.add(Self::prompt_capitalize_word);
        actions.add(Self::prompt_yank_last_arg);
        actions.add(Self::command_history_list);
        actions.add(Self::about);
        actions.add(Self::screen_next);
        actions.add(Self::screen_prev);
        actions.add(Self::screen_list);
        actions.add(Self::select_codepage);
        actions.add(Self::clipboard_copy);
        actions.add(Self::clipboard_cut);
        actions.add(Self::clipboard_paste);
        actions.add(Self::panelize);
        actions.add(Self::view);
        actions.add(Self::screen_close);
        actions.add(Self::hex_mode);
        actions.add(Self::wrap_mode);
        actions.add(Self::nroff_mode);
        actions.add(Self::goto);
        actions.add(crate::dialog::dialog_only::<DialogNext>);
        actions.add(crate::dialog::dialog_only::<DialogPrev>);
        actions.add(crate::dialog::dialog_only::<DialogToggle>);
        actions.add(Self::show_menu);
        actions.add(Self::menu_next);
        actions.add(Self::menu_prev);
        actions.add(Self::menu_first);
        actions.add(Self::menu_last);
        actions.add(Self::menu_right);
        actions.add(Self::menu_left);
        actions.add(Self::menu_run);
        actions.add(crate::dialog::dialog_only::<DialogOk>);
        actions.add(Self::dialog_cancel);
        actions.add(Self::quit);
        actions.add(|_, _: &FullScreen, window, _| window.toggle_fullscreen());
    }
}

impl Render for McShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (layer, contexts) = self.input_context();
        let columns = self.window_columns(window);
        let screen = div()
            .key_context(contexts.last().map_or("", String::as_str))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, window, cx| {
                // Діалог чи меню над редактором: фокус лишається на редакторі
                // Zed, і клавіша, яку діалог не взяв, дійшла б до його
                // обробника введення — знак ліг би у файл під діалогом.
                let blocking = this.input_layer().blocked();
                this.modal_key(event, window, cx);
                if blocking {
                    cx.stop_propagation();
                }
            }))
            .capture_key_up(|event, _, _| keypress::up(&event.keystroke))
            // Мазок «фарби» закінчується, коли відпущено Sht чи праву кнопку.
            .on_modifiers_changed(cx.listener(|this, event: &gpui::ModifiersChangedEvent, window, cx| {
                if !event.modifiers.shift {
                    this.paint = None;
                }
                keypress::modifiers(event.modifiers);
                this.key_hints_modifiers(&event.modifiers, window, cx);
                this.same_word_modifiers(&event.modifiers, window, cx);
            }))
            // Оверлей і тимчасове виділення прибирає гачок клавіш вікна
            // (`attach_window`, KP-6.1, I-4.17b).
            .on_mouse_up(gpui::MouseButton::Right, cx.listener(|this, _, _, _| this.drag_paint = None))
            // Клік у паузі знімає її, як перша клавіша (ST-5.3, ST-7.4), — це
            // вирішує шар миші на відпусканні (MK-3.3): протягування паузу лишає.
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.key_hints_hide(cx);
                this.same_word_hide(cx);
            }))
            // Середня кнопка вставляє PRIMARY туди, де вводять (I-4.17d, MK-2.3):
            // у поле, Prompt, програму термінала. Редактор ловить її сам.
            .on_mouse_down(
                gpui::MouseButton::Middle,
                cx.listener(|this, _, _, cx| {
                    if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
                        this.paste_text(&text, cx);
                    }
                }),
            );
        // Дії вікна — з одного переліку з командами протоколу (EN-12.3).
        let mut actions = crate::dialog::KeyActions { div: Some(screen), cx: &mut *cx };
        Self::shell_actions(&mut actions);
        let screen = actions.div.take().expect("корінь екрана з діями")
            .relative()
            .w_full()
            // Ціле число рядків, як екран термінала: дробовий залишок висоти
            // вікна лишається порожньою смугою внизу, а не розтягує список —
            // інакше все під списком стоїть на дробових позиціях.
            .h(self.metrics.line_height * self.screen_rows(window) as f32)
            .flex()
            .flex_col()
            .bg(mc_theme::app_background(&self.theme))
            // Сітка екрана (§4.8): перший і останній діти кореня обрамляють
            // кадр, між ними кожен текст і штрих записує себе.
            .child(mc_widget::screen::begin_frame(
                self.metrics.cell_width,
                self.metrics.line_height,
            ))
            .map(|el| {
                if self.session.shell.shown().is_some() {
                    return el.child(self.render_shell_layer(window, cx));
                }
                // Code layer: екран згори, strip знизу, кожен — на своїх
                // рядках (ST-2.1); висоту strip вікно бере в Shell layer.
                let strip = self.strip_rows(window);
                let code = match self.screen() {
                    // A2: панелі зберігають стан, поки відкритий інший екран.
                    Screen::File(file) => {
                        use crate::open::Shown;
                        match file.shown() {
                            Some(Shown::Editor(..)) => Some(self.render_editor(window, cx)),
                            Some(Shown::Text(_)) => Some(self.render_viewer(window, cx)),
                            Some(Shown::Markdown(_)) => Some(self.render_markdown(window, cx)),
                            Some(Shown::Source(..)) => Some(self.render_source(window, cx)),
                            Some(Shown::Image) => Some(self.render_image(window)),
                            None => None,
                        }
                    }
                    // Колесо — по два рядки за клацання (`dview_mouse_callback`).
                    Screen::Diff(state) => Some(
                        div()
                            .size_full()
                            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, cx| {
                                if let Some(shift) = this.hand.wheel(scrolling::wheel_delta(event), 2., &this.metrics, &scrolling::paces(cx)) {
                                    this.with_active_diff(window, cx, |state, scx| state.cmd(DiffCmd::Scroll(shift), scx));
                                }
                            }))
                            .child(self.render_diff(state, window))
                            .into_any_element(),
                    ),
                    Screen::Panels => Some(self.render_panels(window, cx)),
                };
                el.child(
                    div()
                        .w_full()
                        .h(self.metrics.line_height * crate::navigation::code_screen_rows(self.screen_rows(window), strip) as f32)
                        .flex()
                        .flex_col()
                        // Клік над strip з командою повертає людину в Code
                        // layer, як Ctl-o, і діє там (ST-7.4).
                        .capture_any_mouse_down(cx.listener(|this, _, window, cx| this.leave_strip(window, cx)))
                        .children(code),
                )
                .children(self.render_strip(columns, strip, window, cx))
            })
            .when(self.has_under_layer(), |el| {
                el.child(self.render_modal(columns, self.screen_rows(window), modal::Layer::Under))
            })
            .children(self.render_front(columns, self.screen_rows(window)))
            // Виділення мишею — одне на вікно (B-189): Sht-миша — по сітці
            // екрана на всіх екранах, і на терміналі; без Sht — там, де
            // елемент не має свого протягування.
            .child(self.render_selection(cx))
            .children(self.render_notices(self.notice_rows(window)))
            .children(self.render_waits())
            .children(self.render_bell_notice(self.notice_rows(window)))
            .children(self.render_key_hints(columns, window, cx))
            .child(mc_widget::screen::end_frame());
        // Залишок вікна під останнім цілим рядком — кольором тла, а не
        // чорним: сітка займає цілі рядки, решту вікна ніхто б не малював.
        // Під терміналом залишок — його тлом, а не синім.
        let background = match self.screen() {
            _ if self.session.shell.shown().is_some() => self.theme.palette.default_bg,
            _ if self.active_markdown().is_some() => self.markdown_theme.colors.background,
            _ => mc_theme::app_background(&self.theme),
        };
        // Контексти keymap вкладаються (SPEC §35.2, SL-5.10): `zmc` → шар →
        // режим → Prompt → його питання → швидкий пошук; фокус — у
        // найглибшому.
        let mut screen = screen.into_any_element();
        for context in contexts.iter().rev().skip(1) {
            screen = div().size_full().key_context(context.as_str()).child(screen).into_any_element();
        }
        let screen = match layer {
            Some(layer) => div().size_full().key_context(layer).child(screen).into_any_element(),
            None => screen.into_any_element(),
        };
        div().size_full().bg(background).key_context("zmc").child(screen)
    }
}

/// `користувач@машина` для запрошення командного рядка.
impl McShell {
    /// Запрошення командного рядка, як його видно: `user@host:каталог$ `,
    /// задовге обрізане до `cols - 8` (`layout.c:988`), щоб полю лишилось
    /// місце. Панель на архіві чи сервері — локальний каталог панелі: команди
    /// там не виконуються (SH-7.5).
    pub(crate) fn displayed_prompt(&self, columns: usize) -> String {
        let list = self.list(self.active);
        let active_dir = if list.cwd.command_dir().is_some() {
            list.display_path(&self.host_facts())
        } else {
            let dir = self.local_dir(self.active);
            self.host_facts().tilde(&dir.into()).display()
        };
        let mut prompt = format!("{}:{active_dir}$ ", self.host_facts().login_at_host());
        if columns > 8 && mc_text::display_width(&prompt) > columns - 8 {
            prompt = mc_text::truncate_right(&prompt, columns - 8 + 1);
            prompt.pop();
        }
        prompt
    }
}

/// Шрифт із конфігу (`[appearance]`): сімейство і кегль у логічних пікселях.
/// Кегль у конфігу — у пунктах; логічний піксель — 1/96 дюйма, як у GTK.
pub fn configured_font() -> (String, Pixels) {
    let appearance = mc_config::conf::load_all(mc_config::config_dir().fs_path()).0.appearance;
    (appearance.font_family, px(appearance.font_size * 96. / 72.))
}

/// Готує у фоні мови з `[editor] preload_languages`. Результат — імена, яких
/// серед доступних мов нема (бінарник пише їх у лог).
pub fn preload_languages(cx: &mut gpui::App) -> gpui::Task<Vec<String>> {
    let names = mc_config::conf::load_all(mc_config::config_dir().fs_path()).0.editor.preload_languages;
    mc_editor::preload_languages(&names, cx)
}

/// Як перечитати робочий keymap і перев'язати всі клавіші; ставить
/// бінарник. Повертає попередження keymap (B-050); keymap, що не
/// прочитався, старих прив'язок не знімає (SPEC key-place KP-3.2).
pub struct KeymapReload(pub fn(&mut gpui::App) -> Vec<String>);

impl gpui::Global for KeymapReload {}

/// Як передати метрики знакомісця редактору Zed (кегль, висота рядка);
/// ставить бінарник — вікно кличе його, коли метрики перебудовано під новий
/// масштаб екрана.
pub struct EditorFont(pub fn(&TextMetrics, &mut gpui::App));

impl gpui::Global for EditorFont {}

/// Дії пунктів меню редактора — для тесту реєстру бінарника: кожна має
/// клас першого етапу з таблиці (AS-2.3).
pub fn editor_menu_actions() -> Vec<Box<dyn gpui::Action>> {
    McShell::editor_menus()
        .into_iter()
        .flat_map(|menu| menu.items)
        .filter_map(|item| match item {
            crate::menu::Item::Entry { action, .. } => Some(action),
            crate::menu::Item::Separator => None,
        })
        .collect()
}

/// Висота одного рядка — потрібна бінарнику для мінімального розміру вікна.
/// Найменше вікно (I-4.9): 80×24 знакомісця за метриками вікна — з його
/// масштабом, бо знакомісце квантується до пристроєвих пікселів
/// (window-min-size WM-1.1, R-70). Одне правило для відкриття вікна й
/// для кожної зміни метрик.
pub fn min_window_size(metrics: &TextMetrics) -> gpui::Size<Pixels> {
    gpui::size(metrics.width_of(80), line_height(metrics) * 24.)
}

pub fn line_height(metrics: &TextMetrics) -> Pixels {
    metrics.line_height.max(px(1.))
}

