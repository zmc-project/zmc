//! Документи редактора (P-6.3). Основна копія кожного відкритого файла — тут:
//! буфер крейта `text` (репліка 0). Кожне відкриття в Pult — окрема репліка
//! з власним номером; її правки приходять операціями, застосовуються до
//! основної копії й розсилаються іншим реплікам того самого файла. Запис на
//! диск — тут же, з основної копії. Історію Undo й чернетку веде журнал
//! документа (`journal`, bigjob doc-journal): кожна правка — на диск одразу,
//! чернетка мусить пережити падіння саме тоді, коли Pult відключений (PRD §11).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;

use uuid::Uuid;

use clock::{Global, ReplicaId};
use mc_proto::opsbox_capnp::{EntryHow, document, document_listener, entry, saved};
use mc_proto::{convert, textops};
use mc_textfile::{Charset, Decoded, LineEnding, Reading, TextFormat};
use mc_vfs::{DocPlace, VfsError, VfsPath};
use text::{BufferId, Operation};

use crate::journal::{self, Change, Journal};
use crate::server::spawn_local;
use crate::slot::Slot;
use crate::vfs_calls::{blocking, put};

/// Перший номер репліки Pult (`ReplicaId::FIRST_COLLAB_ID`): менші Zed бере
/// для своїх потреб.
const FIRST_REPLICA: u16 = 8;

use mc_vfs::Stamp;

/// Відбиток файла на хості (TS-7.1): час зміни з наносекундами, де
/// провайдер їх дає, і розмір; `None` — файла нема. Чужа зміна на `ops://` в
/// ту саму секунду, що й наш запис, теж помітна.
fn stamp_of(path: &VfsPath) -> Option<Stamp> {
    mc_vfs::block_on(mc_vfs::metadata(path, true)).ok().map(|meta| Stamp::of(&meta))
}

/// Місце документа (SPEC one-path OP-3.4): файл і чи дає він запис. Поля
/// приватні в модулі, а створює місце лише `probe`: ознаку запису
/// пораховано для того самого шляху, тож відкриття, Save As і відщеплення
/// не розійдуться (FL-4.1).
mod place {
    use mc_vfs::DocPlace;

    #[derive(Clone)]
    pub struct Place {
        /// Файл документа чи документ без імені (`edit_cmd_new`, TS-9.1).
        path: DocPlace,
        /// Місце дає запис (SPEC §45.4); невідомо (SFTP) — так.
        writable: bool,
    }

    impl Place {
        /// Місце `path`. Блокує (право на сервері питається мережею) —
        /// лише в пулі, `blocking`. Документ без імені пишеться в Save As.
        pub fn probe(path: DocPlace) -> Self {
            let writable = match &path {
                DocPlace::Path(path) => mc_vfs::block_on(mc_vfs::writable(path)) != mc_vfs::Writable::No,
                DocPlace::Unnamed => true,
            };
            Self { path, writable }
        }

        /// Місце документа з чернетки (DJ-4.2): сервера не питаємо, запис
        /// перевірить F2.
        pub fn assumed(path: DocPlace) -> Self {
            Self { path, writable: true }
        }

        pub fn path(&self) -> &DocPlace {
            &self.path
        }

        pub fn writable(&self) -> bool {
            self.writable
        }
    }
}

use place::Place;

pub struct Doc {
    place: Place,
    buffer: text::Buffer,
    /// Сторінка й переноси файла: як текст пишеться (`encode`).
    format: TextFormat,
    /// Файл, яким його прочитано чи записано; `None` — файла нема.
    stamp: Option<Stamp>,
    /// Зміна на диску з цим відбитком не читається текстом (OP-3.2), і
    /// чому: про неї вже сказано, повторні події стеження її не
    /// перечитують, а репліка, що підключається, дізнається зі знімка
    /// (OP-3.8).
    unreadable: Option<(Stamp, String)>,
    /// Версія буфера, на якій текст востаннє збігся з файлом (DJ-1.7): запис,
    /// перечитування, Undo до позиції збереження.
    saved: Global,
    /// Текст файла, яким його востаннє прочитано чи записано: основа, щоб
    /// звести зміну диска (агент, інша програма) зі зміненим буфером
    /// (bigjob claude-code-acp DR-125).
    disk: String,
    /// Історія Undo й чернетка (DJ-1).
    journal: Journal,
    /// Репліки Pult, що підключені зараз: їм ідуть правки інших.
    /// Приймачі реплік (SC-5.1): у кожної репліки свій слот.
    listeners: BTreeMap<u16, Rc<Slot<document_listener::Client>>>,
    /// Лічильник буфера (bigjob screen-cache EK-1.4): у скількох пунктах
    /// списків сесій він стоїть. Нуль — буфер закривається (EK-1.5).
    lists: u32,
    next_replica: u16,
    /// Стеження за файлом (P-6.3): незмінена копія перечитується.
    watch: Option<crate::watch::Guard>,
    /// Закріплення того, на чому стоїть файл (PT-6.22): архів, сервер, хост
    /// `ops://`. Для розділу документа Markdown — ще й його документ (bigjob
    /// entities EN-1.4): знімок, з яким пишеться розділ, не звільняється LRU
    /// й Free VFSs now, поки репліка відкрита. Тримає ключ, а не версію:
    /// запис розділу відбудовує знімок.
    hold: Option<mc_vfs::Hold>,
    /// Документ закрито (лічильник дійшов до нуля, EK-1.5): репліки до нього
    /// вже не підключаються.
    closed: bool,
    /// Черга запису (PT-5.3).
    writes: Rc<WriteQueue>,
}

/// Черга запису документа (PT-5.3): `save`, `saveAs`, `setCharset` і
/// `setLineBreaks` одного документа, спільного для реплік усіх сесій, — по
/// одному в порядку надходження. `edit` і `undo` її не чекають.
#[derive(Default)]
struct WriteQueue(RefCell<WriteState>);

#[derive(Default)]
struct WriteState {
    /// Хід зайнято.
    busy: bool,
    /// Виклики, що чекають ходу, у порядку надходження.
    waiting: std::collections::VecDeque<futures::channel::oneshot::Sender<()>>,
}

impl WriteQueue {
    /// Хід: настає, коли скінчились усі, хто прийшов раніше.
    async fn turn(self: Rc<Self>) -> WriteTurn {
        let waiting = {
            let mut state = self.0.borrow_mut();
            if state.busy {
                let (sender, receiver) = futures::channel::oneshot::channel();
                state.waiting.push_back(sender);
                Some(receiver)
            } else {
                state.busy = true;
                None
            }
        };
        let Some(receiver) = waiting else { return WriteTurn(self) };
        let mut waiting = Waiting { queue: Some(self), receiver };
        let _ = (&mut waiting.receiver).await;
        WriteTurn(waiting.queue.take().expect("черга чекання"))
    }

    /// Хід скінчився: наступному, хто ще чекає; нікого — черга вільна.
    fn pass(&self) {
        let mut state = self.0.borrow_mut();
        while let Some(next) = state.waiting.pop_front() {
            if next.send(()).is_ok() {
                return;
            }
        }
        state.busy = false;
    }
}

/// Хід у черзі запису: кінець (`Drop`) віддає його наступному.
struct WriteTurn(Rc<WriteQueue>);

impl Drop for WriteTurn {
    fn drop(&mut self) {
        self.0.pass();
    }
}

/// Виклик, що чекає ходу. Кинутий до ходу — у черзі його пропустять;
/// кинутий, коли хід йому вже віддано, — віддає хід далі.
struct Waiting {
    queue: Option<Rc<WriteQueue>>,
    receiver: futures::channel::oneshot::Receiver<()>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let Some(queue) = self.queue.take() else { return };
        self.receiver.close();
        if let Ok(Some(())) = self.receiver.try_recv() {
            queue.pass();
        }
    }
}

/// Що репліки бачать у стані документа (`write_state`): змінилось — нова
/// подія `state`.
#[derive(PartialEq)]
struct Published {
    path: DocPlace,
    writable: bool,
    unreadable: Option<String>,
    breaks: mc_proto::opsbox_capnp::LineBreaks,
    charset: String,
    saved: Global,
    mtime: i64,
    shared: bool,
}

impl Doc {
    fn dirty(&self) -> bool {
        self.journal.dirty()
    }

    fn published(&self) -> Published {
        Published {
            path: self.path().clone(),
            writable: self.place.writable(),
            unreadable: self.unreadable.as_ref().map(|(_, reason)| reason.clone()),
            breaks: wire_breaks(&self.format),
            charset: charset_name(&self.format),
            saved: self.saved.clone(),
            mtime: self.stamp.map_or(0, |stamp| stamp.mtime),
            shared: self.lists > 1,
        }
    }

