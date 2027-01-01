//! Екран файла (OP-5.1): стан, який створює й перемикає лише `open`.

use std::path::Path;
use std::sync::Arc;

use mc_vfs::{DocPlace, VfsPath};

use crate::McShell;
use crate::markdown::MarkdownView;
use crate::views::name_of;
use gpui::Context;

/// Режим файла на екрані.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileMode {
    View,
    Edit,
}

/// Вигляд файла (SB-1.1): чим екран показує файл у перегляді. Вікно файла
/// лежить у вигляді, що його показує (SB-1.3), і зникає разом із ним.
pub(crate) enum FileView {
    /// Простий переглядач (`mc_viewer`): великий, двійковий, вивід команди.
    /// `source` — його файл в Opsbox (PT-6.23); `back` — вигляд, з якого його
    /// відкрили HEX, Format чи вибором сторінки (FO-4.8): вертається на місце
    /// разом зі своїм вікном.
    Text { viewer: Box<mc_viewer::Viewer>, source: Option<crate::viewerlink::ViewSource>, back: Option<Box<FileView>> },
    Markdown(gpui::Entity<MarkdownView>),
    Image(Arc<gpui::Image>),
    /// Вигляд вікна (SPEC instant-open розділ 4): редактор лише для читання над
    /// буфером вікна, саме вікно й повний вигляд, що готується на його місце
    /// (двійник FO-8.2, вигляд над реплікою FO-8.3).
    Window { editor: Box<mc_editor::McEditor>, win: Box<super::window::FileWin>, coming: Option<super::stages::Coming> },
    /// Вигляд вікна першого етапу F4 (FO-8.4): над буфером вікна першого етапу,
    /// а вікно — у першому етапі.
    StageWindow(Box<mc_editor::McEditor>),
    /// Вигляд над усім буфером: двійник редактора екрана чи репліка (FO-8.1).
    Whole(Box<mc_editor::McEditor>),
}

impl FileView {
    /// Простий переглядач без файла й без вигляду, що чекав би.
    pub(crate) fn text(viewer: mc_viewer::Viewer) -> Self {
        FileView::Text { viewer: Box::new(viewer), source: None, back: None }
    }

    pub(crate) fn viewer(&self) -> Option<&mc_viewer::Viewer> {
        match self {
            FileView::Text { viewer, .. } => Some(viewer),
            _ => None,
        }
    }

    pub(crate) fn viewer_mut(&mut self) -> Option<&mut mc_viewer::Viewer> {
        match self {
            FileView::Text { viewer, .. } => Some(viewer),
            _ => None,
        }
    }

    /// Файл простого переглядача в Opsbox (PT-6.23).
    pub(crate) fn text_source(&self) -> Option<&crate::viewerlink::ViewSource> {
        match self {
            FileView::Text { source, .. } => source.as_ref(),
            _ => None,
        }
    }

    /// Новий файл простого переглядача; інший вигляд файла не має.
    pub(crate) fn set_text_source(&mut self, file: crate::viewerlink::ViewSource) {
        if let FileView::Text { source, .. } = self {
            *source = Some(file);
        }
    }

    /// Редактор лише для читання вигляду (сирці): вигляд вікна, вигляд вікна
    /// першого етапу чи вигляд над буфером.
    pub(crate) fn source(&self) -> Option<&mc_editor::McEditor> {
        match self {
            FileView::Window { editor, .. } | FileView::StageWindow(editor) | FileView::Whole(editor) => Some(editor),
            _ => None,
        }
    }

    pub(crate) fn source_mut(&mut self) -> Option<&mut mc_editor::McEditor> {
        match self {
            FileView::Window { editor, .. } | FileView::StageWindow(editor) | FileView::Whole(editor) => Some(editor),
            _ => None,
        }
    }

    pub(crate) fn markdown(&self) -> Option<&gpui::Entity<MarkdownView>> {
        match self {
            FileView::Markdown(view) => Some(view),
            _ => None,
        }
    }

    /// Редактори Zed вигляду: його сирці й сирці вигляду, що чекає за
    /// простим переглядачем.
    fn editors_mut(&mut self) -> Vec<&mut mc_editor::McEditor> {
        match self {
            FileView::Window { editor, .. } | FileView::StageWindow(editor) | FileView::Whole(editor) => vec![&mut **editor],
            FileView::Text { back: Some(back), .. } => back.editors_mut(),
            _ => Vec::new(),
        }
    }

    /// Вигляд без репліки документа, що готувалась для нього (SB-2.4): документ
    /// екрана відтепер свій (R-38).
    fn without_replica(mut self) -> Self {
        if let FileView::Window { coming, .. } = &mut self
            && coming.as_ref().is_some_and(super::stages::Coming::has_doc)
        {
            *coming = None;
        }
        self
    }
}

/// Що редагує екран (SB-1.1): перший етап F4 чи редактор над реплікою.
pub(crate) enum Doc {
    /// Перший етап F4 (SPEC instant-open розділ 7): редактор лише для читання
    /// над буфером вікна, вікно й черга правок з реплікою, що готується.
    Stage { editor: Box<mc_editor::McEditor>, win: Box<super::window::FileWin>, stage: Box<super::stages::EditStage> },
    /// Редактор над реплікою документа.
    Editor(Box<mc_editor::McEditor>),
}

impl Doc {
    pub(crate) fn editor(&self) -> &mc_editor::McEditor {
        match self {
            Doc::Stage { editor, .. } | Doc::Editor(editor) => editor,
        }
    }

