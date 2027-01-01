//! Одне відкриття файла (SPEC §45.6, one-path OP-5.1): «відкрити місце X у
//! режимі M» — одна функція для View (F3), Edit (F4), View raw, FileNext /
//! FilePrev, Find, історії файлів, `zmc-cmd`, відновлення валізи, посилань
//! Markdown, мовних серверів і простого переглядача виводу.
//! Шлях екрана — завжди справжнє місце: копію, якщо вона потрібна, тримає
//! провайдер у Opsbox, і Pult її не бачить.
//!
//! Модуль — єдиний, хто створює чи перемикає файловий екран: конструктори
//! `FileScreen` і його поля режиму видно лише тут, тож обійти його не
//! скомпілюється.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;

mod edit;
mod refresh;
mod screen;
mod view;
pub(crate) mod aim;
pub(crate) mod stages;
pub(crate) mod window;

pub(crate) use screen::{AfterClose, Body, Doc, FileMode, FileScreen, FileView, GotoBy, Holder, Shown};
pub(crate) use aim::Aim;
pub(crate) use window::{Asked, Placed, WinText};

/// Набір наперед відкриття (SPEC instant-open FO-6): від F3 чи F4 до першого
/// кадру файла клавіші належать файлу — стають у чергу й віддаються його
/// екрану по порядку; Esc скасовує відкриття. Число — номер відкриття, якому
/// належить черга (`TypeaheadHold`).
#[derive(Default)]
pub(crate) enum FileTypeahead {
    #[default]
    Idle,
    Pending(u64, Vec<gpui::Keystroke>),
    Cancelled(u64),
}

/// Номер відкриття з набором наперед.
static HOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Набір наперед одного відкриття (FO-6) — частина запиту, і живе стільки,
/// скільки запит. Екран став — черга йому (`place`); відкриття йде далі без
/// екрана, питанням чи дією `mc.ext.ini`, — черга кидається (`release`);
/// запит кинуто будь-де інакше (помилка, відмова Opsbox, пункт тримає інше
/// відкриття, вікно закрилось) — черга кидається разом із ним (FO-6.3), без
/// кроку в кожній гілці. Черга новішого відкриття старе не чіпає.
pub(crate) struct TypeaheadHold {
    state: Rc<RefCell<FileTypeahead>>,
    token: u64,
}

impl TypeaheadHold {
    /// Клавіші вікна відтепер ідуть у чергу цього відкриття.
    pub(crate) fn new(state: Rc<RefCell<FileTypeahead>>) -> Self {
        let token = HOLD.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        *state.borrow_mut() = FileTypeahead::Pending(token, Vec::new());
        Self { state, token }
    }

    /// Стан, поки він цього відкриття; вікно після цього — без черги.
    fn take(&self) -> Option<FileTypeahead> {
        let mut state = self.state.borrow_mut();
        match &*state {
            FileTypeahead::Pending(token, _) | FileTypeahead::Cancelled(token) if *token == self.token => Some(std::mem::take(&mut *state)),
            _ => None,
        }
    }

    /// Чи скасовано відкриття: Esc чи вже новіше відкриття з набором
    /// наперед (стан після Esc перейшов до нього, opening OP-2.2, R-129).
    pub(crate) fn cancelled(&self) -> bool {
        self.watch().cancelled()
    }

    /// Спостерігач скасування для другої половини того самого відкриття
    /// (OP-2.1): черги він не тримає.
    pub(crate) fn watch(&self) -> TypeaheadWatch {
        TypeaheadWatch { state: self.state.clone(), token: self.token }
    }

    /// Екран файла став (FO-6.2): черга — йому, наступним кадром.
    /// Відкриття скасоване Esc чи витіснене новішим — `false`, екран не
    /// ставиться.
    pub(crate) fn place(self, window: &mut Window) -> bool {
        match self.take() {
            Some(FileTypeahead::Cancelled(_)) | None => false,
            Some(FileTypeahead::Pending(_, keys)) if !keys.is_empty() => {
                window.on_next_frame(move |window, cx| {
                    for key in keys {
                        crate::keypress::resend(key, window, cx);
                    }
                });
                true
            }
            _ => true,
        }
    }

