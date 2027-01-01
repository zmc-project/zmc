//! F4 у два етапи (SPEC instant-open розділ 7): перший етап — вікно файла в
//! редакторі лише для читання з переносником редактора; другий — паралельно,
//! репліка документа поза екраном. Готова репліка стає на місце першого етапу
//! на першій дії людини, одним кадром із наслідком цієї дії (PRD FO-6).
//! Дія над буфером до готовності відкриває чергу правок: вона й усі наступні
//! клавіші виконуються в репліці по порядку (FO-7.2).

use mc_session::ViewFile;
use mc_vfs::VfsPath;

use super::*;
use crate::doclink::LoadedDoc;
use mc_textfile::place::{ColumnUnit, FileColumn, FilePlace};

/// Каретка першого етапу: зміщення початку її рядка (запит, що вже йде) і
/// стовпець у рядку файла (FS-1.4).
pub(crate) type CaretAt = (futures::future::LocalBoxFuture<'static, mc_vfs::VfsResult<u64>>, FileColumn);

/// Зміщення рядка позиції запиту, уже послане конвеєром із відкриттям
/// (FO-7.1, FQ-5.1).
type LineAsk = mc_session::Reply<mc_vfs::VfsResult<u64>>;

/// Рядок позиції запиту відкриття (з одиниці), чиє зміщення потрібне до
/// першого вікна: місце й верх рядком.
fn request_line(at: &Option<At>) -> Option<u64> {
    match at {
        Some(At::Caret(place)) => Some(place.line_number()),
        Some(At::Top(Top::Line(line))) => Some(u64::from(*line) + 1),
        _ => None,
    }
}

/// Номер відкриття у два етапи: готова репліка стає на екран свого
/// першого етапу, а не на інший екран того самого файла (перше F4 закрили,
/// друге вже відкрите).
static STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Новий номер відкриття у два етапи.
pub(super) fn next_stage() -> u64 {
    STAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Готова репліка другого етапу: редактор і зв'язок з документом.
type Built = (Box<mc_editor::McEditor>, crate::doclink::DocParts);

/// Відкриття F4 у два етапи (opening OP-1.1): один об'єкт на запит. Він, а
/// не екран, тримає результат другого етапу, доки перший не став на екран:
/// репліка, що прийшла раніше за вікно першого етапу, не губиться (R-44).
// Один на запит відкриття, у `Rc`: розмір варіантів неважливий.
#[allow(clippy::large_enum_variant)]
#[derive(Default)]
enum Second {
    /// Перший етап ще не на екрані, результату другого ще нема.
    #[default]
    Waiting,
    /// Результат другого етапу прийшов раніше за перший.
    Ready(Built),
    Failed(anyhow::Error),
    /// Перший етап став на екран: результат — йому за номером відкриття.
    Placed,
    /// Перший етап не став (Esc, помилка вікна, відмова): результат
    /// кидається, і документ закривається разом із ним.
    Gone,
}

/// Результат другого етапу і його задача. Задача тут, доки перший етап не
/// став, далі — в `EditStage`: відпускати її (`detach`) не можна — закритий
/// екран має кидати читання в Opsbox (FO-7.8).
#[derive(Clone, Default)]
struct Opening {
    second: Rc<RefCell<Second>>,
    task: Rc<RefCell<Option<gpui::Task<()>>>>,
}

/// Половина першого етапу: кинута, не ставши на екран, — відкриття кінчене.
struct FirstHalf(Opening);

impl FirstHalf {
    /// Другий етап уже відмовив — екрана не ставити (OP-1.2).
    fn refused(&self) -> Option<anyhow::Error> {
        let mut state = self.0.second.borrow_mut();
        match std::mem::take(&mut *state) {
            Second::Failed(err) => {
                *state = Second::Gone;
                Some(err)
            }
            other => {
                *state = other;
                None
            }
        }
    }

    /// Екран став: готова раніше репліка й задача другого етапу — йому.
    fn placed(self) -> (Option<Built>, Option<gpui::Task<()>>) {
        let built = match std::mem::replace(&mut *self.0.second.borrow_mut(), Second::Placed) {
            Second::Ready(built) => Some(built),
            _ => None,
        };
        (built, self.0.task.take())
    }
}

impl Drop for FirstHalf {
    fn drop(&mut self) {
        {
            let mut state = self.0.second.borrow_mut();
            if matches!(*state, Second::Placed) {
                return;
            }
            *state = Second::Gone;
        }
        drop(self.0.task.take());
    }
}

/// Перший етап F4 на екрані.
#[derive(Default)]
pub(crate) struct EditStage {
    /// Номер відкриття (`next_stage`).
    token: u64,
    /// Останній рядок блоку запиту (`файл#L10-L20`, CS-11.1) і рядок файла, з
    /// якого він починається: блок позначається в репліці з підміною (FS-1.4).
    pub(crate) mark: Option<(u64, u32)>,
    /// Черга першого етапу (FS-3.1): дії, а не клавіші.
    queue: Vec<Queued>,
    /// Репліка готова: редактор поза екраном і документ.
    ready: Option<(Box<mc_editor::McEditor>, crate::doclink::DocParts)>,
    /// Черга чекає репліки — очікування на обліку вікна: понад секунду воно
    /// видне блоком O-1.4 (FO-7.2).
    waiting: Option<crate::waits::WaitGuard>,
    /// «Yes» на закриття з чергою: заглушка очікування до підміни, далі
    /// черга, запис і закриття (FS-3.4). Прапорець — Esc на заглушці
    /// скасував закриття (FS-3.5).
    closing: Option<(crate::modals::Ticket, std::rc::Rc<std::cell::Cell<bool>>)>,
    /// Питання про закриття з чергою відкрите: підміна чекає відповіді.
    asking: bool,
    /// Репліка переноситься поза екраном після зміни налаштувань чи ширини:
    /// підміна чекає кінця, а задача його ловить (FO-9.2, SS-2.4, R-50).
    rewrap: Option<gpui::Task<()>>,
    /// Другий етап, поки йде: екран закрито — задача кинута, а з нею й
    /// читання файла в Opsbox (FO-7.8).
    second: Option<gpui::Task<()>>,
}

impl crate::views::FileScreen {
    /// Готова репліка першого етапу, що чекає підміни (FS-3.7).
    pub(crate) fn stage_replica(&self) -> Option<&mc_editor::McEditor> {
        self.stage()?.ready.as_ref().map(|(editor, _)| &**editor)
    }

    /// Повний вигляд, що готується для вигляду вікна з номером `serial`
    /// (SB-2.7): показаного, того, що чекає F3, чи того, що чекає за простим
    /// переглядачем (R-147). Того вигляду нема — `None` (R-38).
    fn coming_for(&mut self, serial: u64) -> Option<&mut Option<Coming>> {
        fn find(view: &mut FileView, serial: u64) -> Option<&mut Option<Coming>> {
            match view {
                FileView::Window { win, coming, .. } if win.serial() == serial => Some(coming),
                FileView::Text { back: Some(back), .. } => find(back, serial),
                _ => None,
            }
        }
        find(self.view_mut()?, serial)
    }

    /// Дія людини на вигляді вікна з готовим повним виглядом (SB-2.6, FO-8.2,
    /// FO-8.3): двійник стає показаним виглядом, а вікно й документ двійника
    /// — викликачеві. Перевірка й узяття — одне місце: на іншому тілі (HEX,
    /// редагування) нічого не береться (R-147).
    fn take_coming(&mut self) -> Option<(Box<super::window::FileWin>, Option<crate::doclink::DocParts>)> {
        let (doc, view) = match std::mem::replace(&mut self.body, Body::Joining) {
            Body::View(view) => (None, view),
            Body::ViewOver(doc, view) => (Some(doc), view),
            other => {
                self.body = other;
                return None;
            }
        };
        let (view, taken) = match view {
            FileView::Window { coming: Some(Coming { twin: Some(twin), parts, .. }), win, .. } => (FileView::Whole(twin), Some((win, parts.map(|parts| *parts)))),
            view => (view, None),
        };
        self.body = match doc {
            Some(doc) => Body::ViewOver(doc, view),
            None => Body::View(view),
        };
        taken
    }

    /// Другий етап відмовив після постановки (SB-4.1): перший етап кидає
    /// себе. Перший етап над виглядом вікна — екран вертається у вигляд вікна
    /// (`true`); з панелі — екран лишається, як є, і закривається викликачем.
    /// Черга кинута в обох; заглушка закриття, якщо була, — викликачеві.
    fn stage_drop(&mut self) -> (Option<Box<EditStage>>, bool) {
        match std::mem::replace(&mut self.body, Body::Joining) {
            Body::Edit(Doc::Stage { win, stage, .. }, Some(FileView::StageWindow(editor))) | Body::ViewOver(Doc::Stage { win, stage, .. }, FileView::StageWindow(editor)) => {
                self.body = Body::View(FileView::Window { editor, win, coming: None });
                (Some(stage), true)
            }
            Body::Edit(Doc::Stage { stage, .. }, Some(view @ FileView::Window { .. })) | Body::ViewOver(Doc::Stage { stage, .. }, view @ FileView::Window { .. }) => {
                self.body = Body::View(view);
                (Some(stage), true)
            }
            mut other => {
                let stage = match &mut other {
                    Body::Edit(Doc::Stage { stage, .. }, _) | Body::ViewOver(Doc::Stage { stage, .. }, _) => {
                        stage.discard();
                        Some(Box::new(EditStage { closing: stage.closing.take(), ..EditStage::new(stage.token) }))
                    }
                    _ => None,
                };
                self.body = other;
                (stage, false)
            }
        }
    }
}

impl EditStage {
    /// Перший етап номера відкриття `token`.
    pub(super) fn new(token: u64) -> Self {
        Self { token, ..Default::default() }
    }

    /// «No» на закриття з чергою (FS-3.4): черга кинута, екран закривається
    /// без питань.
    fn discard(&mut self) {
        self.queue.clear();
    }

    pub(crate) fn queued(&self) -> bool {
        !self.queue.is_empty()
    }

    /// У черзі є правка (FS-3.4): екран змінений, закриття питає. Черга з
    /// самих дій, яким потрібна репліка (`Whole`), правкою не є.
    pub(crate) fn edits(&self) -> bool {
        self.queue.iter().any(|queued| matches!(queued, Queued::Text(_) | Queued::Action(_, StageClass::Edit)))
    }

    /// Останнє в черзі — Ctl-q: наступна клавіша — знак (AS-3.1).
    fn literal_next(&self) -> bool {
        matches!(self.queue.last(), Some(Queued::Action(action, _)) if action.as_any().is::<crate::EditorInsertLiteral>())
    }
}

/// Елемент черги першого етапу (FS-3.1).
enum Queued {
    /// Дія з keymap чи з протоколу (`zmc-cmd editor-…`) і її клас.
    Action(Box<dyn gpui::Action>, StageClass),
    /// Знак, набраний без прив'язки, — ввід у репліку.
    Text(gpui::Keystroke),
}

/// Що зробити з клавішею на екрані з першим етапом.
pub(crate) enum StageKey {
    /// Діє як звичайно.
    Pass,
    /// Забрав перший етап: у черзі, або репліка стала на місце й програє
    /// її разом із цією клавішею, щойно її намальовано (FS-3.1).
    Queued,
}

/// Клас дії першого етапу F4 (SPEC first-stage-edit FS-2.1): властивість
/// команди реєстру, а не перелік імен, де все пропущене — правка. Клас
/// каже і коли виконати дію, і над чим (action-scope AS-1.1): виконати
/// одразу можна лише те, що має обсяг (`Scope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageClass {
    /// Рух каретки, виділення, прокрутка, пошук, перехід на рядок: перший
    /// етап виконує сам, з чергою — у чергу.
    Move(Scope),
    /// Дії екрана й вікна, налаштування вигляду: завжди одразу.
    Window,
    /// Лише читає (запити lscode, копіювання): перший етап виконує сам, з
    /// чергою — у чергу.
    Read(Scope),
    /// Потрібна репліка, але буфера не міняє (список символів, доповнення,
    /// порівняння з диском, закладки, позначення до країв файла): чекає
    /// репліку в черзі, екран при цьому не змінений.
    Whole,
    /// Правка буфера, запис, команди блоку: відкриває чергу.
    Edit,
}

/// Над чим перший етап виконує дію сам (AS-1.1). Обсягу «увесь файл без
/// вікна» тут нема навмисно: дія, чий результат залежить від тексту поза
/// шматком і для якої нема шляху через вікно файла, — `Whole` чи `Edit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Шматок у буфері вікна: каретка, прокрутка, виділення кроком від
    /// каретки, запит за місцем каретки; вікно доростає за кареткою (FS-4.5).
    Piece,
    /// Увесь файл через вікно файла: у першого етапу для дії є свій шлях
    /// (FS-4.2) — краї файла, край рядка, розрізаного вікном, пошук,
    /// перехід на рядок, копіювання виділення зміщеннями файла.
    FileWindow,
}

