//! Документ редактора в Opsbox (P-6.3) очима Pult: основна копія там, тут —
//! репліка. Свої правки Pult шле операціями (`Document::edit`), правки інших
//! реплік і «збережено іншим» приходять подіями.

use crate::asked::{Ask as _, AskStream as _};
use crate::Deliver as _;
use std::cell::RefCell;
use std::os::unix::ffi::OsStrExt as _;
use std::rc::Rc;

use futures::channel::mpsc;
use mc_proto::opsbox_capnp::{LineBreaks as WireLineBreaks, byte_sink, document, document_listener, entry, saved};
use mc_proto::{convert, textops};
use mc_vfs::{VfsError, VfsPath, VfsResult};


use crate::rpc;

/// Переноси рядків файла.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineBreaks {
    Unix,
    Windows,
    /// Одиночні CR (старий Mac).
    Mac,
}

/// Стан репліки — одна структура (bigjob entities EN-9.1).
#[derive(Clone, Debug, PartialEq)]
pub struct ReplicaState {
    /// Місце документа: Save As, що завершився під час обриву, його змінив
    /// (OP-3.7).
    pub path: mc_vfs::DocPlace,
    /// Місце дає запис (SPEC §45.4).
    pub writable: bool,
    /// Зміна на диску не читається текстом — причина (OP-3.2).
    pub unreadable: Option<String>,
    pub line_breaks: LineBreaks,
    /// `None` — UTF-8.
    pub charset: Option<String>,
    /// Збережена версія і час зміни файла; 0 — файла ще нема.
    pub saved: clock::Global,
    pub mtime: i64,
    /// Буфер стоїть ще й в інших пунктах списків сесій (bigjob screen-cache
    /// EK-2.1): закриття пункту його не закриває й про незбережене не питає.
    pub shared: bool,
}

/// Ключ пункту списку сесії (bigjob state-owners SO-4.5): закрити чи
/// перемкнути пункт можна лише ним. Ключ один на пункт, без `Clone`; його
/// дають `Session::add_entry` (новий пункт) і `Session::claim` (наявний).
/// Ключ — обгортка над об'єктом `Entry` (bigjob opsbox-protocol PT-5.13):
/// номер — для `Session.held` і черги звільнень, об'єкт — для дій. Поки
/// з'єднання, з якого об'єкт прийшов, поточне, дії йдуть на нього, після
/// переприв'язки — на пункт, знайдений за номером (`Documents.entry`)
/// конвеєром. Ключ тримає свою сесію слабко: ключ старої сесії нічого не шле
/// новій, а сесії вже нема — нічого не робить.
pub struct EntryKey {
    entry: u64,
    /// Об'єкт пункту й спроба з'єднання, з якої він; `None` — пункт узято
    /// номером (`Session::claim`), об'єкт знаходиться, коли потрібен.
    object: Option<(Entry, u64)>,
    session: std::rc::Weak<crate::session::Inner>,
}

impl EntryKey {
    pub(crate) fn new(entry: u64, object: Option<(Entry, u64)>, session: std::rc::Weak<crate::session::Inner>) -> Self {
        Self { entry, object, session }
    }

    /// Номер пункту — для пошуку екрана й точки повернення.
    pub fn number(&self) -> u64 {
        self.entry
    }

    fn session(&self) -> Option<crate::Session> {
        self.session.upgrade().map(crate::Session::from_inner)
    }

    pub(crate) fn object_ref(&self) -> Option<&(Entry, u64)> {
        self.object.as_ref()
    }

    /// Об'єкт пункту на поточному з'єднанні сесії: свій, поки з'єднання те
    /// саме, інакше — знайдений за номером конвеєром.
    pub fn object(&self) -> Option<Entry> {
        let session = self.session()?;
        Some(session.entry_object(self.entry, self.object.as_ref()))
    }

    /// Закрити пункт (`discard` — людина відмовилась від змін) і записати
    /// позицію у файлі `pos` (PT-5.11): без з'єднання — у черзі сесії. Ключ
    /// споживається.
    pub fn close(self, discard: bool, pos: Option<mc_textfile::FilePos>) -> futures::future::LocalBoxFuture<'static, ()> {
        match self.session() {
            Some(session) => session.close_entry(self.entry, self.object.clone(), discard, pos),
            None => Box::pin(async {}),
        }
    }

    /// Закрити без очікування: робота — у сесії (власник пункту зникає).
    pub fn forget(self) {
        if let Some(session) = self.session() {
            session.forget_entry(self.entry, self.object.clone());
        }
    }

    /// Інший показ пункту (SO-1.6).
    pub fn set_how(&self, how: EntryHow) -> futures::future::LocalBoxFuture<'static, ()> {
        match self.session() {
            Some(session) => session.set_entry_how(self.entry, self.object.clone(), how),
            None => Box::pin(async {}),
        }
    }

    /// Позиція у файлі без закриття (PT-5.11): екран лишається. Без
    /// з'єднання — нічого: наступний такт пошле її знову.
    pub fn save_pos(&self, pos: &mc_textfile::FilePos) -> futures::future::LocalBoxFuture<'static, ()> {
        match self.session().filter(|session| session.id().is_some()) {
            Some(_) => match self.object() {
                Some(object) => Box::pin(object.save_pos(pos)),
                None => Box::pin(async {}),
            },
            None => Box::pin(async {}),
        }
    }

    /// Файл пункту для перегляду (PT-5.10): файл — одразу, відповідь —
    /// початок файла й позиція.
    pub fn view(&self) -> Option<crate::Found<crate::ViewFile, Viewed>> {
        self.viewer().view()
    }

    /// Пункт для показу, що питатиме його файл не раз, а ключа не тримає.
    pub fn viewer(&self) -> EntryView {
        EntryView { entry: self.entry, object: self.object.clone(), session: self.session.clone() }
    }
}

/// Пункт лише для перегляду (`EntryKey::viewer`): ключ і закриття — в екрана.
#[derive(Clone)]
pub struct EntryView {
    entry: u64,
    object: Option<(Entry, u64)>,
    session: std::rc::Weak<crate::session::Inner>,
}