    /// Відкриття йде далі без екрана — питанням чи дією `mc.ext.ini`: черга
    /// кидається (FO-6.3). Відкриття скасоване Esc — `false`, продовження не
    /// буде (FO-6.2).
    pub(crate) fn release(self) -> bool {
        matches!(self.take(), Some(FileTypeahead::Pending(..)))
    }
}

/// Чи скасовано відкриття з набором наперед (`TypeaheadHold::watch`).
pub(crate) struct TypeaheadWatch {
    state: Rc<RefCell<FileTypeahead>>,
    token: u64,
}

impl TypeaheadWatch {
    pub(crate) fn cancelled(&self) -> bool {
        match &*self.state.borrow() {
            FileTypeahead::Pending(token, _) => *token != self.token,
            FileTypeahead::Cancelled(_) | FileTypeahead::Idle => true,
        }
    }
}

impl Drop for TypeaheadHold {
    fn drop(&mut self) {
        self.take();
    }
}

/// Режими простого переглядача (ANSI, nroff, hex) — до показу.
pub(crate) type ViewerSetup = Box<dyn FnOnce(&mut mc_viewer::Viewer)>;

/// Що зробити з екраном, коли він відкрився: номер екрана, а не редактор —
/// редактор живе всередині `McShell`.
pub(crate) type Then = Box<dyn FnOnce(&mut McShell, u64, &mut Window, &mut Context<McShell>)>;

/// Режим відкриття.
pub(crate) enum Open {
    /// Найкращий показ (SPEC I-18.10) з дією `mc.ext.ini`.
    View,
    /// Текстом, без дії `mc.ext.ini`, Markdown і картинок: View raw
    /// (Sht-F3), View file і `%view` без команди й без прапорців (FO-5.1).
    Raw,
    /// Редагування.
    Edit,
    /// Простий переглядач з режимами (Runs, `%view` з HEX чи nroff), без
    /// `mc.ext.ini`.
    Text(ViewerSetup),
    /// Простий переглядач над уже прочитаним (дані `zmc-cmd`) чи над виводом
    /// команди фільтрованого перегляду, що росте.
    Output(Box<mc_viewer::Viewer>, Option<FilterOutput>),
}

/// Вивід команди фільтрованого перегляду для екрана (bigjob opsbox-protocol
/// PT-6.25): дзеркало команди і її вивід, відкритий `Filter.output`.
pub(crate) struct FilterOutput {
    pub mirror: mc_session::launch::FilterMirror,
    pub file: mc_session::ViewFile,
}

/// Верхній рядок показу: рядок файла чи зміщення (простий переглядач знає
/// лише зміщення).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Top {
    Line(u32),
    Offset(usize),
}

/// Де стати у відкритому файлі.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// Каретка редактора — місце у файлі, а не точка буфера: у вікні файла
    /// їх переводить вікно (SPEC first-stage-edit FS-1.3).
    Caret(mc_textfile::place::FilePlace),
    /// Верхній рядок показу: рядок файла чи зміщення у файлі.
    Top(Top),
}

/// Запит відкриття: що, як і що далі.
pub(crate) struct OpenRequest {
    /// Місце файла; документ без імені — `DocPlace::Unnamed` (TS-9.1).
    pub path: mc_vfs::DocPlace,
    pub how: Open,
    /// `None` — де файл покинули востаннє (`filepos`).
    pub at: Option<At>,
    /// Останній рядок блоку від рядка каретки (`файл#L10-L20`).
    pub mark: Option<u32>,
    /// «File is too large» уже підтверджено.
    pub confirmed: bool,
    /// Пункт списку сесії, який показує запит (bigjob screen-cache EK-2.2):
    /// узятий з Alt-` чи щойно доданий `open_file`.
    pub claim: Option<EntryClaim>,
    /// Екран, на який лягає показ (OP-5.2): файл законно буває на двох
    /// екранах (FL-4.3). `None` — уже відкритий екран цього файла чи новий.
    pub screen: Option<u64>,
    /// Продовження запиту, коли екран став.
    pub then: Option<Then>,
    /// Відповідь `zmc-cmd` (PT-7.7): екран став — `shown`; запит кинуто, не
    /// показавши файла, — помилка, яку показано людині.
    pub reply: Option<OpenReply>,
    /// Набір наперед цього відкриття (FO-6.1): ставить `open_file`, коли
    /// запит чекає Opsbox.
    pub typeahead: Option<TypeaheadHold>,
}

