//! Документ в Opsbox (DR-439): вміст одного місця в таборі і порядок дій над
//! ним — текст, формат, відбиток файла, журнал, приймачі реплік, черга запису
//! й життя. Кожен перехід стану — метод документа, а поля поза цим модулем
//! недосяжні: правило документа не може тримати хтось інший. Закритий
//! документ нічого не приймає й чернетки не пише (EK-1.5).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use clock::Global;
use mc_proto::opsbox_capnp::document_listener;
use mc_proto::{convert, textops};
use mc_textfile::{Charset, LineEnding, Reading, TextFormat};
use mc_vfs::{DocPlace, Stamp};
use text::Operation;

use super::registry::Token;
use crate::journal::{self, Change, Journal};
use crate::slot::Slot;

/// Перший номер репліки Pult (`ReplicaId::FIRST_COLLAB_ID`): менші Zed бере
/// для своїх потреб.
const FIRST_REPLICA: u16 = 8;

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

pub(super) use place::Place;

/// Правки за діапазонами: діапазон — у тексті до правок, текст — новий.
pub(super) type Edits = Vec<(Range<usize>, String)>;

/// Правки буфера `buffer` від версії `version`: діапазони — у тексті тієї
/// версії, тож їх можна покласти на будь-який текст, рівний їй.
pub(super) fn edits_since(buffer: &text::Buffer, version: &Global) -> Edits {
    buffer.edits_since::<usize>(version).map(|edit| (edit.old, buffer.text_for_range(edit.new).collect())).collect()
}

/// Копія буфера з усіма правками: текст той самий, і правки, що спираються
/// на будь-яку з них, лягають на копію (відщеплення, пересилання після
/// злиття).
pub(super) fn replay(buffer: &text::Buffer) -> text::Buffer {
    let mut copy = text::Buffer::new_normalized(clock::ReplicaId::LOCAL, buffer.remote_id(), buffer.line_ending(), buffer.base_text().clone());
    copy.apply_ops(buffer.operations().values().cloned());
    copy
}

pub(super) struct Doc {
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
    /// Приймачі реплік Pult, підключених зараз (SC-5.1): їм ідуть правки
    /// інших. У кожної репліки свій слот.
    listeners: BTreeMap<u16, Rc<Slot<document_listener::Client>>>,
    /// Скільки пунктів списків сесій прив'язано до документа (EK-1.4); міняє
    /// лише реєстр.
    lists: u32,
    next_replica: u16,
    /// Стеження за файлом (P-6.3): незмінена копія перечитується.
    watch: Option<crate::watch::Guard>,
    /// Закріплення того, на чому стоїть файл (PT-6.22): архів, сервер, хост
    /// `ops://`. Для розділу документа Markdown — ще й його документ (bigjob
    /// entities EN-1.4): знімок, з яким пишеться розділ, не звільняється LRU
    /// й Free VFSs now, поки документ відкритий.
    hold: Option<mc_vfs::Hold>,
    /// Документ закрито (EK-1.5): нічого не приймає.
    closed: bool,
    /// Черга запису (PT-5.3).
    writes: Rc<WriteQueue>,
}

/// Черга запису документа (PT-5.3): запис, Save As, зміна формату й
/// перечитування одного документа, спільного для реплік усіх сесій, — по
/// одному в порядку надходження. Правки й Undo її не чекають.
#[derive(Default)]
pub(super) struct WriteQueue(RefCell<WriteState>);

#[derive(Default)]
struct WriteState {
    /// Хід зайнято.
    busy: bool,
    /// Виклики, що чекають ходу, у порядку надходження.
    waiting: std::collections::VecDeque<futures::channel::oneshot::Sender<()>>,
}

