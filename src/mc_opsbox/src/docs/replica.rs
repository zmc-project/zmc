//! Репліка документа (DR-439) — ручка вікна на документ, і об'єкт `Document`
//! протоколу над нею. Документ репліки міняє лише вона сама, і лише двома
//! переходами Save As: відщеплення (екран іде в новий документ) і злиття
//! (екран стає екраном іншого документа). Виклик репліки бере хід у черзі
//! того документа, у якому вона є, коли робота починається; репліка, що
//! пішла, нічого не пише.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use clock::Global;
use mc_proto::opsbox_capnp::{document, document_listener, saved};
use mc_proto::{convert, textops};
use mc_vfs::{DocPlace, Stamp, VfsError, VfsPath};
use text::Operation;

use super::doc::{Doc, Place, Snapshot, WriteTurn, Written, edits_since, replay};
use super::entry::{Entry, SessionList};
use super::registry::Docs;
use super::{Drafts, stamp_of};
use crate::journal;
use crate::server::spawn_local;
use crate::slot::Slot;
use crate::vfs_calls::{blocking, put};

/// Репліка документа, що належить пункту списку сесії: живе й без
/// підключеного Pult (P-5.8), іде, коли пункт закрито чи вікно його вже не
/// показує.
pub(super) struct Replica {
    id: u16,
    bond: RefCell<Bond>,
    /// Пункт репліки: Save As переводить його на інший документ.
    entry: Weak<RefCell<Entry>>,
    docs: Rc<RefCell<Docs>>,
    /// Приймач Pult (SC-5.1): об'єкт документа старого з'єднання, що зникає
    /// пізно, не знімає приймача, поставленого повторним підключенням.
    listener: Rc<Slot<document_listener::Client>>,
    /// Чернетки валізи сесії цієї репліки: документ, відщеплений нею Save As,
    /// пише чернетки сюди, а не у валізу першого відкривача
    /// (codeReview261006 WGF #61).
    drafts: Drafts,
}

/// Чий документ у репліки.
enum Bond {
    /// Репліка документа.
    Live(Rc<RefCell<Doc>>),
    /// Екран Save As став екраном іншого документа (FL-4.3), але вікно ще
    /// пише в цю репліку, поки не перейде на нову: набране — у ціль (R-22).
    Joined(Box<Forward>),
    /// Репліка пішла: пункт закрито чи вікно його не показує.
    Left,
}

/// Набране у вікні після злиття — у документ цілі. Правки вікна спираються
/// на старий документ, тож лягають спершу на тінь — копію його тексту, що
/// дорівнювала цілі в мить злиття, — а різниця тіні йде в ціль. Старий
/// документ правок не отримує: він або закритий, або належить іншим вікнам.
struct Forward {
    target: Rc<RefCell<Doc>>,
    shadow: text::Buffer,
    /// Версія цілі, на якій її текст дорівнює тіні.
    sync: Global,
}

impl Forward {
    fn edit(&mut self, ops: impl IntoIterator<Item = Operation>) {
        let mut target = self.target.borrow_mut();
        if target.is_closed() {
            return;
        }
        // Правки інших вікон цілі з миті, коли тінь із нею збігалась, — і в
        // тінь: правка вікна тоді лягає на ціль тими самими діапазонами.
        let foreign = target.edits_since(&self.sync);
        if !foreign.is_empty() {
            self.shadow.edit(foreign);
        }
        let version = self.shadow.version();
        self.shadow.apply_ops(ops);
        target.carry(edits_since(&self.shadow, &version));
        self.sync = target.version();
    }
}

impl Replica {
    /// Документ живої репліки.
    pub(super) fn doc(&self) -> Option<Rc<RefCell<Doc>>> {
        match &*self.bond.borrow() {
            Bond::Live(doc) => Some(doc.clone()),
            _ => None,
        }
    }

    /// Репліка жива в документі `doc`.
    fn lives_in(&self, doc: &Rc<RefCell<Doc>>) -> bool {
        self.doc().is_some_and(|live| Rc::ptr_eq(&live, doc)) && !doc.borrow().is_closed()
    }