impl EntryView {
    /// Теперішній файл пункту (PT-5.10) — на поточному з'єднанні сесії;
    /// `None` — сесії вже нема.
    pub fn view(&self) -> Option<crate::Found<crate::ViewFile, Viewed>> {
        let session = self.session.upgrade().map(crate::Session::from_inner)?;
        Some(session.entry_object(self.entry, self.object.as_ref()).view())
    }
}

impl Drop for EntryKey {
    /// Ключ зник — номер вільний; сам пункт `Drop` не закриває: екрани
    /// знімаються й на скиданні сесії, а покинута сесія лишається з
    /// файлами для підхоплення (S-4.1, OP-6.4).
    fn drop(&mut self) {
        if let Some(session) = self.session() {
            session.key_dropped(self.entry);
        }
    }
}

impl std::fmt::Debug for EntryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EntryKey({})", self.entry)
    }
}

/// Пункт списку сесії в Opsbox — об'єкт (bigjob opsbox-protocol PT-5.8):
/// відкрити буфер, переглянути файл, інший показ, позиція, закриття.
/// Знаходження конвеєром (PT-2.29): методи можна кликати до відповіді
/// знаходження; не знайдено — кожен метод із результатом відповідає тією
/// самою помилкою (PT-2.30), решта нічого не робить.
#[derive(Clone)]
pub struct Entry {
    client: entry::Client,
}

/// Файл пункту для перегляду (`Entry.view`, PT-5.10): початок файла й
/// позиція з `filepos`.
#[derive(Clone)]
pub struct Viewed {
    pub probe: crate::Probe,
    pub pos: Option<mc_textfile::FilePos>,
    /// Файл має буфер у таборі: показ — над знімком його тексту (SPEC
    /// instant-open FO-2.7, FO-11.2), репліка — за FO-8.3.
    pub buffered: bool,
    /// У буфері є незбережене (`buffered`).
    pub modified: bool,
    /// Сторінка документа (`buffered`): знімок закодовано нею; порожня —
    /// UTF-8 (FO-2.3, FO-11.2).
    pub codepage: String,
}

/// Відкритий пункт (`Entry::open`): знімок, об'єкт документа, приймач подій і
/// решта подій.
pub type EntryOpened = (Opened, Document, mpsc::UnboundedSender<Event>, mpsc::UnboundedReceiver<Event>);

impl Entry {
    /// Відкриває буфер пункту в Opsbox (PT-5.9). Файл не в UTF-8 читається
    /// сторінкою `fallback`; файл, більший за `size_limit` (0 — без межі), —
    /// `TooLarge` з розміром, документ не відкрито. Стан — знімком, першою
    /// подією приймача: Pult бере його, щойно дочитано текст (EN-9.1).
    /// Друге — об'єкт документа, третє — решта подій.
    pub fn open(
        &self,
        fallback: &str,
        size_limit: u64,
    ) -> crate::Reply<VfsResult<EntryOpened>> {
        let (events, received) = mpsc::unbounded();
        let listener: document_listener::Client = capnp_rpc::new_client(Listener(events.clone()));
        let collected = Rc::new(RefCell::new(Vec::new()));
        let sink: byte_sink::Client = capnp_rpc::new_client(crate::host::Collect(collected.clone()));
        let mut request = self.client.open_request();
        request.get().set_fallback(fallback);
        request.get().set_size_limit(size_limit);
        request.get().set_listener(listener);
        request.get().set_text(sink);
        let head = request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), read_head)
        });
        head.then(move |head| async move { finish_open(head?, collected, events, received).await })
    }

    /// Файл пункту для перегляду (PT-5.10, PT-6.23): файл — одразу, його
    /// методи можна кликати до відповіді.
    pub fn view(&self) -> crate::Found<crate::ViewFile, Viewed> {
        let (pipeline, reply) = self.client.view_request().ask_with(|reply| {
            let reply = reply.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |viewed| {
                Ok(Viewed { probe: crate::viewfile::read_probe(viewed.get_probe()?)?, pos: viewed.has_pos().then(|| viewed.get_pos().and_then(convert::read_file_pos)).transpose()?, buffered: viewed.get_buffered(), modified: viewed.get_modified(), codepage: convert::text(viewed.get_codepage()?)? })
            })
        });
        crate::Found { object: crate::viewfile::from_client(pipeline.get_file()), reply }
    }

    /// Інший показ пункту. Результат — черзі звільнень (PT-5.1): помилку
    /// транспорту вона відрізняє від решти.
    pub fn set_how(&self, how: EntryHow) -> crate::Reply<capnp::Result<()>> {
        let mut request = self.client.set_how_request();
        request.get().set_how(how.wire());
        request.ask(|reply| reply.map(drop))
    }

    /// Позиція у файлі без закриття (PT-5.11).
    pub fn save_pos(&self, pos: &mc_textfile::FilePos) -> crate::Reply<()> {
        let mut request = self.client.save_pos_request();
        convert::write_file_pos(request.get().init_pos(), pos);
        request.ask(crate::host::fire("Entry.savePos"))
    }

    /// Закрити пункт (EK-3.4) і записати позицію `pos`. Результат — як у
    /// `set_how`.
    pub fn close(&self, discard: bool, pos: Option<&mc_textfile::FilePos>) -> crate::Reply<capnp::Result<()>> {
        let mut request = self.client.close_request();
        request.get().set_discard(discard);
        if let Some(pos) = pos {
            convert::write_file_pos(request.get().init_pos(), pos);
            request.get().set_has_pos(true);
        }
        request.ask(|reply| reply.map(drop))
    }
}

/// Пункт для файла: новий — з ключем, наявний — номером (`Session::claim`).
#[derive(Debug)]
pub enum Added {
    Fresh(EntryKey),
    Existing(u64),
}

/// Як показано файл пункту списку сесії (EK-1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryHow {
    Edit,
    View,
    Raw,
}

