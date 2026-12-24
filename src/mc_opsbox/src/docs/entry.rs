//! Пункти списків сесій (EK-1) і їхні об'єкти протоколу: пункт `Entry`,
//! список `SessionList`, `EntryObject` і `DocsHubImpl`. Пункт тримає
//! прив'язку до документа (`Binding`), але сам її не створює й не рахує:
//! документ пункту міняє лише реєстр.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use mc_proto::opsbox_capnp::{EntryHow, entry};
use mc_proto::{convert, textops};
use mc_textfile::Charset;
use mc_vfs::{DocPlace, VfsError, VfsPath};
use uuid::Uuid;

use super::Drafts;
use super::doc::Doc;
use super::registry::{Binding, Docs};
use super::replica::{Opened, Replica, document_client, open_replica};
use crate::vfs_calls::{blocking, put};

/// Пункт списку сесії (EK-1.2): файл, як його показано, і документ, якщо
/// пункт текстовий і документ уже є. Номер — у межах сесії, не повторюється.
pub(super) struct Entry {
    number: u64,
    /// Місце, з яким пункт додано; поки є документ, місце — його (Save As).
    place: DocPlace,
    how: EntryHow,
    /// Прив'язка до документа: пункт рахується в його лічильнику (EK-1.4).
    doc: Option<Binding>,
    /// Номер документа, що був у пункту (EK-2.3): після перезапуску Opsbox
    /// документ, прочитаний для пункту, бере саме його.
    doc_id: Option<Uuid>,
    /// Репліка вікна, що показує пункт.
    replica: Option<Rc<Replica>>,
    /// Відкриття пункту (`Entry.open`) іде: друге в цей час — відмова.
    opening: bool,
    /// Список, у якому стоїть пункт: Save As міняє документ пункту, і список
    /// пишеться на диск заново.
    list: Weak<RefCell<SessionList>>,
    /// Архів чи сервер під місцем пункту — утримані, поки пункт у списку:
    /// його екран може повернутися (PT-6.22).
    _hold: Option<mc_vfs::Hold>,
}

impl Entry {
    fn new(number: u64, place: DocPlace, how: EntryHow, doc_id: Option<Uuid>, list: Weak<RefCell<SessionList>>) -> Self {
        Entry { number, _hold: place.path().map(mc_vfs::hold), place, how, doc: None, doc_id, replica: None, opening: false, list }
    }

    /// Пункт `this` ще в своєму списку: закритий пункт дій не приймає
    /// (PT-5.8).
    pub(super) fn listed(this: &Rc<RefCell<Entry>>) -> bool {
        let list = this.borrow().list.upgrade();
        list.is_some_and(|list| list.borrow().holds(this))
    }

    /// Документ пункту.
    fn doc(&self) -> Option<&Rc<RefCell<Doc>>> {
        self.doc.as_ref().map(Binding::doc)
    }

    /// Пункт стає в документ `doc`; прив'язка до старого (інший документ)
    /// іде, і він, якщо пункт був останнім, закривається (EK-1.5).
    pub(super) fn bind_to(&mut self, docs: &Rc<RefCell<Docs>>, doc: Rc<RefCell<Doc>>) {
        if self.doc().is_some_and(|old| Rc::ptr_eq(old, &doc)) {
            return;
        }
        self.doc_id = Some(doc.borrow().id());
        self.doc = Some(Binding::new(docs, doc));
    }

    pub(super) fn take_replica(&mut self) -> Option<Rc<Replica>> {
        self.replica.take()
    }

    pub(super) fn set_replica(&mut self, replica: Rc<Replica>) {
        self.replica = Some(replica);
    }

    /// Номер документа пункту.
    fn doc_id(&self) -> Option<Uuid> {
        self.doc().map(|doc| doc.borrow().id()).or(self.doc_id)
    }

    /// Список пункту — на диск (EK-5.3).
    pub(super) fn persist_list(&self) {
        if let Some(list) = self.list.upgrade()
            && let Ok(list) = list.try_borrow()
        {
            list.persist();
        }
    }

    /// Місце пункту зараз.
    fn place(&self) -> DocPlace {
        match self.doc() {
            Some(doc) => doc.borrow().path().clone(),
            None => self.place.clone(),
        }
    }

