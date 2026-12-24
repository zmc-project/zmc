//! Реєстр документів (DR-439): «одне місце — один документ» і «документ
//! живе, доки прив'язаний». Мапу місць, прив'язку пунктів і закриття
//! документа міняє лише він: документ ці переходи без його токена не
//! приймає, а прив'язку пункту створює й знімає лише `Binding`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use futures::channel::oneshot;
use mc_textfile::Charset;
use mc_vfs::{DocPlace, VfsError, VfsPath};
use uuid::Uuid;

use super::doc::Doc;
use super::entry::SessionList;
use super::{Drafts, load, watch_file};

/// Дозвіл на переходи документа, що належать реєстру (прив'язка пункту,
/// закриття): створити його може лише реєстр.
pub(super) struct Token(());

#[cfg(test)]
impl Token {
    pub(super) fn test() -> Self {
        Token(())
    }
}

/// Що з місцем: файл читається (чи пишеться під це ім'я Save As) — друге
/// відкриття чекає; відкритий документ.
enum PlaceState {
    Busy(Vec<oneshot::Sender<()>>),
    Open(Rc<RefCell<Doc>>),
}

/// Відкриті документи Opsbox — спільні для всіх його сесій, з будь-якими
/// валізами (P-11.2), — і списки сесій.
#[derive(Default)]
pub(super) struct Docs {
    /// Місце → документ; закритого документа тут нема.
    places: HashMap<VfsPath, PlaceState>,
    /// Усі відкриті документи, і без імені теж (DJ-4.4).
    all: Vec<Rc<RefCell<Doc>>>,
    /// Чернетки старту вже відкрито (DJ-4.2): до того відкриття файла чекає,
    /// щоб не прочитати другий документ на шлях чернетки.
    drafts_ready: bool,
    drafts_waiters: Vec<oneshot::Sender<()>>,
    next_buffer: u64,
    /// Списки відкритих файлів сесій (bigjob screen-cache EK-1.1) — за
    /// номером сесії: тут, поруч із документами, тож список і лічильник
    /// міняються в одному потоці.
    lists: HashMap<u64, Rc<RefCell<SessionList>>>,
}

impl Docs {
    /// Номер нового буфера.
    pub(super) fn next_buffer(&mut self) -> u64 {
        self.next_buffer += 1;
        self.next_buffer
    }

    /// Відкритий документ місця `path`.
    pub(super) fn open_doc(&self, path: &VfsPath) -> Option<Rc<RefCell<Doc>>> {
        match self.places.get(path)? {
            PlaceState::Open(doc) => Some(doc.clone()),
            PlaceState::Busy(_) => None,
        }
    }

    /// Відкритий документ з номером `id` (чернетка старту, EK-5.4).
    pub(super) fn by_id(&self, id: Uuid) -> Option<Rc<RefCell<Doc>>> {
        self.all.iter().find(|doc| doc.borrow().id() == id).cloned()
    }

    /// Список сесії `session`; нема — новий порожній.
    pub(super) fn list(&mut self, session: u64) -> Rc<RefCell<SessionList>> {
        self.lists.entry(session).or_insert_with(|| Rc::new(RefCell::new(SessionList::new(session, 0)))).clone()
    }

    /// Список сесії з диска (EK-5.4).
    pub(super) fn put_list(&mut self, session: u64, list: Rc<RefCell<SessionList>>) {
        self.lists.insert(session, list);
    }

    /// Сесію закрито (EK-4.4).
    pub(super) fn remove_list(&mut self, session: u64) -> Option<Rc<RefCell<SessionList>>> {
        self.lists.remove(&session)
    }

    /// Новий документ — у переліки разом зі стеженням і утриманням його
    /// місця (SO-6.1); місце, зайняте на час читання, стає відкритим, і
    /// відкриття, що чекали, його знаходять.
    pub(super) fn register(docs: &Rc<RefCell<Docs>>, doc: &Rc<RefCell<Doc>>) {
        {
            let mut docs = docs.borrow_mut();
            docs.all.push(doc.clone());
            if let DocPlace::Path(path) = doc.borrow().path() {
                docs.places.insert(path.clone(), PlaceState::Open(doc.clone()));
            }
        }
        watch_file(doc);
    }

    /// Документ тепер про інше місце (Save As): старе — геть, якщо воно ще
    /// його, нове — його, і стеження за новим.
    pub(super) fn moved(docs: &Rc<RefCell<Docs>>, doc: &Rc<RefCell<Doc>>, old: Option<VfsPath>) {
        {
            let mut docs = docs.borrow_mut();
            if let Some(old) = old
                && docs.holds(&old, doc)
            {
                docs.places.remove(&old);
            }
            if let DocPlace::Path(path) = doc.borrow().path() {
                docs.places.insert(path.clone(), PlaceState::Open(doc.clone()));
            }
        }
        watch_file(doc);
    }

    /// Місце `path` — за документом `doc`.
    fn holds(&self, path: &VfsPath, doc: &Rc<RefCell<Doc>>) -> bool {
        matches!(self.places.get(path), Some(PlaceState::Open(open)) if Rc::ptr_eq(open, doc))
    }