/// Клас команди редактора (`editor_action` бінарника, SPEC FS-2.2). `None` —
/// такої команди редактора нема; тест реєстру валиться на команду без класу.
pub fn editor_command_class(command: &str) -> Option<StageClass> {
    use Scope::*;
    use StageClass::*;
    Some(match command {
        "Up" | "Down" | "Left" | "Right" | "WordLeft" | "WordRight" | "PageUp" | "PageDown" | "TopOnScreen" | "BottomOnScreen" | "ScrollUp" | "ScrollDown"
        | "ParagraphUp" | "ParagraphDown" => Move(Piece),
        // Краї файла й край рядка, розрізаного вікном, — через вікно (FS-4.2).
        "Home" | "End" | "Top" | "Bottom" => Move(FileWindow),
        "Mark" | "MarkColumn" | "MarkWord" | "MarkLine" | "Unmark" | "SelectInvert" | "MarkLeft" | "MarkRight" | "MarkUp" | "MarkDown" | "MarkToWordBegin" | "MarkToWordEnd"
        | "MarkToHome" | "MarkToEnd" | "MarkPageUp" | "MarkPageDown" | "MarkToPageBegin" | "MarkToPageEnd" | "MarkScrollUp" | "MarkScrollDown" | "MarkParagraphUp"
        | "MarkParagraphDown" | "MarkColumnLeft" | "MarkColumnRight" | "MarkColumnUp" | "MarkColumnDown" | "MarkColumnPageUp" | "MarkColumnPageDown" => Move(Piece),
        "Search" | "SearchContinue" | "Goto" => Move(FileWindow),
        // Історія назад і вперед веде на інші місця й екрани (SPEC §65).
        "FilePrev" | "FileNext" | "History" | "ShowNumbers" | "WrapMode" | "SyntaxOnOff" | "Refresh" | "Options" | "OptionsSaveMode" => Window,
        "Find" | "FindUsages" | "TypeInfo" => Read(Piece),
        // Виділення першого етапу — зміщеннями файла (AS-3.2).
        "Store" => Read(FileWindow),
        "Complete" | "CompareWithDisk" | "BlockSave" | "Bookmark" | "BookmarkFlush" | "InsertOverwrite" | "SyntaxChoose" | "RenameSymbol" => Whole,
        // Результат залежить від тексту поза шматком, а шляху через вікно
        // нема (AS-1.2): закладки редакторові вікна не ставлять (R-18),
        // позначення — до країв файла чи всього файла (R-83, N-02), парна
        // дужка й дужка блоку можуть лежати поза шматком.
        "BookmarkNext" | "BookmarkPrev" | "MarkToFileBegin" | "MarkToFileEnd" | "MarkAll" | "MatchBracket" | "BlockOpenBracket" | "BlockCloseBracket" => Whole,
        "Enter" | "Return" | "BackSpace" | "Delete" | "Tab" | "Undo" | "Redo" | "DeleteToWordBegin" | "DeleteToWordEnd" | "DeleteLine" | "DeleteToEnd" | "DeleteToHome"
        | "Paste" | "Cut" | "DeleteBlock" | "Copy" | "Move" | "Remove" | "BlockShiftLeft" | "BlockShiftRight" | "Replace" | "ReplaceContinue" | "SaveAs" | "InsertFile"
        | "Date" | "ParagraphFormat" | "Sort" | "ExternalCommand" | "InsertLiteral" => Edit,
        _ => return None,
    })
}

/// Клас команди спільного реєстру (`action_for` бінарника), до якої
/// редактор переходить, коли своєї дії з тим самим іменем нема (FS-2.2).
/// Таблиця діє лише над редактором першого етапу. Команда без власного
/// запису — `Whole` (AS-1.3): нова команда чекає репліку, а не діє над
/// шматком.
pub fn global_command_class(command: &str) -> StageClass {
    use StageClass::*;
    match command {
        // Запис і буфер обміну над редактором — правка.
        "SaveModified" | "Save" | "ClipboardCut" | "ClipboardPaste" | "Redo" => Edit,
        "FindImplementations" => Read(Scope::Piece),
        // Копіювання — та сама дія, що `Store` редактора (MK-2.1): позначене
        // першого етапу береться у вікні файла (FO-4.3).
        "ClipboardCopy" => Read(Scope::FileWindow),
        // Вибір кодової сторінки над редактором — дія над документом (R-17).
        "Complete" | "FileSymbols" | "SelectCodepage" => Whole,
        command if GLOBAL_WINDOW.contains(&command) => Window,
        _ => Whole,
    }
}