    fn dirty(&self) -> bool {
        self.doc().is_some_and(|doc| doc.borrow().dirty())
    }

    /// Скільки ще пунктів стоїть у документі пункту.
    fn others(&self) -> u32 {
        self.doc().map_or(0, |doc| doc.borrow().lists().saturating_sub(1))
    }

    fn write(&self, mut out: mc_proto::opsbox_capnp::entry_info::Builder<'_>) {
        out.set_entry(self.number);
        convert::write_doc_place(out.reborrow().init_place(), &self.place());
        out.set_how(self.how);
        out.set_dirty(self.dirty());
        out.set_others(self.others());
    }

    /// Пункт закривається: репліка йде, прив'язка до документа — теж.
    fn close(&mut self) {
        if let Some(replica) = self.replica.take() {
            replica.leave();
        }
        self.doc = None;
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
        let live = held.replica.as_ref().is_some_and(|replica| replica.showing());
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

/// Список відкритих файлів однієї сесії (EK-1.1).
#[derive(Default)]
pub(super) struct SessionList {
    /// Номер сесії: ним список пишеться на диск.
    id: u64,
    next: u64,
    entries: Vec<Rc<RefCell<Entry>>>,
    /// Сесію закрито (EK-4.4): на диск список більше не пишеться.
    closed: bool,
}

impl SessionList {
    pub(super) fn new(id: u64, next: u64) -> Self {
        Self { id, next, ..Default::default() }
    }

    /// Список — на диск, у черзі (EK-5.3).
    fn persist(&self) {
        if self.closed {
            return;
        }
        let entries = self
            .entries
            .iter()
            .filter_map(|entry| entry.try_borrow().ok())
            .map(|entry| crate::persist::EntryFile { number: entry.number, how: entry.how, doc: entry.doc_id(), place: entry.place().stored() })
            .collect();
        crate::persist::write_files(self.id, crate::persist::FilesFile { next: self.next, entries });
    }

    fn find(&self, number: u64) -> Option<Rc<RefCell<Entry>>> {
        self.entries.iter().find(|entry| entry.borrow().number == number).cloned()
    }

    /// Пункт `entry` ще в списку.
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
                let entry = Rc::new(RefCell::new(Entry::new(list.next, place, how, None, Rc::downgrade(this))));
                list.entries.push(entry.clone());
                (entry, false)
            }
        };
        list.persist();
        added
    }

    /// Пункт `entry` перейшов на нове місце (Save As: запис у нове місце,
    /// відщеплення, злиття — SPEC save-end SE-4.1). На місце в сесії один
    /// пункт (EK-1.3): інший пункт цього списку з тим самим місцем знімається
    /// тим самим кроком — репліка йде, прив'язка до документа теж. Список —
    /// на диск. Номери знятих пунктів: їхні екрани закриває вікно.
    pub(super) fn moved(entry: &Rc<RefCell<Entry>>) -> Vec<u64> {
        let (list, place) = {
            let held = entry.borrow();
            (held.list.upgrade(), held.place())
        };
        let Some(list) = list else { return Vec::new() };
        let gone: Vec<Rc<RefCell<Entry>>> = {
            let mut list = list.borrow_mut();
            let gone: Vec<_> = match place.path() {
                Some(_) => list.entries.iter().filter(|other| !Rc::ptr_eq(other, entry) && other.borrow().place() == place).cloned().collect(),
                None => Vec::new(),
            };
            for other in &gone {
                list.remove(other);
            }
            list.persist();
            gone
        };
        gone.iter()
            .map(|other| {
                let mut other = other.borrow_mut();
                other.close();
                other.number
            })
            .collect()
    }

    /// Пункт `entry` — геть зі списку; повертає, чи він там був.
    fn remove(&mut self, entry: &Rc<RefCell<Entry>>) -> bool {
        let before = self.entries.len();
        self.entries.retain(|held| !Rc::ptr_eq(held, entry));
        before != self.entries.len()
    }

    /// Потік сесії зник, не закривши сесії: репліки — геть, список
    /// лишається.
    pub(super) fn drop_replicas(&self) {
        for entry in &self.entries {
            if let Some(replica) = entry.borrow_mut().replica.take() {
                replica.leave();
            }
        }
    }
}