    /// Зміна стану документа (SO-6.2): формат, місце, відбиток, позиція
    /// збереження, нечитність, спільність — і одна публікація наприкінці,
    /// якщо репліки побачать інше.
    fn update<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        let before = self.published();
        let result = change(self);
        if self.published() != before {
            self.publish_state();
        }
        result
    }

    /// Операція Pult з міткою кроку `tag`: до основної копії, зміни — у
    /// журнал (DJ-1.4). Місце зміни — `new.start`: зміни пачки відсортовані,
    /// і в цьому місці попередні зміни пачки вже застосовані.
    fn apply_edit(&mut self, op: Operation, tag: journal::Tag) {
        let before = self.buffer.snapshot().clone();
        let version = self.buffer.version();
        self.buffer.apply_ops([op]);
        let changes: Vec<Change> = self
            .buffer
            .edits_since::<usize>(&version)
            .map(|edit| Change {
                at: edit.new.start,
                old: before.text_for_range(edit.old).collect(),
                new: self.buffer.text_for_range(edit.new).collect(),
            })
            .collect();
        let buffer = &self.buffer;
        self.journal.edited(changes, tag, buffer.len(), || buffer.text());
    }

    /// Undo чи Redo історії (DJ-1.6): правки від імені Opsbox і місце
    /// курсора; `None` — нічого. Повернулись на позицію збереження —
    /// `saved` на поточну версію (DJ-1.7), і всім новий стан.
    fn undo(&mut self, redo: bool) -> Option<(Vec<Operation>, usize)> {
        let buffer = &self.buffer;
        let replay = if redo { self.journal.redo(buffer.len(), || buffer.text()) } else { self.journal.undo(buffer.len(), || buffer.text()) }?;
        let ops = replay.edits.iter().map(|change| self.buffer.edit([(change.at..change.at + change.old.len(), change.new.as_str())])).collect();
        self.update(|doc| {
            if !doc.journal.dirty() {
                doc.saved = doc.buffer.version();
            }
        });
        Some((ops, replay.cursor))
    }

    fn path(&self) -> &DocPlace {
        self.place.path()
    }

    /// Нове місце документа (відкриття, Save As, відщеплення); стан
    /// реплікам — `update` (OP-3.4, EN-9.1).
    fn set_place(&mut self, place: Place) {
        self.place = place;
    }

    /// Стан репліки `replica` — одна структура (bigjob entities EN-9.1):
    /// місце, запис, нечитна зміна на диску, формат, збережена версія, час
    /// зміни й чи стоїть буфер ще в інших пунктах (EK-2.1).
    fn write_state(&self, mut out: mc_proto::opsbox_capnp::replica_state::Builder<'_>, replica: u16) {
        convert::write_doc_place(out.reborrow().init_path(), self.path());
        out.set_writable(self.place.writable());
        out.set_unreadable(self.unreadable.as_ref().map_or("", |(_, reason)| reason.as_str()));
        out.set_line_breaks(wire_breaks(&self.format));
        out.set_charset(&charset_name(&self.format));
        textops::write_version(out.reborrow().init_saved(textops::version_len(&self.saved)), &self.saved);
        out.set_mtime(self.stamp.map_or(0, |stamp| stamp.mtime));
        let _ = replica;
        out.set_shared(self.lists > 1);
    }

    /// Стан змінився — усім реплікам подією `state`.
    fn publish_state(&self) {
        self.publish_state_except(None);
    }

    /// Те саме, крім репліки `except`: вона щойно отримала стан знімком.
    fn publish_state_except(&self, except: Option<u16>) {
        for (replica, slot) in &self.listeners {
            if Some(*replica) == except {
                continue;
            }
            slot.call(|listener| {
                let mut request = listener.state_request();
                self.write_state(request.get().init_state(), *replica);
                request.send().promise
            });
        }
    }

    /// Текст файла, що змінився на диску (OP-3.3): лише `Decoded`, тож
    /// знаки заміни сюди не потраплять. Незмінений буфер бере текст і стає
    /// збереженим; змінений людиною — зміну диска зводимо трьома сторонами.
    /// Не зводиться (ті самі рядки) — буфер не чіпаємо, запис спитає
    /// «modified in the meantime». Повертає правку для реплік.
    fn set_text(&mut self, decoded: Decoded, stamp: Stamp) -> Option<Operation> {
        let (text, _) = decoded.into_parts();
        let old = self.buffer.text();
        let mut op = None;
        let dirty = self.dirty();
        if dirty {
            let edits = mc_diff::merge3(&self.disk, &old, &text)?;
            if !edits.is_empty() {
                op = Some(self.buffer.edit(edits));
            }
        } else {
            if old != text {
                let (range, new) = middle(&old, &text);
                op = Some(self.buffer.edit([(range, new)]));
            }
            self.saved = self.buffer.version();
        }
        self.stamp = Some(stamp);
        self.forget_unreadable();
        self.disk = text;
        // Перечитування починає історію заново (DJ-1.8).
        let buffer = &self.buffer;
        self.journal.reloaded(Some(stamp), dirty, || buffer.text());
        op
    }

    /// Файл на диску знову читається текстом документа (перечитано чи
    /// записано): причини більше нема.
    fn forget_unreadable(&mut self) {
        self.unreadable = None;
    }

    /// Новий формат документа (сторінка, переноси): формат пише Opsbox, а
    /// репліки показують його й кодують ним блок (archReview261011 §9.6);
    /// стан реплікам — `update`.
    fn set_format(&mut self, format: TextFormat) {
        self.journal.formatted(journal_format(&format));
        self.format = format;
    }

    /// Розіслати іншим реплікам.
    fn broadcast(&self, from: u16, ops: &[Operation]) {
        for (replica, slot) in &self.listeners {
            if *replica == from {
                continue;
            }
            slot.call(|listener| {
                let mut request = listener.ops_request();
                textops::write_ops(request.get().init_ops(ops.len() as u32), ops);
                request.send()
            });
        }
    }
}

/// Переноси формату — як їх несе протокол.
fn wire_breaks(format: &TextFormat) -> mc_proto::opsbox_capnp::LineBreaks {
    match (format.cr_breaks, format.line_ending) {
        (true, _) => mc_proto::opsbox_capnp::LineBreaks::Mac,
        (false, LineEnding::Windows) => mc_proto::opsbox_capnp::LineBreaks::Windows,
        (false, LineEnding::Unix) => mc_proto::opsbox_capnp::LineBreaks::Unix,
    }
}

/// Формат для журналу: сторінка й переноси, як `with_line_breaks`.
fn journal_format(format: &TextFormat) -> journal::Format {
    let breaks = match (format.cr_breaks, format.line_ending) {
        (true, _) => 3,
        (false, LineEnding::Windows) => 2,
        (false, LineEnding::Unix) => 1,
    };
    journal::Format { charset: charset_name(format), breaks }
}

/// Дії з файлом чернетки — у черзі чернеток (`draft_io`).
fn draft_sink() -> journal::DiskSink {
    Rc::new(|disk: journal::Disk| spawn_local(draft_io(move || disk.run())))
}

/// Сторінка формату — як її несе протокол: "" — UTF-8.
fn charset_name(format: &TextFormat) -> String {
    format.charset.as_ref().map_or(String::new(), |c| c.name.clone())
}

/// Знімок для репліки — першою подією приймача (EN-9.1, правило дзеркал
/// §0.4, п. 4): стан, правки, яких копія Pult ще не бачила, і версія
/// основної копії. Ставиться разом із приймачем (`Slot::attach`).
struct Snapshot<'a> {
    doc: &'a Doc,
    ops: &'a [Operation],
    replica: u16,
}

impl crate::slot::Current<document_listener::Client> for Snapshot<'_> {
    fn current(&self, slot: &Slot<document_listener::Client>) {
        slot.call(|listener| {
            let mut request = listener.snapshot_request();
            self.doc.write_state(request.get().init_state(), self.replica);
            textops::write_ops(request.get().init_ops(self.ops.len() as u32), self.ops);
            let version = self.doc.buffer.version();
            textops::write_version(request.get().init_version(textops::version_len(&version)), &version);
            request.send().promise
        });
    }
}

/// Відкриті документи Opsbox — спільні для всіх його сесій, з будь-якими
/// валізами (P-11.2).
#[derive(Default)]
pub struct Docs {
    open: HashMap<VfsPath, Rc<RefCell<Doc>>>,
    /// Усі відкриті документи, і без імені теж (DJ-4.4).
    all: Vec<Rc<RefCell<Doc>>>,
    /// Чернетки старту вже відкрито (DJ-4.2): до того відкриття файла чекає,
    /// щоб не прочитати другий документ на шлях чернетки.
    drafts_ready: bool,
    drafts_waiters: Vec<futures::channel::oneshot::Sender<()>>,
    /// Файли, що саме читаються: друге відкриття того самого шляху чекає
    /// першого, а не читає свою основну копію.
    loading: HashMap<VfsPath, Vec<futures::channel::oneshot::Sender<()>>>,
    next_buffer: u64,
    /// Списки відкритих файлів сесій (bigjob screen-cache EK-1.1) — за
    /// номером сесії: тут, поруч із буферами, тож список і лічильник
    /// міняються в одному потоці.
    lists: HashMap<u64, Rc<RefCell<SessionList>>>,
}

impl Docs {
    /// Документ — у перелік усіх (SO-6.1); у мапу за шляхом — ще й `insert`.
    fn track(&mut self, doc: &Rc<RefCell<Doc>>) {
        self.all.push(doc.clone());
    }

    /// Документ — у переліки: усіх і, з іменем, за шляхом.
    fn insert(&mut self, doc: &Rc<RefCell<Doc>>) {
        if let DocPlace::Path(path) = doc.borrow().path() {
            self.open.insert(path.clone(), doc.clone());
        }
        self.track(doc);
    }

    /// Документ тепер за шляхом `new` (Save As): старий шлях — геть, якщо
    /// він ще його.
    fn rename(&mut self, doc: &Rc<RefCell<Doc>>, old: Option<VfsPath>, new: VfsPath) {
        if let Some(old) = old
            && self.open.get(&old).is_some_and(|open| Rc::ptr_eq(open, doc))
        {
            self.open.remove(&old);
        }
        self.open.insert(new, doc.clone());
    }

    /// Шлях зайнято на час читання чи запису: друге відкриття чекає.
    fn begin_load(docs: &Rc<RefCell<Docs>>, path: &VfsPath) -> Loading {
        docs.borrow_mut().loading.insert(path.clone(), Vec::new());
        Loading { docs: docs.clone(), path: path.clone() }
    }

    fn end_load(&mut self, path: &VfsPath) {
        self.loading.remove(path);
    }

    /// Документ закривається: журнал прибирає чернетку, якщо незбережене
    /// викидається, і документ зникає з переліків.
    fn close(&mut self, doc_rc: &Rc<RefCell<Doc>>, discard: bool) {
        let path = {
            let mut doc = doc_rc.borrow_mut();
            if doc.closed {
                return;
            }
            doc.closed = true;
            doc.journal.closed(discard);
            doc.path().path().cloned()
        };
        if let Some(path) = path
            && self.open.get(&path).is_some_and(|open| Rc::ptr_eq(open, doc_rc))
        {
            self.open.remove(&path);
        }
        self.all.retain(|doc| !Rc::ptr_eq(doc, doc_rc));
    }
}

/// Чернетки старту відкрито.
async fn drafts_ready(docs: &Rc<RefCell<Docs>>) {
    let waiting = {
        let mut docs = docs.borrow_mut();
        (!docs.drafts_ready).then(|| {
            let (sender, receiver) = futures::channel::oneshot::channel();
            docs.drafts_waiters.push(sender);
            receiver
        })
    };
    if let Some(receiver) = waiting {
        let _ = receiver.await;
    }
}

/// Файл читається: зникає — відкриття, що чекали, пробують знову (і тоді,
/// коли читання впало чи його скасовано).
struct Loading {
    docs: Rc<RefCell<Docs>>,
    path: VfsPath,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.docs.borrow_mut().end_load(&self.path);
    }
}

/// Відкриття пункту, що йде (`Entry.open`): друге відкриття того самого
/// пункту, поки йде перше чи поки його репліку тримає вікно, — відмова. Pult
/// шле відкриття конвеєром із додаванням (PT-5.9), ще не знаючи, чи пункт
/// вільний; заміна живої репліки вивела б з документа екран першого
/// відкриття, а Pult другий запит однаково відкидає (codeReview261018 R-03).
struct EntryOpening(Rc<RefCell<Entry>>);

impl EntryOpening {
    fn begin(entry: &Rc<RefCell<Entry>>) -> Result<Self, VfsError> {
        let mut held = entry.borrow_mut();
        let live = held.replica.as_ref().is_some_and(|replica| !replica.closed.get() && replica.listener.is_set());
        if held.opening || live {
            return Err(VfsError::Io("The file is already open in this window".into()));
        }
        held.opening = true;
        Ok(Self(entry.clone()))
    }
}