impl WriteQueue {
    /// Хід: настає, коли скінчились усі, хто прийшов раніше.
    pub(super) async fn turn(self: Rc<Self>) -> WriteTurn {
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
pub(super) struct WriteTurn(Rc<WriteQueue>);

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

/// Стан документа, як його бачать репліки (EN-9.1, SO-6.2): одне значення,
/// і порівнюється, і пишеться в протокол саме воно — поле не можна додати
/// в одне й забути в іншому.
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

impl Published {
    fn write(&self, mut out: mc_proto::opsbox_capnp::replica_state::Builder<'_>) {
        convert::write_doc_place(out.reborrow().init_path(), &self.path);
        out.set_writable(self.writable);
        out.set_unreadable(self.unreadable.as_deref().unwrap_or(""));
        out.set_line_breaks(self.breaks);
        out.set_charset(self.charset.as_str());
        textops::write_version(out.reborrow().init_saved(textops::version_len(&self.saved)), &self.saved);
        out.set_mtime(self.mtime);
        out.set_shared(self.shared);
    }
}

/// Що вийшло із запису: файл тепер такий (`Doc::written`).
pub(super) struct Written {
    pub format: TextFormat,
    pub stamp: Option<Stamp>,
    /// Версія знімка, який записано.
    pub version: Global,
    /// Текст знімка.
    pub text: String,
    /// Позиція збереження журналу на мить знімка (codeReview261017 R-01).
    pub mark: journal::SaveMark,
}

/// Знімок тексту для запису: байти, формат запису, версія, текст і позиція
/// журналу — на одну мить.
pub(super) struct Snapshot {
    pub bytes: Vec<u8>,
    pub format: TextFormat,
    pub version: Global,
    pub text: String,
    pub mark: journal::SaveMark,
}

impl Doc {
    /// Документ над буфером `buffer`, текст якого збігався з файлом на
    /// версії `saved` (прочитано, відновлено з чернетки); `disk` — текст
    /// файла, основа зведення.
    pub(super) fn new(place: Place, buffer: text::Buffer, saved: Global, format: TextFormat, stamp: Option<Stamp>, disk: String, journal: Journal) -> Self {
        Self {
            place,
            buffer,
            format,
            stamp,
            unreadable: None,
            saved,
            disk,
            journal,
            listeners: BTreeMap::new(),
            lists: 0,
            next_replica: FIRST_REPLICA,
            watch: None,
            hold: None,
            closed: false,
            writes: Rc::default(),
        }
    }

    /// Копія для екрана, що відщеплюється Save As (EK-1.7, DJ-4.8): той
    /// самий текст з усіма правками — стільки їх бачить вікно, — і новий
    /// номер з копією історії, чернетки — у `drafts`. Місце й стан
    /// записаного ставить `written`; номери реплік продовжують старі, бо
    /// вони є в історії.
    pub(super) fn fork(&self, drafts: std::path::PathBuf) -> Self {
        let journal = self.journal.fork(uuid::Uuid::new_v4(), drafts);
        Self { next_replica: self.next_replica, ..Self::new(self.place.clone(), replay(&self.buffer), self.saved.clone(), self.format.clone(), None, self.disk.clone(), journal) }
    }

    pub(super) fn path(&self) -> &DocPlace {
        self.place.path()
    }

    pub(super) fn dirty(&self) -> bool {
        self.journal.dirty()
    }

    pub(super) fn lists(&self) -> u32 {
        self.lists
    }

    pub(super) fn is_closed(&self) -> bool {
        self.closed
    }

    /// Номер документа: ним названо його чернетку (DJ-4.2).
    pub(super) fn id(&self) -> uuid::Uuid {
        self.journal.id()
    }

    pub(super) fn buffer_id(&self) -> u64 {
        u64::from(self.buffer.remote_id())
    }

    pub(super) fn format(&self) -> &TextFormat {
        &self.format
    }

    pub(super) fn version(&self) -> Global {
        self.buffer.version()
    }

    pub(super) fn buffer(&self) -> &text::Buffer {
        &self.buffer
    }

    /// Відбитки, за якими перечитування знає файл: прочитаний чи записаний
    /// і той, що текстом не читається.
    pub(super) fn known_stamps(&self) -> (Option<Stamp>, Option<Stamp>) {
        (self.stamp, self.unreadable.as_ref().map(|(stamp, _)| *stamp))
    }

    /// Відбиток файла, з яким звіряється запис у те саме місце.
    pub(super) fn stamp(&self) -> Option<Stamp> {
        self.stamp
    }

    /// Черга запису документа.
    pub(super) fn queue(&self) -> Rc<WriteQueue> {
        self.writes.clone()
    }

    /// Знімок для запису з переносами `lb` (0 — як є).
    pub(super) fn snapshot(&mut self, lb: u8) -> Snapshot {
        let format = self.format.with_line_breaks(lb);
        let text = self.buffer.text();
        Snapshot { bytes: mc_textfile::encode(&text, &format), format, version: self.buffer.version(), text, mark: self.journal.mark() }
    }

    /// Показ документа F3 (FO-2.7, FO-11.2): байти тексту з незбереженими
    /// правками в сторінці й переносах документа, чи він змінений і назва
    /// сторінки.
    pub(super) fn view(&self) -> (Vec<u8>, bool, String) {
        let codepage = self.format.charset.as_ref().map(|charset| charset.name.clone()).unwrap_or_default();
        (mc_textfile::encode(&self.buffer.text(), &self.format), self.buffer.has_edits_since(&self.saved), codepage)
    }

    /// Правки від версії `version`, діапазонами в тексті тієї версії.
    pub(super) fn edits_since(&self, version: &Global) -> Edits {
        edits_since(&self.buffer, version)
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

    /// Зміна стану документа (SO-6.2) і одна публікація наприкінці, якщо
    /// репліки побачать інше. Правки, розіслані всередині, ідуть раніше за
    /// стан (R-469).
    fn update<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        let before = self.published();
        let result = change(self);
        if self.published() != before {
            self.publish(None);
        }
        result
    }

    /// Стан — подією `state` усім реплікам, крім `except`: вона щойно
    /// отримала його знімком.
    fn publish(&self, except: Option<u16>) {
        let state = self.published();
        for (replica, slot) in &self.listeners {
            if Some(*replica) == except {
                continue;
            }
            slot.call(|listener| {
                let mut request = listener.state_request();
                state.write(request.get().init_state());
                request.send().promise
            });
        }
    }

    /// Розіслати правки всім реплікам, крім `from`; 0 — від імені Opsbox,
    /// усім (SO-6.3).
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

    /// Правки репліки `from` з мітками кроків: до основної копії, у журнал
    /// (DJ-1.4) і іншим реплікам.
    pub(super) fn edit(&mut self, from: u16, ops: Vec<(Operation, journal::Tag)>) {
        if self.closed {
            return;
        }
        let mut sent = Vec::with_capacity(ops.len());
        for (op, tag) in ops {
            let version = self.buffer.version();
            let before = self.buffer.snapshot().clone();
            self.buffer.apply_ops([op.clone()]);
            self.journal_step(&before, &version, tag);
            sent.push(op);
        }
        self.broadcast(from, &sent);
    }

    /// Зміни буфера від `version` — у журнал одним кроком з міткою `tag`.
    /// Місце зміни — `new.start`: зміни відсортовані, і в цьому місці
    /// попередні вже застосовані.
    fn journal_step(&mut self, before: &text::BufferSnapshot, version: &Global, tag: journal::Tag) {
        let changes: Vec<Change> = self
            .buffer
            .edits_since::<usize>(version)
            .map(|edit| Change { at: edit.new.start, old: before.text_for_range(edit.old).collect(), new: self.buffer.text_for_range(edit.new).collect() })
            .collect();
        let buffer = &self.buffer;
        self.journal.edited(changes, tag, buffer.len(), || buffer.text());
    }

    /// Правки, набрані в іншому документі (Save As з приєднанням: під час
    /// запису й поки вікно ще не перейшло, DQ-2.1, R-22): діапазони — у
    /// поточному тексті. Від імені Opsbox, у журнал одним кроком, усім
    /// реплікам.
    pub(super) fn carry(&mut self, edits: Edits) {
        if self.closed || edits.is_empty() {
            return;
        }
        let version = self.buffer.version();
        let before = self.buffer.snapshot().clone();
        let op = self.buffer.edit(edits);
        self.journal_step(&before, &version, (0, 0));
        self.broadcast(0, &[op]);
    }

    /// Undo чи Redo історії (DJ-1.6) на прохання репліки `from`: правки —
    /// іншим реплікам, їй — у відповідь із місцем курсора; `None` — нічого.
    /// Повернулись на позицію збереження — `saved` на поточну версію
    /// (DJ-1.7), і новий стан — після правок.
    pub(super) fn undo(&mut self, from: u16, redo: bool) -> Option<(Vec<Operation>, usize)> {
        if self.closed {
            return None;
        }
        let buffer = &self.buffer;
        let replay = if redo { self.journal.redo(buffer.len(), || buffer.text()) } else { self.journal.undo(buffer.len(), || buffer.text()) }?;
        self.update(|doc| {
            let ops: Vec<Operation> = replay.edits.iter().map(|change| doc.buffer.edit([(change.at..change.at + change.old.len(), change.new.as_str())])).collect();
            doc.broadcast(from, &ops);
            if !doc.journal.dirty() {
                doc.saved = doc.buffer.version();
            }
            Some((ops, replay.cursor))
        })
    }

    /// Файл змінився на диску й читається текстом (OP-3.3).
    pub(super) fn reread(&mut self, text: String, stamp: Stamp) {
        if self.closed {
            return;
        }
        self.update(|doc| doc.take_text(text, Some(stamp)));
    }

    /// Файл змінився на диску, але текстом не читається (OP-3.2): текст
    /// лишається, причина — реплікам.
    pub(super) fn unreadable(&mut self, stamp: Stamp, reason: String) {
        if self.closed {
            return;
        }
        self.update(|doc| doc.unreadable = Some((stamp, reason)));
    }

    /// Файл документа переписав інший документ (Save As у відкритий файл,
    /// FL-4.3): на диску тепер `text` у форматі `format`, і документ бере
    /// їх, як перечитаний файл — разом із форматом, бо байти записано ним.
    pub(super) fn rewritten(&mut self, text: String, format: TextFormat, stamp: Option<Stamp>) {
        if self.closed {
            return;
        }
        self.update(|doc| {
            doc.set_format(format);
            doc.take_text(text, stamp);
        });
    }

    /// Текст файла `text`: незмінений буфер бере його й стає збереженим;
    /// змінений людиною — зміну диска зводимо трьома сторонами, і зведене,
    /// що дорівнює диску, теж збережене (R-634). Не зводиться (ті самі
    /// рядки) — буфер і відбиток лишаються, запис спитає «modified in the
    /// meantime»; файл однак читається, тож старої причини нечитності вже
    /// нема (R-984). Правка — усім від імені Opsbox (SO-6.3).
    ///
    /// Історію починає заново лише справжня зміна тексту диска (DJ-1.8):
    /// той самий текст (`touch`, форматер без змін) міняє лише відбиток, а
    /// диск, що став рівним буферу, — лише позицію збереження.
    fn take_text(&mut self, text: String, stamp: Option<Stamp>) {
        self.unreadable = None;
        if text == self.disk {
            self.stamp = stamp;
            let buffer = &self.buffer;
            self.journal.restamped(stamp, || buffer.text());
            return;
        }
        let old = self.buffer.text();
        if old == text {
            self.saved = self.buffer.version();
            self.stamp = stamp;
            self.disk = text;
            let mark = self.journal.mark();
            let place = self.journal.place().to_owned();
            let buffer = &self.buffer;
            self.journal.saved(place, stamp, mark, || buffer.text());
            return;
        }
        let op = if self.dirty() {
            let Some(edits) = mc_diff::merge3(&self.disk, &old, &text) else {
                return;
            };
            (!edits.is_empty()).then(|| self.buffer.edit(edits))
        } else {
            let (range, new) = middle(&old, &text);
            Some(self.buffer.edit([(range, new)]))
        };
        let dirty = self.buffer.text() != text;
        if !dirty {
            self.saved = self.buffer.version();
        }
        self.stamp = stamp;
        self.disk = text;
        // Перечитування починає історію заново (DJ-1.8).
        let buffer = &self.buffer;
        self.journal.reloaded(stamp, dirty, || buffer.text());
        if let Some(op) = op {
            self.broadcast(0, &[op]);
        }
    }

    /// Файл записано (SO-6.2): формат, відбиток, позиція збереження, текст
    /// диска, нове місце (Save As) — однією подією стану. На диску тепер
    /// текст буфера, тож причина нечитності — у минулому (codeReview261011
    /// R-06); позиція збереження й місце — журналу: чернетку геть, а
    /// наступна піде вже з новим місцем (DJ-1.2).
    pub(super) fn written(&mut self, written: Written, place: Option<Place>) {
        if self.closed {
            return;
        }
        self.update(|doc| {
            doc.set_format(written.format);
            doc.stamp = written.stamp;
            doc.saved = written.version;
            doc.disk = written.text;
            doc.unreadable = None;
            let saved_place = place.as_ref().map_or_else(|| doc.path().stored(), |place| place.path().stored());
            let buffer = &doc.buffer;
            doc.journal.saved(saved_place, written.stamp, written.mark, || buffer.text());
            if let Some(place) = place {
                doc.place = place;
            }
        });
    }

    /// Запис у файл документа не вдався (R-976): на диску тепер те, що
    /// встиг записати сам документ, а не чужа зміна. Відбиток стає тим, що
    /// лишилось, і стеження не перечитує недописаного; правки лишаються
    /// незбереженими, а наступний запис не питає «modified in the meantime»
    /// про власний обірваний.
    pub(super) fn write_failed(&mut self, stamp: Option<Stamp>) {
        if self.closed {
            return;
        }
        self.update(|doc| doc.stamp = stamp);
    }

    /// Нова кодова сторінка (I-19.15). Невідома сторінка чи байти, що нею не
    /// складаються, — відмова, і формат лишається тим, яким прочитано текст
    /// (R-12). Незмінений буфер — той самий файл, прочитаний новою сторінкою:
    /// текст міняється, як при перечитуванні (DJ-1.8), без кроку журналу,
    /// тож Undo не вертає старого розшифрування (R-16).
    pub(super) fn set_charset(&mut self, name: &str) -> Result<(), String> {
        if self.closed {
            return Err("The file is no longer open".into());
        }
        let old = self.format.clone();
        let format = TextFormat { charset: Charset::named(name)?, ..old.clone() };
        let reread = match self.stamp.filter(|_| !self.dirty()) {
            Some(stamp) => Some((mc_textfile::decode(mc_textfile::encode(&self.disk, &old), Reading::As(&format))?.into_parts().0, stamp)),
            None => None,
        };
        self.update(|doc| {
            doc.set_format(format);
            if let Some((text, stamp)) = reread {
                doc.take_text(text, Some(stamp));
            }
        });
        Ok(())
    }

    /// Переноси для наступних записів.
    pub(super) fn set_line_breaks(&mut self, lb: u8) {
        if self.closed {
            return;
        }
        let format = self.format.with_line_breaks(lb);
        self.update(|doc| doc.set_format(format));
    }

    /// Новий формат: формат пише Opsbox, а репліки показують його й кодують
    /// ним блок (archReview261011 §9.6).
    fn set_format(&mut self, format: TextFormat) {
        self.journal.formatted(journal_format(&format));
        self.format = format;
    }

    /// Пункт прив'язано (EK-1.4).
    pub(super) fn bound(&mut self, _: &Token) {
        self.update(|doc| doc.lists += 1);
    }

    /// Пункт відв'язано; повертає, чи пунктів більше нема.
    pub(super) fn unbound(&mut self, _: &Token) -> bool {
        self.update(|doc| {
            doc.lists = doc.lists.saturating_sub(1);
            doc.lists == 0
        })
    }

    /// Документ закривається (EK-1.5): журнал прибирає чернетку, якщо
    /// незбережене викидається; стеження й утримання місця — геть, і
    /// репліки більше нічого не отримують.
    pub(super) fn close(&mut self, _: &Token, discard: bool) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.journal.closed(discard);
        self.watch = None;
        self.hold = None;
        self.listeners.clear();
    }

    /// Стеження за файлом і утримання місця (P-6.3, PT-6.22); закритому —
    /// ні.
    pub(super) fn set_watch(&mut self, watch: Option<crate::watch::Guard>, hold: Option<mc_vfs::Hold>) {
        if !self.closed {
            self.watch = watch;
            self.hold = hold;
        }
    }

    /// Стеження наново (DQ-3.1): утримання місця лишається.
    pub(super) fn rewatch(&mut self, watch: Option<crate::watch::Guard>) {
        if !self.closed {
            self.watch = watch;
        }
    }

    /// Нова репліка Pult: номер, слот приймача зі знімком першою подією
    /// (EN-9.1) — правки від відкриття поверх тексту основи — і текст
    /// основи для потоку — без копії: спільні вузли Rope. Закритий документ
    /// репліки не дає.
    pub(super) fn add_listener(&mut self, listener: document_listener::Client) -> Option<(u16, Rc<Slot<document_listener::Client>>, text::Rope)> {
        if self.closed {
            return None;
        }
        let replica = self.next_replica;
        self.next_replica += 1;
        let slot = Rc::new(Slot::default());
        let ops: Vec<Operation> = self.buffer.operations().values().cloned().collect();
        slot.attach(None, listener, &Listening { doc: self, ops: &ops });
        self.listeners.insert(replica, slot.clone());
        Some((replica, slot, self.buffer.base_text().clone()))
    }

    /// Pult підключився знову (P-5.8): приймач у слот `slot` і правки, яких
    /// його копія ще не бачила (`version`), знімком. Закритий — `false`.
    pub(super) fn attach_listener(&mut self, replica: u16, slot: &Rc<Slot<document_listener::Client>>, listener: document_listener::Client, version: &Global) -> bool {
        if self.closed {
            return false;
        }
        self.listeners.insert(replica, slot.clone());
        let missing: Vec<Operation> = self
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
        slot.attach(None, listener, &Listening { doc: self, ops: &missing });
        self.publish(Some(replica));
        true
    }

    /// Приймач репліки — геть: вона пішла чи переходить в інший документ.
    pub(super) fn take_listener(&mut self, replica: u16) -> Option<Rc<Slot<document_listener::Client>>> {
        self.listeners.remove(&replica)
    }

    /// Приймач репліки, що перейшла сюди з документа, від якого цей
    /// відщеплено: її копія вже має всі правки.
    pub(super) fn put_listener(&mut self, replica: u16, slot: Rc<Slot<document_listener::Client>>) {
        if !self.closed {
            self.listeners.insert(replica, slot);
        }
    }
}

/// Знімок для приймача — першою подією (EN-9.1, правило дзеркал §0.4,
/// п. 4): стан, правки, яких копія Pult ще не бачила, і версія основної
/// копії. Ставиться разом із приймачем (`Slot::attach`).
struct Listening<'a> {
    doc: &'a Doc,
    ops: &'a [Operation],
}