/// Списки сесій з диска (EK-5.4): пункти — у свої документи з чернеток.
pub(super) fn restore_lists(docs: &Rc<RefCell<Docs>>, saved: std::collections::HashMap<u64, crate::persist::FilesFile>) {
    for (id, files) in saved {
        let list = Rc::new(RefCell::new(SessionList::new(id, files.next)));
        for saved in files.entries {
            let place = match saved.place.as_str() {
                "" => DocPlace::Unnamed,
                text => VfsPath::parse_stored(text).map_or(DocPlace::Unnamed, DocPlace::Path),
            };
            let mut entry = Entry::new(saved.number, place, saved.how, saved.doc, Rc::downgrade(&list));
            let draft = saved.doc.and_then(|id| docs.borrow().by_id(id));
            if let Some(doc) = draft {
                entry.bind_to(docs, doc);
            }
            list.borrow_mut().entries.push(Rc::new(RefCell::new(entry)));
        }
        docs.borrow_mut().put_list(id, list);
    }
}

/// Документ пункту `entry` для нової репліки (EK-2.2): документ пункту, а
/// нема — знайдений за місцем чи щойно прочитаний; пункт стає в нього. Текст
/// відкриття — потоком у `sink`.
async fn open_entry(
    docs: Rc<RefCell<Docs>>,
    entry: Rc<RefCell<Entry>>,
    drafts: Drafts,
    fallback: Option<Charset>,
    listener: mc_proto::opsbox_capnp::document_listener::Client,
    sink: mc_proto::opsbox_capnp::byte_sink::Client,
) -> Result<Opened, VfsError> {
    if !Entry::listed(&entry) {
        return Err(VfsError::NotFound);
    }
    let (bound, place, id) = {
        let entry = entry.borrow();
        (entry.doc().cloned(), entry.place(), entry.doc_id)
    };
    let doc = match bound {
        Some(doc) => doc,
        None => Docs::find_or_load(&docs, drafts.clone(), place, fallback, id).await?,
    };
    // Пункт могли закрити, поки файл читався: документ, якого не тримає жоден
    // пункт, закривається (R-51).
    if !Entry::listed(&entry) {
        Docs::abandon(&docs, &doc);
        return Err(VfsError::NotFound);
    }
    let old = {
        let mut held = entry.borrow_mut();
        held.bind_to(&docs, doc.clone());
        held.replica.take()
    };
    entry.borrow().persist_list();
    if let Some(old) = old {
        old.leave();
    }
    let opened = open_replica(docs, doc, Rc::downgrade(&entry), drafts, listener, sink).await?;
    // Пункт закрили, поки текст ішов у вікно (R-895): репліка — геть, а не
    // в пункт, якого вже нема.
    if !Entry::listed(&entry) {
        opened.replica().leave();
        return Err(VfsError::NotFound);
    }
    entry.borrow_mut().replica = Some(opened.replica());
    Ok(opened)
}

/// Список однієї сесії в потоці документів.
pub(super) struct DocsHubImpl {
    pub docs: Rc<RefCell<Docs>>,
    pub session: u64,
    pub list: Rc<RefCell<SessionList>>,
}

impl DocsHubImpl {
    /// Пункти `entries` — у відповідь.
    fn write_entries(&self, out: capnp::struct_list::Builder<'_, mc_proto::opsbox_capnp::entry_info::Owned>, entries: &[Rc<RefCell<Entry>>]) {
        let mut out = out;
        for (index, entry) in entries.iter().enumerate() {
            entry.borrow().write(out.reborrow().get(index as u32));
        }
    }

    /// Об'єкт пункту `entry` з ключем чернеток `drafts` (PT-5.8).
    fn entry_client(&self, entry: Rc<RefCell<Entry>>, drafts: &str) -> entry::Client {
        capnp_rpc::new_client(EntryObject { docs: self.docs.clone(), list: self.list.clone(), entry, drafts: Drafts::of(drafts) })
    }
}