impl EntryHow {
    fn wire(self) -> mc_proto::opsbox_capnp::EntryHow {
        match self {
            EntryHow::Edit => mc_proto::opsbox_capnp::EntryHow::Edit,
            EntryHow::View => mc_proto::opsbox_capnp::EntryHow::View,
            EntryHow::Raw => mc_proto::opsbox_capnp::EntryHow::Raw,
        }
    }

    fn read(wire: mc_proto::opsbox_capnp::EntryHow) -> Self {
        match wire {
            mc_proto::opsbox_capnp::EntryHow::Edit => EntryHow::Edit,
            mc_proto::opsbox_capnp::EntryHow::View => EntryHow::View,
            mc_proto::opsbox_capnp::EntryHow::Raw => EntryHow::Raw,
        }
    }
}

/// Пункт списку відкритих файлів сесії (EK-2.1): Pult питає список, коли він
/// потрібен.
#[derive(Clone, Debug)]
pub struct EntryInfo {
    pub entry: u64,
    pub place: mc_vfs::DocPlace,
    pub how: EntryHow,
    /// Буфер пункту змінений.
    pub dirty: bool,
    /// Скільки ще пунктів стоїть у буфері.
    pub others: u32,
}

pub(crate) fn read_entries(list: capnp::struct_list::Reader<'_, mc_proto::opsbox_capnp::entry_info::Owned>) -> VfsResult<Vec<EntryInfo>> {
    let mut out = Vec::new();
    for item in list.iter() {
        out.push(EntryInfo {
            entry: item.get_entry(),
            place: convert::read_doc_place(item.get_place().map_err(rpc)?).map_err(rpc)?,
            how: EntryHow::read(item.get_how().map_err(|_| VfsError::Protocol("unknown entry kind".into()))?),
            dirty: item.get_dirty(),
            others: item.get_others(),
        });
    }
    Ok(out)
}


/// Стан щойно відкритого документа: те, що визначає об'єкт, текст і знімок.
pub struct Opened {
    pub replica: u16,
    pub buffer_id: u64,
    /// Розмір файла в мить відкриття (PT-5.8).
    pub size: u64,
    /// Позиція у файлі з `filepos` Opsbox (PT-5.11); `None` — її нема.
    pub pos: Option<mc_textfile::FilePos>,
    /// Текст відкриття — основа реплік; поверх нього — `ops`.
    pub text: String,
    pub ops: Vec<text::Operation>,
    pub state: ReplicaState,
}

/// Подія документа для репліки.
pub enum Event {
    /// Правки інших реплік.
    Ops(Vec<text::Operation>),
    /// Знімок після повторного підключення: стан, правки, яких копія ще не
    /// бачила, і версія основної копії (свої правки, яких у ній нема,
    /// треба дослати).
    Snapshot { state: ReplicaState, ops: Vec<text::Operation>, version: clock::Global },
    /// Стан змінився (запис, Save As, формат, нечитна зміна на диску).
    State(ReplicaState),
    /// Репліки на новому з'єднанні вже нема: екран лишає буфер без
    /// документа, як після кінця.
    Gone,
}

/// Постачальник дзеркала документа (SPEC transitions TS-13.1): буфер
/// вікна. Кличеться лише з майбутнього, не з синхронного тіла `rebind`.
pub trait DocSource {
    /// Версія буфера; `None` — буфера вже нема.
    fn version(&self) -> Option<clock::Global>;
    /// Правки буфера, яких версія `seen` не бачила.
    fn unsent(&self, seen: &clock::Global) -> Vec<text::Operation>;
}

/// Ворота дзеркала документа (TS-13.1): відчиняє пара «знімок + відповідь
/// `attach`»; до того події стоять у черзі, а правки вікна не йдуть.
enum Gate {
    Open,
    Closed(Box<Waiting>),
}

/// Що зачинені ворота вже отримали.
#[derive(Default)]
struct Waiting {
    snapshot: Option<Event>,
    attached: Option<Document>,
    queue: Vec<Event>,
}

impl Gate {
    fn closed() -> Self {
        Gate::Closed(Box::default())
    }
}

fn read_breaks(wire: WireLineBreaks) -> LineBreaks {
    match wire {
        WireLineBreaks::Unix => LineBreaks::Unix,
        WireLineBreaks::Windows => LineBreaks::Windows,
        WireLineBreaks::Mac => LineBreaks::Mac,
    }
}

fn read_state(input: mc_proto::opsbox_capnp::replica_state::Reader<'_>) -> capnp::Result<ReplicaState> {
    let charset = convert::text(input.get_charset()?)?;
    let unreadable = convert::text(input.get_unreadable()?)?;
    Ok(ReplicaState {
        path: convert::read_doc_place(input.get_path()?)?,
        writable: input.get_writable(),
        unreadable: (!unreadable.is_empty()).then_some(unreadable),
        line_breaks: read_breaks(input.get_line_breaks()?),
        charset: (!charset.is_empty()).then_some(charset),
        saved: textops::read_version(input.get_saved()?),
        mtime: input.get_mtime(),
        shared: input.get_shared(),
    })
}

/// Дзеркало репліки в сесії (EN-9.4, правило дзеркал §0.4): пункт списку,
/// номер репліки, місце, поточний об'єкт протоколу й канал подій, що
/// переживає з'єднання. На новому з'єднанні підключається само за пунктом
/// (SPEC transitions TS-13.1): версію й невідіслані правки дає постачальник —
/// буфер вікна. Закриття пункту — явне (`close`), а `Drop` лише від'єднує.
#[derive(Clone)]
pub struct DocMirror(Rc<DocInner>);

pub(crate) struct DocInner {
    /// Пункт списку сесії (bigjob screen-cache EK-1.2).
    entry: u64,
    replica: u16,
    path: RefCell<mc_vfs::DocPlace>,
    document: RefCell<Document>,
    events: mpsc::UnboundedSender<Event>,
    session: crate::Session,
    gate: RefCell<Gate>,
    source: RefCell<Option<Rc<dyn DocSource>>>,
    /// Підключення спроби, що чекає постачальника (`rebind` між відкриттям
    /// і буфером).
    wanted: std::cell::Cell<Option<u64>>,
    /// Мітки кроків правок, які можуть опинитись серед невідісланих
    /// (PT-5.2, DJ-2.1): мітку кладе кожна правка, а з нею — номер, під яким
    /// її покладено. Прибирає мітку підтвердження Opsbox (`confirm`).
    tags: RefCell<std::collections::HashMap<clock::Lamport, (u32, u64)>>,
    /// Номер останньої покладеної мітки.
    tag_seq: std::cell::Cell<u64>,
    /// Покоління об'єкта документа: нове на кожному відкритті воріт.
    generation: std::cell::Cell<u64>,
}