    pub(crate) fn editor_mut(&mut self) -> &mut mc_editor::McEditor {
        match self {
            Doc::Stage { editor, .. } | Doc::Editor(editor) => editor,
        }
    }
}

/// Тіло екрана файла (SB-1.1, RC-03): одне значення замість полів «редактор»,
/// «вигляд», «вікно», «етап», «відкладене», «вигляд, що чекає». Режим — з
/// нього (SB-1.2): перегляду без вигляду й редагування без редактора поза
/// переходом на інший документ не буває. Переходи — методи екрана нижче.
pub(crate) enum Body {
    /// Перегляд без документа на екрані.
    View(FileView),
    /// Редагування; вигляд, що лишився з перегляду, чекає F3 (FO-8.2, FO-8.4).
    Edit(Doc, Option<FileView>),
    /// Перегляд, а документ екрана чекає F4.
    ViewOver(Doc, FileView),
    /// Документ екрана переходить на інший (Save As у файл, відкритий іншим
    /// екраном, PT-5.12): старого редактора нема, новий вантажиться.
    Joining,
}

/// Тіло, яке показано зараз (SO-4.9): позичене, для питань. Видів п'ять і
/// нових ззовні не буває, тож це перелік, а не трейт-об'єкт: `match` по ньому
/// вичерпний. Редактор і сирці несуть вікно, якщо тіло над ним.
pub(crate) enum Shown<'a> {
    Editor(&'a mc_editor::McEditor, Option<&'a super::window::FileWin>),
    Source(&'a mc_editor::McEditor, Option<&'a super::window::FileWin>),
    Text(&'a mc_viewer::Viewer),
    Markdown(&'a gpui::Entity<MarkdownView>),
    Image,
}

/// Що відкриває «Goto» тіла.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GotoBy {
    /// «Goto line» редактора (`edit_goto_cmd`).
    Line,
    /// «Goto» переглядача: рядок, відсоток, зміщення.
    Viewer,
    None,
}

/// Куди лягає ціль на екрані (FQ-1.2).
pub(crate) enum Holder {
    /// Редактор над буфером вікна: перший етап чи вигляд вікна.
    Window,
    /// Редактор над усім текстом: репліка, вигляд над буфером, двійник.
    Whole,
    /// Простий переглядач.
    Viewer,
    /// Markdown (місце ставить `MarkdownView`), зображення.
    Other,
}

impl<'a> Shown<'a> {
    /// Редактор тіла: редактор документа чи сирці вигляду.
    pub(crate) fn editor(&self) -> Option<&'a mc_editor::McEditor> {
        match self {
            Shown::Editor(state, _) | Shown::Source(state, _) => Some(state),
            _ => None,
        }
    }

    /// «Goto» для цього тіла.
    pub(crate) fn goto_by(&self) -> GotoBy {
        match self {
            Shown::Editor(..) | Shown::Source(..) => GotoBy::Line,
            Shown::Text(_) | Shown::Markdown(_) => GotoBy::Viewer,
            Shown::Image => GotoBy::None,
        }
    }

    /// Переглядач: пошук у нього свій (`mcview`), від позиції пошуку, а не
    /// каретки.
    pub(crate) fn is_viewer(&self) -> bool {
        matches!(self, Shown::Text(_) | Shown::Source(..) | Shown::Markdown(_))
    }

    /// Пошук переглядача (`mcview`): звідки шукати далі; редактор шукає від
    /// каретки — `None`.
    pub(crate) fn view_search_start(&self, window: &gpui::Window, cx: &gpui::App) -> Option<u64> {
        match self {
            Shown::Text(viewer) => Some(viewer.search_start),
            Shown::Source(state, _) => Some(state.view_search_start as u64),
            Shown::Markdown(view) => Some(view.read(cx).search_start(window)),
            Shown::Editor(..) | Shown::Image => None,
        }
    }

    /// Куди лягає ціль (FQ-1.2).
    pub(crate) fn holder(&self) -> Holder {
        match self {
            Shown::Editor(_, Some(_)) | Shown::Source(_, Some(_)) => Holder::Window,
            Shown::Editor(_, None) | Shown::Source(_, None) => Holder::Whole,
            Shown::Text(_) => Holder::Viewer,
            Shown::Markdown(_) | Shown::Image => Holder::Other,
        }
    }

    /// Верхній файловий рядок і зміщення його початку для `filepos`:
    /// простий переглядач знає лише зміщення — рядок `None` (рядок
    /// рахувався б від початку файла: секунди на гігабайтному лозі).
    pub(crate) fn top(&self, window: &mut gpui::Window, cx: &mut Context<McShell>) -> Option<(Option<u32>, u64)> {
        match self {
            Shown::Editor(state, _) | Shown::Source(state, _) => {
                let top = state.top_line(window, cx);
                Some((Some(top), state.line_offset(top, cx) as u64))
            }
            Shown::Text(viewer) => Some((None, viewer.top)),
            Shown::Markdown(view) => {
                let view = view.read(cx);
                Some((Some(view.top_line()), view.top_offset()))
            }
            Shown::Image => None,
        }
    }
}

/// Що зробити, коли екран файла закрито. Їде з самим закриттям — через
/// питання «Save before close?» і запис, якого воно чекає (OP-4.3).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum AfterClose {
    /// Лише закрити (F10, Esc, вихід): панелі — як їх лишили.
    #[default]
    Nothing,
    /// Показати сусідній файл (FileNext / FilePrev).
    View(VfsPath),
    /// Стати в панелі на закритий файл (F3, I-18.11).
    Land,
}