    /// Вікно показує репліку зараз: вона жива, і Pult на ній.
    pub(super) fn showing(&self) -> bool {
        self.doc().is_some() && self.listener.is_set()
    }

    /// Хід у черзі запису документа репліки (PT-5.3). Репліка за час
    /// очікування перейшла в інший документ (відщеплення) — хід віддається,
    /// і виклик стає в чергу нового: виклик належить репліці, а хід —
    /// документу, у якому вона є, коли робота починається.
    async fn turn(&self) -> Result<(Rc<RefCell<Doc>>, WriteTurn), VfsError> {
        loop {
            let doc = self.doc().ok_or(VfsError::NotFound)?;
            let queue = doc.borrow().queue();
            let turn = queue.turn().await;
            if self.lives_in(&doc) {
                return Ok((doc, turn));
            }
            if self.doc().is_some_and(|now| Rc::ptr_eq(&now, &doc)) {
                // Документ закрито під живою реплікою: його вже нема.
                return Err(VfsError::NotFound);
            }
        }
    }

    /// Об'єкт документа епохи `epoch` зник (обрив, Pult кинув його): правки
    /// інших реплік йому більше не йдуть, якщо приймач досі його.
    fn detach(&self, epoch: u64) {
        self.listener.lost(epoch);
    }

    /// Pult підключився знову (P-5.8): приймач і правки, яких його копія
    /// ще не бачила (`version`). Документ закрила людина в іншому вікні чи
    /// репліка пішла — відмова.
    pub(super) fn attach(&self, listener: document_listener::Client, version: &Global) -> Result<(), VfsError> {
        let doc = self.doc().ok_or(VfsError::NotFound)?;
        let attached = doc.borrow_mut().attach_listener(self.id, &self.listener, listener, version);
        if attached { Ok(()) } else { Err(VfsError::NotFound) }
    }

    /// Репліка йде з документа: пункт закрито чи вікно його вже не
    /// показує. Документ живе, доки до нього прив'язано хоч один пункт
    /// (EK-1.5).
    pub(super) fn leave(&self) {
        if let Bond::Live(doc) = self.bond.replace(Bond::Left) {
            doc.borrow_mut().take_listener(self.id);
        }
    }

    /// Правки вікна з мітками кроків.
    fn edit(&self, ops: Vec<(Operation, journal::Tag)>) {
        match &mut *self.bond.borrow_mut() {
            Bond::Live(doc) => doc.borrow_mut().edit(self.id, ops),
            Bond::Joined(forward) => forward.edit(ops.into_iter().map(|(op, _)| op)),
            Bond::Left => log::debug!("document: edits of a replica that has left dropped"),
        }
    }

    /// Undo чи Redo історії документа; репліка, що вже не жива, — нічого.
    fn undo(&self, redo: bool) -> Option<(Vec<Operation>, usize)> {
        let doc = self.doc()?;
        doc.borrow_mut().undo(self.id, redo)
    }

    /// Save As документа, що стоїть ще в інших пунктах (EK-1.7, DJ-4.8):
    /// екран іде в новий документ з тим самим текстом та історією, і правки
    /// вікна відтепер ідуть лише туди. Під ходом старого документа: виклики,
    /// що чекають у його черзі, підуть за реплікою.
    fn split(&self, from: &Rc<RefCell<Doc>>, written: Written, place: Place) {
        let doc = Rc::new(RefCell::new(from.borrow().fork(self.drafts.dir())));
        let slot = from.borrow_mut().take_listener(self.id);
        if let Some(slot) = slot {
            doc.borrow_mut().put_listener(self.id, slot);
        }
        *self.bond.borrow_mut() = Bond::Live(doc.clone());
        if let Some(entry) = self.entry.upgrade() {
            entry.borrow_mut().bind_to(&self.docs, doc.clone());
        }
        // Стан новому документу — один раз, уже з новим місцем і
        // відбитком (SO-6.2).
        doc.borrow_mut().written(written, Some(place));
        Docs::register(&self.docs, &doc);
    }