/// Мітки, покладені до виклику на об'єкті документа: успішна відповідь
/// виклику їх підтверджує (`DocMirror::confirm`).
struct TagMark {
    mirror: std::rc::Weak<DocInner>,
    generation: u64,
    seq: u64,
}

impl TagMark {
    /// Виклик на тому самому об'єкті документа повернувся (не збій зв'язку):
    /// Opsbox виконує його після правок, відісланих раніше тим самим
    /// об'єктом (E-order, а за потоком `edit` — і виконання), тож ці правки в
    /// нього є.
    fn confirm<T>(self, result: &VfsResult<T>) {
        if matches!(result, Err(VfsError::Lost(_))) {
            return;
        }
        let Some(mirror) = self.mirror.upgrade() else { return };
        if mirror.generation.get() == self.generation {
            mirror.tags.borrow_mut().retain(|_, (_, seq)| *seq > self.seq);
        }
    }
}

/// Дія документа, яку робить Opsbox, а з'єднання нема (DJ-3.5): людина
/// бачить це одразу, нічого не стоїть у черзі.
pub const NO_CONNECTION: &str = "No connection to Opsbox";

fn no_connection() -> VfsError {
    VfsError::Lost(NO_CONNECTION.into())
}

/// Відмітка часу правки — ключ її мітки кроку.
fn op_timestamp(op: &text::Operation) -> clock::Lamport {
    match op {
        text::Operation::Edit(edit) => edit.timestamp,
        text::Operation::Undo(undo) => undo.timestamp,
    }
}

/// Undo чи Redo, виконане Opsbox: правки для буфера й місце курсора.
pub struct Undone {
    pub ops: Vec<text::Operation>,
    pub cursor: usize,
}

impl DocMirror {
    pub(crate) fn new(entry: u64, replica: u16, path: mc_vfs::DocPlace, document: Document, events: mpsc::UnboundedSender<Event>, session: crate::Session) -> Self {
        Self(Rc::new(DocInner {
            entry,
            replica,
            path: RefCell::new(path),
            document: RefCell::new(document),
            events,
            session,
            gate: RefCell::new(Gate::Open),
            source: RefCell::new(None),
            wanted: std::cell::Cell::new(None),
            tags: RefCell::default(),
            tag_seq: std::cell::Cell::new(0),
            generation: std::cell::Cell::new(0),
        }))
    }

    pub(crate) fn downgrade(&self) -> std::rc::Weak<DocInner> {
        Rc::downgrade(&self.0)
    }

    pub(crate) fn upgrade(weak: &std::rc::Weak<DocInner>) -> Option<Self> {
        weak.upgrade().map(Self)
    }

    pub fn replica(&self) -> u16 {
        self.0.replica
    }

    /// Пункт списку сесії.
    pub(crate) fn entry(&self) -> u64 {
        self.0.entry
    }

    /// Місце документа.
    pub fn path(&self) -> mc_vfs::DocPlace {
        self.0.path.borrow().clone()
    }

    /// Нове місце: Save As власника, що завершився.
    pub fn set_path(&self, path: mc_vfs::DocPlace) {
        *self.0.path.borrow_mut() = path;
    }

    pub(crate) fn document(&self) -> Document {
        self.0.document.borrow().clone()
    }

    /// Постачальник — буфер вікна (ставить власник, коли буфер є). Підключення,
    /// що чекало його, — зараз.
    pub fn set_source(&self, source: Rc<dyn DocSource>) {
        *self.0.source.borrow_mut() = Some(source);
        if let Some(attempt) = self.0.wanted.take()
            && self.0.session.still(attempt)
        {
            self.0.session.spawner().spawn(self.reconnect(attempt));
        }
    }

    /// З'єднання нема чи повернення йде: ворота зачинено.
    pub(crate) fn connecting(&self) {
        *self.0.gate.borrow_mut() = Gate::closed();
    }