/// Файл на екрані: шлях, тіло, документ і стан екрана. Створює й перемикає
/// екран лише модуль `open` (OP-5.1): шлях і тіло видно лише йому, а приватне
/// поле `_open` не дає зібрати екран деінде.
pub(crate) struct FileScreen {
    /// Файл екрана — шлях VFS (B-123): на машині табору, на сервері, в
    /// архіві. За ним екран шукається, пишеться позиція й заголовок; шлях
    /// машини Pult сюди не потрапляє. Документ без імені — окремим видом
    /// місця (TS-9.1).
    pub(super) path: DocPlace,
    /// Тіло екрана (SB-1.1): що показано й що чекає.
    pub(super) body: Body,
    /// Панель, з якої файл відкрито: на неї веде F3 (`AfterClose::Land`).
    /// `None` — відкрито не з панелей.
    pub(crate) from: Option<crate::Side>,
    /// Документ Opsbox, чия репліка — буфер редактора й вигляду сирців.
    pub(super) doc: Option<crate::doclink::DocLink>,
    /// Ключ пункту списку сесії, кешем якого є екран (bigjob screen-cache
    /// EK-0.3, state-owners SO-4.5): закриття екрана закриває пункт, і
    /// закрити його можна лише цим ключем. `None` — місцевий екран (вивід
    /// команди, журнал) чи пункт ще не відповів.
    pub(super) key: Option<mc_session::document::EntryKey>,
    /// Закриття екрана чекає запису («Save before close?» → Yes): закрити
    /// екран чи закрити й показати сусідній файл (FileNext / FilePrev), коли
    /// запис скінчиться вдало. Є лише, поки закриття чекає; читають і міняють
    /// його лише методи екрана (SPEC save-end SE-3.1). Продовження належить
    /// екрану, а не вікну, і зникає з ним (SPEC dialog-continuation §1).
    after_save: Option<AfterClose>,
    /// Версія буфера, яку зараз пише Opsbox (OP-4.3): друге F2 тієї самої
    /// версії не пише вдруге, а після правки під час запису — пише.
    pub(crate) saving: Option<clock::Global>,
    /// «Modified in the meantime» прийшло, коли екран був не згори: питання
    /// — коли людина на нього повернеться (OP-4.4), і повтор — того самого
    /// запису (SPEC save-end SE-1.3).
    pub(crate) pending_question: Option<crate::screen_write::WriteTo>,
    /// Файл Pult, копію якого правлять на хості (OP-5.6, EN-4.4), і сама
    /// копія — копія вікна: запис кладе текст на місце, закриття екрана
    /// відпускає копію разом із ним. Діє, лише поки файл екрана — сама
    /// копія ([`Self::pult_target`]).
    pult_file: Option<(crate::config_files::PultFile, mc_session::CopyGuard)>,
    /// Команда фільтрованого перегляду, вивід якої показує екран (EN-5):
    /// закриття екрана зупиняє її (`forget`), скидання сесії — ні.
    pub(crate) filter: Option<mc_session::launch::FilterMirror>,
    /// Позиція пошуку й заміна, що йде (SO-4.6).
    pub(crate) search: crate::editsearch::ScreenSearch,
    /// Фоновий пошук переглядача (SO-4.6).
    pub(crate) hunt: crate::viewersearch::ViewerHunt,
    /// Останній рядок «Goto line» (`INPUT_LAST_TEXT` після першого разу).
    pub(crate) goto_last: Option<String>,
    /// Закладки `filepos`, прочитані при відкритті (`saved_bookmarks` MC):
    /// пишуться назад, поки екран не має редактора з власними закладками
    /// (SPEC first-stage-edit FS-1.5, R-122).
    pub(crate) saved_bookmarks: Vec<u32>,
    /// Перенос на показаному екрані, що йде (FO-9.3): очікування на обліку
    /// вікна, видне блоком понад секунду, і задача, що його знімає; закриття
    /// екрана кидає обидва (FS-5.5, R-279).
    pub(crate) wrapping: Option<(crate::waits::WaitGuard, gpui::Task<()>)>,
    /// Довгі запити дій людини над екраном файла, що йдуть (SPEC
    /// file-screen-query FQ-1.3): закриття екрана кидає їх (FS-4.6).
    pub(crate) queries: super::aim::Queries,
    _open: (),
}

/// Скільки знакомісць першого рядка — у назві документа без файла.
const NAME_COLUMNS: usize = 40;

impl FileScreen {
    fn with_body(path: &DocPlace, body: Body) -> Self {
        Self {
            path: path.clone(),
            body,
            from: None,
            doc: None,
            key: None,
            after_save: None,
            saving: None,
            pending_question: None,
            pult_file: None,
            filter: None,
            search: Default::default(),
            hunt: Default::default(),
            goto_last: None,
            saved_bookmarks: Vec::new(),
            wrapping: None,
            queries: Default::default(),
            _open: (),
        }
    }

    pub(super) fn viewing(path: &DocPlace, view: FileView) -> Self {
        Self::with_body(path, Body::View(view))
    }

    pub(super) fn editing(path: &DocPlace, doc: Doc) -> Self {
        Self::with_body(path, Body::Edit(doc, None))
    }