/// Команди спільного реєстру, що над редактором — справді дії екрана й
/// вікна (FS-2.2): кожна названа, а не «решта».
pub(crate) const GLOBAL_WINDOW: &[&str] = &[
    "Up", "Down", "PageUp", "PageDown", "Top", "Bottom", "Enter", "CdParent", "ChangePanel", "Mark", "ShowHidden", "Search", "Select", "Unselect", "SelectInvert",
    "CycleListingFormat", "DirSize", "Reread", "Swap", "SortByName", "SortByExt", "SortByMTime", "SortBySize", "Filter", "ChangeMode", "ChangeOwn",
    "HistoryPrev", "HistoryNext", "History", "HotList", "VfsList", "ValiseList", "ValiseSave", "ChatList", "ClaudeMention", "SessionList", "LanguageExtensions",
    "Reindex", "FindSymbol", "MoveCamp", "HotListAdd", "Find", "Panelize", "PanelInfo", "PanelQuickView", "PanelListing", "OptionsPanel",
    "OptionsConfirm", "OptionsLayout", "CommandRun", "RunToPanels", "TerminalInterrupt", "TerminalSuspend", "TerminalPageUp", "TerminalPageDown", "PromptPageUp", "PromptPageDown", "FreshPrompt", "CommandRunNewShell", "SuperFreshPrompt",
    "RunsPrev", "MainLogPrev", "RunsNext", "MainLogNext", "RunsView", "MainLogView", "RunsSearch", "MainLogSearch", "AnswerQuestion", "DismissQuestion",
    "QuestionLeft", "QuestionRight", "QuestionHome", "QuestionEnd", "PromptLeft", "PromptRight", "PromptHome", "PromptEnd", "PromptUp", "PromptDown", "Shell", "ShowShell", "ViewLast",
    "EditLast", "CommandHistoryPrev", "CommandHistoryNext", "Link", "LinkSymbolic", "LinkSymbolicRelative", "View", "Edit", "CompareFiles", "BackupFile", "HunkNext",
    "HunkPrev", "Merge", "MergeOther", "EditOther", "ShowSymbols", "ShowNumbers", "SplitFull", "SplitEqual", "SplitMore", "SplitLess", "Tab2", "Tab3", "Tab4", "Tab8",
    "LeftQuick", "RightQuick", "Home", "Sort", "Options", "CompareDirs", "ViewFile", "ViewFiltered", "UserMenu", "CopySingle", "MoveSingle", "DeleteSingle", "DeletePermanent", "EditAlternative", "CommandPalette", "ViewRaw",
    "MarkdownStyle", "MarkdownFontBigger", "MarkdownFontSmaller", "CdChild", "PanelOtherCd", "PanelOtherCdLink", "PanelOtherSync", "ScrollLeft", "ScrollRight",
    "ScrollHome", "ScrollEnd", "TopOnScreen", "MiddleOnScreen", "BottomOnScreen", "PutOtherTagged", "PutCurrentLink", "PutOtherLink", "QuitQuiet",
    "MenuLastSelected", "SortNext", "SortPrev", "SortReverse", "SortByVersion", "EditNew", "ExternalPanelize", "OptionsAppearance", "Jobs", "ChangeOwnAdvanced",
    "EditorViewerHistory", "EditUserMenu", "EditFileHighlightFile", "EditExtensionsFile", "EditKeyHintsFile", "LinkSymbolicEdit", "SetupListingFormat", "MarkUp", "MarkDown",
    "SplitVertHoriz", "PutCurrentSelected", "PutCurrentFullSelected", "PutCurrentPath", "PutOtherPath", "PutCurrentTagged", "PromptKillLine", "PromptWordRubout", "PromptUndo",
    "PromptHistorySearch", "PromptTransposeChars", "PromptTransposeWords", "PromptUpcaseWord", "PromptDowncaseWord", "PromptCapitalizeWord", "PromptYankLastArg",
    "CommandHistory", "About", "ShowPanels", "JumpBack", "JumpForward", "ScreenNext", "ScreenPrev", "ScreenList", "ConnectSftp", "HexMode", "WrapMode", "NroffMode", "Goto",
    "ScreenClose", "Copy", "Move", "MakeDir", "Delete", "ShowMenu", "Quit", "DialogOk", "DialogCancel", "DialogNext", "DialogPrev", "DialogToggle", "ConflictYes",
    "ConflictNo", "ConflictAll", "ConflictNone", "ConflictAppend", "ConflictReget", "ConflictOlder", "ConflictSmaller", "ConflictSizeDiffers", "ConflictAbort",
    "ConflictZeroGuard", "ErrorRetry", "ErrorSkip", "ErrorIgnoreAll", "OpSkip", "OpSuspend", "ChmodMark", "ChmodSetAll", "ChmodMarkedAll", "ChmodSetMarked",
    "ChmodClearMarked", "Left", "HalfPageDown", "HalfPageUp", "FindAgain", "FindSuspend", "Clear", "RemoveScreenshots", "Right", "ChownSetAll", "ChownSetGroups", "ChownSetUsers", "MenuNext",
    "MenuPrev", "MenuFirst", "MenuLast", "MenuRight", "MenuLeft", "MenuRun", "FullScreen",
];

/// Класи дій першого етапу за самою дією (AS-2.1): пари (дія, клас), які
/// бінарник будує з реєстрів. Дія шукається рівністю дій GPUI, тож дія з
/// даними (`MarkMove`, `EditorMove`) має клас свого руху, а не спільний на
/// всі рухи.
#[derive(Default)]
pub struct StageClasses(Vec<(Box<dyn gpui::Action>, StageClass)>);

impl StageClasses {
    pub fn new(classes: Vec<(Box<dyn gpui::Action>, StageClass)>) -> Self {
        Self(classes)
    }

    /// Клас із таблиці; `None` — таблиця цієї дії не знає.
    pub fn known(&self, action: &dyn gpui::Action) -> Option<StageClass> {
        self.0.iter().find(|(known, _)| known.partial_eq(action)).map(|(_, class)| *class)
    }

    /// Клас дії над першим етапом. Користувацька команда — дія вікна: її
    /// команди редактора самі йдуть через перший етап (FS-3.3, R-392).
    /// Дії, якої таблиця не знає, — репліка, а не шматок (AS-2.1).
    pub fn of(&self, action: &dyn gpui::Action) -> StageClass {
        if action.as_any().is::<crate::RunUserCommand>() {
            return StageClass::Window;
        }
        self.known(action).unwrap_or(StageClass::Whole)
    }
}

impl McShell {
    /// Таблиця класів першого етапу — з реєстрів бінарника (FS-2.3, AS-2.1).
    pub fn set_stage_classes(&mut self, classes: StageClasses) {
        self.stage_classes = classes;
    }

    /// Дія, яку клавіша `key` справді викличе в поточному стеку контекстів
    /// вікна, і її клас (FS-2.3). Без прив'язки: знак — правка, решта —
    /// `None` (клавіша нічого не робить).
    fn key_stage_class(&self, key: &gpui::Keystroke, window: &Window, cx: &App) -> Option<(Option<Box<dyn gpui::Action>>, StageClass)> {
        let (bindings, _) = cx.key_bindings().borrow().bindings_for_input(std::slice::from_ref(key), &window.context_stack());
        match bindings.first() {
            Some(binding) => {
                let action = binding.action();
                if action.as_any().is::<gpui::NoAction>() {
                    return None;
                }
                Some((Some(action.boxed_clone()), self.stage_classes.of(action)))
            }
            None => {
                let typed = key.key_char.as_ref().is_some_and(|text| !text.is_empty()) && !key.modifiers.control && !key.modifiers.alt && !key.modifiers.platform;
                typed.then_some((None, StageClass::Edit))
            }
        }
    }
}