    /// Підключитися на з'єднанні спроби `attempt`: версія — від
    /// постачальника, знімок — подією; ворота відчинить пара «знімок +
    /// відповідь».
    pub(crate) fn reconnect(&self, attempt: u64) -> futures::future::LocalBoxFuture<'static, ()> {
        let this = self.clone();
        Box::pin(async move {
            let source = this.0.source.borrow().clone();
            let Some(source) = source else {
                this.0.wanted.set(Some(attempt));
                return;
            };
            let Some(version) = source.version() else { return };
            let listener: document_listener::Client = capnp_rpc::new_client(MirrorListener(this.downgrade()));
            let attached = this.0.session.link_host().documents().attach_with(this.0.entry, &version, listener);
            match attached.await {
                Ok(document) if this.0.session.still(attempt) => {
                    if let Gate::Closed(waiting) = &mut *this.0.gate.borrow_mut() {
                        waiting.attached = Some(document);
                    }
                    this.try_open();
                }
                Ok(_) => {}
                // Відмова старої спроби — уже не про цей документ (AO-1.4,
                // R-478): новіша спроба скаже своє.
                Err(VfsError::NotFound) if this.0.session.still(attempt) => this.0.events.deliver(Event::Gone),
                Err(VfsError::NotFound) => {}
                // Збій зв'язку — наступне з'єднання спробує знову (CE-1.2).
                Err(VfsError::Lost(_)) => {}
                Err(err) => log::warn!("document: {err}"),
            }
        })
    }

    /// Подія документа на новому з'єднанні: до воріт — у чергу.
    fn incoming(&self, event: Event) {
        {
            let mut gate = self.0.gate.borrow_mut();
            match &mut *gate {
                Gate::Open => {}
                Gate::Closed(waiting) => {
                    match event {
                        Event::Snapshot { .. } => waiting.snapshot = Some(event),
                        other => waiting.queue.push(other),
                    }
                    drop(gate);
                    self.try_open();
                    return;
                }
            }
        }
        self.0.events.deliver(event);
    }

    /// Знімок і відповідь `attach` є: один синхронний крок — невідіслане
    /// від версії знімка новим клієнтом, знімок і черга вікну, ворота
    /// відчинено. Постачальник кличеться без позики воріт.
    fn try_open(&self) {
        let ready = matches!(&*self.0.gate.borrow(), Gate::Closed(waiting) if waiting.snapshot.is_some() && waiting.attached.is_some());
        if !ready {
            return;
        }
        let Gate::Closed(waiting) = std::mem::replace(&mut *self.0.gate.borrow_mut(), Gate::Open) else {
            return;
        };
        let Waiting { snapshot: Some(snapshot), attached: Some(document), queue } = *waiting else {
            return;
        };
        *self.0.document.borrow_mut() = document.clone();
        self.0.generation.set(self.0.generation.get() + 1);
        let source = self.0.source.borrow().clone();
        if let (Event::Snapshot { version, .. }, Some(source)) = (&snapshot, source) {
            let unsent = source.unsent(version);
            // Правки поза невідісланим Opsbox має: їхні мітки — геть. Мітки
            // досланих лишаються, доки їх не підтвердить Opsbox (PT-5.2).
            let mut tags = self.0.tags.borrow_mut();
            let stamps: std::collections::HashSet<clock::Lamport> = unsent.iter().map(op_timestamp).collect();
            tags.retain(|stamp, _| stamps.contains(stamp));
            if !unsent.is_empty() {
                let steps: Vec<u32> = unsent
                    .iter()
                    .map(|op| {
                        let stamp = op_timestamp(op);
                        tags.get(&stamp).map(|(step, _)| *step).unwrap_or_else(|| {
                            // Помилка дзеркала, а не крок, що зливається:
                            // правка стає своїм кроком.
                            log::error!("document: unsent edit {stamp:?} without a step tag");
                            stamp.value
                        })
                    })
                    .collect();
                drop(tags);
                self.0.session.spawner().spawn(Box::pin(document.edit(&unsent, &steps)));
            }
        }
        self.0.events.deliver(snapshot);
        for event in queue {
            self.0.events.deliver(event);
        }
    }

    /// Ворота відчинено: дії Opsbox доступні.
    pub fn is_open(&self) -> bool {
        matches!(&*self.0.gate.borrow(), Gate::Open)
    }

    /// Свої правки з міткою кроку `step` — в Opsbox, поки ворота відчинено;
    /// до воріт вони лишаються невідісланими й ідуть на відкритті
    /// (постачальник). Мітку дзеркало пам'ятає завжди (PT-5.2): правка, що
    /// пішла в з'єднання, яке вже мертве, теж опиниться серед невідісланих.
    pub fn edit(&self, ops: &[text::Operation], step: u32) -> crate::Reply<()> {
        {
            let mut tags = self.0.tags.borrow_mut();
            for op in ops {
                let seq = self.0.tag_seq.get() + 1;
                self.0.tag_seq.set(seq);
                tags.insert(op_timestamp(op), (step, seq));
            }
        }
        match &*self.0.gate.borrow() {
            Gate::Open => self.document().edit(ops, &vec![step; ops.len()]),
            Gate::Closed(_) => crate::Reply::ready(()),
        }
    }

    /// Мітки, покладені досі, на поточному об'єкті документа.
    fn tag_mark(&self) -> TagMark {
        TagMark { mirror: self.downgrade(), generation: self.0.generation.get(), seq: self.0.tag_seq.get() }
    }

    /// Undo (Redo — `redo`) історії документа (DJ-3.2). Тим самим об'єктом,
    /// що й правки, — після них (DJ-3.4). Ворота зачинено — одразу відмова
    /// (DJ-3.5); `Ok(None)` — скасовувати нічого, і так само, коли з'єднання
    /// впало посеред виклику: зробив Opsbox Undo — правки прийдуть після
    /// повторного підключення (DJ-3.7).
    pub fn undo(&self, redo: bool) -> crate::Reply<VfsResult<Option<Undone>>> {
        if !self.is_open() {
            return crate::Reply::ready(Err(no_connection()));
        }
        let mark = self.tag_mark();
        self.document().undo(redo).map(move |undone| {
            mark.confirm(&undone);
            match undone {
                Err(VfsError::Lost(_)) => Ok(None),
                other => other,
            }
        })
    }

    /// Запис: ворота зачинено — одразу відмова (DJ-3.6).
    pub fn save(&self, options: &SaveOptions) -> crate::Reply<VfsResult<Saved>> {
        if !self.is_open() {
            return crate::Reply::ready(Err(no_connection()));
        }
        let mark = self.tag_mark();
        self.document().save(options).map(move |saved| {
            mark.confirm(&saved);
            saved
        })
    }

    /// Save As: запис, що влився в інший документ, віддає дзеркало репліки
    /// пункту в ньому (PT-5.12).
    pub fn save_as(&self, path: &VfsPath, line_breaks: u8, options: &SaveOptions) -> crate::Reply<VfsResult<Saved>> {
        if !self.is_open() {
            return crate::Reply::ready(Err(no_connection()));
        }
        let mark = self.tag_mark();
        let (session, entry) = (self.0.session.clone(), self.0.entry);
        self.document().save_as(path, line_breaks, options).map(move |saved| {
            mark.confirm(&saved);
            match saved {
                Ok(Saved::Joined(Joined { opening: Some(opening), dropped, .. })) => Ok(Saved::Joined(Joined { opening: None, mirror: Some(Box::new(session.mirror_of(entry, *opening))), dropped })),
                other => other,
            }
        })
    }

    /// Кодова сторінка: ворота зачинено — відмова, сторінка не міняється.
    pub fn set_charset(&self, name: &str) -> VfsResult<crate::Reply<VfsResult<()>>> {
        if !self.is_open() {
            return Err(no_connection());
        }
        Ok(self.document().set_charset(name))
    }

    pub fn set_line_breaks(&self, line_breaks: u8) -> VfsResult<crate::Reply<()>> {
        if !self.is_open() {
            return Err(no_connection());
        }
        Ok(self.document().set_line_breaks(line_breaks))
    }

}