    /// Екран переходить в документ `target` (FL-4.3): приймач старого
    /// документа — геть, а набране, поки вікно не взяло нову репліку, — у
    /// ціль через тінь. Текст цілі зараз дорівнює тексту `from`.
    fn join(&self, from: &Rc<RefCell<Doc>>, target: &Rc<RefCell<Doc>>) {
        let shadow = {
            let mut from = from.borrow_mut();
            from.take_listener(self.id);
            replay(from.buffer())
        };
        let sync = target.borrow().version();
        *self.bond.borrow_mut() = Bond::Joined(Box::new(Forward { target: target.clone(), shadow, sync }));
    }
}

/// Нова репліка документа `doc` для пункту `entry`: знімок — першою подією
/// приймача, текст основи — потоком у `sink` (P-5.3: розмір файла нічим не
/// обмежений). Відкриття, що впало чи скасоване, репліку прибирає.
pub(super) async fn open_replica(
    docs: Rc<RefCell<Docs>>,
    doc: Rc<RefCell<Doc>>,
    entry: Weak<RefCell<Entry>>,
    drafts: Drafts,
    listener: document_listener::Client,
    sink: mc_proto::opsbox_capnp::byte_sink::Client,
) -> Result<Opened, VfsError> {
    let (id, slot, base) = doc.borrow_mut().add_listener(listener).ok_or(VfsError::NotFound)?;
    let replica = Rc::new(Replica { id, bond: RefCell::new(Bond::Live(doc)), entry, docs, listener: slot, drafts });
    let mut unclaimed = Unclaimed(Some(replica));
    let mut sent = 0;
    while sent < base.len() {
        let end = base.len().min(sent + 64 * 1024);
        let mut chunk = Vec::with_capacity(end - sent);
        for piece in base.bytes_in_range(sent..end) {
            chunk.extend_from_slice(piece);
        }
        sent = end;
        let mut write = sink.write_request();
        write.get().set_chunk(&chunk);
        write.send().await.map_err(|err| VfsError::Protocol(err.to_string()))?;
    }
    sink.end_request().send().promise.await.map_err(|err| VfsError::Protocol(err.to_string()))?;
    let replica = unclaimed.0.take().expect("replica is claimed once");
    Ok(Opened { replica, size: 0, pos: None })
}

/// Репліка, поставлена в документ, але ще не віддана Pult: відкриття впало
/// чи скасоване — репліка йде з документа (пункт лишається).
struct Unclaimed(Option<Rc<Replica>>);

impl Drop for Unclaimed {
    fn drop(&mut self) {
        if let Some(replica) = self.0.take() {
            replica.leave();
        }
    }
}

/// Щойно відкритий документ: об'єкт для Pult і стан для відповіді, разом із
/// розміром файла й позицією пункту (PT-5.8).
pub(super) struct Opened {
    replica: Rc<Replica>,
    pub size: u64,
    pub pos: Option<mc_textfile::FilePos>,
}

impl Opened {
    pub(super) fn replica(&self) -> Rc<Replica> {
        self.replica.clone()
    }

    /// Відповідь на відкриття — те, що визначає об'єкт: репліка й буфер;
    /// стан — знімком приймача (EN-9.1).
    pub(super) fn write(self, mut out: mc_proto::opsbox_capnp::document_state::Builder<'_>) {
        out.set_replica(self.replica.id);
        out.set_buffer_id(self.replica.doc().map_or(0, |doc| doc.borrow().buffer_id()));
        out.set_size(self.size);
        if let Some(pos) = &self.pos {
            convert::write_file_pos(out.reborrow().init_pos(), pos);
        }
        out.set_document(document_client(self.replica));
    }
}

/// Об'єкт документа для Pult над реплікою пункту.
pub(super) fn document_client(replica: Rc<Replica>) -> document::Client {
    let epoch = replica.listener.epoch().unwrap_or(0);
    capnp_rpc::new_client(DocumentImpl { replica, epoch })
}

struct DocumentImpl {
    replica: Rc<Replica>,
    /// Епоха приймача, з яким віддано об'єкт.
    epoch: u64,
}

impl Drop for DocumentImpl {
    fn drop(&mut self) {
        // Обрив чи Pult кинув об'єкт: репліка лишається в сесії (P-5.8).
        // Приймач — лише свій: після повторного підключення він уже новий.
        self.replica.detach(self.epoch);
    }
}