    /// Що показано, для рядка стану: команда, вивід якої тут, або місце файла —
    /// справжнє, і з сервера чи архіву теж (B-121, SPEC §45.6).
    pub(crate) fn shown_name(&self) -> String {
        match self.shown_view().and_then(FileView::viewer).map(mc_viewer::Viewer::label) {
            Some(label) if !label.is_empty() => label,
            _ => self.path.title(),
        }
    }

    /// Назва документа там, де його вибирають чи питають про незбережене: у
    /// документа без файла — ще й перший рядок тексту, бо нових буває кілька
    /// (I-3.3c, DR-532).
    pub(crate) fn name(&self, columns: usize, cx: &Context<McShell>) -> String {
        match self.doc_editor().filter(|_| self.path.is_unnamed()).and_then(|editor| editor.first_words(NAME_COLUMNS, cx)) {
            Some(words) => mc_text::truncate_right(&format!("{} {words}", self.path.title()), columns),
            None => mc_text::trim_left(&self.shown_name(), columns),
        }
    }

    pub(crate) fn path(&self) -> &DocPlace {
        &self.path
    }

    /// Файл екрана; документ без імені — `None`.
    pub(crate) fn named(&self) -> Option<&VfsPath> {
        self.path.path()
    }

    /// Чим простий переглядач екрана знаходить свій файл (PT-6.24): вивід
    /// команди фільтрованого перегляду — її `output`, файл — шлях. Дані без
    /// файла (`ViewData`) — `None`.
    pub(crate) fn view_origin(&self) -> Option<crate::viewerlink::ViewOrigin> {
        if let Some(mirror) = &self.filter {
            let shown = self.shown_view().and_then(FileView::viewer).map(mc_viewer::Viewer::label).unwrap_or_default();
            return Some(crate::viewerlink::ViewOrigin::Filter { mirror: mirror.clone(), shown });
        }
        self.named().cloned().map(crate::viewerlink::ViewOrigin::Path)
    }

    /// Файл на машині табору (там живуть мовні сервери, програми Run, логи);
    /// файл сервера чи архіву — `None` (B-123).
    pub(crate) fn host_path(&self) -> Option<&Path> {
        self.path.as_local()
    }

    /// Файл як шлях VFS: документ знає його точно; без документа — локальний
    /// шлях або адреса, з якої екран збудовано.
    pub(crate) fn key(&self) -> DocPlace {
        match &self.doc {
            Some(doc) => doc.path(),
            None => self.path.clone(),
        }
    }

    /// Файл не на диску хоста табору: сервер, `ops://`, архів, розділ.
    pub(crate) fn not_on_camp_disk(&self) -> bool {
        !matches!(self.key(), DocPlace::Path(VfsPath::Local(_)))
    }

    /// Новий файл екрана (Save As): шлях екрана, документа й редактора
    /// міняються разом, в одному місці.
    pub(crate) fn set_key(&mut self, key: VfsPath) {
        let path = name_of(&key);
        self.path = DocPlace::Path(key.clone());
        if let Some(doc) = self.doc.as_mut() {
            doc.mirror.set_path(DocPlace::Path(key));
        }
        for editor in self.zed_editors_mut() {
            editor.path = path.clone();
        }
    }

    /// Закриття екрана чекає запису (SPEC save-end SE-3.1).
    pub(crate) fn closing(&self) -> bool {
        self.after_save.is_some()
    }

    /// Закриття чекатиме запису, а після нього — `next`.
    /// Закриття, що вже чекає, лишається своїм: його не переписує ні
    /// FileNext, ні друге «Yes» (R-202).
    pub(crate) fn await_close(&mut self, next: AfterClose) {
        if self.after_save.is_none() {
            self.after_save = Some(next);
        }
    }

    /// Запис, якого чекало закриття, скінчився вдало: закриття знято, і ось
    /// що далі.
    pub(crate) fn take_close(&mut self) -> AfterClose {
        self.after_save.take().unwrap_or_default()
    }

    /// Файл, на який F3 ставить панель. Вивід команди й копія файла Pult
    /// лежать у службових каталогах: вести туди панель нема чого.
    pub(crate) fn landing(&self) -> Option<&VfsPath> {
        let output = self.filter.is_some() || self.view().and_then(FileView::viewer).is_some_and(|viewer| viewer.command.is_some());
        self.named().filter(|_| !output && self.pult_target().is_none())
    }

    /// Екран лишається відкритим: закриття, що чекало, скасовано.
    pub(crate) fn keep_open(&mut self) {
        self.after_save = None;
    }

    /// Екран — копія файла Pult `target` на хості.
    pub(crate) fn set_pult_file(&mut self, target: crate::config_files::PultFile, copy: mc_session::CopyGuard) {
        self.pult_file = Some((target, copy));
    }

    /// Файл Pult, куди йде записане: лише поки файл екрана — копія. Після
    /// Save As чи приєднання до іншого документа екран править уже інший
    /// файл, і його F2 файла Pult не чіпає (codeReview261011 R-02). Ознака
    /// виводиться з файла екрана, а не скидається в кожному місці, де він
    /// міняється.
    pub(crate) fn pult_target(&self) -> Option<&crate::config_files::PultFile> {
        let (target, copy) = self.pult_file.as_ref()?;
        (self.key().as_local() == Some(copy.path())).then_some(target)
    }

    /// Режим — з тіла (SB-1.2).
    pub(crate) fn mode(&self) -> FileMode {
        match &self.body {
            Body::View(_) | Body::ViewOver(..) => FileMode::View,
            Body::Edit(..) | Body::Joining => FileMode::Edit,
        }
    }

