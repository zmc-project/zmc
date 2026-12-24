//! Копії місць для програм (bigjob entities EN-4; SPEC transitions TS-3):
//! копія — квиток `OwnedCopy` (свій `TempDir`, оригінал, відбиток копії на
//! мить створення й політика повернення), і тримає його власник. Реєстр
//! сесії тримає лише копії вікна (з номером: до передачі Run чи фільтру,
//! `release`, звірка `held`) і копії сесії. Run і фільтр кладуть квитки в
//! себе й повертають їх `give_back` на своєму кінці.
//!
//! Копія вікна в протоколі — об'єкт `Copy` (bigjob opsbox-protocol PT-6.26):
//! `release` на ньому, передача власнику — capability в параметрі
//! `Runner.run` і `Viewer.runFiltered`, яку реєстр упізнає сам (PT-2.35).
//! Номер лишається для `Session.held` і `Files.getCopy`.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use mc_proto::opsbox_capnp::copy;
use mc_vfs::{TempCopy, VfsError, VfsPath};


/// Повертати змінене на місце на кінці власника чи ні.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Never,
    AtEnd,
}

/// Оригінал копії з політикою `AtEnd`, відбиток копії на мить створення і
/// відбиток оригіналу перед копіюванням: змінений відтоді оригінал назад не
/// переписується (EN-4.1).
struct Back {
    place: VfsPath,
    stamp: Option<mc_vfs::Stamp>,
    origin: Option<mc_vfs::Stamp>,
}

/// Копія з усім, що треба для повернення (TS-3.1): її тримає власник.
pub struct OwnedCopy {
    copy: TempCopy,
    back: Option<Back>,
}

impl OwnedCopy {
    /// `place` з політикою `AtEnd` — куди повертати змінене. Локальне місце
    /// — сам файл: програма пише просто в нього, повертати нічого.
    pub fn new(copy: TempCopy, place: Option<VfsPath>, policy: Policy) -> Self {
        let back = (policy == Policy::AtEnd && copy.temporary()).then_some(place).flatten().map(|place| Back { place, stamp: mc_vfs::Stamp::of_file(copy.path()), origin: None });
        Self { copy, back }
    }

    /// Відбиток оригіналу, знятий перед копіюванням (EN-4.1).
    pub fn with_origin(mut self, origin: Option<mc_vfs::Stamp>) -> Self {
        if let Some(back) = &mut self.back {
            back.origin = origin;
        }
        self
    }

    pub fn path(&self) -> &Path {
        self.copy.path()
    }

    pub fn temporary(&self) -> bool {
        self.copy.temporary()
    }
}

/// Хто з реєстру тримає копію.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holder {
    /// Вікно: до передачі Run чи фільтру.
    Window,
    /// Сесія: `Get … local` поза Run чи з Run, що вже скінчився.
    Session,
}

struct Entry {
    id: u64,
    holder: Holder,
    copy: OwnedCopy,
}

/// Невдале повернення: копію лишено людині (EN-4.1).
#[derive(Clone, Debug)]
pub struct Failure {
    pub place: VfsPath,
    pub error: VfsError,
    pub kept: PathBuf,
}

/// Копія вікна — об'єкт протоколу (PT-6.26): номер у реєстрі сесії.
pub struct CopyImpl {
    copies: Weak<Copies>,
    id: u64,
}

impl copy::Server for CopyImpl {
    /// Копії, переданої власнику, у реєстрі вже нема — нічого.
    async fn release(self: capnp::capability::Rc<Self>, params: copy::ReleaseParams, _: copy::ReleaseResults) -> Result<(), capnp::Error> {
        let keep = params.get()?.get_keep();
        if let Some(copies) = self.copies.upgrade() {
            copies.release(self.id, keep);
        }
        Ok(())
    }
}