impl Drop for EntryOpening {
    fn drop(&mut self) {
        self.0.borrow_mut().opening = false;
    }
}

/// Репліка, записана в документ, але ще не віддана Pult: відкриття впало чи
/// скасоване — репліка йде з документа (пункт лишається).
struct Unclaimed(Option<Rc<Replica>>);

impl Drop for Unclaimed {
    fn drop(&mut self) {
        if let Some(replica) = self.0.take() {
            replica.leave();
        }
    }
}

/// Пункт списку сесії (EK-1.2): файл, як його показано, і буфер, якщо
/// пункт текстовий і буфер уже є. Номер — у межах сесії, не повторюється.
pub struct Entry {
    number: u64,
    /// Місце, з яким пункт додано; поки є буфер, місце — його (Save As).
    place: DocPlace,
    how: EntryHow,
    /// Буфер пункту: пункт рахується в його лічильнику (EK-1.4).
    doc: Option<Rc<RefCell<Doc>>>,
    /// Номер буфера, що був у пункту (EK-2.3): після перезапуску Opsbox
    /// буфер, прочитаний для пункту, бере саме його.
    doc_id: Option<Uuid>,
    /// Репліка вікна, що показує пункт.
    replica: Option<Rc<Replica>>,
    /// Відкриття пункту (`Entry.open`) іде: друге в цей час — відмова.
    opening: bool,
    /// Список, у якому стоїть пункт: Save As міняє буфер пункту, і список
    /// пишеться на диск заново.
    list: std::rc::Weak<RefCell<SessionList>>,
    /// Архів чи сервер під місцем пункту — утримані, поки пункт у списку:
    /// його екран може повернутися (PT-6.22).
    _hold: Option<mc_vfs::Hold>,
}

impl Entry {
    /// Номер буфера пункту.
    fn doc_id(&self) -> Option<Uuid> {
        self.doc.as_ref().map(|doc| doc.borrow().journal.id()).or(self.doc_id)
    }

    /// Список пункту — на диск (EK-5.3).
    fn persist_list(&self) {
        if let Some(list) = self.list.upgrade()
            && let Ok(list) = list.try_borrow()
        {
            list.persist();
        }
    }

    /// Місце пункту зараз.
    fn place(&self) -> DocPlace {
        match &self.doc {
            Some(doc) => doc.borrow().path().clone(),
            None => self.place.clone(),
        }
    }

    fn dirty(&self) -> bool {
        self.doc.as_ref().is_some_and(|doc| doc.borrow().dirty())
    }

    /// Скільки ще пунктів стоїть у буфері пункту.
    fn others(&self) -> u32 {
        self.doc.as_ref().map_or(0, |doc| doc.borrow().lists.saturating_sub(1))
    }

    fn write(&self, mut out: mc_proto::opsbox_capnp::entry_info::Builder<'_>) {
        out.set_entry(self.number);
        convert::write_doc_place(out.reborrow().init_place(), &self.place());
        out.set_how(self.how);
        out.set_dirty(self.dirty());
        out.set_others(self.others());
    }
}

/// Список відкритих файлів однієї сесії (EK-1.1).
#[derive(Default)]
pub struct SessionList {
    /// Номер сесії: ним список пишеться на диск.
    id: u64,
    next: u64,
    entries: Vec<Rc<RefCell<Entry>>>,
    /// Сесію закрито (EK-4.4): на диск список більше не пишеться.
    closed: bool,
}

impl SessionList {
    /// Список — на диск, у черзі (EK-5.3).
    fn persist(&self) {
        if self.closed {
            return;
        }
        let entries = self
            .entries
            .iter()
            .filter_map(|entry| entry.try_borrow().ok())
            .map(|entry| crate::persist::EntryFile { number: entry.number, how: entry.how, doc: entry.doc_id(), place: entry.place().display() })
            .collect();
        crate::persist::write_files(self.id, crate::persist::FilesFile { next: self.next, entries });
    }

    fn find(&self, number: u64) -> Option<Rc<RefCell<Entry>>> {
        self.entries.iter().find(|entry| entry.borrow().number == number).cloned()
    }

    /// Пункт `entry` ще в списку: закритий пункт дій не приймає (PT-5.8).
    fn holds(&self, entry: &Rc<RefCell<Entry>>) -> bool {
        self.entries.iter().any(|held| Rc::ptr_eq(held, entry))
    }

    /// Пункт для `place` (EK-1.3): є — лише новий показ; безіменне місце —
    /// завжди новий пункт. Пункт і чи був він уже.
    fn add(this: &Rc<RefCell<Self>>, place: DocPlace, how: EntryHow) -> (Rc<RefCell<Entry>>, bool) {
        let mut list = this.borrow_mut();
        let found = place.path().and_then(|_| list.entries.iter().find(|entry| entry.borrow().place() == place).cloned());
        let added = match found {
            Some(entry) => {
                entry.borrow_mut().how = how;
                (entry, true)
            }
            None => {
                list.next += 1;
                let number = list.next;
                let entry = Rc::new(RefCell::new(Entry { number, _hold: place.path().map(mc_vfs::hold), place, how, doc: None, doc_id: None, replica: None, opening: false, list: Rc::downgrade(this) }));
                list.entries.push(entry.clone());
                (entry, false)
            }
        };
        list.persist();
        added
    }

    /// Пункт `entry` — геть зі списку; повертає, чи він там був.
    fn remove(&mut self, entry: &Rc<RefCell<Entry>>) -> bool {
        let before = self.entries.len();
        self.entries.retain(|held| !Rc::ptr_eq(held, entry));
        before != self.entries.len()
    }
}

/// Пункт стає в буфер `doc`: лічильник більшає, а старий буфер пункту (якщо
/// інший) свій пункт втрачає.
fn bind(docs: &Rc<RefCell<Docs>>, entry: &mut Entry, doc: Rc<RefCell<Doc>>) {
    if entry.doc.as_ref().is_some_and(|old| Rc::ptr_eq(old, &doc)) {
        return;
    }
    unbind(docs, entry);
    doc.borrow_mut().update(|doc| doc.lists += 1);
    entry.doc_id = Some(doc.borrow().journal.id());
    entry.doc = Some(doc);
}

/// Пункт іде з буфера: лічильник меншає; нуль — буфер закривається, і
/// незбережене викидається (EK-1.5).
fn unbind(docs: &Rc<RefCell<Docs>>, entry: &mut Entry) {
    let Some(doc) = entry.doc.take() else { return };
    let last = doc.borrow_mut().update(|doc| {
        doc.lists = doc.lists.saturating_sub(1);
        doc.lists == 0
    });
    if last {
        docs.borrow_mut().close(&doc, true);
    }
}

/// Пункт закривається: репліка йде, буфер втрачає пункт.
fn close_entry(docs: &Rc<RefCell<Docs>>, entry: &Rc<RefCell<Entry>>) {
    let mut entry = entry.borrow_mut();
    if let Some(replica) = entry.replica.take() {
        replica.leave();
    }
    unbind(docs, &mut entry);
}

/// Чернетки валізи: `$XDG_STATE_HOME/zmc/drafts/<ключ валізи>/` (P-6.3),
/// ключ — UUID валізи чи `none`. Файл чернетки — `<номер документа>.draft`
/// (`journal`).
#[derive(Clone)]
pub struct Drafts {
    dir: PathBuf,
}

fn drafts_base() -> PathBuf {
    crate::paths::state_dir().join("drafts")
}

impl Drafts {
    pub fn of(valise: &str) -> Self {
        Drafts { dir: drafts_base().join(valise) }
    }

    /// Чернетки всіх валіз.
    fn all() -> Vec<Self> {
        let Ok(entries) = std::fs::read_dir(drafts_base()) else {
            return Vec::new();
        };
        entries.flatten().map(|entry| Drafts { dir: entry.path() }).collect()
    }

    fn dir(&self) -> PathBuf {
        self.dir.clone()
    }

    /// Файли чернеток документів.
    fn files(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|ext| ext == journal::DRAFT_EXT)).collect()
    }
}

/// Дії з чернетками — однією чергою в одному потоці, по порядку: запис,
/// прибирання й читання при відкритті не обганяють одне одного. Інакше
/// «прибрати» чистого документа, відкритого щойно знову, виконувалось би після
/// запису чернетки, що йшов раніше, і чернетка губилась.
fn draft_io<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> impl std::future::Future<Output = T> {
    let (tx, rx) = futures::channel::oneshot::channel();
    draft_job(move || {
        let _ = tx.send(job());
    });
    async move { rx.await.expect("draft queue") }
}

/// Завдання в черзі чернеток без відповіді: файли сесій (bigjob screen-cache
/// EK-5.3) ідуть тією самою чергою, що й чернетки.
pub(crate) fn draft_job(job: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let _ = std::thread::Builder::new().name("opsbox-drafts".into()).spawn(move || {
            for job in rx {
                job();
            }
        });
        tx
    });
    let _ = queue.send(Box::new(job));
}

/// Старт потоку документів (DJ-4.2, bigjob screen-cache EK-5.4): чернетки
/// всіх валіз відкриваються документами без звернення до файла, а списки
/// сесій з диска стають на місце — пункт із номером буфера чернетки стає в
/// нього одразу, тож лічильник змінених буферів правильний з першої миті.
/// Чернеток без пункту тут уже нема: їх зібрала в сесію `persist`.
pub fn start_drafts(docs: Rc<RefCell<Docs>>, saved: HashMap<u64, crate::persist::FilesFile>) {
    spawn_local(async move {
        let found = draft_io(move || Drafts::all().into_iter().map(|drafts| drafts.files()).collect::<Vec<_>>()).await;
        for files in found {
            for file in files {
                match Journal::recover(&file, draft_sink()) {
                    Some(recovered) => {
                        if let Some(doc) = from_draft(&docs, recovered) {
                            // Стеження й утримання — для будь-якого місця,
                            // як у `find_or_load`: розділ `.md` тримає свій
                            // документ (B-142).
                            register(&docs, &Rc::new(RefCell::new(doc)));
                        }
                    }
                    None => log::warn!("draft {}: cannot read", file.display()),
                }
            }
        }
        restore_lists(&docs, saved);
        let waiters = {
            let mut docs = docs.borrow_mut();
            docs.drafts_ready = true;
            std::mem::take(&mut docs.drafts_waiters)
        };
        for waiter in waiters {
            let _ = waiter.send(());
        }
    });
}