    /// Те, що редагує екран: показане чи те, що чекає F4.
    pub(crate) fn doc_body(&self) -> Option<&Doc> {
        match &self.body {
            Body::Edit(doc, _) | Body::ViewOver(doc, _) => Some(doc),
            Body::View(_) | Body::Joining => None,
        }
    }

    pub(super) fn doc_body_mut(&mut self) -> Option<&mut Doc> {
        match &mut self.body {
            Body::Edit(doc, _) | Body::ViewOver(doc, _) => Some(doc),
            Body::View(_) | Body::Joining => None,
        }
    }

    /// Редактор екрана: перший етап чи редактор над реплікою, показаний чи
    /// той, що чекає F4.
    pub(crate) fn editor(&self) -> Option<&mc_editor::McEditor> {
        self.doc_body().map(Doc::editor)
    }

    pub(crate) fn editor_mut(&mut self) -> Option<&mut mc_editor::McEditor> {
        self.doc_body_mut().map(Doc::editor_mut)
    }

    /// Вигляд екрана: показаний чи той, що чекає F3.
    pub(crate) fn view(&self) -> Option<&FileView> {
        match &self.body {
            Body::View(view) | Body::ViewOver(_, view) | Body::Edit(_, Some(view)) => Some(view),
            Body::Edit(_, None) | Body::Joining => None,
        }
    }

    pub(crate) fn view_mut(&mut self) -> Option<&mut FileView> {
        match &mut self.body {
            Body::View(view) | Body::ViewOver(_, view) | Body::Edit(_, Some(view)) => Some(view),
            Body::Edit(_, None) | Body::Joining => None,
        }
    }

    /// Вигляд, показаний зараз: лише в перегляді.
    pub(crate) fn shown_view(&self) -> Option<&FileView> {
        match &self.body {
            Body::View(view) | Body::ViewOver(_, view) => Some(view),
            _ => None,
        }
    }

    pub(crate) fn shown_view_mut(&mut self) -> Option<&mut FileView> {
        match &mut self.body {
            Body::View(view) | Body::ViewOver(_, view) => Some(view),
            _ => None,
        }
    }

    /// Вікно показаного тіла (SB-1.3): вигляду вікна, вигляду вікна першого
    /// етапу чи першого етапу в редагуванні. Простий переглядач, редактор над
    /// реплікою, Markdown — без вікна; вікно вигляду, що чекає, не показане.
    pub(crate) fn win(&self) -> Option<&super::window::FileWin> {
        match &self.body {
            Body::Edit(Doc::Stage { win, .. }, _) => Some(win),
            Body::View(FileView::Window { win, .. }) | Body::ViewOver(_, FileView::Window { win, .. }) => Some(win),
            Body::ViewOver(Doc::Stage { win, .. }, FileView::StageWindow(_)) => Some(win),
            _ => None,
        }
    }

    pub(crate) fn win_mut(&mut self) -> Option<&mut super::window::FileWin> {
        match &mut self.body {
            Body::Edit(Doc::Stage { win, .. }, _) => Some(win),
            Body::View(FileView::Window { win, .. }) | Body::ViewOver(_, FileView::Window { win, .. }) => Some(win),
            Body::ViewOver(Doc::Stage { win, .. }, FileView::StageWindow(_)) => Some(win),
            _ => None,
        }
    }

    /// Редактор, що показує вікно: у редагуванні — перший етап, у перегляді —
    /// вигляд вікна.
    pub(crate) fn window_editor(&self) -> Option<&mc_editor::McEditor> {
        match &self.body {
            Body::Edit(Doc::Stage { editor, .. }, _) => Some(editor),
            Body::View(FileView::Window { editor, .. }) | Body::ViewOver(_, FileView::Window { editor, .. }) => Some(editor),
            Body::ViewOver(Doc::Stage { .. }, FileView::StageWindow(editor)) => Some(editor),
            _ => None,
        }
    }

    pub(crate) fn window_editor_mut(&mut self) -> Option<&mut mc_editor::McEditor> {
        match &mut self.body {
            Body::Edit(Doc::Stage { editor, .. }, _) => Some(editor),
            Body::View(FileView::Window { editor, .. }) | Body::ViewOver(_, FileView::Window { editor, .. }) => Some(editor),
            Body::ViewOver(Doc::Stage { .. }, FileView::StageWindow(editor)) => Some(editor),
            _ => None,
        }
    }

    /// Перший етап F4 екрана, показаний чи той, що чекає F4.
    pub(crate) fn stage(&self) -> Option<&super::stages::EditStage> {
        match self.doc_body() {
            Some(Doc::Stage { stage, .. }) => Some(stage),
            _ => None,
        }
    }

    pub(crate) fn stage_mut(&mut self) -> Option<&mut super::stages::EditStage> {
        match self.doc_body_mut() {
            Some(Doc::Stage { stage, .. }) => Some(stage),
            _ => None,
        }
    }

    /// Пункт списку сесії екрана — одне джерело, ключ екрана (SO-4.1).
    pub(crate) fn entry(&self) -> Option<u64> {
        self.key.as_ref().map(mc_session::document::EntryKey::number)
    }

    pub(crate) fn entry_key(&self) -> Option<&mc_session::document::EntryKey> {
        self.key.as_ref()
    }