/// Слот відповіді `zmc-cmd` на відкриття (PT-7.7): `shown`, коли екран
/// став; кинутий без цього — відкриття не вдалось (тоді відповідь бере
/// текст повідомлення, показаного людині).
pub(crate) struct OpenReply(futures::channel::oneshot::Sender<()>);

impl OpenReply {
    pub(crate) fn new() -> (Self, futures::channel::oneshot::Receiver<()>) {
        let (sender, receiver) = futures::channel::oneshot::channel();
        (Self(sender), receiver)
    }

    pub(crate) fn shown(self) {
        let _ = self.0.send(());
    }
}

impl OpenRequest {
    pub(crate) fn new(path: impl Into<mc_vfs::DocPlace>, how: Open) -> Self {
        Self { path: path.into(), how, at: None, mark: None, confirmed: false, claim: None, screen: None, then: None, reply: None, typeahead: None }
    }

    pub(crate) fn view(path: impl Into<mc_vfs::DocPlace>) -> Self {
        Self::new(path, Open::View)
    }

    pub(crate) fn edit(path: impl Into<mc_vfs::DocPlace>) -> Self {
        Self::new(path, Open::Edit)
    }

    pub(crate) fn at(mut self, at: At) -> Self {
        self.at = Some(at);
        self
    }

    pub(crate) fn mark(mut self, last: Option<u32>) -> Self {
        self.mark = last;
        self
    }

    pub(crate) fn confirmed(mut self, confirmed: bool) -> Self {
        self.confirmed = confirmed;
        self
    }

    /// Наявний пункт списку сесії.
    pub(crate) fn entry(mut self, entry: u64) -> Self {
        self.claim = Some(EntryClaim { entry, key: None, fresh: false });
        self
    }

    /// Номер пункту запиту.
    pub(crate) fn entry_number(&self) -> Option<u64> {
        self.claim.as_ref().map(|claim| claim.entry)
    }

    pub(crate) fn screen(mut self, screen: u64) -> Self {
        self.screen = Some(screen);
        self
    }

    pub(crate) fn then(mut self, then: impl FnOnce(&mut McShell, u64, &mut Window, &mut Context<McShell>) + 'static) -> Self {
        self.then = Some(Box::new(then));
        self
    }

    pub(crate) fn reply(mut self, reply: OpenReply) -> Self {
        self.reply = Some(reply);
        self
    }

    /// Екран запиту став: черга набору наперед — йому
    /// (`TypeaheadHold::place`); `false` — відкриття скасоване Esc.
    pub(crate) fn typeahead_placed(&mut self, window: &mut Window) -> bool {
        self.typeahead.take().is_none_or(|hold| hold.place(window))
    }

    /// Запит іде далі без екрана (`TypeaheadHold::release`); `false` —
    /// відкриття скасоване Esc.
    pub(crate) fn typeahead_released(&mut self) -> bool {
        self.typeahead.take().is_none_or(TypeaheadHold::release)
    }
}

impl std::fmt::Debug for OpenRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenRequest").field("path", &self.path).field("at", &self.at).field("screen", &self.screen).finish()
    }
}

/// Пункт списку сесії, узятий запитом відкриття (bigjob screen-cache EK-2.2).
/// Щойно доданий пункт закривається, якщо екран для нього так і не став:
/// відкриття впало, дія `mc.ext.ini` показала вивід команди, людина
/// відмовилась від великого файла. Екран, що став, забирає пункт (`take`).
pub(crate) struct EntryClaim {
    entry: u64,
    /// Ключ пункту (SO-4.5): `None` — пункт уже має екран, ключ у нього.
    key: Option<mc_session::document::EntryKey>,
    /// Пункт щойно додано: екран не став — пункт закривається.
    fresh: bool,
}