/// Приймач документа дзеркала на новому з'єднанні: події — через ворота.
struct MirrorListener(std::rc::Weak<DocInner>);

impl MirrorListener {
    fn deliver(&self, event: Event) {
        if let Some(mirror) = DocMirror::upgrade(&self.0) {
            mirror.incoming(event);
        }
    }
}

impl document_listener::Server for MirrorListener {
    async fn ops(self: capnp::capability::Rc<Self>, params: document_listener::OpsParams) -> Result<(), capnp::Error> {
        self.deliver(Event::Ops(textops::read_ops(params.get()?.get_ops()?)?));
        Ok(())
    }

    async fn snapshot(self: capnp::capability::Rc<Self>, params: document_listener::SnapshotParams, _: document_listener::SnapshotResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.deliver(Event::Snapshot { state: read_state(params.get_state()?)?, ops: textops::read_ops(params.get_ops()?)?, version: textops::read_version(params.get_version()?) });
        Ok(())
    }

    async fn state(self: capnp::capability::Rc<Self>, params: document_listener::StateParams, _: document_listener::StateResults) -> Result<(), capnp::Error> {
        self.deliver(Event::State(read_state(params.get()?.get_state()?)?));
        Ok(())
    }
}

/// Відповідь відкриття репліки (`Entry.open`, `Saved.joined`): стан, об'єкт
/// документа й канал подій.
pub(crate) type Opening = (Opened, Document, mpsc::UnboundedSender<Event>, mpsc::UnboundedReceiver<Event>);

/// Налаштування запису: режим один — на місці (SPEC §45.2).
#[derive(Clone)]
pub struct SaveOptions {
    pub check_modified: bool,
}

/// Що вийшло із запису.
#[derive(Debug)]
pub enum Saved {
    Saved(Written),
    /// Save As у файл, відкритий іншим документом без правок: екран має
    /// стати екраном того документа (SPEC §45.4); репліка пункту в ньому —
    /// у самій відповіді (PT-5.12).
    Joined(Joined),
    Modified,
}

impl Saved {
    /// Пункти сесії, зняті записом (SPEC save-end SE-4.3): Save As перевів
    /// пункт туди, де вже стояв інший пункт сесії. Їхні екрани вікно
    /// закриває.
    pub fn dropped(&self) -> &[u64] {
        match self {
            Saved::Saved(written) => &written.dropped,
            Saved::Joined(joined) => &joined.dropped,
            Saved::Modified => &[],
        }
    }
}

/// Записано: час зміни файла й зняті пункти сесії.
#[derive(Debug)]
pub struct Written {
    pub mtime: i64,
    pub dropped: Vec<u64>,
}

/// Репліка документа, у який уллється Save As (PT-5.12): відповідь запису
/// несе її стан, текст прийшов потоком, знімок — першою подією.
pub struct Joined {
    opening: Option<Box<Opening>>,
    mirror: Option<Box<crate::OpenedDocument>>,
    dropped: Vec<u64>,
}

impl Joined {
    /// Відкритий документ для екрана: дзеркало репліки, стан і канал подій.
    /// `None` — запис ішов не через дзеркало (`Document::save_as`).
    pub fn document(self) -> Option<crate::OpenedDocument> {
        self.mirror.map(|mirror| *mirror)
    }

    /// Репліка без дзеркала (запис через `Document::save_as`: клієнт
    /// з'єднання, тести): стан, об'єкт документа й канал подій.
    pub fn replica(self) -> Option<(Opened, Document, mpsc::UnboundedReceiver<Event>)> {
        self.opening.map(|opening| {
            let (opened, document, _, received) = *opening;
            (opened, document, received)
        })
    }
}

impl std::fmt::Debug for Joined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Joined")
    }
}

#[derive(Clone)]
pub struct Document {
    client: document::Client,
}

/// Документи сесії (SC-9.1).
#[derive(Clone)]
pub struct Documents {
    pub(crate) client: mc_proto::opsbox_capnp::documents::Client,
}

impl Documents {
    /// Пункт для файла `place` (EK-1.3): об'єкт пункту — одразу (на ньому
    /// конвеєром ідуть `open` чи `view`, PT-5.9, PT-5.10), відповідь — номер і
    /// чи був він уже.
    pub fn add(&self, place: &mc_vfs::DocPlace, how: EntryHow) -> crate::Found<Entry, (u64, bool)> {
        let mut request = self.client.add_request();
        convert::write_doc_place(request.get().init_place(), place);
        request.get().set_how(how.wire());
        let (pipeline, reply) = request.ask_with(|reply| {
            let reply = reply.map_err(rpc)?;
            let reply = reply.get().map_err(rpc)?;
            Ok((reply.get_number(), reply.get_existed()))
        });
        crate::Found { object: Entry { client: pipeline.get_entry() }, reply }
    }

    /// Пункт за номером без репліки — для черги звільнень і дій ключа після
    /// переприв'язки (PT-5.13): об'єкт — одразу, конвеєром.
    pub fn entry(&self, number: u64) -> Entry {
        let mut request = self.client.entry_request();
        request.get().set_number(number);
        Entry { client: request.pipe().get_entry() }
    }