    /// Екран стає кешем пункту `key`; повертає ключ іншого пункту, кешем
    /// якого екран був: той пункт закривається.
    pub(super) fn bind_entry(&mut self, key: mc_session::document::EntryKey) -> Option<mc_session::document::EntryKey> {
        self.key.replace(key)
    }

    /// Закрити пункт екрана (`discard` — людина відмовилась від змін) і
    /// записати позицію `pos` (PT-5.11): ключ іде з екрана, тож закриття
    /// одне.
    pub(crate) fn close_entry(&mut self, discard: bool, pos: Option<mc_textfile::FilePos>) -> Option<futures::future::LocalBoxFuture<'static, ()>> {
        self.key.take().map(|key| key.close(discard, pos))
    }

    /// Пункт екрана зняв Opsbox (Save As іншого екрана перевів свій пункт на
    /// це місце, SPEC save-end SE-4.1): закривати вже нічого, екран — лише
    /// місцевий.
    pub(crate) fn forget_entry(&mut self) {
        self.key = None;
    }

    /// Ключ пункту йде з екрана до запиту, що відкриє той самий пункт
    /// наново (SB-4.1): екран, що закривається, пункту вже не закриває.
    pub(super) fn take_entry(&mut self) -> Option<mc_session::document::EntryKey> {
        self.key.take()
    }

    /// Позиція у файлі — пункту екрана без закриття (PT-5.11); екрана без
    /// пункту позиція не стосується.
    pub(crate) fn save_position(&self, pos: &mc_textfile::FilePos) -> Option<futures::future::LocalBoxFuture<'static, ()>> {
        self.key.as_ref().map(|key| key.save_pos(pos))
    }

    /// Новий показ пункту екрана — у список сесії (EK-1.3).
    pub(super) fn set_entry_how(&self, how: mc_session::document::EntryHow) -> Option<futures::future::LocalBoxFuture<'static, ()>> {
        self.key.as_ref().map(|key| key.set_how(how))
    }

    pub(crate) fn doc(&self) -> Option<&crate::doclink::DocLink> {
        self.doc.as_ref()
    }

    pub(crate) fn doc_mut(&mut self) -> Option<&mut crate::doclink::DocLink> {
        self.doc.as_mut()
    }

    /// Новий документ екрана; повертає попередній.
    pub(crate) fn replace_doc(&mut self, doc: crate::doclink::DocLink) -> Option<crate::doclink::DocLink> {
        self.doc.replace(doc)
    }

    /// Від'єднати документ і редактор: екран перейде на інший документ
    /// (Save As у файл, відкритий іншим екраном, SPEC §45.4, SB-2.8).
    pub(super) fn detach_doc(&mut self) -> Option<crate::doclink::DocLink> {
        self.body = Body::Joining;
        self.doc.take()
    }

    /// Репліки вже нема (зникла за обрив, EN-8.3): екран лишає буфер і
    /// редактор, але без документа.
    pub(crate) fn drop_doc(&mut self) -> Option<crate::doclink::DocLink> {
        self.doc.take()
    }

    /// Чи цей екран — документ зі зв'язком `id`.
    pub(crate) fn has_doc(&self, id: u64) -> bool {
        self.doc.as_ref().is_some_and(|doc| doc.id == id)
    }

    /// Тіло, яке показано зараз.
    pub(crate) fn shown(&self) -> Option<Shown<'_>> {
        match &self.body {
            Body::Edit(Doc::Stage { editor, win, .. }, _) => Some(Shown::Editor(editor, Some(win))),
            Body::Edit(Doc::Editor(editor), _) => Some(Shown::Editor(editor, None)),
            Body::Joining => None,
            Body::View(view) | Body::ViewOver(_, view) => Some(match view {
                FileView::Window { editor, win, .. } => Shown::Source(editor, Some(win)),
                FileView::StageWindow(editor) => Shown::Source(editor, self.win()),
                FileView::Whole(editor) => Shown::Source(editor, None),
                FileView::Text { viewer, .. } => Shown::Text(viewer),
                FileView::Markdown(view) => Shown::Markdown(view),
                FileView::Image(_) => Shown::Image,
            }),
        }
    }

    /// Буфер відрізняється від диска (SO-4.10): позначки «M» і «(*)». Вигляд
    /// над реплікою буфера (FO-8.3) — теж за буфером документа, а не лише
    /// редактор екрана (R-07).
    /// Перший етап F4 із правкою в черзі — теж змінений (SPEC
    /// first-stage-edit FS-3.4): «M» з першої правки, а закриття питає.
    pub(crate) fn modified(&self, cx: &Context<McShell>) -> bool {
        self.doc_editor().is_some_and(|e| e.is_dirty(cx)) || self.stage_edits()
    }

    /// У черзі першого етапу є правка (FS-3.4).
    pub(crate) fn stage_edits(&self) -> bool {
        self.stage().is_some_and(super::stages::EditStage::edits)
    }

    /// Редактор Zed над буфером документа пункту: редактор екрана чи вигляд
    /// сирців над реплікою (FO-8.3); запис і питання про незбережене — над
    /// ним (EK-3.4).
    pub(crate) fn doc_editor(&self) -> Option<&mc_editor::McEditor> {
        match (&self.body, &self.doc) {
            (Body::Edit(doc, _) | Body::ViewOver(doc, _), _) => Some(doc.editor()),
            (Body::View(FileView::Whole(state)), Some(_)) => Some(state),
            _ => None,
        }
    }

    /// Чи пропаде щось, якщо закрити цей екран (SO-4.10): закриття й вихід.
    /// Спільний буфер стоїть ще в іншому пункті (EK-3.4) — закриття нічого не
    /// губить, хоч екран і лишається зміненим.
    pub(crate) fn closing_loses(&self, cx: &Context<McShell>) -> bool {
        self.modified(cx) && !self.doc.as_ref().is_some_and(|doc| doc.shared)
    }

    /// Редактори Zed цього файла: спершу редактор документа, далі сирці
    /// вигляду (і того, що чекає за простим переглядачем).
    pub(crate) fn zed_editors_mut(&mut self) -> impl Iterator<Item = &mut mc_editor::McEditor> {
        let (doc, view) = match &mut self.body {
            Body::View(view) => (None, Some(view)),
            Body::Edit(doc, view) => (Some(doc), view.as_mut()),
            Body::ViewOver(doc, view) => (Some(doc), Some(view)),
            Body::Joining => (None, None),
        };
        doc.map(Doc::editor_mut).into_iter().chain(view.map(FileView::editors_mut).unwrap_or_default())
    }

    // --- Переходи тіла (SB-2) ---------------------------------------------

    /// Новий вигляд — показаним (SB-2.1): з перегляду без документа й з
    /// переходу на інший документ — перегляд, з редагування й перегляду над
    /// документом — перегляд над тим самим документом. Новий вигляд вікна
    /// замість вигляду вікна (перехід поза вікно) бере повний вигляд, що
    /// готувався; простий переглядач замість вигляду вікна стає без вікна —
    /// старе вікно зникає разом зі своїм виглядом (R-89).
    pub(super) fn show_view(&mut self, mut view: FileView) {
        let (doc, old) = match std::mem::replace(&mut self.body, Body::Joining) {
            Body::View(old) => (None, Some(old)),
            Body::ViewOver(doc, old) => (Some(doc), Some(old)),
            Body::Edit(doc, kept) => (Some(doc), kept),
            Body::Joining => (None, None),
        };
        if let (Some(FileView::Window { coming: old, .. }), FileView::Window { coming, .. }) = (old, &mut view)
            && coming.is_none()
        {
            *coming = old;
        }
        self.body = match doc {
            Some(doc) => Body::ViewOver(doc, view),
            None => Body::View(view),
        };
    }

    /// HEX, Format чи сторінка (SB-2.2, FO-4.8): показаний вигляд іде в `back`
    /// нового простого переглядача — разом зі своїм вікном і повним виглядом,
    /// що готується (R-147). Ціль переходу вікна, що йшов, — викликачеві:
    /// вона простому переглядачеві. `false` — показано не вигляд.
    pub(super) fn show_viewer(&mut self, viewer: mc_viewer::Viewer, source: Option<crate::viewerlink::ViewSource>) -> Option<Option<super::window::Landing>> {
        let landing = match &mut self.body {
            Body::View(FileView::Window { win, .. }) | Body::ViewOver(_, FileView::Window { win, .. }) => win.hide(),
            Body::ViewOver(Doc::Stage { win, .. }, FileView::StageWindow(_)) => win.hide(),
            Body::View(FileView::Whole(_)) | Body::ViewOver(_, FileView::Whole(_)) => None,
            _ => return None,
        };
        let view = match &mut self.body {
            Body::View(view) | Body::ViewOver(_, view) => view,
            _ => return None,
        };
        let back = std::mem::replace(view, FileView::text(viewer));
        if let FileView::Text { source: slot, back: slot_back, .. } = view {
            *slot = source;
            *slot_back = Some(Box::new(back));
        }
        Some(landing)
    }

    /// Вигляд, з якого відкрили простий переглядач, — назад на екран
    /// (SB-2.2): повертає верх переглядача — зміщення у файлі. `None` —
    /// вигляду, що чекав, нема.
    pub(super) fn unpark(&mut self) -> Option<u64> {
        let view = self.shown_view_mut()?;
        let FileView::Text { viewer, back, .. } = view else { return None };
        let back = back.take()?;
        let top = viewer.top;
        *view = *back;
        Some(top)
    }

    /// Вигляд, що чекав у редагуванні, — показаним (SB-2.3, F3). `false` —
    /// вигляду нема.
    pub(super) fn view_kept(&mut self) -> bool {
        match std::mem::replace(&mut self.body, Body::Joining) {
            Body::Edit(doc, Some(view)) => {
                self.body = Body::ViewOver(doc, view);
                true
            }
            other => {
                self.body = other;
                false
            }
        }
    }

    /// Документ, що чекав за виглядом, — показаним (SB-2.3, F4); вигляд
    /// чекає F3. Ціль переходу вигляду вікна, що йшов, редакторові не
    /// належить — кинуто (FQ-3.1). `false` — документа нема.
    pub(super) fn edit_shown(&mut self) -> bool {
        match std::mem::replace(&mut self.body, Body::Joining) {
            Body::ViewOver(doc, mut view) => {
                if let FileView::Window { win, .. } = &mut view {
                    win.take_jump();
                }
                self.body = Body::Edit(doc, Some(view));
                true
            }
            other => {
                let edit = matches!(other, Body::Edit(..));
                self.body = other;
                edit
            }
        }
    }

    /// Новий документ екрана — показаним (SB-2.4): вигляд, що був, чекає F3,
    /// але без репліки, що готувалась для нього (R-38). Повертає старий
    /// документ.
    pub(super) fn attach(&mut self, doc: Doc) -> Option<Doc> {
        let (old, view) = match std::mem::replace(&mut self.body, Body::Joining) {
            Body::View(view) => (None, Some(view)),
            Body::Edit(old, view) => (Some(old), view),
            Body::ViewOver(old, view) => (Some(old), Some(view)),
            Body::Joining => (None, None),
        };
        self.body = Body::Edit(doc, view.map(FileView::without_replica));
        old
    }

    /// F4 з вигляду вікна (SB-2.4, FO-8.4): вікно переходить у перший етап, а
    /// вигляд стає виглядом вікна першого етапу над ним; репліка вигляду, що
    /// готувалась, кидається (R-38). `Err` — показано не вигляд вікна, і
    /// редактор вертається.
    pub(super) fn stage_over_window(&mut self, editor: Box<mc_editor::McEditor>, stage: super::stages::EditStage) -> Result<(), Box<mc_editor::McEditor>> {
        match std::mem::replace(&mut self.body, Body::Joining) {
            Body::View(FileView::Window { editor: view, win, .. }) => {
                self.body = Body::Edit(Doc::Stage { editor, win, stage: Box::new(stage) }, Some(FileView::StageWindow(view)));
                Ok(())
            }
            other => {
                self.body = other;
                Err(editor)
            }
        }
    }

    /// Нове вікно першого етапу (SB-2.5, FS-4.1): редактор і вікно міняються
    /// разом, етап лишається; вигляд вікна першого етапу був над старим
    /// вікном — геть. `Err` — перший етап не показано.
    pub(super) fn stage_window(&mut self, editor: Box<mc_editor::McEditor>, win: Box<super::window::FileWin>) -> Result<(), Box<mc_editor::McEditor>> {
        match std::mem::replace(&mut self.body, Body::Joining) {
            Body::Edit(Doc::Stage { stage, .. }, view) => {
                let view = view.filter(|view| !matches!(view, FileView::StageWindow(_)));
                self.body = Body::Edit(Doc::Stage { editor, win, stage }, view);
                Ok(())
            }
            other => {
                self.body = other;
                Err(editor)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer(label: &str, top: u64) -> mc_viewer::Viewer {
        let mut viewer = mc_viewer::Viewer::new(std::path::PathBuf::from(label), 10_000, vec![b'x'; 4096], false);
        viewer.top = top;
        viewer
    }

    fn place() -> DocPlace {
        DocPlace::Path(VfsPath::Local("/tmp/a.txt".into()))
    }

    /// Режим і тіло — одне значення (SB-1.2): перегляд без документа не має
    /// ні редактора, ні вікна, ні етапу.
    #[test]
    fn режим_з_тіла() {
        let screen = FileScreen::viewing(&place(), FileView::text(viewer("a.txt", 0)));
        assert_eq!(screen.mode(), FileMode::View);
        assert!(screen.editor().is_none() && screen.win().is_none() && screen.stage().is_none());
        assert!(matches!(screen.shown(), Some(Shown::Text(_))));
        assert_eq!(screen.shown_name(), "a.txt");
    }

    /// Перехід на інший документ (SB-2.8): тіла нема, режим — редагування.
    #[test]
    fn перехід_на_інший_документ() {
        let mut screen = FileScreen::viewing(&place(), FileView::text(viewer("a.txt", 0)));
        assert!(screen.detach_doc().is_none());
        assert_eq!(screen.mode(), FileMode::Edit);
        assert!(screen.shown().is_none() && screen.view().is_none());
    }

    /// Вигляд, що чекав за простим переглядачем, вертається на місце з
    /// верхом переглядача (SB-2.2); без нього — нічого (FO-4.8).
    #[test]
    fn повернення_вигляду() {
        let mut screen = FileScreen::viewing(&place(), FileView::text(viewer("a.txt", 0)));
        assert_eq!(screen.unpark(), None);
        let back = FileView::text(viewer("back", 0));
        screen.show_view(FileView::Text { viewer: Box::new(viewer("hex", 777)), source: None, back: Some(Box::new(back)) });
        assert_eq!(screen.unpark(), Some(777));
        assert_eq!(screen.shown_name(), "back");
        assert_eq!(screen.unpark(), None);
    }

    /// Новий вигляд у перегляді лишає перегляд; переходи F3 і F4 без
    /// документа нічого не міняють (SB-2.3).
    #[test]
    fn переходи_без_документа() {
        let mut screen = FileScreen::viewing(&place(), FileView::text(viewer("a.txt", 0)));
        screen.show_view(FileView::text(viewer("b.txt", 0)));
        assert_eq!(screen.mode(), FileMode::View);
        assert_eq!(screen.shown_name(), "b.txt");
        assert!(!screen.view_kept());
        assert!(!screen.edit_shown());
        assert_eq!(screen.mode(), FileMode::View);
        // Простий переглядач у простий переглядач не переходить (SB-2.2).
        assert!(screen.show_viewer(viewer("hex", 0), None).is_none());
        assert_eq!(screen.shown_name(), "b.txt");
    }

    /// Сторінка простого переглядача — та сама, що в тексту вигляду (R-149).
    #[test]
    fn сторінка_переглядача() {
        use super::super::window::viewer_codepage;
        assert_eq!(viewer_codepage(None), None);
        let cp1251 = mc_textfile::Charset::named("CP1251").unwrap();
        assert_eq!(viewer_codepage(cp1251.as_ref()).map(|i| mc_viewer::CODEPAGES[i].0), Some("CP1251"));
    }
}
