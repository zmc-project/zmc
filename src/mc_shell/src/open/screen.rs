//! Екран файла (OP-5.1): стан, який створює й перемикає лише `open`.

use std::path::Path;
use std::sync::Arc;

use mc_vfs::{DocPlace, VfsPath};

use crate::McShell;
use crate::markdown_view::MarkdownView;
use crate::views::name_of;
use gpui::Context;

/// Режим файла на екрані.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileMode {
    View,
    Edit,
}

/// Як файл показано в перегляді.
pub(crate) enum FileView {
    /// Сирці й текст — редактор Zed read-only.
    Source(Box<mc_editor::McEditor>),
    /// Великий, бінарний, вивід команди — `mc_viewer`.
    Text(Box<mc_viewer::Viewer>),
    Markdown(Box<MarkdownView>),
    Image(Arc<gpui::Image>),
}

/// Тіло файлового екрана, яке зараз показано (SO-4.9): редактор, сирці,
/// текст, Markdown чи зображення. Видів п'ять і нових ззовні не буває, тож
/// це перелік, а не трейт-об'єкт: `match` по ньому вичерпний, і новий вид
/// компілятор не дасть забути в жодному з питань нижче.
pub(crate) enum Body<'a> {
    Editor(&'a mc_editor::McEditor),
    Source(&'a mc_editor::McEditor),
    Text(&'a mc_viewer::Viewer),
    Markdown(&'a MarkdownView),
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

impl Body<'_> {
    /// «Goto» для цього тіла.
    pub(crate) fn goto_by(&self) -> GotoBy {
        match self {
            Body::Editor(_) | Body::Source(_) => GotoBy::Line,
            Body::Text(_) => GotoBy::Viewer,
            Body::Markdown(_) | Body::Image => GotoBy::None,
        }
    }

    /// Пошук переглядача (`mcview`): звідки шукати далі; редактор шукає від
    /// каретки — `None`.
    pub(crate) fn view_search_start(&self) -> Option<u64> {
        match self {
            Body::Text(viewer) => Some(viewer.search_start),
            Body::Source(state) => Some(state.view_search_start as u64),
            Body::Editor(_) | Body::Markdown(_) | Body::Image => None,
        }
    }

    /// Верхній файловий рядок і зміщення його початку для `filepos`:
    /// простий переглядач знає лише зміщення — рядок `None` (рядок
    /// рахувався б від початку файла: секунди на гігабайтному лозі).
    pub(crate) fn top(&self, window: &mut gpui::Window, cx: &mut Context<McShell>) -> Option<(Option<u32>, u64)> {
        match self {
            Body::Editor(state) | Body::Source(state) => {
                let top = state.top_line(window, cx);
                Some((Some(top), state.line_offset(top, cx) as u64))
            }
            Body::Text(viewer) => Some((None, viewer.top)),
            Body::Markdown(view) => {
                let top = view.top_line();
                Some((Some(top), view.line_offset(top) as u64))
            }
            Body::Image => None,
        }
    }
}

/// Продовження екрана файла після запису (OP-4.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AfterSave {
    /// Закрити екран («Save before close?», вихід).
    Close,
    /// Закрити й показати сусідній файл (FileNext / FilePrev).
    View(VfsPath),
}

/// Файл на екрані: режим, редактор і вигляд — що вже створено. У режимі
/// редагування редактор є завжди, у перегляді — вигляд. Створює й
/// перемикає екран лише модуль `open` (OP-5.1): шлях, режим, редактор і
/// вигляд видно лише йому, а приватне поле `_open` не дає зібрати екран
/// деінде.
pub(crate) struct FileScreen {
    /// Файл екрана — шлях VFS (B-123): на машині табору, на сервері, в
    /// архіві. За ним екран шукається, пишеться позиція й заголовок; шлях
    /// машини Pult сюди не потрапляє. Документ без імені — окремим видом
    /// місця (TS-9.1).
    pub(super) path: DocPlace,
    pub(super) mode: FileMode,
    pub(super) editor: Option<Box<mc_editor::McEditor>>,
    pub(super) view: Option<FileView>,
    /// Документ Opsbox, чия репліка — буфер редактора й вигляду сирців.
    pub(super) doc: Option<crate::doclink::DocLink>,
    /// Ключ пункту списку сесії, кешем якого є екран (bigjob screen-cache
    /// EK-0.3, state-owners SO-4.5): закриття екрана закриває пункт, і
    /// закрити його можна лише цим ключем. `None` — місцевий екран (вивід
    /// команди, журнал) чи пункт ще не відповів.
    pub(super) key: Option<mc_session::document::EntryKey>,
    /// Що робити, коли запис скінчиться чи закриття не чекає запису:
    /// закрити екран чи закрити й показати сусідній файл (FileNext /
    /// FilePrev). Продовження належить екрану, а не вікну, і зникає з ним
    /// (SPEC dialog-continuation §1, one-path OP-4.3).
    pub(crate) after_save: Option<AfterSave>,
    /// Версія буфера, яку зараз пише Opsbox (OP-4.3): друге F2 тієї самої
    /// версії не пише вдруге, а після правки під час запису — пише.
    pub(crate) saving: Option<clock::Global>,
    /// «Modified in the meantime» прийшло, коли екран був не згори: питання
    /// — коли людина на нього повернеться (OP-4.4).
    pub(crate) pending_question: bool,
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
    /// Файл простого переглядача в Opsbox (`ViewFile`, PT-6.23): кинутий з
    /// екраном — Opsbox закриває файл.
    pub(crate) source: Option<crate::viewerlink::ViewSource>,
    /// Вікно файла (SPEC instant-open розділ 2): буфер вигляду F3 чи першого
    /// етапу F4 — шматок файла навколо позиції.
    pub(crate) window: Option<Box<super::window::FileWin>>,
    /// Перший етап F4 (SPEC instant-open розділ 7): черга правок і репліка,
    /// що чекає дії людини.
    pub(crate) stage: Option<Box<super::stages::EditStage>>,
    /// Вигляд вікна, що чекає, поки `mc_viewer` показує HEX чи Format
    /// (FO-4.8).
    pub(crate) window_view: Option<FileView>,
    /// Вигляд з тексту репліки, що чекає двійника (FO-8.2).
    pub(crate) view_stage: Option<super::stages::ViewStage>,
    _open: (),
}

impl FileScreen {

    pub(super) fn viewing(path: &DocPlace, view: FileView) -> Self {
        Self {
            path: path.clone(),
            mode: FileMode::View,
            editor: None,
            view: Some(view),
            doc: None,
            key: None,
            after_save: None,
            saving: None,
            pending_question: false,
            pult_file: None,
            filter: None,
            search: Default::default(),
            hunt: Default::default(),
            goto_last: None,
            source: None,
            window: None,
            stage: None,
            window_view: None,
            view_stage: None,
            _open: (),
        }
    }

    pub(super) fn editing(path: &DocPlace, editor: Box<mc_editor::McEditor>) -> Self {
        Self {
            path: path.clone(),
            mode: FileMode::Edit,
            editor: Some(editor),
            view: None,
            doc: None,
            key: None,
            after_save: None,
            saving: None,
            pending_question: false,
            pult_file: None,
            filter: None,
            search: Default::default(),
            hunt: Default::default(),
            goto_last: None,
            source: None,
            window: None,
            stage: None,
            window_view: None,
            view_stage: None,
            _open: (),
        }
    }

    /// Ім'я файла для показу: шлях екрана — справжнє місце, і з сервера чи
    /// архіву теж (B-121, SPEC §45.6).
    pub(crate) fn shown_name(&self) -> String {
        self.path.display()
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
            let shown = match &self.view {
                Some(crate::views::FileView::Text(viewer)) => viewer.label(),
                _ => String::new(),
            };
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

    pub(crate) fn mode(&self) -> FileMode {
        self.mode
    }

    pub(super) fn set_mode(&mut self, mode: FileMode) {
        self.mode = mode;
    }

    pub(crate) fn editor(&self) -> Option<&mc_editor::McEditor> {
        self.editor.as_deref()
    }

    pub(crate) fn editor_mut(&mut self) -> Option<&mut mc_editor::McEditor> {
        self.editor.as_deref_mut()
    }

    pub(super) fn set_editor(&mut self, editor: Option<Box<mc_editor::McEditor>>) {
        self.editor = editor;
    }

    pub(crate) fn view(&self) -> Option<&FileView> {
        self.view.as_ref()
    }

    pub(crate) fn view_mut(&mut self) -> Option<&mut FileView> {
        self.view.as_mut()
    }

    pub(crate) fn doc(&self) -> Option<&crate::doclink::DocLink> {
        self.doc.as_ref()
    }

    pub(crate) fn doc_mut(&mut self) -> Option<&mut crate::doclink::DocLink> {
        self.doc.as_mut()
    }

    /// Пункт списку сесії екрана — одне джерело, ключ екрана (SO-4.1).
    pub(crate) fn entry(&self) -> Option<u64> {
        self.key.as_ref().map(mc_session::document::EntryKey::number)
    }

    pub(super) fn entry_key(&self) -> Option<&mc_session::document::EntryKey> {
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

    /// Позиція у файлі — пункту екрана без закриття (PT-5.11); екрана без
    /// пункту позиція не стосується.
    pub(crate) fn save_position(&self, pos: &mc_textfile::FilePos) -> Option<futures::future::LocalBoxFuture<'static, ()>> {
        self.key.as_ref().map(|key| key.save_pos(pos))
    }

    /// Новий показ пункту екрана — у список сесії (EK-1.3).
    pub(super) fn set_entry_how(&self, how: mc_session::document::EntryHow) -> Option<futures::future::LocalBoxFuture<'static, ()>> {
        self.key.as_ref().map(|key| key.set_how(how))
    }

    /// Новий документ екрана; повертає попередній.
    pub(crate) fn replace_doc(&mut self, doc: crate::doclink::DocLink) -> Option<crate::doclink::DocLink> {
        self.doc.replace(doc)
    }

    /// Від'єднати документ і редактор: екран перейде на інший документ
    /// (Save As у файл, відкритий іншим екраном, SPEC §45.4).
    pub(super) fn detach_doc(&mut self) -> Option<crate::doclink::DocLink> {
        self.editor = None;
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
    pub(crate) fn body(&self) -> Option<Body<'_>> {
        match (self.mode, self.editor.as_deref(), &self.view) {
            (FileMode::Edit, Some(editor), _) => Some(Body::Editor(editor)),
            (FileMode::Edit, None, _) => None,
            (FileMode::View, _, Some(FileView::Source(state))) => Some(Body::Source(state)),
            (FileMode::View, _, Some(FileView::Text(viewer))) => Some(Body::Text(viewer)),
            (FileMode::View, _, Some(FileView::Markdown(view))) => Some(Body::Markdown(view)),
            (FileMode::View, _, Some(FileView::Image(_))) => Some(Body::Image),
            (FileMode::View, _, None) => None,
        }
    }

    /// Буфер відрізняється від диска (SO-4.10): позначки «M» і «(*)».
    pub(crate) fn modified(&self, cx: &Context<McShell>) -> bool {
        self.editor.as_ref().is_some_and(|e| e.is_dirty(cx))
    }

    /// Чи пропаде щось, якщо закрити цей екран (SO-4.10): закриття й вихід.
    /// Спільний буфер стоїть ще в іншому пункті (EK-3.4) — закриття нічого не
    /// губить, хоч екран і лишається зміненим.
    pub(crate) fn closing_loses(&self, cx: &Context<McShell>) -> bool {
        self.modified(cx) && !self.doc.as_ref().is_some_and(|doc| doc.shared)
    }

    /// Редактори Zed цього файла: редактор і вигляд сирців.
    pub(crate) fn zed_editors_mut(&mut self) -> impl Iterator<Item = &mut mc_editor::McEditor> {
        let source = match &mut self.view {
            Some(FileView::Source(state)) => Some(state.as_mut()),
            _ => None,
        };
        self.editor.as_deref_mut().into_iter().chain(source)
    }

    /// Заголовок у списку екранів і назва екрана.
    pub(crate) fn title(&self) -> String {
        match (self.mode, &self.view) {
            (FileMode::View, Some(FileView::Text(viewer))) => format!("View: {}", viewer.label()),
            (FileMode::View, _) => format!("View: {}", self.shown_name()),
            (FileMode::Edit, _) => format!("Edit: {}", self.path.title()),
        }
    }
}