    /// Список сесії, у порядку номерів.
    pub fn list(&self) -> crate::Reply<VfsResult<Vec<EntryInfo>>> {
        let request = self.client.list_request();
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            read_entries(reply.get().and_then(|r| r.get_entries()).map_err(rpc)?)
        })
    }

    /// Пункти, незбережене яких пропаде, якщо закрити сесію (EK-4.3).
    pub fn closing(&self) -> crate::Reply<VfsResult<Vec<EntryInfo>>> {
        let request = self.client.closing_request();
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            read_entries(reply.get().and_then(|r| r.get_entries()).map_err(rpc)?)
        })
    }

    /// Репліка пункту на новому з'єднанні (P-5.8): знімок — подією в
    /// наявний канал.
    pub(crate) fn attach_into(&self, entry: u64, version: &clock::Global, events: mpsc::UnboundedSender<Event>) -> crate::Reply<VfsResult<Document>> {
        self.attach_with(entry, version, capnp_rpc::new_client(Listener(events)))
    }

    /// Те саме з приймачем, який дав власник (дзеркало з воротами).
    pub(crate) fn attach_with(&self, entry: u64, version: &clock::Global, listener: document_listener::Client) -> crate::Reply<VfsResult<Document>> {
        let mut request = self.client.attach_request();
        request.get().set_number(entry);
        textops::write_version(request.get().init_version(textops::version_len(version)), version);
        request.get().set_listener(listener);
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |attached| Ok(Document { client: attached.get_document()? }))
        })
    }

    /// Репліка на новому з'єднанні для клієнта з'єднання (Opsbox `ops://`,
    /// тести): об'єкт документа й канал подій, першою в якому — знімок.
    pub fn attach(&self, entry: u64, version: &clock::Global) -> crate::Reply<VfsResult<(Document, mpsc::UnboundedReceiver<Event>)>> {
        let (events, received) = mpsc::unbounded();
        self.attach_into(entry, version, events).map(move |attached| Ok((attached?, received)))
    }
}

/// Відповідь на відкриття: об'єкт, репліка, буфер, розмір файла й позиція.
struct Head {
    document: Document,
    replica: u16,
    buffer_id: u64,
    size: u64,
    pos: Option<mc_textfile::FilePos>,
}

fn read_head(state: mc_proto::opsbox_capnp::document_state::Reader<'_>) -> capnp::Result<Head> {
    Ok(Head {
        document: Document { client: state.get_document()? },
        replica: state.get_replica(),
        buffer_id: state.get_buffer_id(),
        size: state.get_size(),
        pos: state.has_pos().then(|| state.get_pos().and_then(convert::read_file_pos)).transpose()?,
    })
}

/// Відкриття після відповіді: текст основи з потоку й знімок — першою
/// подією приймача.
async fn finish_open(
    head: Head,
    collected: Rc<RefCell<Vec<u8>>>,
    events: mpsc::UnboundedSender<Event>,
    mut received: mpsc::UnboundedReceiver<Event>,
) -> VfsResult<(Opened, Document, mpsc::UnboundedSender<Event>, mpsc::UnboundedReceiver<Event>)> {
    use futures::StreamExt as _;
    let Head { document, replica, buffer_id, size, pos } = head;
    let text = String::from_utf8(std::mem::take(&mut *collected.borrow_mut())).map_err(|_| VfsError::Protocol("document text is not UTF-8".into()))?;
    let Some(Event::Snapshot { state, ops, .. }) = received.next().await else {
        return Err(VfsError::Protocol("the document has no snapshot".into()));
    };
    Ok((Opened { replica, buffer_id, size, pos, text, ops, state }, document, events, received))
}

/// Пункти сесії, зняті записом (`Saved.dropped`).
fn read_dropped(input: saved::Reader<'_>) -> capnp::Result<Vec<u64>> {
    Ok(input.get_dropped()?.iter().collect())
}

fn write_options(mut out: mc_proto::opsbox_capnp::save_options::Builder<'_>, options: &SaveOptions) {
    out.set_check_modified(options.check_modified);
}

/// Відповідь запису; `Joined` — лише в Save As, якому є куди взяти репліку.
fn read_saved(input: saved::Reader<'_>) -> capnp::Result<Saved> {
    Ok(match input.which()? {
        saved::Saved(mtime) => Saved::Saved(Written { mtime, dropped: read_dropped(input)? }),
        saved::Joined(_) => return Err(convert::rpc_failure(VfsError::Protocol("Save joined another document".into()))),
        saved::Modified(_) => Saved::Modified,
    })
}

impl Document {
    /// Свої правки з мітками кроків (по одній на правку) — в Opsbox.
    pub fn edit(&self, ops: &[text::Operation], steps: &[u32]) -> crate::Reply<()> {
        let mut request = self.client.edit_request();
        let mut list = request.get().init_ops(ops.len() as u32);
        for (index, op) in ops.iter().enumerate() {
            let mut out = list.reborrow().get(index as u32);
            textops::write_op(out.reborrow(), op);
            out.set_step(u64::from(steps.get(index).copied().unwrap_or(0)));
        }
        // Обрив — у журнал: правки, яких Opsbox не прийняв, відновить
        // повторне підключення (P-5.8), людині тут нічого вирішувати.
        request.ask(crate::host::fire("document edit"))
    }