impl EntryClaim {
    fn key(&self) -> Option<&mc_session::document::EntryKey> {
        self.key.as_ref()
    }

    /// Пункт тепер має екран: ключ — екрану, закривати нічого.
    pub(crate) fn take(mut self) -> Option<mc_session::document::EntryKey> {
        self.fresh = false;
        self.key.take()
    }
}

impl Drop for EntryClaim {
    fn drop(&mut self) {
        if self.fresh
            && let Some(key) = self.key.take()
        {
            key.forget();
        }
    }
}

/// Запит, що чекає відповіді людини (питання про великий файл): продовження
/// питання — `Clone`, запит — ні; бере його той, хто відповів першим.
#[derive(Clone)]
pub(crate) struct Shared(Rc<RefCell<Option<OpenRequest>>>);

impl Shared {
    pub(crate) fn new(request: OpenRequest) -> Self {
        Self(Rc::new(RefCell::new(Some(request))))
    }

    pub(crate) fn take(&self) -> Option<OpenRequest> {
        self.0.borrow_mut().take()
    }
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared(OpenRequest)")
    }
}

impl McShell {
    /// Відкрити файл за запитом. Файл сесії (не вивід команди) спершу бере
    /// пункт списку сесії: екран знаходиться за пунктом (bigjob screen-cache
    /// EK-3.2), а Opsbox знає, чи файл уже відкритий у сесії. Пункт, якого
    /// екрана тут нема, додається разом із відкриттям — `open` чи `view`
    /// конвеєром на його об'єкті, одним очікуванням (PT-5.9, PT-5.10).
    pub(crate) fn open_file(&mut self, mut request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        use mc_session::document::EntryHow;
        let how = match &request.how {
            Open::View => Some(EntryHow::View),
            Open::Raw => Some(EntryHow::Raw),
            Open::Edit => Some(EntryHow::Edit),
            Open::Text(_) | Open::Output(..) => None,
        };
        if let Some(how) = how
            && request.claim.is_none()
            && let Some(host) = self.quiet()
        {
            // Екран того самого пункту вже є — запит ляже на нього.
            match self.known_screen(&request) {
                Some((screen, entry)) => {
                    // Вже відкритий файл узято з панелі ще раз: F3 вестиме
                    // сюди.
                    if self.active_screen() == crate::screens::PANELS {
                        let side = self.active;
                        if let Some(file) = self.file_by_id_mut(screen) {
                            file.from = Some(side);
                        }
                    }
                    request.screen = Some(screen);
                    request.claim = entry.map(|entry| EntryClaim { entry, key: None, fresh: false });
                }
                None => {
                    // Повтор того самого відкриття (тип файла для
                    // `mc.ext.ini`) везе свою чергу.
                    if request.typeahead.is_none() {
                        request.typeahead = Some(TypeaheadHold::new(self.file_typeahead.clone()));
                    }
                    self.add_and_open(request, how, host, window, cx);
                    return;
                }
            }
        }
        // Наявний пункт без екрана — ключ для екрана, що стане (SO-4.5);
        // є екран — запит ляже на нього.
        if !self.claim_key(&mut request) {
            return;
        }
        match &request.how {
            Open::View | Open::Raw => self.open_view(request, window, cx),
            Open::Edit => self.open_edit(request, window, cx),
            Open::Text(_) | Open::Output(..) => self.open_text(request, window, cx),
        }
    }

    /// Екран, на який ляже запит без нового відкриття: названий у запиті й
    /// відкритий, чи екран того самого місця з пунктом списку. Номер екрана
    /// і його пункт.
    fn known_screen(&self, request: &OpenRequest) -> Option<(u64, Option<u64>)> {
        if let Some(id) = request.screen.filter(|id| self.screen_open(*id))
            && let Some(file) = self.file_by_id(id)
            && file.entry().is_some()
        {
            return Some((id, file.entry()));
        }
        if request.path.is_unnamed() {
            return None;
        }
        self.screens_with_ids().find_map(|(id, screen)| match screen {
            Screen::File(file) if file.entry().is_some() && file.path == request.path => Some((id, file.entry())),
            _ => None,
        })
    }