/// Списки сесій з диска (EK-5.4): пункти — у свої буфери з чернеток.
fn restore_lists(docs: &Rc<RefCell<Docs>>, saved: HashMap<u64, crate::persist::FilesFile>) {
    for (id, files) in saved {
        let list = Rc::new(RefCell::new(SessionList { id, next: files.next, ..Default::default() }));
        for saved in files.entries {
            let place = match saved.place.as_str() {
                "" => DocPlace::Unnamed,
                text => VfsPath::parse(text).map_or(DocPlace::Unnamed, DocPlace::Path),
            };
            let mut entry = Entry { number: saved.number, _hold: place.path().map(mc_vfs::hold), place, how: saved.how, doc: None, doc_id: saved.doc, replica: None, opening: false, list: Rc::downgrade(&list) };
            let draft = saved.doc.and_then(|id| docs.borrow().all.iter().find(|doc| doc.borrow().journal.id() == id).cloned());
            if let Some(doc) = draft {
                bind(docs, &mut entry, doc);
            }
            list.borrow_mut().entries.push(Rc::new(RefCell::new(entry)));
        }
        docs.borrow_mut().lists.insert(id, list);
    }
}

/// Документ із чернетки (DJ-4.2): текст, формат, відбиток і історія — з
/// неї, файл не читається. Буфер: основа порожня, текст вставляє одна
/// правка Opsbox, тож `saved` — порожня версія і документ у Pult змінений.
fn from_draft(docs: &Rc<RefCell<Docs>>, recovered: journal::Recovered) -> Option<Doc> {
    let journal::Recovered { journal, text } = recovered;
    let place = match journal.place() {
        "" => DocPlace::Unnamed,
        display => DocPlace::Path(VfsPath::parse(display)?),
    };
    let format = journal.format().clone();
    let format = TextFormat { charset: Charset::named(&format.charset), ..TextFormat::default().with_line_breaks(format.breaks) };
    let id = {
        let mut docs = docs.borrow_mut();
        docs.next_buffer += 1;
        docs.next_buffer
    };
    let mut buffer = text::Buffer::new_normalized(ReplicaId::LOCAL, BufferId::new(id).ok()?, format.line_ending, text::Rope::new());
    let saved = buffer.version();
    buffer.edit([(0..0, text.as_str())]);
    Some(Doc {
        place: Place::assumed(place),
        buffer,
        format,
        stamp: journal.stamp(),
        unreadable: None,
        saved,
        // Текст файла на момент читання невідомий: основа зведення трьома
        // сторонами порожня — зміна на диску не зводиться, і F2 спитає
        // «modified in the meantime».
        disk: String::new(),
        journal,
        listeners: BTreeMap::new(),
        lists: 0,
        next_replica: FIRST_REPLICA,
        watch: None,
        hold: None,
        closed: false,
        writes: Rc::default(),
    })
}

/// Буфер місця `place`: відкритий (за шляхом) чи щойно прочитаний.
async fn find_or_load(docs: &Rc<RefCell<Docs>>, drafts: Drafts, place: DocPlace, fallback: Option<Charset>, id: Option<Uuid>) -> Result<Rc<RefCell<Doc>>, VfsError> {
    drafts_ready(docs).await;
    let doc = loop {
        // Документ без імені — свій кожному відкриттю: у мапі його нема.
        let DocPlace::Path(path) = &place else {
            let doc = Rc::new(RefCell::new(load(docs, drafts.clone(), place.clone(), fallback, id).await?));
            docs.borrow_mut().track(&doc);
            break doc;
        };
        let existing = docs.borrow().open.get(path).cloned();
        if let Some(doc) = existing {
            break doc;
        }
        let waiting = docs.borrow_mut().loading.get_mut(path).map(|waiters| {
            let (sender, receiver) = futures::channel::oneshot::channel();
            waiters.push(sender);
            receiver
        });
        if let Some(receiver) = waiting {
            let _ = receiver.await;
            continue;
        }
        let _loading = Docs::begin_load(docs, path);
        let doc = Rc::new(RefCell::new(load(docs, drafts.clone(), place.clone(), fallback, id).await?));
        register(docs, &doc);
        break doc;
    };
    Ok(doc)
}

/// Буфер пункту `entry` для нової репліки (EK-2.2): буфер пункту, а нема —
/// знайдений за місцем чи щойно прочитаний; пункт стає в нього. Текст
/// відкриття — потоком у `sink`.
async fn open_entry(
    docs: Rc<RefCell<Docs>>,
    list: Rc<RefCell<SessionList>>,
    entry: Rc<RefCell<Entry>>,
    drafts: Drafts,
    fallback: Option<Charset>,
    listener: document_listener::Client,
    sink: mc_proto::opsbox_capnp::byte_sink::Client,
) -> Result<Opened, VfsError> {
    if !list.borrow().holds(&entry) {
        return Err(VfsError::NotFound);
    }
    let (bound, place, id) = {
        let entry = entry.borrow();
        (entry.doc.clone().filter(|doc| !doc.borrow().closed), entry.place(), entry.doc_id)
    };
    let doc = match bound {
        Some(doc) => doc,
        None => find_or_load(&docs, drafts.clone(), place, fallback, id).await?,
    };
    // Пункт могли закрити, поки файл читався.
    if !list.borrow().holds(&entry) {
        return Err(VfsError::NotFound);
    }
    let old = {
        let mut entry = entry.borrow_mut();
        bind(&docs, &mut entry, doc.clone());
        entry.replica.take()
    };
    list.borrow().persist();
    if let Some(old) = old {
        old.leave();
    }
    let opened = add_replica(docs, doc, Rc::downgrade(&entry), drafts, listener, sink).await?;
    entry.borrow_mut().replica = Some(opened.replica());
    Ok(opened)
}

/// Репліка документа для Pult: знімок — першою подією приймача, текст
/// основи — потоком у `sink`.
async fn add_replica(
    docs: Rc<RefCell<Docs>>,
    doc: Rc<RefCell<Doc>>,
    entry: std::rc::Weak<RefCell<Entry>>,
    drafts: Drafts,
    listener: document_listener::Client,
    sink: mc_proto::opsbox_capnp::byte_sink::Client,
) -> Result<Opened, VfsError> {
    let replica = {
        let mut state = doc.borrow_mut();
        let replica = state.next_replica;
        state.next_replica += 1;
        let slot = Rc::new(Slot::default());
        // Знімок — першою подією приймача: правки від відкриття поверх
        // тексту, що піде потоком (EN-9.1).
        let ops: Vec<Operation> = state.buffer.operations().values().cloned().collect();
        slot.attach(None, listener, &Snapshot { doc: &state, ops: &ops, replica });
        state.listeners.insert(replica, slot.clone());
        (replica, state.buffer.base_text().to_string(), slot)
    };
    let (replica, base, listener) = (replica.0, replica.1, replica.2);
    let replica = Rc::new(Replica { doc: RefCell::new(doc), entry, id: replica, docs, closed: Cell::new(false), listener, drafts });
    let mut unclaimed = Unclaimed(Some(replica));
    // Текст відкриття — потоком (P-5.3): розмір файла нічим не обмежений.
    for chunk in base.as_bytes().chunks(64 * 1024) {
        let mut write = sink.write_request();
        write.get().set_chunk(chunk);
        write.send().await.map_err(|err| VfsError::Protocol(err.to_string()))?;
    }
    sink.end_request().send().promise.await.map_err(|err| VfsError::Protocol(err.to_string()))?;
    let replica = unclaimed.0.take().expect("replica is claimed once");
    Ok(Opened { replica, size: 0, pos: None })
}

/// Читає файл у нову основну копію; номер — `id`, а нема — новий.
async fn load(docs: &Rc<RefCell<Docs>>, drafts: Drafts, path: DocPlace, fallback: Option<Charset>, id: Option<Uuid>) -> Result<Doc, VfsError> {
    let read_path = path.clone();
    let (bytes, stamp, place) = blocking(move || {
        let place = Place::probe(read_path.clone());
        let (bytes, stamp) = match &read_path {
            // Файл без імені — порожній документ; запишеться в Save As.
            DocPlace::Unnamed => (Vec::new(), None),
            DocPlace::Path(other) => {
                let stamp = stamp_of(other);
                match mc_vfs::block_on(mc_vfs::read_all(other)) {
                    Ok(bytes) => (bytes, stamp),
                    Err(VfsError::NotFound) => (Vec::new(), None),
                    Err(err) => return Err(err),
                }
            }
        };
        Ok((bytes, stamp, place))
    })
    .await?;
    let decoded = mc_textfile::decode(bytes, Reading::Detect(fallback.as_ref())).map_err(VfsError::Io)?;
    let buffer_id = {
        let mut docs = docs.borrow_mut();
        docs.next_buffer += 1;
        docs.next_buffer
    };
    let (text, format) = decoded.into_parts();
    let buffer = text::Buffer::new_normalized(
        ReplicaId::LOCAL,
        BufferId::new(buffer_id).map_err(|err| VfsError::Io(err.to_string()))?,
        format.line_ending,
        text::Rope::from(text.as_str()),
    );
    let saved = buffer.version();
    let journal = Journal::new(id.unwrap_or_else(Uuid::new_v4), path.display(), journal_format(&format), stamp, drafts.dir(), draft_sink());
    let doc = Doc {
        place,
        buffer,
        format,
        stamp,
        unreadable: None,
        saved,
        disk: text,
        journal,
        listeners: BTreeMap::new(),
        lists: 0,
        next_replica: FIRST_REPLICA,
        watch: None,
        hold: None,
        closed: false,
        writes: Rc::default(),
    };
    Ok(doc)
}

/// Новий документ — у переліки, і стеження та утримання його місця (SO-6.1).
fn register(docs: &Rc<RefCell<Docs>>, doc: &Rc<RefCell<Doc>>) {
    docs.borrow_mut().insert(doc);
    watch_file(doc);
}

/// Стежить за файлом документа: змінений на диску, поки основна копія не
/// змінена, — перечитується в неї правкою репліки 0, і всі репліки її
/// отримують разом із «збережено».
fn watch_file(doc: &Rc<RefCell<Doc>>) {
    let weak = Rc::downgrade(doc);
    let guard = match doc.borrow().path() {
        DocPlace::Path(VfsPath::Local(path)) => crate::watch::file(path, move || {
            if let Some(doc) = weak.upgrade() {
                spawn_local(reload(doc));
            }
        }),
        _ => None,
    };
    let hold = match doc.borrow().path() {
        DocPlace::Path(path) => Some(mc_vfs::hold(path)),
        _ => None,
    };
    let mut doc = doc.borrow_mut();
    doc.watch = guard;
    doc.hold = hold;
}