impl mc_proto::opsbox_capnp::docs_hub::Server for DocsHubImpl {
    async fn add(self: capnp::capability::Rc<Self>, params: mc_proto::opsbox_capnp::docs_hub::AddParams, mut results: mc_proto::opsbox_capnp::docs_hub::AddResults) -> Result<(), capnp::Error> {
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

    async fn attach(self: capnp::capability::Rc<Self>, params: mc_proto::opsbox_capnp::docs_hub::AttachParams, mut results: mc_proto::opsbox_capnp::docs_hub::AttachResults) -> Result<(), capnp::Error> {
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

    async fn entry(self: capnp::capability::Rc<Self>, params: mc_proto::opsbox_capnp::docs_hub::EntryParams, mut results: mc_proto::opsbox_capnp::docs_hub::EntryResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let found = self.list.borrow().find(params.get_number());
        let client = match found {
            Some(entry) => self.entry_client(entry, &convert::text(params.get_drafts()?)?),
            None => crate::objects::refused(VfsError::NotFound),
        };
        results.get().set_entry(client);
        Ok(())
    }

    async fn list(self: capnp::capability::Rc<Self>, _: mc_proto::opsbox_capnp::docs_hub::ListParams, mut results: mc_proto::opsbox_capnp::docs_hub::ListResults) -> Result<(), capnp::Error> {
        let entries = self.list.borrow().entries.clone();
        self.write_entries(results.get().init_entries(entries.len() as u32), &entries);
        Ok(())
    }

    async fn closing(self: capnp::capability::Rc<Self>, _: mc_proto::opsbox_capnp::docs_hub::ClosingParams, mut results: mc_proto::opsbox_capnp::docs_hub::ClosingResults) -> Result<(), capnp::Error> {
        let entries = self.list.borrow().entries.clone();
        let losing = losing(&entries);
        self.write_entries(results.get().init_entries(losing.len() as u32), &losing);
        Ok(())
    }

    async fn held(self: capnp::capability::Rc<Self>, params: mc_proto::opsbox_capnp::docs_hub::HeldParams, _: mc_proto::opsbox_capnp::docs_hub::HeldResults) -> Result<(), capnp::Error> {
        let held: Vec<u64> = params.get()?.get_entries()?.iter().collect();
        // Вікно тримає пункт — за номером. До відповіді `held` вікно нічого
        // нового не створює (SPEC transitions TS-12.3), тож звіряти свіже від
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

    async fn release(self: capnp::capability::Rc<Self>, _: mc_proto::opsbox_capnp::docs_hub::ReleaseParams, _: mc_proto::opsbox_capnp::docs_hub::ReleaseResults) -> Result<(), capnp::Error> {
        // Сесія закривається (EK-4.4): усі пункти — геть, документи без
        // пунктів закриваються разом із незбереженим. Каталог сесії —
        // останнім завданням у черзі, і більше список не пишеться (EK-5.3).
        let entries = {
            let mut list = self.list.borrow_mut();
            list.closed = true;
            std::mem::take(&mut list.entries)
        };
        for entry in &entries {
            entry.borrow_mut().close();
        }
        self.docs.borrow_mut().remove_list(self.session);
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
    /// Ключ чернеток сесії, яка знайшла пункт: документ, прочитаний уперше,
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
    match super::draft_io(move || crate::filepos::load(&key)).await {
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
    super::draft_job(move || {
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
        let fallback = convert::text(params.get_fallback()?)?;
        let (limit, listener, sink) = (params.get_size_limit(), params.get_listener()?, params.get_text()?);
        let path = self.path();
        // Поріг «File is too large» (PT-5.9, DR-076): розмір — тут, і
        // документ понад поріг не читається.
        let opened = async {
            if !self.listed() {
                return Err(VfsError::NotFound);
            }
            // Невідома сторінка — помилка відкриття з видом (OP-8.10), як у
            // `view`.
            let fallback = Charset::named(&fallback).map_err(VfsError::Io)?;
            // До першого очікування: друге відкриття, що прийшло слідом,
            // уже бачить перше.
            let _opening = EntryOpening::begin(&self.entry)?;
            // Документ уже в таборі (змінений буфер, R-03): показується
            // документ, а не файл з диска, тож ні поріг, ні недосяжне місце
            // відкриттю не заважають — розмір лише для відомості.
            let held = path.as_ref().is_some_and(|path| self.docs.borrow().open_doc(path).is_some());
            let size = match file_size(path.clone()).await {
                Ok(size) => size,
                Err(_) if held => 0,
                Err(err) => return Err(err),
            };
            if !held && limit > 0 && size > limit {
                return Err(VfsError::TooLarge(size));
            }
            let mut opened = open_entry(self.docs.clone(), self.entry.clone(), self.drafts.clone(), fallback, listener, sink).await?;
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
        // Файл має документ у таборі (відкритий у редакторі будь-якого вікна)
        // — показ над знімком його тексту, з незбереженими правками, у
        // кодуванні й з переносами документа (FO-2.7, FO-11.2).
        let snapshot = path.as_ref().and_then(|path| self.docs.borrow().open_doc(path)).map(|doc| doc.borrow().view());
        let buffered = snapshot.is_some();
        let modified = snapshot.as_ref().is_some_and(|(_, modified, _)| *modified);
        let codepage = snapshot.as_ref().map(|(_, _, codepage)| codepage.clone()).unwrap_or_default();
        let snapshot = snapshot.map(|(bytes, _, _)| bytes);
        let opened = match (&path, self.listed(), snapshot) {
            (_, false, _) => Err(VfsError::NotFound),
            (_, true, Some(bytes)) => crate::view::open_snapshot(bytes, codepage.is_empty()).map(Some),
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
                viewed.set_codepage(codepage.as_str());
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
        // Місце — до закриття: після Save As це місце документа.
        let path = self.path();
        if !self.list.borrow_mut().remove(&self.entry) {
            return Ok(());
        }
        self.entry.borrow_mut().close();
        self.list.borrow().persist();
        if let Some(pos) = pos {
            save_position(path, pos);
        }
        Ok(())
    }
}

/// Пункти, незбережене яких пропаде, якщо закрити список `entries` (EK-4.3):
/// документ змінений, і всі його пункти — у цьому списку.
fn losing(entries: &[Rc<RefCell<Entry>>]) -> Vec<Rc<RefCell<Entry>>> {
    entries
        .iter()
        .filter(|entry| {
            let entry = entry.borrow();
            let Some(doc) = entry.doc() else { return false };
            let here = entries.iter().filter(|other| other.borrow().doc().is_some_and(|other| Rc::ptr_eq(other, doc))).count() as u32;
            doc.borrow().dirty() && doc.borrow().lists() <= here
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Друге відкриття пункту, поки йде перше, — відмова; перше скінчилось —
    /// відкривати знову можна (codeReviewCases261122 R-27).
    #[test]
    fn second_open_of_entry_is_refused() {
        let entry = Rc::new(RefCell::new(Entry::new(1, DocPlace::Unnamed, EntryHow::Edit, None, Weak::new())));
        let first = EntryOpening::begin(&entry).expect("перше відкриття");
        assert!(EntryOpening::begin(&entry).is_err(), "друге, поки йде перше");
        drop(first);
        assert!(EntryOpening::begin(&entry).is_ok(), "перше скінчилось");
    }

    /// Документ живе, доки до нього прив'язано хоч один пункт (EK-1.5): друга
    /// прив'язка, що пішла, закриває його й прибирає з реєстру.
    #[test]
    fn last_binding_closes_doc() {
        let docs: Rc<RefCell<Docs>> = Rc::default();
        let (doc, _tmp) = super::super::doc::tests::doc("x");
        let doc = Rc::new(RefCell::new(doc));
        Docs::register(&docs, &doc);
        let mut a = Entry::new(1, DocPlace::Unnamed, EntryHow::Edit, None, Weak::new());
        let mut b = Entry::new(2, DocPlace::Unnamed, EntryHow::Edit, None, Weak::new());
        a.bind_to(&docs, doc.clone());
        b.bind_to(&docs, doc.clone());
        assert_eq!(doc.borrow().lists(), 2);
        a.close();
        assert!(!doc.borrow().is_closed());
        b.close();
        assert!(doc.borrow().is_closed());
        assert!(docs.borrow().by_id(doc.borrow().id()).is_none());
    }
}