enum SaveOutcome {
    /// Записано; номери пунктів сесії, знятих тим, що пункт перейшов на нове
    /// місце (SPEC save-end SE-4.1).
    Saved(Option<Stamp>, Vec<u64>),
    /// Save As приєднав екран до відкритого документа (SPEC §45.4): репліка
    /// пункту в ньому (PT-5.12) і зняті пункти сесії.
    Joined(Opened, Vec<u64>),
    Modified,
}

/// Куди віддати репліку документа, у який уллється Save As (PT-5.12).
struct Join {
    listener: document_listener::Client,
    text: mc_proto::opsbox_capnp::byte_sink::Client,
}

fn write_saved(mut out: saved::Builder<'_>, outcome: SaveOutcome) {
    let dropped = match outcome {
        SaveOutcome::Saved(stamp, dropped) => {
            out.set_saved(stamp.map_or(0, |stamp| stamp.mtime));
            dropped
        }
        SaveOutcome::Joined(opened, dropped) => {
            opened.write(out.reborrow().init_joined());
            dropped
        }
        SaveOutcome::Modified => {
            out.reborrow().init_modified();
            Vec::new()
        }
    };
    let mut list = out.init_dropped(dropped.len() as u32);
    for (index, number) in dropped.into_iter().enumerate() {
        list.set(index as u32, number);
    }
}

/// Робота запису — задачею, а не майбутнім виклику (R-892): кинутий виклик
/// (обрив, Pult закрив вікно) не віддає хід черги посеред запису — задача
/// допише файл і оновить стан документа, а Pult побачить його подією стану.
/// Хід задача отримує готовим (SPEC save-end SE-5.1): виклик, кинутий до
/// свого ходу, черга пропускає.
async fn detached<T: 'static>(job: impl std::future::Future<Output = Result<T, VfsError>> + 'static) -> Result<T, VfsError> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    spawn_local(async move {
        let _ = sender.send(job.await);
    });
    receiver.await.unwrap_or_else(|_| Err(VfsError::Protocol("the document thread has stopped".into())))
}

/// Запис документа репліки в `target` (нема — у його місце) з переносами
/// `lb` (0 — як є). Місце, знімок, відбиток і формат — коли настав хід
/// (PT-5.3, PT-2.5). Режим збереження один — на місці (SPEC §45.2).
/// `join` — приймач і потік тексту для репліки документа, у який запис
/// уллється (Save As, PT-5.12). Ходи береться тут, у виклику, а робота
/// після них — задачею документа (SPEC save-end SE-5.1, FL-2.4c).
async fn save(replica: Rc<Replica>, target: Option<VfsPath>, lb: u8, check_modified: bool, join: Option<Join>) -> Result<SaveOutcome, VfsError> {
    let place = target.as_ref().map_or_else(|| replica.doc().map_or_else(|| "?".into(), |doc| format!("{:?}", doc.borrow().path())), |target| format!("{target:?}"));
    let outcome = match turns(&replica, target, join).await {
        Ok(turned) => detached(write_turned(replica, turned, lb, check_modified)).await,
        Err(err) => Err(err),
    };
    match &outcome {
        Ok(SaveOutcome::Saved(..)) => log::info!("document {place}: saved"),
        Ok(SaveOutcome::Joined(..)) => log::info!("document {place}: saved into the open document"),
        Ok(SaveOutcome::Modified) => log::info!("document {place}: changed on disk, not saved"),
        Err(err) => log::info!("document {place}: not saved: {err}"),
    }
    outcome
}

/// Запис, що дочекався своїх ходів: куди він піде і ходи черг, які він
/// тримає, поки пише.
enum Turned {
    /// У власне місце документа чи в нове, ще нічиє.
    Own { doc: Rc<RefCell<Doc>>, _turn: WriteTurn, path: VfsPath, same: bool },
    /// У файл, відкритий іншим документом (FL-4.3): хід і його черги.
    Join { doc: Rc<RefCell<Doc>>, _turn: WriteTurn, target: Rc<RefCell<Doc>>, _target_turn: WriteTurn, path: VfsPath, join: Join },
}