/// Перечитує файл, змінений на диску, у основну копію (`Doc::set_text`).
/// Перечитування, що не декодується, — як відкриття: текст не
/// замінюється, документ лишається зміненим відносно диска (відбиток
/// старий — запис спитає «modified in the meantime»), а репліки отримують
/// причину (OP-3.2).
async fn reload(doc: Rc<RefCell<Doc>>) {
    let (path, known, unreadable, format) = {
        let doc = doc.borrow();
        (doc.path().clone(), doc.stamp, doc.unreadable.as_ref().map(|(stamp, _)| *stamp), doc.format.clone())
    };
    let read = blocking(move || {
        let Some(path) = path.path() else {
            return Ok(None);
        };
        let Some(stamp) = stamp_of(path) else {
            return Ok(None);
        };
        if Some(stamp) == known || Some(stamp) == unreadable {
            return Ok(None);
        }
        let bytes = mc_vfs::block_on(mc_vfs::read_all(path))?;
        Ok(Some((mc_textfile::decode(bytes, Reading::As(&format)), stamp)))
    })
    .await;
    let Ok(Some((decoded, stamp))) = read else {
        return;
    };
    let mut doc = doc.borrow_mut();
    let decoded = match decoded {
        Ok(decoded) => decoded,
        Err(reason) => {
            doc.update(|doc| doc.unreadable = Some((stamp, reason)));
            return;
        }
    };
    // Не звелось — нічого не змінилось, і «збережено» не розсилається.
    doc.update(|doc| {
        let ops: Vec<Operation> = doc.set_text(decoded, stamp).into_iter().collect();
        // Правка — від репліки 0, якої нема (`FIRST_REPLICA`): усім (SO-6.3).
        if !ops.is_empty() {
            doc.broadcast(0, &ops);
        }
    });
}

/// Відмінна середина двох текстів: діапазон у старому й новий текст — одна
/// правка замість заміни всього (курсори поза нею лишаються на місці).
fn middle<'a>(old: &str, new: &'a str) -> (std::ops::Range<usize>, &'a str) {
    use mc_textfile::usertext::UserText as _;
    let (old_range, new_range) = mc_textfile::usertext::changed_middle(old, new);
    (old_range.start.get()..old_range.end.get(), new.part(new_range))
}

/// Репліка документа, що належить пункту списку сесії: живе й без
/// підключеного Pult (P-5.8), іде, коли пункт закрито чи вікно його вже не
/// показує.
pub struct Replica {
    /// Документ репліки; Save As спільного документа відщеплює репліці
    /// новий.
    doc: RefCell<Rc<RefCell<Doc>>>,
    /// Пункт репліки: Save As переводить його на інший буфер.
    entry: std::rc::Weak<RefCell<Entry>>,
    id: u16,
    docs: Rc<RefCell<Docs>>,
    closed: Cell<bool>,
    /// Приймач Pult (SC-5.1): об'єкт документа старого з'єднання, що зникає
    /// пізно, не знімає приймача, поставленого повторним підключенням.
    listener: Rc<Slot<document_listener::Client>>,
    /// Чернетки валізи сесії цієї репліки: документ, відщеплений нею Save As,
    /// пише чернетки сюди, а не у валізу першого відкривача
    /// (codeReview261006 WGF #61).
    drafts: Drafts,
}

impl Replica {
    fn doc(&self) -> Rc<RefCell<Doc>> {
        self.doc.borrow().clone()
    }

    /// Об'єкт документа епохи `epoch` зник (обрив, Pult кинув його): правки
    /// інших реплік йому більше не йдуть, якщо приймач досі його.
    fn detach(&self, epoch: u64) {
        self.listener.lost(epoch);
    }

    /// Pult підключився знову (P-5.8): приймач і правки, яких його копія
    /// ще не бачила (`version`). Ознака запису — поточна: зміна під час
    /// обриву старому приймачу не дійшла.
    pub fn attach(&self, listener: document_listener::Client, version: &Global) -> Result<(), VfsError> {
        let doc = self.doc();
        let mut doc = doc.borrow_mut();
        // Документ закрила людина в іншому вікні: репліки вже нема.
        if doc.closed {
            return Err(VfsError::NotFound);
        }
        doc.listeners.insert(self.id, self.listener.clone());
        let missing: Vec<Operation> = doc
            .buffer
            .operations()
            .values()
            .filter(|op| {
                let timestamp = match op {
                    Operation::Edit(edit) => edit.timestamp,
                    Operation::Undo(undo) => undo.timestamp,
                };
                !version.observed(timestamp)
            })
            .cloned()
            .collect();
        // Знімок — першою подією нового приймача, разом із ним (EN-9.1).
        self.listener.attach(None, listener, &Snapshot { doc: &doc, ops: &missing, replica: self.id });
        doc.publish_state_except(Some(self.id));
        Ok(())
    }

    /// Репліка йде з документа: пункт закрито чи вікно його вже не
    /// показує. Буфер живе, доки стоїть хоч в одному пункті (EK-1.5).
    pub fn leave(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.doc().borrow_mut().listeners.remove(&self.id);
    }
}

/// Щойно відкритий документ: об'єкт для Pult і стан для відповіді, разом із
/// розміром файла й позицією пункту (PT-5.8).
pub struct Opened {
    replica: Rc<Replica>,
    size: u64,
    pos: Option<mc_textfile::FilePos>,
}

impl Opened {
    pub fn replica(&self) -> Rc<Replica> {
        self.replica.clone()
    }

    /// Відповідь на відкриття — те, що визначає об'єкт: репліка й буфер;
    /// стан — знімком приймача (EN-9.1).
    pub fn write(self, mut out: mc_proto::opsbox_capnp::document_state::Builder<'_>) {
        let doc_rc = self.replica.doc();
        let doc = doc_rc.borrow();
        out.set_replica(self.replica.id);
        out.set_buffer_id(u64::from(doc.buffer.remote_id()));
        drop(doc);
        out.set_size(self.size);
        if let Some(pos) = &self.pos {
            convert::write_file_pos(out.reborrow().init_pos(), pos);
        }
        out.set_document(document_client(self.replica));
    }
}

/// Об'єкт документа для Pult над реплікою пункту.
pub fn document_client(replica: Rc<Replica>) -> document::Client {
    let epoch = replica.listener.epoch().unwrap_or(0);
    capnp_rpc::new_client(DocumentImpl { replica, epoch })
}

struct DocumentImpl {
    replica: Rc<Replica>,
    /// Епоха приймача, з яким віддано об'єкт.
    epoch: u64,
}

impl DocumentImpl {
    /// Хід у черзі запису документа репліки (PT-5.3).
    async fn write_turn(&self) -> WriteTurn {
        let queue = self.replica.doc().borrow().writes.clone();
        queue.turn().await
    }

    /// Запис у `path` з переносами `lb` (0 — як є). Повертає, що вийшло.
    /// Переноси Save As — лише формат цього запису (OP-3.5): документ їх
    /// бере, тільки коли файл записано й документ відтепер про нього; у
    /// гілках Joined, Modified і помилки він лишається, яким був.
    /// `join` — приймач і потік тексту для репліки документа, у який запис
    /// уллється (Save As, PT-5.12).
    async fn write_file(&self, path: VfsPath, lb: u8, options: mc_proto::opsbox_capnp::save_options::Reader<'_>, join: Option<Join>) -> Result<SavedAs, VfsError> {
        // Режим збереження один — на місці (SPEC §45.2); старі поля режиму
        // в опціях ігноруються.
        let check_modified = options.get_check_modified();
        let doc_rc = self.replica.doc();
        let same = doc_rc.borrow().path().path() == Some(&path);
        // Save As у файл, відкритий іншим документом. З незбереженими
        // правками — відмова: нічиї правки не пропадають мовчки. Без них —
        // вміст пишеться туди, той документ перечитує файл, а екран, з
        // якого зроблено Save As, стає ще одним його екраном (SPEC §45.4).
        let other = (!same).then(|| self.replica.docs.borrow().open.get(&path).cloned()).flatten().filter(|other| !Rc::ptr_eq(other, &doc_rc));
        if let Some(other) = other {
            if other.borrow().dirty() {
                return Err(VfsError::Io("The file is open in another editor with unsaved changes".into()));
            }
            let bytes = {
                let doc = doc_rc.borrow();
                mc_textfile::encode(&doc.buffer.text(), &doc.format.with_line_breaks(lb))
            };
            let target = path.clone();
            blocking(move || mc_vfs::block_on(mc_vfs::write_all(&target, bytes))).await?;
            reload(other.clone()).await;
            // Пункт тепер про той документ: свій буфер він втрачає (вміст уже
            // записано туди), а репліку пункту в тому документі віддає ця сама
            // відповідь (PT-5.12) — без окремого відкриття.
            let entry = self.replica.entry.upgrade().ok_or(VfsError::NotFound)?;
            let Join { listener, text } = join.ok_or_else(|| VfsError::Protocol("Save As without a listener".into()))?;
            let old = {
                let mut held = entry.borrow_mut();
                bind(&self.replica.docs, &mut held, other.clone());
                held.replica.take()
            };
            if let Some(old) = old {
                old.leave();
            }
            entry.borrow().persist_list();
            let opened = add_replica(self.replica.docs.clone(), other, Rc::downgrade(&entry), self.replica.drafts.clone(), listener, text).await?;
            entry.borrow_mut().replica = Some(opened.replica());
            return Ok(SavedAs { outcome: SaveOutcome::Joined(opened) });
        }
        // Шлях зайнято на час запису: відкриття того самого файла в іншому
        // вікні чекає, а не читає свою копію, яку потім витіснила б вставка
        // в мапу (codeReview261006 WGF #62).
        if !same && self.replica.docs.borrow().loading.contains_key(&path) {
            return Err(VfsError::Io("The file is being opened in another editor".into()));
        }
        let _claim = (!same).then(|| Docs::begin_load(&self.replica.docs, &path));
        let (bytes, format, known, version, text, mark) = {
            let mut doc = doc_rc.borrow_mut();
            let format = doc.format.with_line_breaks(lb);
            let text = doc.buffer.text();
            // Позиція збереження — на мить знімка: набране, поки файл
            // пишеться, лишається незбереженим (codeReview261017 R-01).
            let mark = doc.journal.mark();
            (mc_textfile::encode(&text, &format), format, doc.stamp.filter(|_| same), doc.buffer.version(), text, mark)
        };
        let target = path.clone();
        // `None` — файл змінив хтось інший; інакше відбиток записаного.
        let (written, place) = blocking(move || {
            // Файл змінив хтось інший, відколи його прочитано.
            if check_modified && known.is_some() && stamp_of(&target) != known {
                return Ok((None, None));
            }
            // Запис у місце: на місці, з `fsync` — чернетку можна прибирати
            // лише після нього (SPEC §45.2).
            mc_vfs::block_on(mc_vfs::write_all(&target, bytes))?;
            let stamp = stamp_of(&target);
            // Місце — заново й для того самого шляху: Save As з тим самим
            // ім'ям після `chmod u+w` знімає `[read-only]` (FL-4.1,
            // codeReview261011 R-05). Подію шле `set_place`, лише якщо
            // ознака змінилась.
            Ok((Some(stamp), Some(Place::probe(DocPlace::Path(target)))))
        })
        .await?;
        let outcome = written.map_or(SaveOutcome::Modified, SaveOutcome::Saved);
        if let SaveOutcome::Saved(stamp) = outcome {
            let doc_rc = match &place {
                // Save As буфера, що стоїть ще в інших пунктах (EK-1.7): файл
                // під новим іменем — лише цього пункту, решта лишається на
                // старому файлі.
                Some(place) if !same && doc_rc.borrow().lists > 1 => self.split(&doc_rc, place.clone()),
                _ => doc_rc,
            };
            let mut doc = doc_rc.borrow_mut();
            let old = doc.path().path().cloned();
            // Усе, що змінив запис, — однією подією стану реплікам (SO-6.2,
            // EN-9.1): відщеплений документ теж отримує першу вже з
            // відбитком і позицією збереження.
            doc.update(|doc| {
                // Файл тепер такий, яким його записано.
                doc.set_format(format);
                doc.stamp = stamp;
                doc.saved = version;
                doc.disk = text;
                // На диску тепер текст буфера: причина нечитності — у
                // минулому (codeReview261011 R-06).
                doc.forget_unreadable();
                // Позиція збереження й нове місце — журналу: чернетку геть, а
                // наступна піде вже з новим місцем (DJ-1.2).
                let saved_place = place.as_ref().map_or_else(|| doc.path().display(), |place| place.path().display());
                let buffer = &doc.buffer;
                doc.journal.saved(saved_place, stamp, mark, || buffer.text());
                if let Some(place) = place {
                    doc.set_place(place);
                }
            });
            drop(doc);
            if !same {
                // Документ відтепер — про новий файл.
                self.replica.docs.borrow_mut().rename(&doc_rc, old, path);
                watch_file(&doc_rc);
            }
        }
        // Пункт тепер про інший файл чи буфер — список на диск (EK-5.3).
        if !same && let Some(entry) = self.replica.entry.upgrade() {
            entry.borrow().persist_list();
        }
        Ok(SavedAs { outcome })
    }

