//! Копія вікна (bigjob entities EN-4.4; bigjob opsbox-protocol PT-6.26):
//! обгортка над об'єктом `Copy` з номером. Тримає копію в реєстрі сесії
//! Opsbox, доки та не перейшла до Run чи фільтра. `Drop` відпускає її
//! (`Copy.release`) через чергу звільнень сесії (PT-5.1, PT-5.13): поки
//! з'єднання, з якого копія прийшла, поточне, — на її capability, після
//! переприв'язки — на знайденій за номером (`Files.getCopy`). Чи копія цієї
//! сесії, перевіряє Opsbox (PT-2.35): запобіжник лише відпускає її у свою.

use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use mc_proto::opsbox_capnp::copy;

/// Копія вікна на хості Opsbox.
pub struct CopyGuard {
    id: u64,
    path: PathBuf,
    temporary: bool,
    copy: copy::Client,
    /// Спроба з'єднання сесії, якою копія прийшла: capability жива, поки
    /// вона поточна.
    link: u64,
    session: Weak<crate::session::Inner>,
    /// Живе, доки вікно тримає копію: `Session.held` бачить її за ним.
    alive: Option<Rc<()>>,
}

impl CopyGuard {
    pub(crate) fn new(info: crate::host::CopyInfo, copy: copy::Client, link: u64, session: &crate::Session) -> Self {
        let alive = Rc::new(());
        session.track_copy(info.id, &alive);
        Self { id: info.id, path: info.path, temporary: info.temporary, copy, link, session: session.downgrade(), alive: Some(alive) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Копія тимчасова; `false` — сам локальний файл.
    pub fn temporary(&self) -> bool {
        self.temporary
    }

    /// Копію лишити людині (у ній її дані): шлях той самий.
    pub fn keep(mut self) -> PathBuf {
        self.release(true);
        std::mem::take(&mut self.path)
    }

    /// Capability копії для запуску (PT-4.11): на поточному з'єднанні своєї
    /// сесії — своя, після переприв'язки — знайдена за номером конвеєром.
    /// Запобіжник живе далі, доки запуск не відповів (`handed`).
    pub(crate) fn hand_over(&self) -> copy::Client {
        match crate::Session::upgrade(&self.session) {
            Some(session) => session.copy_object(self.id, &self.copy, self.link),
            None => self.copy.clone(),
        }
    }

    /// Копію взяв власник (Run, фільтр): запобіжник гасне без `release`.
    pub(crate) fn handed(mut self) {
        self.alive = None;
    }

    fn release(&mut self, keep: bool) {
        if self.alive.take().is_none() {
            return;
        }
        if let Some(session) = crate::Session::upgrade(&self.session) {
            session.release_copy(self.id, self.copy.clone(), self.link, keep);
        }
    }
}

impl std::fmt::Debug for CopyGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopyGuard").field("id", &self.id).field("path", &self.path).finish()
    }
}

impl Drop for CopyGuard {
    fn drop(&mut self) {
        self.release(false);
    }
}

/// Запобіжник, який ділять копії стану, що клонується (діалог параметра
/// дії, скрипт, що чекає відповідей): копію відпускає останній.
pub type SharedCopy = Rc<std::cell::RefCell<Option<CopyGuard>>>;

/// Копія місця на машині Pult для програми робочого столу («Open with»,
/// EN-4.4): файл тримає вікно (процес Pult), а не сесія — переїзд табору чи
/// відібрана сесія не видаляють файл, відкритий у програмі. Повернення
/// належить сесії, де копію створено, і гине з нею: після переїзду запис у
/// новий табір зі шляхом старого не йде.
pub struct PultCopy {
    dir: std::cell::RefCell<Option<mc_vfs::TempDir>>,
    path: mc_paths::PultPath,
    place: mc_vfs::VfsPath,
    session: Weak<crate::session::Inner>,
    /// Вузол місця з мить читання чи останнього запису (PT-6.14): зворотний
    /// запис — його `rewrite` з `unchanged`, тож місце, змінене відтоді,
    /// відмовляє `Changed` у самому Opsbox (PT-12.19, EN-4.4a).
    node: std::cell::RefCell<crate::Node>,
}

impl PultCopy {
    /// Копія місця `place` з хоста сесії у своєму каталозі 0700 на машині
    /// Pult: вміст іде з Opsbox потоком просто у файл копії, а не в пам'ять
    /// Pult (великий файл після «Download it to open?» — кілька гігабайтів).
    /// Читає вузол, знайдений до читання: його розмір і час зміни — те, з
    /// чим звірить зворотний запис (EN-4.4a). Не вдалося — каталог копії
    /// прибирається.
    pub fn download(name: &std::ffi::OsStr, place: mc_vfs::VfsPath, session: &crate::Session) -> impl std::future::Future<Output = mc_vfs::VfsResult<Self>> + 'static + use<> {
        let crate::Found { object: node, reply: found } = session.files().node(&place, true);
        let weak = session.downgrade();
        let prepared = (|| -> mc_vfs::VfsResult<_> {
            let dir = mc_vfs::TempDir::new()?;
            let path = dir.path().join(name);
            let file = mc_paths::scratch::create(&path)?;
            Ok((dir, path, file))
        })()
        .map(|(dir, path, file)| (dir, path, node.read_into(file)));
        async move {
            let (dir, path, read) = prepared?;
            futures::join!(found, read).1?;
            Ok(Self { dir: std::cell::RefCell::new(Some(dir)), path: mc_paths::PultPath::new(path), place, session: weak, node: std::cell::RefCell::new(node) })
        }
    }

    pub(crate) fn node(&self) -> crate::Node {
        self.node.borrow().clone()
    }

    /// Вузол того, що записано останнім: з ним звірятиметься наступний запис.
    pub(crate) fn set_node(&self, node: crate::Node) {
        *self.node.borrow_mut() = node;
    }

    pub fn path(&self) -> &mc_paths::PultPath {
        &self.path
    }

    pub fn place(&self) -> &mc_vfs::VfsPath {
        &self.place
    }

    /// Копію лишити людині (невдалий запис): вихід її не прибирає.
    pub fn keep(&self) {
        if let Some(dir) = self.dir.borrow_mut().take() {
            dir.keep();
        }
    }

    /// Копію вже лишено людині.
    pub fn kept(&self) -> bool {
        self.dir.borrow().is_none()
    }

    pub(crate) fn belongs_to(&self, session: &crate::Session) -> bool {
        self.session.ptr_eq(&session.downgrade())
    }
}