impl crate::slot::Current<document_listener::Client> for Listening<'_> {
    fn current(&self, slot: &Slot<document_listener::Client>) {
        let state = self.doc.published();
        slot.call(|listener| {
            let mut request = listener.snapshot_request();
            state.write(request.get().init_state());
            textops::write_ops(request.get().init_ops(self.ops.len() as u32), self.ops);
            let version = self.doc.buffer.version();
            textops::write_version(request.get().init_version(textops::version_len(&version)), &version);
            request.send().promise
        });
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
pub(super) fn journal_format(format: &TextFormat) -> journal::Format {
    let breaks = match (format.cr_breaks, format.line_ending) {
        (true, _) => 3,
        (false, LineEnding::Windows) => 2,
        (false, LineEnding::Unix) => 1,
    };
    journal::Format { charset: charset_name(format), breaks }
}

/// Сторінка формату — як її несе протокол: "" — UTF-8.
fn charset_name(format: &TextFormat) -> String {
    format.charset.as_ref().map_or(String::new(), |c| c.name.clone())
}

/// Відмінна середина двох текстів: діапазон у старому й новий текст — одна
/// правка замість заміни всього (курсори поза нею лишаються на місці).
fn middle<'a>(old: &str, new: &'a str) -> (Range<usize>, &'a str) {
    use mc_textfile::usertext::UserText as _;
    let (old_range, new_range) = mc_textfile::usertext::changed_middle(old, new);
    (old_range.start.get()..old_range.end.get(), new.part(new_range))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use clock::ReplicaId;
    use text::BufferId;
    use uuid::Uuid;

    /// Каталог журналів тесту: зникає разом зі значенням.
    pub(crate) fn temp() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("docs-").tempdir().unwrap()
    }

    /// Документ без імені над текстом `text`, журнал — у тимчасовому
    /// каталозі, дії з файлом — одразу.
    pub(crate) fn doc(text: &str) -> (Doc, tempfile::TempDir) {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let buffer = text::Buffer::new_normalized(ReplicaId::LOCAL, BufferId::new(1).unwrap(), LineEnding::Unix, text::Rope::from(text));
        let format = TextFormat::default();
        let journal = Journal::new(Uuid::new_v4(), mc_vfs::Stored::default(), journal_format(&format), None, dir.clone(), Rc::new(journal::Disk::run));
        let saved = buffer.version();
        (Doc::new(Place::probe(DocPlace::Unnamed), buffer, saved, format, None, text.into(), journal), tmp)
    }

    /// Репліка Pult над тим самим текстом.
    pub(crate) fn replica(doc: &Doc, id: u16) -> text::Buffer {
        let mut buffer = text::Buffer::new_normalized(ReplicaId::new(id), doc.buffer.remote_id(), LineEnding::Unix, doc.buffer.base_text().clone());
        buffer.apply_ops(doc.buffer.operations().values().cloned());
        buffer
    }

    fn stamp(mtime: i64) -> Stamp {
        Stamp { mtime, size: 1, nsec: 0 }
    }

    #[test]
    fn набране_під_час_save_as_переходить_у_документ_цілі() {
        // Знімок записано у файл цілі, ціль перечитала його; потім у старий
        // документ лягли дві правки — вони мають дійти до цілі (DQ-2.1).
        let (mut old, _a) = doc("hello world");
        let snapshot = old.buffer.version();
        let mut pult = replica(&old, 8);
        let op = pult.edit([(5..5, ",")]);
        old.edit(8, vec![(op, (8, 1))]);
        let op = pult.edit([(12..12, "!")]);
        old.edit(8, vec![(op, (8, 2))]);
        let (mut target, _b) = doc("hello world");
        target.carry(old.edits_since(&snapshot));
        assert_eq!(target.buffer.text(), "hello, world!");
        assert!(target.dirty());
    }

    #[test]
    fn undo_takes_last_step_of_any_replica() {
        let (mut doc, _tmp) = doc("abc");
        let mut a = replica(&doc, 8);
        let mut b = replica(&doc, 9);
        let op = a.edit([(3..3, "1")]);
        doc.edit(8, vec![(op.clone(), (8, 1))]);
        b.apply_ops([op]);
        let op = b.edit([(0..1, "X")]);
        doc.edit(9, vec![(op, (9, 1))]);
        assert_eq!(doc.buffer.text(), "Xbc1");
        assert!(doc.dirty());
        // Скасовується правка вікна b, хоч просить вікно a.
        let (ops, cursor) = doc.undo(8, false).unwrap();
        a.apply_ops(ops);
        assert_eq!(doc.buffer.text(), "abc1");
        assert_eq!(a.text(), "abc1");
        assert_eq!(cursor, 0);
        doc.undo(8, false).unwrap();
        assert_eq!(doc.buffer.text(), "abc");
        // Позиція збереження: `saved` — поточна версія, буфер не змінений.
        assert!(!doc.dirty());
        assert!(!doc.buffer.has_edits_since(&doc.saved));
        assert!(doc.undo(8, false).is_none());
        doc.undo(8, true).unwrap();
        assert_eq!(doc.buffer.text(), "abc1");
        assert!(doc.dirty());
    }

    #[test]
    fn multi_range_edit_undoes_exactly() {
        let (mut doc, _tmp) = doc("one two three");
        let mut a = replica(&doc, 8);
        let op = a.edit([(0..3, "1"), (4..7, "22"), (8..13, "")]);
        doc.edit(8, vec![(op, (8, 1))]);
        assert_eq!(doc.buffer.text(), "1 22 ");
        doc.undo(8, false).unwrap();
        assert_eq!(doc.buffer.text(), "one two three");
    }

    /// PT-5.3: ходи — у порядку надходження; кинутий до ходу пропускається,
    /// кинутий після того, як хід йому вже віддано, віддає його далі.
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

    #[test]
    fn draft_follows_edits() {
        let (mut doc, tmp) = doc("");
        let dir = tmp.path();
        let mut a = replica(&doc, 8);
        let op = a.edit([(0..0, "hello")]);
        doc.edit(8, vec![(op, (8, 1))]);
        let file = Journal::file_of(dir, doc.journal.id());
        let recovered = Journal::recover(&file, Rc::new(journal::Disk::run)).unwrap();
        assert_eq!(recovered.text, "hello");
        doc.undo(8, false).unwrap();
        assert!(!file.exists(), "збережений документ чернетки не має");
    }

    /// Зведення трьома сторонами, що дало текст диска, лишає документ
    /// незміненим (R-634): людина набрала те саме, що з'явилось на диску.
    #[test]
    fn merge_equal_to_disk_is_saved() {
        let (mut doc, _tmp) = doc("one\ntwo\n");
        let mut a = replica(&doc, 8);
        let op = a.edit([(4..7, "TWO")]);
        doc.edit(8, vec![(op, (8, 1))]);
        assert!(doc.dirty());
        doc.reread("one\nTWO\n".into(), stamp(2));
        assert_eq!(doc.buffer.text(), "one\nTWO\n");
        assert!(!doc.dirty());
        assert!(!doc.buffer.has_edits_since(&doc.saved));
    }

    /// Зміна диска, що не зводиться, лишає текст і відбиток, але знімає стару
    /// причину нечитності: файл знову читається (R-984).
    #[test]
    fn unmerged_change_forgets_unreadable() {
        let (mut doc, _tmp) = doc("one\n");
        let mut a = replica(&doc, 8);
        let op = a.edit([(0..3, "ONE")]);
        doc.edit(8, vec![(op, (8, 1))]);
        doc.unreadable(stamp(2), "bad bytes".into());
        doc.reread("uno\n".into(), stamp(3));
        assert_eq!(doc.buffer.text(), "ONE\n");
        assert!(doc.dirty());
        assert_eq!(doc.known_stamps(), (None, None));
    }

    /// Диск переписано тим самим текстом (`touch`): історія лишається, і
    /// в незбереженого документа теж — з позицією збереження (DJ-1.8).
    #[test]
    fn same_text_reread_keeps_history() {
        let (mut doc, _tmp) = doc("abc");
        let mut a = replica(&doc, 8);
        let op = a.edit([(3..3, "1")]);
        doc.edit(8, vec![(op, (8, 1))]);
        // Чистий документ: збережене — «abc1», потім `touch`.
        doc.reread("abc".into(), stamp(2));
        assert!(doc.dirty());
        assert_eq!(doc.known_stamps().0, Some(stamp(2)));
        assert_eq!(doc.journal.stamp(), Some(stamp(2)));
        doc.undo(8, false).expect("Undo незбереженої правки лишився");
        assert_eq!(doc.buffer.text(), "abc");
        assert!(!doc.dirty(), "позиція збереження не загубилась");
        doc.reread("abc".into(), stamp(3));
        doc.undo(8, true).expect("Redo лишився");
        assert_eq!(doc.buffer.text(), "abc1");
    }

    /// Диск став рівним буферу: документ збережений, а Undo лишився.
    #[test]
    fn disk_equal_to_buffer_keeps_history() {
        let (mut doc, _tmp) = doc("abc");
        let mut a = replica(&doc, 8);
        let op = a.edit([(3..3, "1")]);
        doc.edit(8, vec![(op, (8, 1))]);
        doc.reread("abc1".into(), stamp(2));
        assert!(!doc.dirty());
        doc.undo(8, false).expect("Undo лишився");
        assert_eq!(doc.buffer.text(), "abc");
        assert!(doc.dirty(), "диск тепер «abc1»");
    }

    /// Закритий документ нічого не приймає й чернетки не пише (EK-1.5).
    #[test]
    fn closed_doc_takes_nothing() {
        let (mut doc, tmp) = doc("abc");
        doc.close(&Token::test(), true);
        let mut a = replica(&doc, 8);
        let op = a.edit([(0..0, "x")]);
        doc.edit(8, vec![(op, (8, 1))]);
        doc.reread("zzz".into(), stamp(2));
        assert_eq!(doc.buffer.text(), "abc");
        assert!(!Journal::file_of(tmp.path(), doc.journal.id()).exists(), "чернетки-сироти нема");
        assert!(doc.add_listener(capnp_rpc::new_client(NoListener)).is_none());
    }

    struct NoListener;
    impl document_listener::Server for NoListener {}
}