/// Реєстр копій вікна й сесії.
#[derive(Default)]
pub struct Copies {
    next: Cell<u64>,
    entries: RefCell<Vec<Entry>>,
    /// Об'єкти `Copy`, які роздав реєстр: упізнати свою копію в параметрі.
    objects: crate::objects::Objects<CopyImpl, copy::Client>,
}

impl Copies {
    /// Об'єкт копії вікна `id`.
    pub fn object(self: &Rc<Self>, id: u64) -> copy::Client {
        self.objects.client(Rc::new(CopyImpl { copies: Rc::downgrade(self), id }))
    }

    /// Копія вікна за номером (`Files.getCopy`, PT-5.13): невідомий номер чи
    /// копія, якої вікно вже не тримає, — об'єкт-відмова.
    pub fn get(self: &Rc<Self>, id: u64) -> copy::Client {
        match self.window_holds(id) {
            true => self.object(id),
            false => crate::objects::refused(VfsError::NotFound),
        }
    }

    fn window_holds(&self, id: u64) -> bool {
        self.entries.borrow().iter().any(|entry| entry.id == id && matches!(entry.holder, Holder::Window))
    }

    /// Копії вікна з параметра `copies` — новому власнику (Run, фільтр) у
    /// мить, коли Opsbox прийняв запит (TS-3.2, PT-4.11). Спершу перевірка
    /// всіх (PT-2.35): копія іншої сесії, не цього Opsbox чи вже не вікна
    /// (відпущена, передана) — `notFound`, відмова в параметрі — її помилка;
    /// тоді не переходить жодна. `what` — виклик, для журналу.
    pub async fn take(&self, copies: &[copy::Client], what: &str) -> Result<Vec<OwnedCopy>, VfsError> {
        let mut ids = Vec::with_capacity(copies.len());
        for client in copies {
            let server = self.objects.find(client, |server| std::ptr::eq(server.copies.as_ptr(), self), what).await?;
            ids.push(server.id);
        }
        // Після останнього `await` — без перерви до передачі.
        if let Some(id) = ids.iter().find(|id| !self.window_holds(**id)) {
            log::warn!("{what}: copy {id} is no longer the window's");
            return Err(VfsError::NotFound);
        }
        Ok(self.hand_over(&ids))
    }

    /// Нова копія вікна: номер, шлях і чи копія тимчасова.
    pub fn add_window(&self, copy: OwnedCopy) -> (u64, PathBuf, bool) {
        let id = self.next.get() + 1;
        self.next.set(id);
        let (path, temporary) = (copy.path().to_path_buf(), copy.temporary());
        self.entries.borrow_mut().push(Entry { id, holder: Holder::Window, copy });
        (id, path, temporary)
    }

    /// Копія сесії: живе до кінця сесії.
    pub fn add_session(&self, copy: OwnedCopy) {
        let id = self.next.get() + 1;
        self.next.set(id);
        self.entries.borrow_mut().push(Entry { id, holder: Holder::Session, copy });
    }

    /// Вікно відпустило копію: геть або — `keep` — лишити людині. Копій
    /// сесії вікно не відпускає.
    pub fn release(&self, id: u64, keep: bool) {
        let entry = {
            let mut entries = self.entries.borrow_mut();
            let Some(at) = entries.iter().position(|entry| entry.id == id && matches!(entry.holder, Holder::Window)) else { return };
            entries.remove(at)
        };
        if keep {
            entry.copy.copy.keep();
        }
    }