/// Ходи запису (PT-5.3): документа репліки, а для Save As у відкритий
/// документ — ще й цілі (DQ-1.2). Чекає їх сам виклик: кинутий до ходу, він
/// виходить із черги, і запису не буде (R-120).
async fn turns(replica: &Rc<Replica>, target: Option<VfsPath>, join: Option<Join>) -> Result<Turned, VfsError> {
    let (doc, turn) = replica.turn().await?;
    let place = doc.borrow().path().clone();
    // Документ без імені записує Save As; Save тут — відмова.
    let path = match (target, place) {
        (Some(path), _) | (None, DocPlace::Path(path)) => path,
        (None, DocPlace::Unnamed) => return Err(VfsError::Unsupported),
    };
    let same = doc.borrow().path().path() == Some(&path);
    if !same {
        let other = replica.docs.borrow().open_doc(&path);
        if let Some(target) = other {
            let join = join.ok_or_else(|| VfsError::Protocol("Save As without a listener".into()))?;
            if target.borrow().dirty() {
                return Err(join_refused());
            }
            let queue = target.borrow().queue();
            let target_turn = queue.turn().await;
            return Ok(Turned::Join { doc, _turn: turn, target, _target_turn: target_turn, path, join });
        }
    }
    Ok(Turned::Own { doc, _turn: turn, path, same })
}

/// Запис після ходів — задачею документа; ходи віддаються, коли вона
/// скінчиться.
async fn write_turned(replica: Rc<Replica>, turned: Turned, lb: u8, check_modified: bool) -> Result<SaveOutcome, VfsError> {
    match turned {
        Turned::Own { doc, _turn, path, same } => write_own(&replica, &doc, path, same, lb, check_modified).await,
        Turned::Join { doc, _turn, target, _target_turn, path, join } => join_into(&replica, &doc, target, path, lb, join).await,
    }
}

/// Відмова Save As у документ, що має незбережені правки (FL-4.3).
fn join_refused() -> VfsError {
    VfsError::Io("The file is open in another editor with unsaved changes".into())
}

/// Що вийшло із запису в пулі.
enum Wrote {
    /// Файл змінив хтось інший, відколи його прочитано.
    Modified,
    /// Записано: відбиток і місце, пораховане заново для того самого шляху.
    Saved(Option<Stamp>, Place),
    /// Запис обірвався; відбиток того, що лишилось.
    Failed(VfsError, Option<Stamp>),
}