    /// Місце займається на час запису Save As (codeReview261006 WGF #62):
    /// відкриття того самого файла в іншому вікні чекає, а не читає свою
    /// копію. Уже читається чи відкрите — відмова.
    pub(super) fn claim(docs: &Rc<RefCell<Docs>>, path: &VfsPath) -> Result<Claim, VfsError> {
        let mut held = docs.borrow_mut();
        match held.places.get(path) {
            Some(PlaceState::Busy(_)) => Err(VfsError::Io("The file is being opened in another editor".into())),
            Some(PlaceState::Open(_)) => Err(VfsError::Io("The file is open in another editor".into())),
            None => {
                held.places.insert(path.clone(), PlaceState::Busy(Vec::new()));
                Ok(Claim { docs: Rc::downgrade(docs), path: path.clone() })
            }
        }
    }

    /// Документ закривається (EK-1.5) — лише з прив'язки, що пішла
    /// останньою, і з `abandon`.
    fn close(&mut self, doc: &Rc<RefCell<Doc>>, discard: bool) {
        let path = {
            let mut held = doc.borrow_mut();
            if held.is_closed() {
                return;
            }
            held.close(&Token(()), discard);
            held.path().path().cloned()
        };
        if let Some(path) = path
            && self.holds(&path, doc)
        {
            self.places.remove(&path);
        }
        self.all.retain(|open| !Rc::ptr_eq(open, doc));
    }

    /// Документ, прочитаний для пункту, якого вже нема (EK-1.5, R-51): жоден
    /// пункт його не тримає — закривається, а прочитаний з чернетки — разом
    /// із чернеткою, що лишається.
    pub(super) fn abandon(docs: &Rc<RefCell<Docs>>, doc: &Rc<RefCell<Doc>>) {
        let (lists, dirty) = {
            let held = doc.borrow();
            (held.lists(), held.dirty())
        };
        if lists == 0 {
            docs.borrow_mut().close(doc, !dirty);
        }
    }

    /// Документ місця `place`: відкритий чи щойно прочитаний (номер — `id`,
    /// нема — новий). Друге відкриття того самого шляху чекає першого, а не
    /// читає свою копію. Документ без імені — свій кожному відкриттю.
    pub(super) async fn find_or_load(docs: &Rc<RefCell<Docs>>, drafts: Drafts, place: DocPlace, fallback: Option<Charset>, id: Option<Uuid>) -> Result<Rc<RefCell<Doc>>, VfsError> {
        drafts_ready(docs).await;
        let claim = match &place {
            DocPlace::Unnamed => None,
            DocPlace::Path(path) => loop {
                let waiting = {
                    let mut held = docs.borrow_mut();
                    match held.places.get_mut(path) {
                        Some(PlaceState::Open(doc)) => return Ok(doc.clone()),
                        Some(PlaceState::Busy(waiters)) => {
                            let (sender, receiver) = oneshot::channel();
                            waiters.push(sender);
                            receiver
                        }
                        None => {
                            held.places.insert(path.clone(), PlaceState::Busy(Vec::new()));
                            break Some(Claim { docs: Rc::downgrade(docs), path: path.clone() });
                        }
                    }
                };
                let _ = waiting.await;
            },
        };
        let doc = Rc::new(RefCell::new(load(docs, drafts, place, fallback, id).await?));
        Self::register(docs, &doc);
        drop(claim);
        Ok(doc)
    }
}

/// Місце, зайняте на час читання чи запису: кінець (і зірване читання, і
/// скасований виклик) звільняє його, якщо документ його так і не взяв, а
/// відкриття, що чекали, пробують знову.
pub(super) struct Claim {
    docs: Weak<RefCell<Docs>>,
    path: VfsPath,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let Some(docs) = self.docs.upgrade() else { return };
        let mut docs = docs.borrow_mut();
        if matches!(docs.places.get(&self.path), Some(PlaceState::Busy(_))) {
            docs.places.remove(&self.path);
        }
    }
}

/// Чернетки старту відкрито.
pub(super) async fn drafts_ready(docs: &Rc<RefCell<Docs>>) {
    let waiting = {
        let mut docs = docs.borrow_mut();
        (!docs.drafts_ready).then(|| {
            let (sender, receiver) = oneshot::channel();
            docs.drafts_waiters.push(sender);
            receiver
        })
    };
    if let Some(receiver) = waiting {
        let _ = receiver.await;
    }
}

/// Чернетки старту відкрито й пункти прив'язано: відкриття, що чекали,
/// ідуть далі.
pub(super) fn drafts_opened(docs: &Rc<RefCell<Docs>>) {
    let waiters = {
        let mut docs = docs.borrow_mut();
        docs.drafts_ready = true;
        std::mem::take(&mut docs.drafts_waiters)
    };
    for waiter in waiters {
        let _ = waiter.send(());
    }
}

/// Прив'язка пункту до документа (EK-1.4): поки вона є, документ живе.
/// Остання прив'язка, що пішла, закриває документ разом із незбереженим
/// (EK-1.5) — іншого шляху закрити прив'язаний документ нема.
pub(super) struct Binding {
    doc: Rc<RefCell<Doc>>,
    docs: Weak<RefCell<Docs>>,
}

impl Binding {
    pub(super) fn new(docs: &Rc<RefCell<Docs>>, doc: Rc<RefCell<Doc>>) -> Self {
        doc.borrow_mut().bound(&Token(()));
        Self { doc, docs: Rc::downgrade(docs) }
    }

    pub(super) fn doc(&self) -> &Rc<RefCell<Doc>> {
        &self.doc
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        let last = self.doc.borrow_mut().unbound(&Token(()));
        if last && let Some(docs) = self.docs.upgrade() {
            docs.borrow_mut().close(&self.doc, true);
        }
    }
}