    /// Копії вікна з номерами `ids` — новому власнику.
    fn hand_over(&self, ids: &[u64]) -> Vec<OwnedCopy> {
        let mut entries = self.entries.borrow_mut();
        let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *entries).into_iter().partition(|entry| ids.contains(&entry.id) && matches!(entry.holder, Holder::Window));
        *entries = kept;
        taken.into_iter().map(|entry| entry.copy).collect()
    }

    /// Звірка після повернення у свою сесію (§0.4, п. 6): копії вікна,
    /// яких вікно вже не тримає, — геть. До відповіді вікно копій не
    /// створює (SPEC transitions TS-12.3).
    pub fn held(&self, held: &[u64]) {
        self.entries.borrow_mut().retain(|entry| match entry.holder {
            Holder::Window => held.contains(&entry.id),
            Holder::Session => true,
        });
    }

    /// Сесію підхопило інше вікно (EN-4.5): копії старого вікна — геть,
    /// копії сесії живуть далі.
    pub fn picked_up(&self) {
        self.entries.borrow_mut().retain(|entry| !matches!(entry.holder, Holder::Window));
    }

    /// Кінець сесії: усе геть.
    pub fn close(&self) {
        self.entries.borrow_mut().clear();
    }
}

/// Повертає змінені копії `AtEnd` на місце (той самий запис, що й Save,
/// OP-1.8) і прибирає копії; невдале — копію лишено людині, і про це
/// невдача. Оригінал, змінений відколи з нього зроблено копію, не
/// переписується: невдача `Changed`, копія — людині (EN-4.1).
///
/// Повернення починається одразу, у власному потоці ОС під квитком хаба
/// (bigjob quit-debts QD-3.1, R-23): вихід Opsbox його чекає, а виконавець
/// сесії, що закривається, не кидає його разом із копіями. Майбутнє — лише
/// невдачі; кинуте — невдачі йдуть у журнал.
pub fn give_back(copies: Vec<OwnedCopy>) -> impl std::future::Future<Output = Vec<Failure>> + 'static {
    let reply = (!copies.iter().all(|copy| copy.back.is_none())).then(|| {
        let (tx, rx) = futures::channel::oneshot::channel();
        give_back_tracked(copies, Some(tx));
        rx
    });
    async move {
        match reply {
            Some(rx) => rx.await.unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

/// Повернення у своєму потоці під квитком хаба; невдачі — тому, хто чекає,
/// а нікому — у журнал.
fn give_back_tracked(copies: Vec<OwnedCopy>, reply: Option<futures::channel::oneshot::Sender<Vec<Failure>>>) {
    let returning = crate::hub::hub().returning();
    let spawned = std::thread::Builder::new().name("opsbox-give-back".into()).spawn(move || {
        let _returning = returning;
        let failures = give_back_now(copies);
        let unheard = match reply {
            Some(reply) => reply.send(failures).err().unwrap_or_default(),
            None => failures,
        };
        for failure in unheard {
            log::warn!("copy of {:?} is not written back: {}; kept in {}", failure.place, failure.error, failure.kept.display());
        }
    });
    if let Err(err) = spawned {
        log::warn!("cannot start writing copies back: {err}");
    }
}

/// `give_back` у цьому потоці: для власника, що падає поза виконавцем
/// сесії (TS-3.3).
pub fn give_back_now(copies: Vec<OwnedCopy>) -> Vec<Failure> {
    let mut failures = Vec::new();
    for OwnedCopy { copy, back } in copies {
        let Some(back) = back else { continue };
        if mc_vfs::Stamp::of_file(copy.path()) == back.stamp {
            continue;
        }
        // Та сама звірка, що й `rewrite` вузла з `unchanged` (PT-12.19):
        // змінене чи зникле місце не переписується.
        if let Some(origin) = back.origin
            && let Err(error) = mc_vfs::block_on(mc_vfs::metadata(&back.place, true)).and_then(|meta| crate::node::unchanged(&meta, Some(origin)))
        {
            failures.push(Failure { place: back.place, error, kept: copy.keep() });
            continue;
        }
        let source = VfsPath::Local(copy.path().to_path_buf());
        // Квиток — відбиток оригіналу (SPEC section-write SW-1.1): розділ
        // Markdown без нього не пишеться.
        let opts = mc_vfs::TransferOptions { seen: back.origin, ..mc_vfs::TransferOptions::default() };
        let written = mc_vfs::block_on(mc_vfs::copy_file(&source, &back.place, mc_vfs::WriteMode::Replace, opts, &mc_vfs::Transfer::quiet()));
        if let Err(err) = written {
            failures.push(Failure { place: back.place, error: err.error, kept: copy.keep() });
        }
    }
    failures
}

/// Власник, що падає, а копії ще в нього (Run, від'єднаний від сесії,
/// падає разом із потоком): повернення — в окремому потоці, щоб пережити
/// виконавець сесії (TS-3.3).
pub fn give_back_detached(copies: Vec<OwnedCopy>) {
    if copies.is_empty() {
        return;
    }
    give_back_tracked(copies, None);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    fn copy(data: &[u8]) -> OwnedCopy {
        OwnedCopy::new(TempCopy::file(std::ffi::OsStr::new("f"), data).unwrap(), None, Policy::Never)
    }

    #[test]
    fn вікно_відпускає_лише_свої() {
        let copies = Copies::default();
        let (window, ..) = copies.add_window(copy(b"a"));
        let (run, ..) = copies.add_window(copy(b"b"));
        copies.add_session(copy(b"c"));
        let handed = copies.hand_over(&[run]);
        assert_eq!(handed.len(), 1, "копія переходить до Run");
        copies.release(window, false);
        copies.release(run, false);
        assert_eq!(copies.entries.borrow().len(), 1, "копія сесії вікном не відпускається");
    }

    #[test]
    fn звірка_лишає_утримані() {
        let copies = Copies::default();
        let (old, ..) = copies.add_window(copy(b"a"));
        let (held, ..) = copies.add_window(copy(b"b"));
        copies.add_session(copy(b"c"));
        copies.held(&[held]);
        let left: Vec<u64> = copies.entries.borrow().iter().map(|entry| entry.id).collect();
        assert_eq!(left.len(), 2, "утримана копія вікна й копія сесії");
        assert!(left.contains(&held) && !left.contains(&old));
    }

    #[test]
    fn змінене_повертається_на_місце() {
        let dir = mc_vfs::TempDir::new().unwrap();
        let place = dir.path().join("place");
        std::fs::write(&place, b"old").unwrap();
        let file = |data: &[u8], place: std::path::PathBuf| OwnedCopy::new(TempCopy::file(std::ffi::OsStr::new("f"), data).unwrap(), Some(VfsPath::Local(place)), Policy::AtEnd);
        let changed = file(b"old", place.clone());
        let path = changed.path().to_path_buf();
        let same = file(b"same", dir.path().join("untouched"));
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, b"new!").unwrap();
        let failures = give_back_now(vec![changed, same]);
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(std::fs::read(&place).unwrap(), b"new!");
        assert!(!dir.path().join("untouched").exists(), "незмінене не пишеться");
    }

    #[test]
    fn змінений_оригінал_не_переписується() {
        let dir = mc_vfs::TempDir::new().unwrap();
        let place = dir.path().join("place");
        std::fs::write(&place, b"old").unwrap();
        let origin = mc_vfs::Stamp::of_file(&place);
        let copy = OwnedCopy::new(TempCopy::file(std::ffi::OsStr::new("f"), b"old").unwrap(), Some(VfsPath::Local(place.clone())), Policy::AtEnd).with_origin(origin);
        let path = copy.path().to_path_buf();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&place, b"colleague").unwrap();
        std::fs::write(&path, b"mine").unwrap();
        let failures = give_back_now(vec![copy]);
        assert_eq!(failures.len(), 1, "зміна оригіналу — невдача");
        assert!(matches!(failures[0].error, VfsError::Changed(_)), "{:?}", failures[0].error);
        assert_eq!(std::fs::read(&place).unwrap(), b"colleague", "чужа зміна лишається");
        assert_eq!(std::fs::read(&failures[0].kept).unwrap(), b"mine", "правку лишено людині");
    }
}