/// Запис у власне місце документа чи в нове, ще нічиє (Save As). Переноси
/// Save As — лише формат цього запису (OP-3.5): документ бере їх, тільки
/// коли файл записано й документ відтепер про нього.
async fn write_own(replica: &Rc<Replica>, doc: &Rc<RefCell<Doc>>, path: VfsPath, same: bool, lb: u8, check_modified: bool) -> Result<SaveOutcome, VfsError> {
    let _claim = if same { None } else { Some(Docs::claim(&replica.docs, &path)?) };
    let (Snapshot { bytes, format, version, text, mark }, known) = {
        let mut doc = doc.borrow_mut();
        let known = doc.stamp().filter(|_| same);
        (doc.snapshot(lb), known)
    };
    let target = path.clone();
    let wrote = blocking(move || {
        // Правило цілі розділу Markdown — раніше за питання «Modified»: його
        // відмову «Save anyway» не обійде (MD-9.2, SPEC section-write
        // SW-1.3); пише за ним сама ціль, квитком `known`.
        mc_vfs::block_on(mc_vfs::may_write(&target, known))?;
        if check_modified && known.is_some() && stamp_of(&target) != known {
            return Ok(Wrote::Modified);
        }
        // Запис у місце: на місці, з `fsync` — чернетку можна прибирати
        // лише після нього (SPEC §45.2). Квиток наступного запису дає ціль
        // розділу сама (SW-1.4), решта — stat місця.
        let stamp = match mc_vfs::block_on(mc_vfs::write_all(&target, bytes, known)) {
            Ok(given) => given.or_else(|| stamp_of(&target)),
            Err(err) => return Ok(Wrote::Failed(err, stamp_of(&target))),
        };
        // Місце — заново й для того самого шляху: Save As з тим самим ім'ям
        // після `chmod u+w` знімає `[read-only]` (FL-4.1, codeReview261011
        // R-05).
        Ok(Wrote::Saved(stamp, Place::probe(DocPlace::Path(target))))
    })
    .await?;
    let (stamp, place) = match wrote {
        Wrote::Modified => return Ok(SaveOutcome::Modified),
        Wrote::Failed(err, stamp) => {
            if same {
                doc.borrow_mut().write_failed(stamp);
            }
            return Err(err);
        }
        Wrote::Saved(stamp, place) => (stamp, place),
    };
    let written = Written { format, stamp, version, text, mark };
    if same {
        // Файл документа тепер такий, хоч би екран, що записував, уже й
        // закрили.
        doc.borrow_mut().written(written, Some(place));
        return Ok(SaveOutcome::Saved(stamp, Vec::new()));
    }
    // Екран закрили, поки файл писався: записане — нічиє, документ лишається
    // про своє місце.
    if !replica.lives_in(doc) {
        return Err(VfsError::NotFound);
    }
    if doc.borrow().lists() > 1 {
        // Документ стоїть ще в інших пунктах (EK-1.7): нове місце — лише
        // цього екрана, решта лишається на старому файлі.
        replica.split(doc, written, place);
    } else {
        let old = doc.borrow().path().path().cloned();
        doc.borrow_mut().written(written, Some(place));
        Docs::moved(&replica.docs, doc, old);
    }
    // Пункт тепер про інший файл чи документ: двійник на новому місці — геть,
    // список — на диск (EK-1.3, EK-5.3, SPEC save-end SE-4.1).
    let dropped = replica.entry.upgrade().map(|entry| SessionList::moved(&entry)).unwrap_or_default();
    Ok(SaveOutcome::Saved(stamp, dropped))
}

/// Save As у файл, відкритий іншим документом (FL-4.3), під ходами обох
/// черг (`turns`, PT-5.3, DQ-1.2). З незбереженими правками — відмова:
/// нічиї правки не пропадають мовчки. Без них — вміст пишеться туди, той
/// документ бере записане, і пункт екрана стає пунктом цього документа на
/// його місці (двійник цієї сесії знімається, SPEC save-end SE-4.1);
/// репліку в ньому віддає ця сама відповідь (PT-5.12).
async fn join_into(replica: &Rc<Replica>, doc: &Rc<RefCell<Doc>>, target: Rc<RefCell<Doc>>, path: VfsPath, lb: u8, join: Join) -> Result<SaveOutcome, VfsError> {
    // За час очікування ціль могли змінити чи закрити, а екран — закрити: і
    // файл пишеться, лише коли є куди вливатись (R-687).
    if target.borrow().dirty() {
        return Err(join_refused());
    }
    if target.borrow().is_closed() {
        return Err(VfsError::Io("The file was closed in another editor: save again".into()));
    }
    let entry = replica.entry.upgrade().filter(Entry::listed).ok_or(VfsError::NotFound)?;
    if !replica.lives_in(doc) {
        return Err(VfsError::NotFound);
    }
    let Snapshot { bytes, format, version, text, .. } = doc.borrow_mut().snapshot(lb);
    let file = path.clone();
    // Квиток — той, з яким ціль прочитала своє місце (SPEC section-write
    // SW-1.1).
    let seen = target.borrow().stamp();
    let stamp = blocking(move || {
        let given = mc_vfs::block_on(mc_vfs::write_all(&file, bytes, seen))?;
        Ok(given.or_else(|| stamp_of(&file)))
    })
    .await?;
    // Ціль бере записане разом із форматом запису: байти на диску — його
    // (R-603: не звіряючись із відбитком).
    target.borrow_mut().rewritten(text, format, stamp);
    // Набране, поки файл писався (правки черги не чекають, FL-2.4c), — у
    // ціль: її текст тепер — знімок, і правки від знімка лягають туди тими
    // самими діапазонами (DQ-2.1, R-22).
    let carried = doc.borrow().edits_since(&version);
    target.borrow_mut().carry(carried);
    // Екран закрили, поки файл писався: записане вже в цілі, вливатись
    // нікому.
    if !Entry::listed(&entry) || !replica.lives_in(doc) {
        return Err(VfsError::NotFound);
    }
    replica.join(doc, &target);
    // Пункт тепер про ціль: свій документ він втрачає (вміст уже там), а
    // стара репліка лишається лише об'єкту, який вікно ще тримає.
    {
        let mut held = entry.borrow_mut();
        held.bind_to(&replica.docs, target.clone());
        drop(held.take_replica());
    }
    let dropped = SessionList::moved(&entry);
    let opened = open_replica(replica.docs.clone(), target, Rc::downgrade(&entry), replica.drafts.clone(), join.listener, join.text).await?;
    if !Entry::listed(&entry) {
        opened.replica().leave();
        return Err(VfsError::NotFound);
    }
    entry.borrow_mut().set_replica(opened.replica());
    Ok(SaveOutcome::Joined(opened, dropped))
}