    /// Відщеплює репліку від спільного документа в новий з тим самим
    /// текстом та історією: правки репліки далі йдуть лише в новий.
    fn split(&self, from: &Rc<RefCell<Doc>>, place: Place) -> Rc<RefCell<Doc>> {
        let id = self.replica.id;
        let mut old = from.borrow_mut();
        let listener = old.listeners.remove(&id);
        let mut buffer = text::Buffer::new_normalized(
            ReplicaId::LOCAL,
            old.buffer.remote_id(),
            old.format.line_ending,
            old.buffer.base_text().clone(),
        );
        buffer.apply_ops(old.buffer.operations().values().cloned());
        let mut doc = Doc {
            // Місце старого документа — до `set_place` нижче: інша ознака
            // запису нового місця дійде до репліки подією.
            place: old.place.clone(),
            buffer,
            format: old.format.clone(),
            stamp: None,
            unreadable: None,
                saved: old.saved.clone(),
            disk: old.disk.clone(),
            // Новий номер і копія історії (DJ-4.8): Undo у вікні, що
            // зберегло, працює далі; старий документ лишає свій журнал.
            journal: old.journal.fork(Uuid::new_v4(), self.replica.drafts.dir()),
            listeners: listener.map(|listener| (id, listener)).into_iter().collect(),
            // Пункт репліки переходить на новий буфер — через `bind` нижче.
            lists: 0,
            // Номери реплік продовжують старі: вони є в історії правок.
            next_replica: old.next_replica,
            watch: None,
            hold: None,
            closed: false,
            writes: Rc::default(),
        };
        drop(old);
        // Стан новому документу — один раз, коли запис дійде до кінця
        // (`write_file`, SO-6.2).
        doc.set_place(place);
        let doc = Rc::new(RefCell::new(doc));
        *self.replica.doc.borrow_mut() = doc.clone();
        if let Some(entry) = self.replica.entry.upgrade() {
            bind(&self.replica.docs, &mut entry.borrow_mut(), doc.clone());
        }
        self.replica.docs.borrow_mut().track(&doc);
        doc
    }
}

enum SaveOutcome {
    Saved(Option<Stamp>),
    /// Save As приєднав екран до відкритого документа (SPEC §45.4): репліка
    /// пункту в ньому (PT-5.12).
    Joined(Opened),
    Modified,
}

/// Куди віддати репліку документа, у який уллється Save As (PT-5.12).
struct Join {
    listener: document_listener::Client,
    text: mc_proto::opsbox_capnp::byte_sink::Client,
}

struct SavedAs {
    outcome: SaveOutcome,
}

fn write_saved(out: saved::Builder<'_>, saved: SavedAs) {
    let mut out = out;
    match saved.outcome {
        SaveOutcome::Saved(stamp) => out.set_saved(stamp.map_or(0, |stamp| stamp.mtime)),
        SaveOutcome::Joined(opened) => opened.write(out.init_joined()),
        SaveOutcome::Modified => {
            out.init_modified();
        }
    }
}

impl Drop for DocumentImpl {
    fn drop(&mut self) {
        // Обрив чи Pult кинув об'єкт: репліка лишається в сесії (P-5.8).
        // Приймач — лише свій: після повторного підключення він уже новий.
        self.replica.detach(self.epoch);
    }
}

impl document::Server for DocumentImpl {
    async fn edit(self: capnp::capability::Rc<Self>, params: document::EditParams) -> Result<(), capnp::Error> {
        let list = params.get()?.get_ops()?;
        let doc_rc = self.replica.doc();
        let mut doc = doc_rc.borrow_mut();
        let mut ops = Vec::with_capacity(list.len() as usize);
        for item in list.iter() {
            let op = textops::read_op(item)?;
            // Undo Zed Pult більше не шле: історію веде журнал (DJ-6).
            if matches!(op, Operation::Undo(_)) {
                log::warn!("document: Undo operation from Pult dropped");
                continue;
            }
            doc.apply_edit(op.clone(), (item.get_replica(), item.get_step() as u32));
            ops.push(op);
        }
        doc.broadcast(self.replica.id, &ops);
        Ok(())
    }

    async fn undo(self: capnp::capability::Rc<Self>, params: document::UndoParams, mut results: document::UndoResults) -> Result<(), capnp::Error> {
        let redo = params.get()?.get_redo();
        let doc_rc = self.replica.doc();
        let mut doc = doc_rc.borrow_mut();
        let Some((ops, cursor)) = doc.undo(redo) else {
            results.get().set_done(false);
            return Ok(());
        };
        doc.broadcast(self.replica.id, &ops);
        let mut out = results.get();
        textops::write_ops(out.reborrow().init_ops(ops.len() as u32), &ops);
        out.set_cursor(cursor as u64);
        out.set_done(true);
        Ok(())
    }

    async fn save(
        self: capnp::capability::Rc<Self>,
        params: document::SaveParams,
        mut results: document::SaveResults,
    ) -> Result<(), capnp::Error> {
        let options = params.get()?.get_options()?;
        // Місце, знімок і відбиток — коли настав хід (PT-5.3, PT-2.5).
        let _turn = self.write_turn().await;
        // Документ без імені записує Save As; Save тут — відмова.
        let place = self.replica.doc().borrow().path().clone();
        let saved = match place {
            DocPlace::Path(path) => self.write_file(path, 0, options, None).await,
            DocPlace::Unnamed => Err(VfsError::Unsupported),
        };
        put(results.get().init_result(), saved, write_saved);
        Ok(())
    }

    async fn save_as(
        self: capnp::capability::Rc<Self>,
        params: document::SaveAsParams,
        mut results: document::SaveAsResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let path = convert::read_path(params.get_path()?)?;
        let join = Join { listener: params.get_listener()?, text: params.get_text()? };
        let _turn = self.write_turn().await;
        let saved = self.write_file(path, params.get_line_breaks(), params.get_options()?, Some(join)).await;
        put(results.get().init_result(), saved, write_saved);
        Ok(())
    }

    async fn set_charset(
        self: capnp::capability::Rc<Self>,
        params: document::SetCharsetParams,
        _: document::SetCharsetResults,
    ) -> Result<(), capnp::Error> {
        let name = convert::text(params.get()?.get_name()?)?;
        // Формат, змінений під час запису, запис не відкочує: зміна чекає
        // його кінця (PT-5.3).
        let _turn = self.write_turn().await;
        let doc = self.replica.doc();
        let mut doc = doc.borrow_mut();
        let format = TextFormat { charset: Charset::named(&name), ..doc.format.clone() };
        doc.update(|doc| doc.set_format(format));
        Ok(())
    }

    async fn set_line_breaks(
        self: capnp::capability::Rc<Self>,
        params: document::SetLineBreaksParams,
        _: document::SetLineBreaksResults,
    ) -> Result<(), capnp::Error> {
        let lb = params.get()?.get_line_breaks();
        let _turn = self.write_turn().await;
        let doc = self.replica.doc();
        let mut doc = doc.borrow_mut();
        let format = doc.format.with_line_breaks(lb);
        doc.update(|doc| doc.set_format(format));
        Ok(())
    }
}

/// Потік документів (P-11.2): буфери файлів спільні для сесій табору, а
/// сесії живуть кожна у своєму потоці, тож документи й списки сесій — тут, в
/// одному місці. Потік сесії приходить кінцем пари сокетів і номером сесії
/// й говорить `DocsHub`.
pub fn start_thread(saved: HashMap<u64, crate::persist::FilesFile>) {
    let (streams, mut incoming) = futures::channel::mpsc::unbounded::<(std::os::unix::net::UnixStream, u64)>();
    crate::hub::hub().set_docs(streams);
    std::thread::Builder::new()
        .name("opsbox-docs".into())
        .spawn(move || {
            crate::server::run_thread(async move {
                use futures::StreamExt as _;
                let docs: Rc<RefCell<Docs>> = Rc::default();
                start_drafts(docs.clone(), saved);
                while let Some((stream, session)) = incoming.next().await {
                    let docs = docs.clone();
                    spawn_local(async move {
                        let Ok(stream) = smol::Async::new(stream) else {
                            return;
                        };
                        // Списки з диска стають на місце разом із чернетками.
                        drafts_ready(&docs).await;
                        let list = docs.borrow_mut().lists.entry(session).or_insert_with(|| Rc::new(RefCell::new(SessionList { id: session, ..Default::default() }))).clone();
                        let hub: mc_proto::opsbox_capnp::docs_hub::Client =
                            capnp_rpc::new_client(DocsHubImpl { docs, session, list: list.clone() });
                        crate::server::serve_rpc(stream, hub.client, None).await;
                        // Потік сесії зник, не закривши сесії: репліки — геть,
                        // список лишається.
                        for entry in &list.borrow().entries {
                            if let Some(replica) = entry.borrow_mut().replica.take() {
                                replica.leave();
                            }
                        }
                    });
                }
            });
        })
        .expect("потік документів");
}