    /// Ключ наявного пункту запиту, якщо екрана в нього нема (SO-4.5).
    /// `false` — ключ ще тримає перше відкриття, що читає файл: його екран
    /// покаже файл, друге відкриття тихо відкидається (codeReview261018
    /// R-03).
    fn claim_key(&self, request: &mut OpenRequest) -> bool {
        if let Some(claim) = request.claim.as_mut()
            && claim.key.is_none()
            && self.screen_of_entry(claim.entry).is_none()
            && let Some(session) = self.quiet()
        {
            claim.key = session.claim(claim.entry);
            if claim.key.is_none() {
                return false;
            }
        }
        true
    }

    /// Пункт для запиту й відкриття його файла — одним очікуванням (PT-5.9,
    /// PT-5.10): F4 — `Documents.add` і `Entry.open` з порогом «File is too
    /// large», F3 — `add` і `Entry.view`.
    fn add_and_open(&mut self, request: OpenRequest, how: mc_session::document::EntryHow, host: mc_session::Session, window: &mut Window, cx: &mut Context<Self>) {
        use mc_session::document::EntryHow;
        let what = if how == EntryHow::Edit { "Edit" } else { "View" };
        if how == EntryHow::Edit {
            // F4 у два етапи (SPEC instant-open розділ 7).
            let _ = what;
            self.open_edit_staged(request, host, window, cx);
            return;
        }
        let sent = host.add_and_view(&request.path, how);
        cx.spawn_in(window, async move |this, cx| {
            let sent = sent.await;
            this.update_in(cx, |this, window, cx| {
                let mut request = request;
                match sent {
                    Ok((added, viewed)) => {
                        if this.take_added(&mut request, added) {
                            this.view_opened(request, viewed, window, cx);
                        }
                    }
                    Err(err) => {
                        this.open_failed(what, &request, err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Відкриття не вдалося — слово про це; скасоване Esc мовчить: відповідь,
    /// що прийшла по ньому, нічого не робить (FO-6.2).
    fn open_failed(&mut self, title: &'static str, request: &OpenRequest, err: impl std::fmt::Display) {
        if !request.typeahead.as_ref().is_some_and(TypeaheadHold::cancelled) {
            self.modals.message(title, err.to_string());
        }
    }

    /// Пункт, який дав `Documents.add`, — запиту; `false` — запит
    /// відкидається (ключ наявного пункту тримає інше відкриття).
    fn take_added(&self, request: &mut OpenRequest, added: mc_session::document::Added) -> bool {
        request.claim = Some(match added {
            mc_session::document::Added::Fresh(key) => EntryClaim { entry: key.number(), key: Some(key), fresh: true },
            mc_session::document::Added::Existing(entry) => EntryClaim { entry, key: None, fresh: false },
        });
        self.claim_key(request)
    }

    /// Сторінка для файла не в UTF-8 (`fallback_codepage`); далі Alt-e.
    pub(super) fn fallback_codepage(&self) -> String {
        if matches!(mc_editor::Charset::named(&self.conf.config().editor.fallback_codepage), Ok(Some(_))) {
            self.conf.config().editor.fallback_codepage.clone()
        } else {
            "ISO-8859-1".to_string()
        }
    }

    /// Відповідь на «File is too large»: Yes — відкрити, No — відкриття не
    /// буде.
    pub(crate) fn answer_edit_large(&mut self, yes: bool, request: Shared, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut request) = request.take() else { return };
        if !yes {
            return;
        }
        // Пункт запиту, поки висіло питання, закрили: відкриття — наново, без
        // номера пункту, а не тихо ніщо (SB-4.1, R-495).
        if !self.claim_key(&mut request) {
            request.claim = None;
        }
        self.open_file(request.confirmed(true), window, cx);
    }

    /// Екран пункту `entry` списку сесії.
    pub(crate) fn screen_of_entry(&self, entry: u64) -> Option<u64> {
        self.screens_with_ids().find_map(|(id, screen)| matches!(screen, Screen::File(file) if file.entry() == Some(entry)).then_some(id))
    }

    /// Екран, на який лягає запит: названий і ще відкритий, інакше екран
    /// пункту запиту (EK-3.2).
    fn target_screen(&self, request: &OpenRequest) -> Option<u64> {
        match request.screen {
            Some(id) if self.screen_open(id) => Some(id),
            Some(_) => None,
            None => request.entry_number().and_then(|entry| self.screen_of_entry(entry)),
        }
    }

    /// Новий показ пункту екрана `screen` — у список сесії (EK-1.3).
    pub(crate) fn note_entry_how(&self, screen: u64, how: mc_session::document::EntryHow, cx: &mut Context<Self>) {
        if let Some(sent) = self.file_by_id(screen).and_then(|file| file.set_entry_how(how)) {
            cx.spawn(async move |_, _| sent.await).detach();
        }
    }

    /// Екран `screen` стає кешем пункту `key` (SO-4.2): пункт, кешем якого
    /// він був, закривається.
    fn bind_entry(&mut self, screen: u64, key: mc_session::document::EntryKey, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id_mut(screen) else { return };
        if let Some(old) = file.bind_entry(key)
            && Some(old.number()) != file.entry()
        {
            let close = old.close(false, None);
            cx.spawn(async move |_, _| close.await).detach();
        }
    }

    /// Екран став (новий чи наявний): продовження запиту — йому, відповідь
    /// `zmc-cmd` — «показано».
    fn opened(&mut self, id: u64, then: Option<Then>, reply: Option<OpenReply>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reply) = reply {
            reply.shown();
        }
        if let Some(then) = then {
            then(self, id, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Rc<RefCell<FileTypeahead>> {
        Rc::new(RefCell::new(FileTypeahead::Idle))
    }

    fn idle(state: &Rc<RefCell<FileTypeahead>>) -> bool {
        matches!(*state.borrow(), FileTypeahead::Idle)
    }

    /// Запит, кинутий без екрана будь-де (помилка, відмова, пункт тримає
    /// інше відкриття), кидає й чергу: вікно не лишається з клавіатурою, яку
    /// ніхто не забере (FO-6.3, R-11, R-52).
    #[test]
    fn dropped_request_drops_queue() {
        let state = state();
        let mut request = OpenRequest::view(mc_vfs::VfsPath::from(std::path::Path::new("/tmp/a")));
        request.typeahead = Some(TypeaheadHold::new(state.clone()));
        assert!(matches!(*state.borrow(), FileTypeahead::Pending(..)));
        drop(request);
        assert!(idle(&state));
    }

    /// Старе відкриття, кинуте пізніше, не знімає черги нового.
    #[test]
    fn older_open_keeps_newer_queue() {
        let state = state();
        let old = TypeaheadHold::new(state.clone());
        let new = TypeaheadHold::new(state.clone());
        drop(old);
        assert!(matches!(*state.borrow(), FileTypeahead::Pending(token, _) if token == new.token));
        drop(new);
        assert!(idle(&state));
    }

    /// Відкриття без екрана (питання, дія `mc.ext.ini`) після Esc не йде далі
    /// (FO-6.2, R-53); без Esc — іде, і черга кидається.
    #[test]
    fn release_respects_escape() {
        let state = state();
        let mut request = OpenRequest::edit(mc_vfs::VfsPath::from(std::path::Path::new("/tmp/a")));
        request.typeahead = Some(TypeaheadHold::new(state.clone()));
        assert!(request.typeahead_released());
        assert!(idle(&state));

        let hold = TypeaheadHold::new(state.clone());
        let token = hold.token;
        *state.borrow_mut() = FileTypeahead::Cancelled(token);
        let mut request = OpenRequest::edit(mc_vfs::VfsPath::from(std::path::Path::new("/tmp/a")));
        request.typeahead = Some(hold);
        assert!(!request.typeahead_released());
        assert!(idle(&state));
    }
}