impl document::Server for DocumentImpl {
    async fn edit(self: capnp::capability::Rc<Self>, params: document::EditParams) -> Result<(), capnp::Error> {
        let list = params.get()?.get_ops()?;
        let mut ops = Vec::with_capacity(list.len() as usize);
        for item in list.iter() {
            let op = textops::read_op(item)?;
            // Undo Zed Pult більше не шле: історію веде журнал (DJ-6).
            if matches!(op, Operation::Undo(_)) {
                log::warn!("document: Undo operation from Pult dropped");
                continue;
            }
            ops.push((op, (item.get_replica(), item.get_step() as u32)));
        }
        self.replica.edit(ops);
        Ok(())
    }

    async fn undo(self: capnp::capability::Rc<Self>, params: document::UndoParams, mut results: document::UndoResults) -> Result<(), capnp::Error> {
        let redo = params.get()?.get_redo();
        let mut out = results.get();
        match self.replica.undo(redo) {
            Some((ops, cursor)) => {
                textops::write_ops(out.reborrow().init_ops(ops.len() as u32), &ops);
                out.set_cursor(cursor as u64);
                out.set_done(true);
            }
            None => out.set_done(false),
        }
        Ok(())
    }

    async fn save(self: capnp::capability::Rc<Self>, params: document::SaveParams, mut results: document::SaveResults) -> Result<(), capnp::Error> {
        let check_modified = params.get()?.get_options()?.get_check_modified();
        let saved = save(self.replica.clone(), None, 0, check_modified, None).await;
        put(results.get().init_result(), saved, write_saved);
        Ok(())
    }

    async fn save_as(self: capnp::capability::Rc<Self>, params: document::SaveAsParams, mut results: document::SaveAsResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let path = convert::read_path(params.get_path()?)?;
        let join = Join { listener: params.get_listener()?, text: params.get_text()? };
        let (lb, check_modified) = (params.get_line_breaks(), params.get_options()?.get_check_modified());
        let saved = save(self.replica.clone(), Some(path), lb, check_modified, Some(join)).await;
        put(results.get().init_result(), saved, write_saved);
        Ok(())
    }

    async fn set_charset(self: capnp::capability::Rc<Self>, params: document::SetCharsetParams, mut results: document::SetCharsetResults) -> Result<(), capnp::Error> {
        let name = convert::text(params.get()?.get_name()?)?;
        // Формат, змінений під час запису, запис не відкочує: зміна чекає
        // його кінця (PT-5.3).
        let done = match self.replica.turn().await {
            Ok((doc, _turn)) => doc.borrow_mut().set_charset(&name).map_err(VfsError::Io),
            Err(err) => Err(err),
        };
        crate::vfs_calls::put_void(results.get().init_result(), done);
        Ok(())
    }