impl McShell {
    /// F4 файла без буфера в таборі (FO-7.1): пункт, вікно для першого етапу
    /// й документ — одним конвеєром.
    pub(super) fn open_edit_staged(&mut self, request: OpenRequest, host: mc_session::Session, window: &mut Window, cx: &mut Context<Self>) {
        let limit = if request.confirmed { 0 } else { self.edit_threshold() };
        let (first, second, sent) = host.add_view_and_open(&request.path, &self.fallback_codepage(), limit, request_line(&request.at));
        let replica = Self::load_opened_as(&request.path, second, true, cx);
        cx.spawn_in(window, async move |this, cx| {
            let first = first.await;
            this.update_in(cx, |this, window, cx| {
                let mut request = request;
                // Запит, кинутий будь-де тут, кидає й набір наперед (FO-6.3).
                match first {
                    Ok((added, viewed)) => {
                        if !this.take_added(&mut request, added) {
                            return;
                        }
                        match viewed {
                            Ok((file, viewed)) => this.edit_stage_one(request, file, viewed, replica, sent, window, cx),
                            Err(err) => {
                                this.open_failed("Edit", &request, err);
                            }
                        }
                    }
                    Err(err) => {
                        this.open_failed("Edit", &request, err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// F4 наявного пункту без екрана (FS-5.2): `Entry.view` і відкриття
    /// документа на тому самому пункті, далі — перший етап.
    pub(super) fn open_edit_staged_key(&mut self, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = request.claim.as_ref().and_then(EntryClaim::key) else { return };
        let Some(found) = key.view() else {
            self.load_editor_now(request, window, cx);
            return;
        };
        let limit = if request.confirmed { 0 } else { self.edit_threshold() };
        let replica = self.load_document_unparsed(&request.path, Some(key), &self.fallback_codepage(), limit, cx);
        let mc_session::Found { object, reply } = found;
        // Зміщення рядка запиту — конвеєром з `Entry.view` (FQ-5.1).
        let sent = request_line(&request.at).map(|line| -> LineAsk { object.line_offset(line) });
        cx.spawn_in(window, async move |this, cx| {
            let viewed = reply.await;
            this.update_in(cx, |this, window, cx| {
                match viewed {
                    Ok(viewed) => this.edit_stage_one(request, object, viewed, replica, sent, window, cx),
                    Err(err) => {
                        this.open_failed("Edit", &request, err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Перший етап: питання про розмір, позиція, вікно в редакторі (FO-7.1).
    /// `sent` — зміщення рядка позиції запиту, послане з відкриттям (FQ-5.1).
    #[allow(clippy::too_many_arguments)]
    fn edit_stage_one(&mut self, request: OpenRequest, file: ViewFile, viewed: mc_session::document::Viewed, replica: gpui::Task<anyhow::Result<LoadedDoc>>, sent: Option<LineAsk>, window: &mut Window, cx: &mut Context<Self>) {
        // Знімок буфера — зі сторінкою документа, файл з диска — зі
        // знаходженням наново (FO-2.3, PT-6.24).
        let text = match &request.path {
            mc_vfs::DocPlace::Path(path) => Some(WinText::viewed(file.clone(), path, &viewed, &self.fallback_codepage())),
            _ => None,
        };
        let probe = viewed.probe;
        // Esc до відповіді: ні вікна, ні репліки (OP-2.1, R-66).
        if request.typeahead.as_ref().is_some_and(TypeaheadHold::cancelled) {
            drop(replica);
            return;
        }
        // Поріг (розділ 10) — до будь-якого показу; кинута репліка кидає й
        // відкриття. Буфер файла вже в таборі — порогу нема: Opsbox показує
        // документ, а не файл (P-6.3, PT-5.9, SB-3.4, R-133).
        if !request.confirmed && !viewed.buffered && self.too_large(probe.size) {
            drop(replica);
            self.ask_too_large(request, cx);
            return;
        }
        // У шматку весь файл — малий, порожній, без розміру, новий чи без
        // імені (`missing`): першому етапу нема чого прискорювати, редактор —
        // одразу реплікою. Набір наперед їде з запитом до редактора на
        // екрані (FO-6.1).
        if probe.complete() {
            self.editor_loading(request, replica, true, window, cx);
            return;
        }
        let mc_vfs::DocPlace::Path(path) = request.path.clone() else { return };
        let Some(text) = text else { return };
        // Блок рядків запиту (`файл#L10-L20`) — етапу, а з підміною — репліці
        // (FS-1.4, R-119).
        let mark = match (&request.at, request.mark) {
            (Some(At::Caret(place)), Some(last)) => Some((place.line_number(), last)),
            _ => None,
        };
        // Закладки `filepos` — екрану за будь-якої позиції запиту, як
        // `edit_load_position` MC (`edit.c:475-477`, SS-1.1, R-46).
        let bookmarks = viewed.pos.as_ref().map(|pos| pos.bookmarks.clone()).unwrap_or_default();
        // Верх екрана — зміщення у файлі; каретка — рядок (з 1) і стовпець
        // (FS-1.4): колонка запиту не губиться (R-119), а каретка `filepos`
        // стоїть на своєму знакомісці (`edit_load_position`).
        let (top, caret): (Option<u64>, Option<(u64, FileColumn)>) = match &request.at {
            Some(At::Caret(place)) => (None, Some((place.line_number(), place.column))),
            Some(At::Top(Top::Line(line))) => (None, Some((u64::from(*line) + 1, FileColumn::Char(0)))),
            Some(At::Top(Top::Offset(offset))) => (Some(*offset as u64), None),
            None => match &viewed.pos {
                Some(pos) if pos.offset > 0 => (Some(pos.offset), (pos.line >= 1).then(|| (pos.line as u64, FileColumn::Screen(pos.column.max(0) as usize)))),
                Some(pos) if pos.line > 1 => (None, Some((pos.line as u64, FileColumn::Screen(pos.column.max(0) as usize)))),
                _ => (Some(0), None),
            },
        };
        // Рядок запиту вже питається конвеєром із відкриттям (FQ-5.1); рядок
        // каретки `filepos` відомий лише з відповіді — конвеєром із вікном.
        let caret = caret.map(|(line, column)| -> CaretAt { (Box::pin(sent.unwrap_or_else(|| file.line_offset(line))), column) });
        // Колонка запиту — ціль після першого вікна: глибока колонка в рядку,
        // довшому за вікно, доходить переходом (FQ-2.3, R-140).
        let deep = match &request.at {
            Some(At::Caret(place)) if place.bytes_hint() > 0 => Some(*place),
            _ => None,
        };
        match top {
            // Верх відомий — вікно одразу, а зміщення рядка каретки — разом із
            // ним, конвеєром (R-280).
            Some(top) => {
                self.edit_stage_window(request, path, text, probe, top, caret, bookmarks, mark, None, replica, window, cx);
            }
            // Верх — рядок запиту: його зміщення потрібне до вікна; збій —
            // відмова, а не початок файла (R-995).
            None => {
                let Some((asked, column)) = caret else { return };
                cx.spawn_in(window, async move |this, cx| {
                    let offset = asked.await;
                    this.update_in(cx, |this, window, cx| match offset {
                        Ok(_) if request.typeahead.as_ref().is_some_and(TypeaheadHold::cancelled) => drop(replica),
                        Ok(offset) => {
                            let caret: CaretAt = (Box::pin(async move { Ok(offset) }), column);
                            let aim = deep.map(|place| super::Aim::Caret { place, start: offset });
                            this.edit_stage_window(request, path, text, probe, offset, Some(caret), bookmarks, mark, aim, replica, window, cx);
                        }
                        Err(err) => {
                            drop(replica);
                            this.open_failed("Edit", &request, err);
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn edit_stage_window(&mut self, request: OpenRequest, path: VfsPath, text: WinText, probe: mc_session::Probe, pos: u64, caret: Option<CaretAt>, bookmarks: Vec<u32>, mark: Option<(u64, u32)>, aim: Option<super::Aim>, replica: gpui::Task<anyhow::Result<LoadedDoc>>, window: &mut Window, cx: &mut Context<Self>) {
        let OpenRequest { path: place, then, claim, reply, screen, typeahead, at, mark: last, .. } = request;
        let token = next_stage();
        let opening = Opening::default();
        let watch = typeahead.as_ref().map(TypeaheadHold::watch);
        let first = FirstHalf(opening.clone());
        let place_fn: view::Place = Box::new(move |this, view, _, window, cx| {
            let FileView::Window { editor, win, .. } = view else { return None };
            // Другий етап відмовив раніше: екран не ставиться, а питання —
            // з усім запитом: позиція, блок, продовження, пункт і відповідь
            // `zmc-cmd` ще тут (OP-1.2, SB-4.1, R-104).
            if let Some(err) = first.refused() {
                let request = OpenRequest { at, mark: last, claim, screen, then, reply, typeahead, ..OpenRequest::edit(place) };
                this.stage_refused(request, err, cx);
                return None;
            }
            if !typeahead.is_none_or(|hold| hold.place(window)) {
                return None;
            }
            let screen = screen.filter(|id| this.screen_open(*id));
            let id = this.attach_stage_editor(screen, &place, editor, win, token, window, cx);
            if let Some(file) = this.file_by_id_mut(id) {
                file.saved_bookmarks = bookmarks;
                if let Some(stage) = file.stage_mut() {
                    stage.mark = mark;
                }
            }
            if let Some(key) = claim.and_then(EntryClaim::take) {
                this.bind_entry(id, key, cx);
            }
            this.opened(id, then, reply, window, cx);
            let (built, task) = first.placed();
            if let Some(stage) = this.file_by_id_mut(id).and_then(FileScreen::stage_mut) {
                stage.second = task;
            }
            if let Some(built) = built {
                this.stage_ready(built, token, window, cx);
            }
            Some(id)
        });
        let landing = aim.map(|aim| Rc::new(RefCell::new(Some(super::window::Landing::fresh(aim)))));
        self.open_window(path, text, probe, pos, Some(caret), place_fn, landing, window, cx);
        let task = self.edit_stage_two(replica, token, opening.clone(), watch, window, cx);
        *opening.task.borrow_mut() = Some(task);
    }

    /// Другий етап відмовив раніше, ніж перший став на екран (OP-1.2):
    /// завеликий файл — питання з тим самим запитом, як у звичайного
    /// відкриття (FS-3.6, SB-4.1), решта — слово.
    fn stage_refused(&mut self, request: OpenRequest, err: anyhow::Error, cx: &mut Context<Self>) {
        if matches!(err.downcast_ref::<mc_vfs::VfsError>(), Some(mc_vfs::VfsError::TooLarge(_))) {
            self.ask_too_large(request, cx);
        } else {
            self.open_failed("Edit", &request, err);
        }
        cx.notify();
    }

    /// Редактор першого етапу над вікном `win` — на екран у режимі
    /// редагування, з етапом (SB-2.4).
    fn attach_stage_editor(&mut self, screen: Option<u64>, path: &mc_vfs::DocPlace, editor: Box<mc_editor::McEditor>, win: Box<super::window::FileWin>, token: u64, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        cx.observe(&editor.editor, |this, _, cx| this.window_tick(cx)).detach();
        self.attach_doc(screen, path, |editor| Doc::Stage { editor, win, stage: Box::new(EditStage::new(token)) }, editor, window, cx)
    }

    /// Другий етап для першого, що вже на екрані (F4 з вікна переглядача).
    pub(super) fn edit_stage_two_placed(&mut self, replica: gpui::Task<anyhow::Result<LoadedDoc>>, token: u64, window: &mut Window, cx: &mut Context<Self>) {
        let opening = Opening { second: Rc::new(RefCell::new(Second::Placed)), ..Default::default() };
        let task = self.edit_stage_two(replica, token, opening, None, window, cx);
        if let Some(stage) = self.screen_of_stage(token).and_then(|id| self.file_by_id_mut(id)).and_then(FileScreen::stage_mut) {
            stage.second = Some(task);
        }
    }

    /// Другий етап: репліка поза екраном (FO-7.4). Готова — чекає дії людини,
    /// а з чергою правок стає на місце одразу. Задача — викликачеві: живе
    /// вона стільки, скільки відкриття чи його екран.
    #[must_use = "кинута задача скасовує другий етап"]
    fn edit_stage_two(&mut self, replica: gpui::Task<anyhow::Result<LoadedDoc>>, token: u64, opening: Opening, watch: Option<crate::open::TypeaheadWatch>, window: &mut Window, cx: &mut Context<Self>) -> gpui::Task<()> {
        // Відкриття кинуте (Esc до постановки, перший етап не став) — репліка
        // не будується й не переноситься (OP-2.1, R-66).
        let dropped = move |opening: &Opening| match &*opening.second.borrow() {
            Second::Gone => true,
            Second::Waiting => watch.as_ref().is_some_and(crate::open::TypeaheadWatch::cancelled),
            _ => false,
        };
        cx.spawn_in(window, async move |this, cx| {
            let loaded = replica.await;
            if dropped(&opening) {
                return;
            }
            let built = this.update_in(cx, |this, window, cx| {
                let LoadedDoc { loaded, mirror, opened, events } = match loaded {
                    Ok(loaded) => loaded,
                    // Перший етап ще не став — відмова чекає його (OP-1.2).
                    Err(err) => {
                        let mut state = opening.second.borrow_mut();
                        if matches!(*state, Second::Waiting) {
                            *state = Second::Failed(err);
                        } else {
                            drop(state);
                            this.stage_failed(token, err, window, cx);
                        }
                        return None;
                    }
                };
                let mut editor = mc_editor::McEditor::open_loaded(loaded, window, cx);
                this.setup_editor(&mut editor, window, cx);
                cx.observe(&editor.editor, |this, _, cx| this.editor_observed(cx)).detach();
                let wait = editor.wrap_done(cx);
                Some(((Box::new(editor), crate::doclink::DocParts { mirror, opened, events }), wait))
            });
            let Ok(Some((built, wait))) = built else { return };
            // Перенос готовий — поза екраном (розділ 9).
            wait.await;
            if dropped(&opening) {
                return;
            }
            // Перший етап ще не став — готова репліка чекає його (OP-1.1).
            let mut state = opening.second.borrow_mut();
            if matches!(*state, Second::Waiting) {
                *state = Second::Ready(built);
                return;
            }
            drop(state);
            this.update_in(cx, |this, window, cx| this.stage_ready(built, token, window, cx)).ok();
        })
    }

    /// Репліка готова. Екрана її етапу вже нема (закрили до готовності) —
    /// вона кидається, і документ закривається разом із нею.
    fn stage_ready(&mut self, built: (Box<mc_editor::McEditor>, crate::doclink::DocParts), token: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.screen_of_stage(token) else { return };
        let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut) else { return };
        stage.ready = Some(built);
        // Черга правок — підміна одразу (FO-7.3), щойно відомий `base`.
        self.stage_settle(id, window, cx);
    }

    /// Другий етап не вдався (FS-3.6): перший етап кінчається без вічної
    /// заглушки над чергою, якої вже ніхто не виконає. Перший етап над
    /// виглядом вікна (F4 з F3) кидає лише себе: екран вертається у вигляд
    /// вікна (SB-4.1, R-104). Перший етап з панелі закриває свій екран, а
    /// ключ пункту йде в питання: «Yes» відкриває той самий пункт, «No» його
    /// закриває. Завеликий файл — питання з позицією екрана, як у
    /// `editor_loading` (FS-5.1).
    fn stage_failed(&mut self, token: u64, err: anyhow::Error, window: &mut Window, cx: &mut Context<Self>) {
        // Екран закрито — відмова відкриття, якого ніхто не чекає: слова про
        // неї не показувати, вона каже про закритий пункт, а не про файл.
        let Some(id) = self.screen_of_stage(token) else { return };
        let too_large = matches!(err.downcast_ref::<mc_vfs::VfsError>(), Some(mc_vfs::VfsError::TooLarge(_)));
        let lost = self.file_by_id(id).is_some_and(FileScreen::stage_edits);
        // Позиція, яку людина бачила, — питанню (SB-4.1).
        let at = match self.caret_place(id, ColumnUnit::Char, cx) {
            Some(crate::open::Placed::At(place)) => Some(At::Caret(place)),
            _ => None,
        };
        let Some(file) = self.file_by_id_mut(id) else { return };
        let path = file.path().clone();
        let (stage, back) = file.stage_drop();
        if let Some(stage) = stage
            && let Some((ticket, _)) = stage.closing
        {
            self.dismiss(ticket, cx);
        }
        let mut request = OpenRequest::edit(path);
        request.at = at;
        if back {
            // Екран переглядача лишається: питання — на нього (R-104).
            request.screen = Some(id);
            self.note_entry_how(id, mc_session::document::EntryHow::View, cx);
            self.focus_active(window, cx);
            self.editor_observed(cx);
        } else {
            // Закриття, що чекало запису після «Yes», закривається й без нього:
            // сусідній файл (FileNext), якщо його чекали, — далі. Пункт — у
            // питання, а не закритий (SB-4.1).
            let key = (too_large && !lost).then(|| self.file_by_id_mut(id).and_then(FileScreen::take_entry)).flatten();
            request.claim = key.map(|key| EntryClaim { entry: key.number(), key: Some(key), fresh: true });
            let next = self.file_by_id_mut(id).map(FileScreen::take_close).unwrap_or_default();
            self.answer_close_file(id, 1, next, window, cx);
        }
        if too_large && !lost {
            self.ask_too_large(request, cx);
        } else {
            let text = if lost { format!("{err}\nThe typed changes were not applied.") } else { format!("{err}") };
            self.modals.message("Edit", text);
        }
        cx.notify();
    }

    /// Екран першого етапу з номером відкриття `token`.
    fn screen_of_stage(&self, token: u64) -> Option<u64> {
        self.screens_with_ids().find_map(|(id, screen)| matches!(screen, Screen::File(file) if file.stage().is_some_and(|stage| stage.token == token)).then_some(id))
    }

    /// Клавіша на активному екрані з першим етапом (FO-7.2, FO-7.3, FS-2.3).
    pub(crate) fn stage_keystroke(&mut self, key: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) -> StageKey {
        // Репліка стала на місце, а черга ще не програна: клавіша — слідом
        // за чергою, а не поперед неї (FS-3.1).
        if let Some(held) = self.stage_replay.as_mut() {
            held.push(key.clone());
            return StageKey::Queued;
        }
        // Поверх екрана меню чи діалог — клавіші їхні, а не редактора (FS-2.4).
        if self.input_layer().top() != crate::input::InputLayer::Editor {
            return StageKey::Pass;
        }
        let id = self.active_screen();
        if self.file_by_id(id).is_none_or(|file| file.stage().is_none()) {
            return StageKey::Pass;
        }
        // Клавіша після Ctl-q у черзі — знак, а не команда: у репліці її
        // бере діалог «Insert literal» (AS-3.1, R-391).
        if self.file_by_id(id).and_then(FileScreen::stage).is_some_and(EditStage::literal_next) {
            return self.stage_take(id, Queued::Text(key.clone()), window, cx);
        }
        let Some((action, class)) = self.key_stage_class(key, window, cx) else { return StageKey::Pass };
        let item = match action {
            Some(action) => Queued::Action(action, class),
            None => Queued::Text(key.clone()),
        };
        self.stage_take(id, item, window, cx)
    }

    /// Дія на екрані з першим етапом (клавіша чи команда протоколу,
    /// FS-3.3): готова репліка стає на місце й бере дію; дію, яку перший
    /// етап не виконує сам, — у чергу.
    fn stage_take(&mut self, id: u64, item: Queued, window: &mut Window, cx: &mut Context<Self>) -> StageKey {
        if self.file_by_id(id).is_none_or(|file| file.mode() != crate::views::FileMode::Edit) {
            return StageKey::Pass;
        }
        // Номер рядка вікна, що не прийшов, питає наступна дія (FQ-4.2).
        self.window_base(id, cx);
        let wrapped = self.stage_replica_wrapped(id, window, cx);
        let Some(file) = self.file_by_id_mut(id) else { return StageKey::Pass };
        let Some(stage) = file.stage_mut() else { return StageKey::Pass };
        let class = match &item {
            Queued::Action(_, class) => *class,
            Queued::Text(_) => StageClass::Edit,
        };
        // Готова репліка — текст і перенос; повного розбору й номера рядка
        // вікна не чекають: кольори дає шматок, а каретку без номера переносить
        // зміщення (FO-7.3, FO-7.5, FQ-4.1). Дія — їй, тим самим програванням,
        // що й черга.
        if wrapped && !stage.queued() && stage.closing.is_none() {
            stage.queue.push(item);
            self.stage_swap(id, window, cx);
            return StageKey::Queued;
        }
        let queued = stage.queued();
        match class {
            // З першого етапу завжди можна піти (FO-7.2).
            StageClass::Window => return StageKey::Pass,
            StageClass::Move(_) | StageClass::Read(_) if !queued => return StageKey::Pass,
            _ => {}
        }
        stage.queue.push(item);
        if !queued {
            // Черга чекає репліки й людини (FS-3.2): блок «Opening file»
            // людині, а відповіді `zmc-cmd` він не тримає (AO-3.5, R-81).
            let waiting = self.wait_notice_aside("Opening file", cx);
            if let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut) {
                stage.waiting = Some(waiting);
            }
        }
        cx.notify();
        StageKey::Queued
    }

    /// Дія над активним екраном не з клавіші — пункт меню чи команда екрана
    /// з протоколу (AS-2.2): спершу її розбирає перший етап, як клавішу
    /// (FS-2.1, FS-3.3, R-89), а не взяв — вона йде у вікно.
    /// `true` — дію забрав перший етап.
    pub(crate) fn dispatch_screen_action(&mut self, action: Box<dyn gpui::Action>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.stage_command(&*action, window, cx) {
            return true;
        }
        window.dispatch_action(action, cx);
        false
    }

    /// Дія на активному екрані з першим етапом. `true` — дію забрав перший
    /// етап (у черзі чи в програванні після підміни).
    fn stage_command(&mut self, action: &dyn gpui::Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let id = self.active_screen();
        if self.file_by_id(id).is_none_or(|file| file.stage().is_none()) {
            return false;
        }
        let class = self.stage_classes.of(action);
        matches!(self.stage_take(id, Queued::Action(action.boxed_clone(), class), window, cx), StageKey::Queued)
    }

    /// «Save before close?» екрана з чергою першого етапу (FS-3.4): крок
    /// закриття — той самий, що в зміненого редактора; закритий екран покаже
    /// `next` (FileNext).
    pub(crate) fn stage_close_question(&mut self, id: u64, next: AfterClose, cx: &Context<Self>) -> Box<dyn crate::dialog::Dialog> {
        if let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut) {
            stage.asking = true;
        }
        let name = self.file_by_id(id).map(|file| file.name(usize::MAX, cx));
        let prompt = format!("File {} was modified.\nSave before close?", name.unwrap_or_default());
        crate::query::QueryDialog::new("Close file", prompt, &crate::modal::QUERY_YES_NO_CANCEL, 2, false, move |this, answer, window, cx| {
            this.answer_stage_close(id, answer.unwrap_or(2), next, window, cx)
        })
        .boxed()
    }

    /// «Yes» — чекати репліку із заглушкою, виконати чергу, записати й
    /// закрити; «No» — кинути чергу й закрити; «Cancel» — лишитися.
    fn answer_stage_close(&mut self, id: u64, answer: usize, next: AfterClose, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut) {
            stage.asking = false;
        }
        match answer {
            0 => {
                // Закриття відтепер чекає запису: його продовження — в екрані
                // (SPEC save-end SE-3.1).
                if let Some(file) = self.file_by_id_mut(id) {
                    file.await_close(next);
                }
                let notice = self.wait_notice("Opening file", cx);
                // Esc на заглушці скасовує закриття, а не лише ховає блок
                // (FS-3.5): прапорець бачить наступна підміна.
                let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
                let flag = cancelled.clone();
                let ticket = self.modals.wait_cancel(notice, Box::new(move |this, cx| {
                    flag.set(true);
                    this.stay_open(id);
                    cx.notify();
                }));
                let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut) else {
                    self.dismiss(ticket, cx);
                    return;
                };
                stage.closing = Some((ticket, cancelled));
                // Репліка могла дійти, поки людина відповідала.
                self.stage_settle(id, window, cx);
            }
            1 => {
                if let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut) {
                    stage.discard();
                }
                self.answer_close_file(id, 1, next, window, cx);
            }
            // Лишитися: вихід скасовано, репліка, що дійшла під час питання,
            // стає на місце.
            _ => {
                self.stay_open(id);
                self.stage_settle(id, window, cx);
            }
        }
        cx.notify();
    }

    /// Готова репліка з чергою (чи з «Yes» на закриття) стає на місце. Черга
    /// виконується лише в редакторі, що стоїть у вікні (FS-3.2): екран етапу
    /// активний і в режимі редагування; інакше чекає повернення людини. Без
    /// черги, поки екран у перегляді над вікном першого етапу, репліка стає
    /// документом під виглядом вікна (FO-8.4, SB-4.2, R-144).
    pub(crate) fn stage_settle(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_screen() == id && self.input_layer().screen() == Some(crate::input::InputLayer::Editor);
        let wrapped = self.stage_replica_wrapped(id, window, cx);
        let Some(file) = self.file_by_id_mut(id) else { return };
        let viewing = matches!(file.shown_view(), Some(FileView::StageWindow(_) | FileView::Window { .. }));
        let Some(stage) = file.stage_mut() else { return };
        // Esc на заглушці закриття: закриття скасоване, черга лишається.
        if stage.closing.as_ref().is_some_and(|(_, cancelled)| cancelled.get()) {
            stage.closing = None;
        }
        let waits = stage.queued() || stage.closing.is_some();
        if wrapped && !stage.asking && (active && waits || viewing && !waits) {
            self.stage_swap(id, window, cx);
        }
    }

    /// Готова репліка — з налаштуваннями й шириною екрана, і перенесена
    /// (FO-7.3: «перенос готовий», FO-9.2, SS-2.4, R-50, R-67): налаштування
    /// й ширина, що змінились, поки вона чекала, застосовуються тут, і
    /// підміна чекає її переносу — кінець переносу кличе `stage_settle`.
    /// `false` — репліки нема чи вона переноситься.
    fn stage_replica_wrapped(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut) else { return false };
        if stage.rewrap.is_some() {
            return false;
        }
        let Some((mut replica, parts)) = stage.ready.take() else { return false };
        self.setup_editor(&mut replica, window, cx);
        let wrapping = replica.is_wrapping(cx);
        let wait = wrapping.then(|| replica.wrap_done(cx));
        let Some(stage) = self.file_by_id_mut(id).and_then(FileScreen::stage_mut) else { return false };
        stage.ready = Some((replica, parts));
        let Some(wait) = wait else { return true };
        stage.rewrap = Some(cx.spawn_in(window, async move |this, cx| {
            wait.await;
            this.update_in(cx, |this, window, cx| {
                if let Some(stage) = this.file_by_id_mut(id).and_then(FileScreen::stage_mut) {
                    stage.rewrap = None;
                }
                this.stage_settle(id, window, cx);
            })
            .ok();
        }));
        false
    }

    /// Активний екран з першим етапом — підміна, якщо черга на неї чекала
    /// (FS-3.2): людина повернулась на екран; чи готова репліка, поки екран
    /// показує вигляд вікна першого етапу (повернення з HEX, SB-4.2).
    pub(crate) fn stage_settle_active(&mut self, cx: &mut Context<Self>) {
        let id = self.active_screen();
        let waits = |file: &FileScreen| {
            let viewing = matches!(file.shown_view(), Some(FileView::StageWindow(_) | FileView::Window { .. }));
            file.stage().is_some_and(|stage| stage.queued() || stage.closing.is_some() || viewing && stage.ready.is_some())
        };
        if self.file_by_id(id).is_some_and(waits) {
            self.with_window(move |this, window, cx| this.stage_settle(id, window, cx), cx);
        }
    }

    /// Репліка — на місце першого етапу (FO-7.3, FO-7.4, SB-2.5): той самий
    /// перший показаний рядок і каретка — місцями у файлі, переведеними через
    /// `base`, а без нього — зміщеннями у файлі (FQ-4.1); черга правок — у
    /// репліці. У перегляді (SB-4.2) репліка стає документом під виглядом
    /// вікна, а вигляд над нею готується на його місце (FO-8.4).
    pub(crate) fn stage_swap(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(id) else { return };
        let viewing = file.mode() == FileMode::View;
        // Підміна — з редагування чи з перегляду над вікном першого етапу.
        let placed = matches!(file.body, Body::Edit(Doc::Stage { .. }, _) | Body::ViewOver(Doc::Stage { .. }, FileView::StageWindow(_) | FileView::Window { .. }));
        if !placed || file.stage().is_none_or(|stage| stage.ready.is_none()) {
            return;
        }
        // Каретка й перший показаний рядок першого етапу — місцями у файлі
        // через його вікно (FS-1.2, FO-7.4).
        let caret = self.caret_place(id, ColumnUnit::Char, cx);
        let top = self.file_by_id(id).and_then(FileScreen::editor).map(|old| {
            let ((top_row, top_col), _) = old.visible_points(cx);
            let top_line = old.line_text(top_row, cx);
            (top_row, top_line.char_indices().take_while(|(i, _)| *i < top_col as usize).count())
        });
        let top = top.and_then(|(row, column)| self.point_place(id, row, column, ColumnUnit::Char, cx));
        let to_replica = |placed: Option<crate::open::Placed>| match placed {
            Some(crate::open::Placed::At(FilePlace { line, column: FileColumn::Char(column) })) => {
                Some(mc_textfile::column::TextPos { row: line as u32, column: mc_textfile::column::CharCol::new(column) })
            }
            _ => None,
        };
        let (caret, top) = (to_replica(caret), to_replica(top));
        // Місця без `base` невідомі — зміщення у файлі (FQ-4.1, R-14).
        let spots = if caret.is_some() && top.is_some() { None } else { self.window_spots(id, cx) };
        let Some(file) = self.file_by_id_mut(id) else { return };
        let Some(stage) = file.stage_mut() else { return };
        let Some((mut replica, parts)) = stage.ready.take() else { return };
        let (mark, queue, waiting, closing) = (stage.mark, std::mem::take(&mut stage.queue), stage.waiting.take(), stage.closing.take());
        drop(waiting);
        let closing = closing.filter(|(_, cancelled)| !cancelled.get()).map(|(ticket, _)| ticket);
        if let Some(ticket) = closing {
            self.dismiss(ticket, cx);
        }
        // Налаштування, змінені на першому етапі (Ctl-w, Alt-n), — і репліці
        // (FS-3.7).
        self.setup_editor(&mut replica, window, cx);
        let version = replica.buffer_entity(cx).map(|buffer| buffer.read(cx).version());
        let Some(file) = self.file_by_id_mut(id) else { return };
        // Старий перший етап живе до кінця підміни: буфер вікна йде з ним.
        let old = std::mem::replace(&mut file.body, Body::Joining);
        let (landing, old) = match old {
            // Перегляд над вікном першого етапу: вікно лишається з виглядом,
            // а повний вигляд над реплікою готується (FO-8.4).
            Body::ViewOver(Doc::Stage { editor, win, .. }, FileView::StageWindow(view)) => {
                let coming = Coming { twin: None, parts: None, version: version.clone() };
                file.body = Body::ViewOver(Doc::Editor(replica), FileView::Window { editor: view, win, coming: Some(coming) });
                (None, Some(editor))
            }
            Body::ViewOver(Doc::Stage { editor, .. }, FileView::Window { editor: view, win, .. }) => {
                let coming = Coming { twin: None, parts: None, version: version.clone() };
                file.body = Body::ViewOver(Doc::Editor(replica), FileView::Window { editor: view, win, coming: Some(coming) });
                (None, Some(editor))
            }
            // Перехід поза вікно, що ще йде (End, Ctl-End, PgDn за край, Goto,
            // каретка lscode), — дія людини: його ціль, з колонкою й знахідкою,
            // бере репліка, а нове вікно, що прийде пізніше, нічого не ставить
            // (B-191, FQ-3.1).
            Body::Edit(Doc::Stage { editor, mut win, .. }, _) => {
                let landing = win.take_jump();
                file.body = Body::Edit(Doc::Editor(replica), None);
                (landing, Some(editor))
            }
            other => {
                file.body = other;
                return;
            }
        };
        let bookmarks = file.saved_bookmarks.clone();
        let crate::doclink::DocParts { mirror, opened, events } = parts;
        self.link_document(id, mirror, opened, events, cx);
        if let Some(editor) = self.file_by_id_mut(id).and_then(FileScreen::editor_mut) {
            match spots {
                Some((caret, top)) => {
                    let caret = editor.buffer_offset_of(caret, cx);
                    editor.goto_offset(caret, window, cx);
                    let top = editor.buffer_offset_of(top, cx);
                    let row = editor.line_of_offset(top, cx);
                    let byte = top.saturating_sub(editor.line_offset(row, cx)) as u32;
                    editor.show_byte_at_top(row, byte, window, cx);
                }
                None => {
                    if let Some(caret) = caret {
                        editor.goto_pos(caret, window, cx);
                    }
                    if let Some(top) = top {
                        editor.show_point_at_top(top, window, cx);
                    }
                }
            }
            editor.restore_bookmarks(&bookmarks, cx);
            if let Some(old) = &old {
                editor.take_motion(old);
            }
        }
        if let Some(landing) = landing {
            self.jump_landed(id, landing, window, cx);
        }
        // Блок рядків запиту (`файл#L10-L20`, FS-1.4) — у репліці.
        if let Some((first, last)) = mark {
            cx.defer_in(window, move |this, window, cx| {
                if let Some(editor) = this.file_by_id_mut(id).and_then(FileScreen::editor_mut) {
                    editor.mark_lines(first as u32, last, window, cx);
                    this.editor_observed(cx);
                }
            });
        }
        drop(old);
        self.focus_active(window, cx);
        self.editor_observed(cx);
        if viewing {
            // Двійник репліки — після кадру, поза екраном (FO-8.2).
            let wrap = self.conf.config().editor.wrap;
            let (width, rows) = (window.viewport_size().width, self.file_rows(window));
            cx.on_next_frame(window, move |this, window, cx| this.view_stage_twin(id, wrap, width, rows, window, cx));
        }
        if !queue.is_empty() || closing.is_some() {
            let this = cx.entity().downgrade();
            let focus = self.file_by_id(id).and_then(|file| file.editor()).map(|editor| editor.editor.read(cx).focus_handle(cx));
            self.stage_replay.get_or_insert_with(Vec::new);
            // Черга — у репліку свого екрана, по порядку (FS-3.1, FS-3.2):
            // дії — на її вузол, знаки — вводом у фокус, де вона й стоїть.
            // Вузол репліки є лише в намальованому кадрі, а виклик наступного
            // кадру йде перед його малюванням: підміна поза кадром (репліка
            // дійшла сама) інакше губила б дії черги. Тож — через кадр;
            // клавіші, що прийшли тим часом, — слідом за чергою.
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |window, cx| {
                    let held = this.update(cx, |this, _| this.stage_replay.take()).ok().flatten().unwrap_or_default();
                    for item in queue {
                        match item {
                            Queued::Action(action, _) => {
                                if let Some(focus) = &focus {
                                    focus.dispatch_action(action.as_ref(), window, cx);
                                }
                            }
                            Queued::Text(key) => {
                                crate::keypress::resend(key, window, cx);
                            }
                        }
                    }
                    // «Yes» на закриття з чергою: черга вже в репліці — запис і
                    // закриття, як «Yes» редактора.
                    if closing.is_some() {
                        this.update(cx, |this, cx| this.answer_close_file(id, 0, AfterClose::Nothing, window, cx)).ok();
                    }
                    for key in held {
                        crate::keypress::resend(key, window, cx);
                    }
                })
            });
        }
        cx.notify();
    }

    /// Показ файла, що має буфер у таборі (FO-8.3): перший кадр — вигляд
    /// вікна над знімком буфера; паралельно — репліка документа, вигляд над
    /// нею готується поза екраном і стає на місце вікна на дію людини. Вона
    /// лягає лише у вигляд вікна, з якого її просили (за номером вікна), де
    /// б він не чекав (SB-2.7): той вигляд зник (F4, інший файл) — кинута
    /// (R-38, R-147).
    pub(super) fn view_replica(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(id) else { return };
        let Some(FileView::Window { win, coming: None, .. }) = file.shown_view() else { return };
        let serial = win.serial();
        let Some(path) = file.named().cloned() else { return };
        let key = file.entry_key();
        let load = self.load_document_unparsed(&mc_vfs::DocPlace::Path(path), key, &self.fallback_codepage(), 0, cx);
        // `base` — для переведення позиції у рядок репліки.
        self.window_base(id, cx);
        let wrap = self.conf.config().editor.wrap;
        let (width, rows) = (window.viewport_size().width, self.file_rows(window));
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(LoadedDoc { loaded, mirror, opened, events }) = load.await else { return };
            let Ok((state, wait)) = this.update_in(cx, |this, window, cx| {
                let mut state = mc_editor::McEditor::open_loaded(loaded, window, cx);
                this.make_source(&mut state, wrap, cx);
                state.prepare(width, rows, window, cx);
                let wait = state.wrap_done(cx);
                (state, wait)
            }) else {
                return;
            };
            wait.await;
            this.update(cx, |this, _| {
                let parts = crate::doclink::DocParts { mirror, opened, events };
                if let Some(coming) = this.file_by_id_mut(id).and_then(|file| file.coming_for(serial))
                    && coming.is_none()
                {
                    *coming = Some(Coming { twin: Some(Box::new(state)), parts: Some(Box::new(parts)), version: None });
                }
            })
            .ok();
        });
        if let Some(FileView::Window { win, .. }) = self.file_by_id_mut(id).and_then(FileScreen::view_mut) {
            win.loading_full(task);
        }
    }

    /// Перше F3 після F4 на великому буфері (FO-8.2): вікно файла над текстом
    /// репліки — шматками, з ростом, як вікно над файлом, і без читання: текст
    /// уже в Pult. Текст кодується форматом документа, тож зміщення в ньому —
    /// зміщення у файлі (FO-3.5). Двійник переноситься поза екраном і стає на
    /// місце вікна на дію людини.
    pub(super) fn view_from_replica(&mut self, top: u32, wrap: bool, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_screen();
        let (width, rows) = (window.viewport_size().width, self.file_rows(window));
        let Some(file) = self.file() else { return };
        let Some(Doc::Editor(editor)) = file.doc_body() else { return };
        let Some(path) = file.named().cloned() else { return };
        let format = editor.format(cx);
        let full = editor.text(cx);
        let version = editor.buffer_entity(cx).map(|buffer| buffer.read(cx).version());
        let page = format.charset.clone();
        let encode = cx.background_spawn(async move {
            let text = mc_vfs::viewtext::TextBytes::new(mc_textfile::encode(&full, &format), format.charset.is_none());
            // Верх — початок рядка `top` у тексті файла.
            let pos = text.line_offset(u64::from(top) + 1).unwrap_or(0);
            (text, pos)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (text, pos) = encode.await;
            let head = text.read(0, mc_viewer::PAGE);
            let probe = mc_session::Probe { size: text.size(), head, whole: false, mtime: 0, missing: false };
            this.update_in(cx, |this, window, cx| {
                // Вигляд — на екран лише перенесеним (FO-9.2): доти лишається
                // редактор; людина тим часом пішла з нього — вигляд не потрібен.
                let place: super::view::Place = Box::new(move |this, view, _, window, cx| {
                    let file = this.file_by_id_mut(id)?;
                    if !matches!(file.body, Body::Edit(Doc::Editor(_), _)) {
                        return None;
                    }
                    let FileView::Window { editor, win, .. } = view else { return None };
                    file.show_view(FileView::Window { editor, win, coming: Some(Coming { twin: None, parts: None, version }) });
                    this.note_entry_how(id, mc_session::document::EntryHow::View, cx);
                    this.focus_active(window, cx);
                    this.editor_observed(cx);
                    // Двійник — після кадру з вікном: його будова над великим
                    // буфером довга і тримала б кадр. Виклик наступного кадру
                    // йде перед його малюванням, тож — через один.
                    cx.on_next_frame(window, move |_, window, cx| {
                        cx.on_next_frame(window, move |this, window, cx| this.view_stage_twin(id, wrap, width, rows, window, cx));
                    });
                    Some(id)
                });
                let text = super::WinText::Replica { text: std::sync::Arc::new(text), page };
                this.open_window(path, text, probe, pos, None, place, None, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Двійник вигляду з тексту репліки (FO-8.2): переносить увесь файл поза
    /// екраном (розділ 9) і, перенесений, чекає дії людини у вигляді вікна,
    /// для якого його будували (SB-2.7).
    fn view_stage_twin(&mut self, id: u64, wrap: bool, width: Pixels, rows: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(id) else { return };
        let Some(Doc::Editor(editor)) = file.doc_body() else { return };
        let Some(FileView::Window { win, coming: Some(Coming { twin: None, parts: None, .. }), .. }) = file.view() else { return };
        let serial = win.serial();
        let Some(twin) = editor.twin(true, window, cx) else { return };
        let mut twin = Box::new(twin);
        self.make_source(&mut twin, wrap, cx);
        twin.prepare(width, rows, window, cx);
        let wait = twin.wrap_done(cx);
        cx.spawn(async move |this, cx| {
            wait.await;
            this.update(cx, |this, _| {
                if let Some(Some(coming)) = this.file_by_id_mut(id).and_then(|file| file.coming_for(serial)) {
                    coming.twin.get_or_insert(twin);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Клавіша на вигляді вікна з готовим повним виглядом: двійник стає на
    /// його місце з того самого першого рядка екрана, одним кадром із
    /// наслідком клавіші (FO-8.2, FO-8.3, FO-6, SB-2.6).
    pub(crate) fn view_stage_keystroke(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let id = self.active_screen();
        let Some(file) = self.file_by_id(id) else { return false };
        let Some(FileView::Window { editor: local, win, coming: Some(Coming { twin: Some(_), .. }) }) = file.shown_view() else { return false };
        // Вигляд над вікном файла — лише з відомим `base` (FO-7.3); номер,
        // що не прийшов, питає ця дія (FQ-4.2).
        let Some(base) = win.base else {
            self.window_base(id, cx);
            return false;
        };
        let (from_row, shift) = (base as u32, win.cut.map_or(0, |(chars, _)| chars as usize));
        let ((row, col), _) = local.visible_points(cx);
        let line = local.line_text(row, cx);
        let chars = line.char_indices().take_while(|(i, _)| *i < col as usize).count();
        let column = mc_textfile::column::CharCol::new(chars + if row == 0 { shift } else { 0 });
        let top = mc_textfile::column::TextPos { row: row + from_row, column };
        let mut glide = local.glide(std::mem::take);
        let Some((mut win, parts)) = self.file_by_id_mut(id).and_then(FileScreen::take_coming) else { return false };
        // Вікно файла більше не потрібне: вигляд — над реплікою. Перехід, що
        // йшов, — двійникові (FQ-3.1).
        let landing = win.take_jump();
        drop(win);
        if let Some(twin) = self.file_by_id_mut(id).and_then(FileScreen::shown_view_mut).and_then(FileView::source_mut) {
            twin.show_point_at_top(top, window, cx);
            // Екран, що їхав, їде далі (SPEC GL-5.7).
            twin.glide(|motion| std::mem::swap(motion, &mut glide));
            twin.view_search_start = twin.line_offset(top.row, cx);
        }
        if let Some(crate::doclink::DocParts { mirror, opened, events }) = parts {
            self.link_document(id, mirror, opened, events, cx);
        }
        if let Some(landing) = landing {
            self.jump_landed(id, landing, window, cx);
        }
        self.focus_active(window, cx);
        self.editor_observed(cx);
        true
    }
}

/// Повний вигляд, що готується на місце вигляду вікна (FO-8.2, FO-8.3):
/// двійник, коли перенесений. Живе у вигляді вікна, для якого його будують,
/// і йде з ним (SB-2.7).
pub(crate) struct Coming {
    twin: Option<Box<mc_editor::McEditor>>,
    /// Документ репліки: зв'язок — з підміною (FO-8.3).
    parts: Option<Box<crate::doclink::DocParts>>,
    /// Версія буфера репліки, з якої вікно взяло текст (FO-8.2): буфер
    /// змінився — вигляд з тексту репліки застарів.
    pub(crate) version: Option<clock::Global>,
}

impl Coming {
    /// Повний вигляд несе свій документ (FO-8.3).
    pub(super) fn has_doc(&self) -> bool {
        self.parts.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Клас дії — не перелік, де все пропущене — правка (FS-2.2): дії
    /// екрана й вікна, які раніше ставали правками (R-993, R-169), мають
    /// свій клас, а правки лишаються правками.
    #[test]
    fn клас_дії_першого_етапу() {
        assert_eq!(global_command_class("QuitQuiet"), StageClass::Window);
        assert_eq!(global_command_class("RunsView"), StageClass::Window);
        assert_eq!(editor_command_class("Find"), Some(StageClass::Read(Scope::Piece)));
        assert_eq!(editor_command_class("TypeInfo"), Some(StageClass::Read(Scope::Piece)));
        assert_eq!(global_command_class("FileSymbols"), StageClass::Whole);
        for name in ["Store", "Up", "Search", "Goto", "Mark"] {
            assert!(matches!(editor_command_class(name), Some(StageClass::Move(_) | StageClass::Read(_))), "{name}");
        }
        for name in ["Paste", "Cut", "Undo", "Redo", "Delete", "BackSpace", "Enter", "Tab", "SaveAs", "Copy", "Move", "Remove", "DeleteBlock", "Replace"] {
            assert_eq!(editor_command_class(name), Some(StageClass::Edit), "{name}");
        }
        assert_eq!(global_command_class("SaveModified"), StageClass::Edit);
        assert_eq!(editor_command_class("NoSuchCommand"), None);
    }

    /// Обсяг (AS-1.2): дія, чий результат залежить від тексту поза шматком
    /// і для якої нема шляху через вікно, чекає репліку; дія з шляхом через
    /// вікно — одразу, над файлом.
    #[test]
    fn клас_каже_над_чим() {
        for name in ["BookmarkNext", "BookmarkPrev", "MarkToFileBegin", "MarkToFileEnd", "MarkAll", "MatchBracket", "BlockOpenBracket", "BlockCloseBracket"] {
            assert_eq!(editor_command_class(name), Some(StageClass::Whole), "{name}");
        }
        for name in ["Top", "Bottom", "Home", "End", "Search", "SearchContinue", "Goto"] {
            assert_eq!(editor_command_class(name), Some(StageClass::Move(Scope::FileWindow)), "{name}");
        }
        assert_eq!(editor_command_class("Store"), Some(StageClass::Read(Scope::FileWindow)));
        assert_eq!(editor_command_class("MarkDown"), Some(StageClass::Move(Scope::Piece)));
        // Вибір сторінки над редактором — дія над документом (R-17); нова
        // команда спільного реєстру чекає репліку (AS-1.3).
        assert_eq!(global_command_class("SelectCodepage"), StageClass::Whole);
        assert_eq!(global_command_class("NoSuchCommand"), StageClass::Whole);
    }

    /// Таблиця шукає за самою дією (AS-2.1): дії з даними розрізняються,
    /// невідома дія чекає репліку, користувацька команда — дія вікна.
    #[test]
    fn клас_за_дією() {
        let classes = StageClasses::new(vec![
            (Box::new(crate::MarkMove { kind: crate::MarkKind::Stream, motion: crate::Motion::Down }), StageClass::Move(Scope::Piece)),
            (Box::new(crate::MarkMove { kind: crate::MarkKind::Stream, motion: crate::Motion::Bottom }), StageClass::Whole),
        ]);
        assert_eq!(classes.of(&crate::MarkMove { kind: crate::MarkKind::Stream, motion: crate::Motion::Down }), StageClass::Move(Scope::Piece));
        assert_eq!(classes.of(&crate::MarkMove { kind: crate::MarkKind::Stream, motion: crate::Motion::Bottom }), StageClass::Whole);
        assert_eq!(classes.known(&crate::EditorMove { motion: crate::Motion::Top }), None);
        assert_eq!(classes.of(&crate::EditorMove { motion: crate::Motion::Top }), StageClass::Whole);
        assert_eq!(classes.of(&crate::RunUserCommand { name: "x".into() }), StageClass::Window);
    }

    /// Після Ctl-q у черзі наступна клавіша — знак (AS-3.1, R-391).
    #[test]
    fn після_ctl_q_знак() {
        let mut stage = EditStage::default();
        assert!(!stage.literal_next());
        stage.queue.push(Queued::Action(Box::new(crate::EditorInsertLiteral), StageClass::Edit));
        assert!(stage.literal_next());
        stage.queue.push(Queued::Text(gpui::Keystroke::parse("escape").unwrap()));
        assert!(!stage.literal_next());
    }

    /// Черга з дій, яким потрібна лише репліка, екран не змінює (FS-3.4).
    #[test]
    fn черга_без_правок_не_змінює_екран() {
        let mut stage = EditStage::default();
        stage.queue.push(Queued::Action(Box::new(gpui::NoAction), StageClass::Whole));
        assert!(stage.queued() && !stage.edits());
        stage.queue.push(Queued::Action(Box::new(gpui::NoAction), StageClass::Edit));
        assert!(stage.edits());
    }
}