    /// Undo чи Redo в Opsbox (DJ-3.2).
    pub fn undo(&self, redo: bool) -> crate::Reply<VfsResult<Option<Undone>>> {
        let mut request = self.client.undo_request();
        request.get().set_redo(redo);
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let reply = reply.get().map_err(rpc)?;
            if !reply.get_done() {
                return Ok(None);
            }
            let ops = textops::read_ops(reply.get_ops().map_err(rpc)?).map_err(rpc)?;
            Ok(Some(Undone { ops, cursor: reply.get_cursor() as usize }))
        })
    }

    pub fn save(&self, options: &SaveOptions) -> crate::Reply<VfsResult<Saved>> {
        let mut request = self.client.save_request();
        write_options(request.get().init_options(), options);
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), read_saved)
        })
    }

    /// «Save As» у `path` з переносами `line_breaks` (0 — як були).
    /// Запис, що влився в документ, відкритий іншим екраном (PT-5.12), несе
    /// репліку того документа: текст — потоком, знімок — першою подією.
    pub fn save_as(&self, path: &VfsPath, line_breaks: u8, options: &SaveOptions) -> crate::Reply<VfsResult<Saved>> {
        let (events, received) = mpsc::unbounded();
        let listener: document_listener::Client = capnp_rpc::new_client(Listener(events.clone()));
        let collected = Rc::new(RefCell::new(Vec::new()));
        let sink: byte_sink::Client = capnp_rpc::new_client(crate::host::Collect(collected.clone()));
        let mut request = self.client.save_as_request();
        convert::write_path(request.get().init_path(), path);
        request.get().set_line_breaks(line_breaks);
        write_options(request.get().init_options(), options);
        request.get().set_listener(listener);
        request.get().set_text(sink);
        let read = request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let joined = crate::host::take(reply.get().and_then(|r| r.get_result()), |saved| match saved.which()? {
                saved::Joined(state) => Ok(Some((read_head(state?)?, read_dropped(saved)?))),
                _ => Ok(None),
            })?;
            match joined {
                Some(joined) => Ok(Err(joined)),
                None => crate::host::take(reply.get().and_then(|r| r.get_result()), read_saved).map(Ok),
            }
        });
        // Запис, що влився: текст документа дочитується з потоку після відповіді.
        read.then(move |read| async move {
            match read? {
                Ok(saved) => Ok(saved),
                Err((head, dropped)) => Ok(Saved::Joined(Joined { opening: Some(Box::new(finish_open(head, collected, events, received).await?)), mirror: None, dropped })),
            }
        })
    }

    /// Сторінка документа: відмова Opsbox (невідома сторінка, байти не
    /// складаються) лишає формат тим самим (R-12).
    pub fn set_charset(&self, name: &str) -> crate::Reply<VfsResult<()>> {
        let mut request = self.client.set_charset_request();
        request.get().set_name(name);
        request.ask(move |reply| {
            let reply = reply.map_err(crate::rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
        })
    }

    pub fn set_line_breaks(&self, line_breaks: u8) -> crate::Reply<()> {
        let mut request = self.client.set_line_breaks_request();
        request.get().set_line_breaks(line_breaks);
        request.ask(crate::host::fire("document"))
    }
}

/// Шлях у байтах — для ключів і повідомлень.
pub fn path_text(path: &VfsPath) -> String {
    match path {
        VfsPath::Local(local) => String::from_utf8_lossy(local.as_os_str().as_bytes()).into_owned(),
        other => other.display(),
    }
}

struct Listener(mpsc::UnboundedSender<Event>);

impl document_listener::Server for Listener {
    async fn ops(self: capnp::capability::Rc<Self>, params: document_listener::OpsParams) -> Result<(), capnp::Error> {
        let ops = textops::read_ops(params.get()?.get_ops()?)?;
        self.0.deliver(Event::Ops(ops));
        Ok(())
    }

    async fn snapshot(
        self: capnp::capability::Rc<Self>,
        params: document_listener::SnapshotParams,
        _: document_listener::SnapshotResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(Event::Snapshot {
            state: read_state(params.get_state()?)?,
            ops: textops::read_ops(params.get_ops()?)?,
            version: textops::read_version(params.get_version()?),
        });
        Ok(())
    }

    async fn state(
        self: capnp::capability::Rc<Self>,
        params: document_listener::StateParams,
        _: document_listener::StateResults,
    ) -> Result<(), capnp::Error> {
        self.0.deliver(Event::State(read_state(params.get()?.get_state()?)?));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broken() -> Document {
        let cap = capnp_rpc::new_broken_cap(capnp::Error::disconnected("gone".into()));
        Document { client: capnp::capability::FromClientHook::new(cap.hook) }
    }

    fn state() -> ReplicaState {
        ReplicaState { path: mc_vfs::DocPlace::Unnamed, writable: true, unreadable: None, line_breaks: LineBreaks::Unix, charset: None, saved: clock::Global::new(), mtime: 0, shared: false }
    }

    fn snapshot() -> Event {
        Event::Snapshot { state: state(), ops: Vec::new(), version: clock::Global::new() }
    }

    struct Nothing;

    impl DocSource for Nothing {
        fn version(&self) -> Option<clock::Global> {
            Some(clock::Global::new())
        }
        fn unsent(&self, _: &clock::Global) -> Vec<text::Operation> {
            Vec::new()
        }
    }

    fn kinds(events: &mut mpsc::UnboundedReceiver<Event>) -> Vec<&'static str> {
        let mut out = Vec::new();
        while let Ok(event) = events.try_recv() {
            out.push(match event {
                Event::Ops(_) => "ops",
                Event::Snapshot { .. } => "snapshot",
                Event::State(_) => "state",
                Event::Gone => "gone",
            });
        }
        out
    }

    fn mirror() -> (DocMirror, mpsc::UnboundedReceiver<Event>) {
        let (events, received) = mpsc::unbounded();
        let mirror = DocMirror::new(1, 8, mc_vfs::DocPlace::Unnamed, broken(), events, crate::Session::new());
        mirror.set_source(Rc::new(Nothing));
        mirror.connecting();
        (mirror, received)
    }

    fn attached(mirror: &DocMirror) {
        if let Gate::Closed(waiting) = &mut *mirror.0.gate.borrow_mut() {
            waiting.attached = Some(broken());
        }
        mirror.try_open();
    }

    /// SPEC transitions TS-13.1: знімок і відповідь `attach` у будь-якому
    /// порядку відчиняють ворота однаково; `State` після знімка не обганяє
    /// знімок — вікно бачить знімок першим.
    #[test]
    fn ворота_відчиняє_пара_в_будь_якому_порядку() {
        let (first, mut seen) = mirror();
        first.incoming(snapshot());
        first.incoming(Event::State(state()));
        assert!(kinds(&mut seen).is_empty(), "до воріт — нічого");
        attached(&first);
        assert_eq!(kinds(&mut seen), ["snapshot", "state"]);

        let (second, mut seen) = mirror();
        attached(&second);
        second.incoming(Event::State(state()));
        assert!(kinds(&mut seen).is_empty(), "відповідь без знімка — ворота зачинені");
        second.incoming(snapshot());
        assert_eq!(kinds(&mut seen), ["snapshot", "state"]);
        second.incoming(Event::Ops(Vec::new()));
        assert_eq!(kinds(&mut seen), ["ops"], "відчинені — напряму");
    }
}