    async fn set_line_breaks(self: capnp::capability::Rc<Self>, params: document::SetLineBreaksParams, _: document::SetLineBreaksResults) -> Result<(), capnp::Error> {
        let lb = params.get()?.get_line_breaks();
        if let Ok((doc, _turn)) = self.replica.turn().await {
            doc.borrow_mut().set_line_breaks(lb);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::doc::tests::{doc, replica};
    use super::*;
    use futures::FutureExt as _;

    fn live(doc: &Rc<RefCell<Doc>>) -> Rc<Replica> {
        Rc::new(Replica { id: 8, bond: RefCell::new(Bond::Live(doc.clone())), entry: Weak::new(), docs: Rc::default(), listener: Rc::default(), drafts: Drafts::of("test") })
    }

    /// Хід іде за реплікою (R-680): виклик, що чекав у черзі документа, з
    /// якого репліку відщепили, бере хід у черзі нового.
    #[test]
    fn turn_follows_replica() {
        let (a, _ta) = doc("a");
        let (b, _tb) = doc("b");
        let (a, b) = (Rc::new(RefCell::new(a)), Rc::new(RefCell::new(b)));
        let replica = live(&a);
        let held = a.borrow().queue().turn().now_or_never().expect("хід a");
        let mut waiting = Box::pin({
            let replica = replica.clone();
            async move { replica.turn().await.map(|(doc, _)| doc) }
        });
        assert!((&mut waiting).now_or_never().is_none(), "чекає ходу a");
        *replica.bond.borrow_mut() = Bond::Live(b.clone());
        drop(held);
        let got = (&mut waiting).now_or_never().expect("хід настав").expect("репліка жива");
        assert!(Rc::ptr_eq(&got, &b), "хід — у документі, де репліка тепер");
    }

    /// Запис, кинутий до свого ходу, черга пропускає (FL-2.4c, PT-5.3, R-120):
    /// файла нема, і хід після чужого запису вільний.
    #[test]
    fn кинутий_до_ходу_запис_не_пише() {
        let (a, tmp) = doc("abc");
        let a = Rc::new(RefCell::new(a));
        let replica = live(&a);
        let held = a.borrow().queue().turn().now_or_never().expect("хід a");
        let path = VfsPath::Local(tmp.path().join("saved.txt"));
        let mut saving = Box::pin(save(replica.clone(), Some(path.clone()), 0, false, None));
        assert!((&mut saving).now_or_never().is_none(), "чекає ходу");
        drop(saving);
        drop(held);
        assert!(a.borrow().queue().turn().now_or_never().is_some(), "черга вільна");
        assert!(!tmp.path().join("saved.txt").exists(), "кинутий запис нічого не записав");
    }

    /// Репліка, що пішла, нічого не пише (R-151).
    #[test]
    fn left_replica_writes_nothing() {
        let (a, _t) = doc("abc");
        let mut pult = replica(&a, 8);
        let a = Rc::new(RefCell::new(a));
        let replica = live(&a);
        replica.leave();
        let op = pult.edit([(0..0, "x")]);
        replica.edit(vec![(op, (8, 1))]);
        assert_eq!(a.borrow().buffer().text(), "abc");
        assert!(replica.undo(false).is_none());
        assert!(replica.turn().now_or_never().expect("одразу").is_err());
    }

    /// Набране у вікні після злиття йде в ціль, а не в старий документ, і
    /// лягає правильно поверх правок інших вікон цілі (R-22).
    #[test]
    fn joined_replica_forwards_to_target() {
        let (old, _ta) = doc("hello");
        let mut pult = replica(&old, 8);
        let (target, _tb) = doc("hello");
        let mut other = replica(&target, 9);
        let (old, target) = (Rc::new(RefCell::new(old)), Rc::new(RefCell::new(target)));
        let replica = live(&old);
        replica.join(&old, &target);
        // Інше вікно цілі вписало на початок.
        let op = other.edit([(0..0, ">> ")]);
        target.borrow_mut().edit(9, vec![(op, (9, 1))]);
        // Вікно, що зберегло, ще пише в стару репліку — у кінець свого тексту.
        let op = pult.edit([(5..5, "!")]);
        replica.edit(vec![(op, (8, 1))]);
        let op = pult.edit([(1..2, "E")]);
        replica.edit(vec![(op, (8, 2))]);
        assert_eq!(target.borrow().buffer().text(), ">> hEllo!");
        assert_eq!(old.borrow().buffer().text(), "hello", "старий документ правок не отримує");
    }
}