/// Список однієї сесії в потоці документів.
struct DocsHubImpl {
    docs: Rc<RefCell<Docs>>,
    session: u64,
    list: Rc<RefCell<SessionList>>,
}

impl DocsHubImpl {
    /// Пункти `entries` — у відповідь.
    fn write_entries(&self, out: capnp::struct_list::Builder<'_, mc_proto::opsbox_capnp::entry_info::Owned>, entries: &[Rc<RefCell<Entry>>]) {
        let mut out = out;
        for (index, entry) in entries.iter().enumerate() {
            entry.borrow().write(out.reborrow().get(index as u32));
        }
    }
}

impl DocsHubImpl {
    /// Об'єкт пункту `entry` з ключем чернеток `drafts` (PT-5.8).
    fn entry_client(&self, entry: Rc<RefCell<Entry>>, drafts: &str) -> entry::Client {
        capnp_rpc::new_client(EntryObject { docs: self.docs.clone(), list: self.list.clone(), entry, drafts: Drafts::of(drafts) })
    }
}

impl mc_proto::opsbox_capnp::docs_hub::Server for DocsHubImpl {
    async fn add(
        self: capnp::capability::Rc<Self>,
        params: mc_proto::opsbox_capnp::docs_hub::AddParams,
        mut results: mc_proto::opsbox_capnp::docs_hub::AddResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let place = convert::read_doc_place(params.get_place()?)?;
        let how = params.get_how()?;
        let (entry, existed) = SessionList::add(&self.list, place, how);
        let mut out = results.get();
        out.set_number(entry.borrow().number);
        out.set_existed(existed);
        out.set_entry(self.entry_client(entry, &convert::text(params.get_drafts()?)?));
        Ok(())
    }

    async fn attach(
        self: capnp::capability::Rc<Self>,
        params: mc_proto::opsbox_capnp::docs_hub::AttachParams,
        mut results: mc_proto::opsbox_capnp::docs_hub::AttachResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        // Репліка — за пунктом: номер пункту не міняє ні Save As, ні обрив.
        let entry = self.list.borrow().find(params.get_number());
        let replica = entry.as_ref().and_then(|entry| entry.borrow().replica.clone());
        let attached = match (&entry, replica) {
            (Some(_), Some(replica)) => replica.attach(params.get_listener()?, &textops::read_version(params.get_version()?)).map(|()| replica),
            _ => Err(VfsError::NotFound),
        };
        let mut out = results.get();
        match (&attached, entry) {
            (Ok(_), Some(entry)) => out.set_entry(self.entry_client(entry, &convert::text(params.get_drafts()?)?)),
            (Err(err), _) => out.set_entry(crate::objects::refused(err.clone())),
            (Ok(_), None) => unreachable!("репліка — лише в пункту"),
        }
        put(out.init_result(), attached, |mut out, replica| out.set_document(document_client(replica)));
        Ok(())
    }

    async fn entry(
        self: capnp::capability::Rc<Self>,
        params: mc_proto::opsbox_capnp::docs_hub::EntryParams,
        mut results: mc_proto::opsbox_capnp::docs_hub::EntryResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let found = self.list.borrow().find(params.get_number());
        let client = match found {
            Some(entry) => self.entry_client(entry, &convert::text(params.get_drafts()?)?),
            None => crate::objects::refused(VfsError::NotFound),
        };
        results.get().set_entry(client);
        Ok(())
    }

    async fn list(
        self: capnp::capability::Rc<Self>,
        _: mc_proto::opsbox_capnp::docs_hub::ListParams,
        mut results: mc_proto::opsbox_capnp::docs_hub::ListResults,
    ) -> Result<(), capnp::Error> {
        let entries = self.list.borrow().entries.clone();
        self.write_entries(results.get().init_entries(entries.len() as u32), &entries);
        Ok(())
    }

    async fn closing(
        self: capnp::capability::Rc<Self>,
        _: mc_proto::opsbox_capnp::docs_hub::ClosingParams,
        mut results: mc_proto::opsbox_capnp::docs_hub::ClosingResults,
    ) -> Result<(), capnp::Error> {
        let entries = self.list.borrow().entries.clone();
        let losing = losing(&entries);
        self.write_entries(results.get().init_entries(losing.len() as u32), &losing);
        Ok(())
    }

    async fn held(
        self: capnp::capability::Rc<Self>,
        params: mc_proto::opsbox_capnp::docs_hub::HeldParams,
        _: mc_proto::opsbox_capnp::docs_hub::HeldResults,
    ) -> Result<(), capnp::Error> {
        let held: Vec<u64> = params.get()?.get_entries()?.iter().collect();
        // Вікно тримає пункт — за номером. До відповіді `held` вікно нічого
        // нового не створює (SPEC transitions TS-12.4), тож звіряти свіже від
        // чужого не треба. Пункти без екрана лишаються в списку.
        for entry in &self.list.borrow().entries {
            let mut entry = entry.borrow_mut();
            if !held.contains(&entry.number)
                && let Some(replica) = entry.replica.take()
            {
                replica.leave();
            }
        }
        Ok(())
    }

    async fn release(
        self: capnp::capability::Rc<Self>,
        _: mc_proto::opsbox_capnp::docs_hub::ReleaseParams,
        _: mc_proto::opsbox_capnp::docs_hub::ReleaseResults,
    ) -> Result<(), capnp::Error> {
        // Сесія закривається (EK-4.4): усі пункти — геть, буфери з нулем
        // закриваються разом із незбереженим. Каталог сесії — останнім
        // завданням у черзі, і більше список не пишеться (EK-5.3).
        let entries = {
            let mut list = self.list.borrow_mut();
            list.closed = true;
            std::mem::take(&mut list.entries)
        };
        for entry in &entries {
            close_entry(&self.docs, entry);
        }
        self.docs.borrow_mut().lists.remove(&self.session);
        crate::persist::remove(self.session);
        Ok(())
    }
}

/// Пункт списку сесії — об'єкт для Pult (PT-5.8, R-135). Живе в потоці
/// документів; потік сесії віддає Pult ту саму capability (PT-5.13). Кидок
/// пункту не закриває (PT-2.33): пункт закриває `close`. Закритий пункт на
/// `setHow`, `savePos` і `close` нічого не робить (PT-2.15), тож позиція з
/// `close` лишається останньою, хоч би `savePos`, посланий раніше, прийшов
/// пізніше: незалежних викликів протокол не впорядковує (PT-2.3).
struct EntryObject {
    docs: Rc<RefCell<Docs>>,
    list: Rc<RefCell<SessionList>>,
    entry: Rc<RefCell<Entry>>,
    /// Ключ чернеток сесії, яка знайшла пункт: буфер, прочитаний уперше,
    /// пише чернетки туди.
    drafts: Drafts,
}

impl EntryObject {
    /// Пункт ще в списку.
    fn listed(&self) -> bool {
        self.list.borrow().holds(&self.entry)
    }

    /// Файл пункту: безіменний пункт файла не має.
    fn path(&self) -> Option<VfsPath> {
        self.entry.borrow().place().path().cloned()
    }
}

/// Позиція файла `path` з `filepos` (PT-5.11); база не прочиталась —
/// позиції нема (журнал, SC-8.2). Читання й запис позицій — однією чергою з
/// диском (`draft_io`), по порядку: позиція, записана закриттям, видна
/// наступному відкриттю того самого файла.
async fn position(path: Option<VfsPath>) -> Option<mc_textfile::FilePos> {
    let key = crate::filepos::key(&path?);
    match draft_io(move || crate::filepos::load(&key)).await {
        Ok(pos) => Some(pos),
        Err(err) => {
            log::warn!("file position: {err}");
            None
        }
    }
}

/// Позиція файла `path` — у `filepos`, у черзі з диском.
fn save_position(path: Option<VfsPath>, pos: mc_textfile::FilePos) {
    let Some(path) = path else { return };
    let key = crate::filepos::key(&path);
    draft_job(move || {
        if let Err(err) = crate::filepos::save(&key, &pos) {
            log::warn!("file position: {err}");
        }
    });
}

/// Розмір файла `path`; файла ще нема — 0.
async fn file_size(path: Option<VfsPath>) -> Result<u64, VfsError> {
    let Some(path) = path else { return Ok(0) };
    match blocking(move || mc_vfs::block_on(mc_vfs::metadata(&path, true))).await {
        Ok(meta) => Ok(meta.size),
        Err(VfsError::NotFound) => Ok(0),
        Err(err) => Err(err),
    }
}

impl entry::Server for EntryObject {
    async fn open(self: capnp::capability::Rc<Self>, params: entry::OpenParams, mut results: entry::OpenResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let fallback = Charset::named(&convert::text(params.get_fallback()?)?);
        let (limit, listener, sink) = (params.get_size_limit(), params.get_listener()?, params.get_text()?);
        let path = self.path();
        // Поріг «File is too large» (PT-5.9, DR-076): розмір — тут, і
        // документ понад поріг не читається.
        let opened = async {
            if !self.listed() {
                return Err(VfsError::NotFound);
            }
            // До першого очікування: друге відкриття, що прийшло слідом,
            // уже бачить перше.
            let _opening = EntryOpening::begin(&self.entry)?;
            let size = file_size(path.clone()).await?;
            if limit > 0 && size > limit {
                return Err(VfsError::TooLarge(size));
            }
            let mut opened = open_entry(self.docs.clone(), self.list.clone(), self.entry.clone(), self.drafts.clone(), fallback, listener, sink).await?;
            opened.size = size;
            opened.pos = position(path).await;
            Ok(opened)
        }
        .await;
        put(results.get().init_result(), opened, |out, opened| opened.write(out));
        Ok(())
    }

    async fn view(self: capnp::capability::Rc<Self>, _: entry::ViewParams, mut results: entry::ViewResults) -> Result<(), capnp::Error> {
        let path = self.path();
        // Файл має буфер у таборі (відкритий у редакторі будь-якого вікна) —
        // показ над знімком його тексту, з незбереженими правками, у
        // кодуванні й з переносами документа (FO-2.7, FO-11.2).
        let snapshot = path.as_ref().and_then(|path| {
            let docs = self.docs.borrow();
            let doc = docs.open.get(path)?.borrow();
            (!doc.closed).then(|| (mc_textfile::encode(&doc.buffer.text(), &doc.format), doc.buffer.has_edits_since(&doc.saved)))
        });
        let buffered = snapshot.is_some();
        let modified = snapshot.as_ref().is_some_and(|(_, modified)| *modified);
        let snapshot = snapshot.map(|(bytes, _)| bytes);
        let opened = match (&path, self.listed(), snapshot) {
            (_, false, _) => Err(VfsError::NotFound),
            (_, true, Some(bytes)) => crate::view::open_snapshot(bytes).map(Some),
            // Пункт без імені й файл, якого нема (новий), — показ без файла,
            // а не помилка: що з ним робити, вирішує показ (F3 — «No such
            // file», F4 — новий файл, як `edit_load_file` у MC).
            (None, true, None) => Ok(None),
            (Some(path), true, None) => match crate::view::open(path.clone()).await {
                Err(VfsError::NotFound) => Ok(None),
                opened => opened.map(Some),
            },
        };
        let mut out = results.get();
        let opened = match opened {
            Ok(None) => {
                out.set_file(crate::objects::refused(VfsError::NotFound));
                let viewed = out.init_result().init_ok();
                crate::view::write_probe(viewed.init_probe(), &crate::view::Probe::missing());
                return Ok(());
            }
            Ok(Some(opened)) => Ok(opened),
            Err(err) => Err(err),
        };
        match opened {
            Ok((file, probe)) => {
                out.set_file(capnp_rpc::new_client_from_rc(file));
                let mut viewed = out.init_result().init_ok();
                viewed.set_buffered(buffered);
                viewed.set_modified(modified);
                crate::view::write_probe(viewed.reborrow().init_probe(), &probe);
                if let Some(pos) = position(path).await {
                    convert::write_file_pos(viewed.init_pos(), &pos);
                }
            }
            Err(err) => {
                out.set_file(crate::objects::refused(err.clone()));
                convert::write_error(out.init_result().init_err(), &err);
            }
        }
        Ok(())
    }

    async fn set_how(self: capnp::capability::Rc<Self>, params: entry::SetHowParams, _: entry::SetHowResults) -> Result<(), capnp::Error> {
        let how = params.get()?.get_how()?;
        if self.listed() {
            self.entry.borrow_mut().how = how;
            self.list.borrow().persist();
        }
        Ok(())
    }

    async fn save_pos(self: capnp::capability::Rc<Self>, params: entry::SavePosParams, _: entry::SavePosResults) -> Result<(), capnp::Error> {
        let pos = convert::read_file_pos(params.get()?.get_pos()?)?;
        if self.listed() {
            save_position(self.path(), pos);
        }
        Ok(())
    }

    async fn close(self: capnp::capability::Rc<Self>, params: entry::CloseParams, _: entry::CloseResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let pos = params.get_has_pos().then(|| params.get_pos().and_then(convert::read_file_pos)).transpose()?;
        // Місце — до закриття: після Save As це місце буфера.
        let path = self.path();
        if !self.list.borrow_mut().remove(&self.entry) {
            return Ok(());
        }
        close_entry(&self.docs, &self.entry);
        self.list.borrow().persist();
        if let Some(pos) = pos {
            save_position(path, pos);
        }
        Ok(())
    }
}

/// Пункти, незбережене яких пропаде, якщо закрити список `entries` (EK-4.3):
/// буфер змінений, і всі його пункти — у цьому списку.
fn losing(entries: &[Rc<RefCell<Entry>>]) -> Vec<Rc<RefCell<Entry>>> {
    entries
        .iter()
        .filter(|entry| {
            let entry = entry.borrow();
            let Some(doc) = &entry.doc else { return false };
            let here = entries.iter().filter(|other| other.borrow().doc.as_ref().is_some_and(|other| Rc::ptr_eq(other, doc))).count() as u32;
            doc.borrow().dirty() && doc.borrow().lists <= here
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Каталог журналів тесту: зникає разом зі значенням.
    fn temp() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("docs-").tempdir().unwrap()
    }

    /// Документ без імені над текстом `text`, журнал — у тимчасовому
    /// каталозі, дії з файлом — одразу.
    fn doc(text: &str) -> (Doc, tempfile::TempDir) {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let buffer = text::Buffer::new_normalized(ReplicaId::LOCAL, BufferId::new(1).unwrap(), LineEnding::Unix, text::Rope::from(text));
        let format = TextFormat::default();
        let journal = Journal::new(Uuid::new_v4(), String::new(), journal_format(&format), None, dir.clone(), Rc::new(journal::Disk::run));
        let doc = Doc {
            place: Place::probe(DocPlace::Unnamed),
            saved: buffer.version(),
            buffer,
            format,
            stamp: None,
            unreadable: None,
            disk: text.into(),
            journal,
            listeners: BTreeMap::new(),
            lists: 0,
            next_replica: FIRST_REPLICA,
            watch: None,
            hold: None,
            closed: false,
            writes: Rc::default(),
        };
        (doc, tmp)
    }

    /// Репліка Pult над тим самим текстом.
    fn replica(doc: &Doc, id: u16) -> text::Buffer {
        let mut buffer = text::Buffer::new_normalized(ReplicaId::new(id), doc.buffer.remote_id(), LineEnding::Unix, doc.buffer.base_text().clone());
        buffer.apply_ops(doc.buffer.operations().values().cloned());
        buffer
    }

    #[test]
    fn undo_takes_last_step_of_any_replica() {
        let (mut doc, _tmp) = doc("abc");
        let mut a = replica(&doc, 8);
        let mut b = replica(&doc, 9);
        let op = a.edit([(3..3, "1")]);
        doc.apply_edit(op.clone(), (8, 1));
        b.apply_ops([op]);
        let op = b.edit([(0..1, "X")]);
        doc.apply_edit(op, (9, 1));
        assert_eq!(doc.buffer.text(), "Xbc1");
        assert!(doc.dirty());
        // Скасовується правка вікна b, хоч просить вікно a.
        let (ops, cursor) = doc.undo(false).unwrap();
        a.apply_ops(ops);
        assert_eq!(doc.buffer.text(), "abc1");
        assert_eq!(a.text(), "abc1");
        assert_eq!(cursor, 0);
        doc.undo(false).unwrap();
        assert_eq!(doc.buffer.text(), "abc");
        // Позиція збереження: `saved` — поточна версія, буфер не змінений.
        assert!(!doc.dirty());
        assert!(!doc.buffer.has_edits_since(&doc.saved));
        assert!(doc.undo(false).is_none());
        doc.undo(true).unwrap();
        assert_eq!(doc.buffer.text(), "abc1");
        assert!(doc.dirty());
    }

    #[test]
    fn multi_range_edit_undoes_exactly() {
        let (mut doc, _tmp) = doc("one two three");
        let mut a = replica(&doc, 8);
        let op = a.edit([(0..3, "1"), (4..7, "22"), (8..13, "")]);
        doc.apply_edit(op, (8, 1));
        assert_eq!(doc.buffer.text(), "1 22 ");
        doc.undo(false).unwrap();
        assert_eq!(doc.buffer.text(), "one two three");
    }

    /// Чернетка файла на сервері відкривається документом без з'єднання
    /// (DJ-4.2): місце не перевіряється, текст і історія — з чернетки, а
    /// документ у Pult змінений.
    #[test]
    fn draft_opens_without_server() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let place = "sftp://nobody@unreachable.invalid/home/x.txt";
        let mut journal = Journal::new(Uuid::new_v4(), place.into(), journal::Format { charset: String::new(), breaks: 1 }, None, dir.clone(), Rc::new(journal::Disk::run));
        journal.edited(vec![Change { at: 0, old: String::new(), new: "draft".into() }], (8, 1), 5, || "draft".into());
        let recovered = Journal::recover(&Journal::file_of(&dir, journal.id()), Rc::new(journal::Disk::run)).unwrap();
        let docs: Rc<RefCell<Docs>> = Rc::default();
        let mut doc = from_draft(&docs, recovered).expect("документ із чернетки");
        assert_eq!(doc.path().display(), place);
        assert_eq!(doc.buffer.text(), "draft");
        assert!(doc.dirty());
        assert!(doc.buffer.has_edits_since(&doc.saved));
        // Історія пережила відновлення.
        doc.undo(false).unwrap();
        assert_eq!(doc.buffer.text(), "");
    }

    /// PT-5.3: ходи — у порядку надходження; кинутий до ходу пропускається,
    /// кинутий після того, як хід йому віддано, віддає його далі.
    #[test]
    fn write_queue_keeps_order() {
        use futures::FutureExt as _;
        let queue: Rc<WriteQueue> = Rc::default();
        let first = queue.clone().turn().now_or_never().expect("вільна черга — хід одразу");
        let mut second = Box::pin(queue.clone().turn());
        let mut dropped = Box::pin(queue.clone().turn());
        let mut third = Box::pin(queue.clone().turn());
        assert!((&mut second).now_or_never().is_none(), "другий чекає першого");
        assert!((&mut dropped).now_or_never().is_none());
        assert!((&mut third).now_or_never().is_none());
        // Кинутий до ходу — пропускається.
        drop(dropped);
        drop(first);
        // Хід віддано другому, але той кинутий, не дочекавшись: хід — далі.
        drop(second);
        let third_turn = (&mut third).now_or_never().expect("хід третього");
        assert!(queue.clone().turn().now_or_never().is_none(), "поки третій пише, черга зайнята");
        drop(third_turn);
        assert!(queue.clone().turn().now_or_never().is_some(), "черга знову вільна");
    }

    /// Друге відкриття пункту, поки йде перше, — відмова; перше скінчилось —
    /// відкривати знову можна (codeReviewCases261122 R-27).
    #[test]
    fn second_open_of_entry_is_refused() {
        let entry = Rc::new(RefCell::new(Entry {
            number: 1,
            place: DocPlace::Unnamed,
            how: EntryHow::Edit,
            doc: None,
            doc_id: None,
            replica: None,
            opening: false,
            list: std::rc::Weak::new(),
            _hold: None,
        }));
        let first = EntryOpening::begin(&entry).expect("перше відкриття");
        assert!(EntryOpening::begin(&entry).is_err(), "друге, поки йде перше");
        drop(first);
        assert!(EntryOpening::begin(&entry).is_ok(), "перше скінчилось");
    }

    #[test]
    fn draft_follows_edits() {
        let (mut doc, tmp) = doc("");
        let dir = tmp.path();
        let mut a = replica(&doc, 8);
        let op = a.edit([(0..0, "hello")]);
        doc.apply_edit(op, (8, 1));
        let file = Journal::file_of(dir, doc.journal.id());
        let recovered = Journal::recover(&file, Rc::new(journal::Disk::run)).unwrap();
        assert_eq!(recovered.text, "hello");
        doc.undo(false).unwrap();
        assert!(!file.exists(), "збережений документ чернетки не має");
    }
}
