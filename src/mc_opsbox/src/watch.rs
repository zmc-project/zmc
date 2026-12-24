//! Стеження за диском хоста (P-6.1, P-6.3): каталоги панелей і файли
//! відкритих документів. Один екземпляр inotify на Opsbox; події читаються
//! на потоці RPC. Файл стежиться через свій каталог: редактори й наш
//! безпечний запис заміняють файл перейменуванням, і стеження за самим
//! файлом загубило б його.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CString, OsString};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use crate::server::spawn_local;

/// Вікно частоти (I-9.10): перша подія ставить таймер, решта до його
/// кінця зливається в одне сповіщення — копіювання сотні файлів дає одне
/// оновлення панелі, а каталог, що змінюється безперервно, все одно
/// перечитується раз на вікно. Це обмеження частоти, а не чекання тиші.
const RATE: Duration = Duration::from_millis(300);

const MASK: u32 = libc::IN_CLOSE_WRITE
    | libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_ATTRIB
    | libc::IN_MODIFY
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR;

struct Inotify(OwnedFd);

impl AsFd for Inotify {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl AsRawFd for Inotify {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

/// Що робити на зміну: для каталогу — будь-яка подія, для файла — події з
/// його іменем.
struct Subscriber {
    id: u64,
    name: Option<OsString>,
    notify: Rc<dyn Fn()>,
    /// Стеженню кінець (PT-6.8): каталог видалено чи переміщено, або ядро
    /// зняло стеження. Дістає кожен підписник — і каталогу, і файла: власник
    /// файла ставить стеження наново за шляхом (DQ-3.1).
    gone: Rc<dyn Fn()>,
    /// Сповіщення вже чекає кінця вікна частоти (не тиші: обмеження частоти).
    pending: Rc<std::cell::Cell<bool>>,
    /// Підписника знято: сповіщення, що чекає вікна частоти, уже не йде.
    ended: Rc<std::cell::Cell<bool>>,
}

struct Dir {
    subscribers: Vec<Subscriber>,
}

pub struct Watcher {
    fd: smol::Async<Inotify>,
    dirs: RefCell<HashMap<i32, Dir>>,
    next: std::cell::Cell<u64>,
}

thread_local! {
    static WATCHER: RefCell<Option<Rc<Watcher>>> = const { RefCell::new(None) };
}

/// Спостерігач потоку RPC; перший виклик його заводить.
fn watcher() -> Option<Rc<Watcher>> {
    WATCHER.with(|slot| {
        if slot.borrow().is_none() {
            let watcher = Watcher::new().map_err(|err| log::warn!("opsbox: inotify: {err}")).ok()?;
            let watcher = Rc::new(watcher);
            spawn_local(read_events(watcher.clone()));
            *slot.borrow_mut() = Some(watcher);
        }
        slot.borrow().clone()
    })
}

impl Watcher {
    fn new() -> std::io::Result<Self> {
        // SAFETY: без передумов; результат перевіряється.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fd щойно відкрито й ніде більше не тримається.
        let fd = Inotify(unsafe { OwnedFd::from_raw_fd(fd) });
        Ok(Self { fd: smol::Async::new(fd)?, dirs: RefCell::new(HashMap::new()), next: std::cell::Cell::new(1) })
    }

    fn add(&self, dir: &Path, name: Option<OsString>, notify: Rc<dyn Fn()>, gone: Rc<dyn Fn()>) -> Option<(i32, u64)> {
        let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: fd живий, шлях — коректний C-рядок.
        let wd = unsafe { libc::inotify_add_watch(self.fd.get_ref().as_raw_fd(), path.as_ptr(), MASK) };
        if wd < 0 {
            return None;
        }
        let id = self.next.get();
        self.next.set(id + 1);
        self.dirs
            .borrow_mut()
            .entry(wd)
            .or_insert_with(|| Dir { subscribers: Vec::new() })
            .subscribers
            .push(Subscriber { id, name, notify, gone, pending: Rc::default(), ended: Rc::default() });
        Some((wd, id))
    }

    fn remove(&self, wd: i32, id: u64) {
        let mut dirs = self.dirs.borrow_mut();
        let Some(dir) = dirs.get_mut(&wd) else {
            return;
        };
        dir.subscribers.retain(|s| {
            let keep = s.id != id;
            if !keep {
                s.ended.set(true);
            }
            keep
        });
        if dir.subscribers.is_empty() {
            dirs.remove(&wd);
            // SAFETY: fd живий; wd повернув inotify_add_watch.
            unsafe { libc::inotify_rm_watch(self.fd.get_ref().as_raw_fd(), wd) };
        }
    }

    /// Подія inotify. `gone` — сам каталог видалено чи переміщено, або
    /// ядро зняло стеження (`IN_IGNORED`, тоді `ignored`): усі підписники
    /// дескриптора — каталогу й файлів — дістають кінець стеження і
    /// знімаються, а стеження ядра знімається одразу (PT-6.8).
    fn event(&self, wd: i32, name: Option<OsString>, gone: bool, ignored: bool) {
        let mut ended = Vec::new();
        {
            let mut dirs = self.dirs.borrow_mut();
            let Some(dir) = dirs.get_mut(&wd) else {
                return;
            };
            for subscriber in &dir.subscribers {
                if gone {
                    subscriber.ended.set(true);
                    ended.push(subscriber.gone.clone());
                    continue;
                }
                let hit = subscriber.name.is_none() || subscriber.name == name;
                if !hit || subscriber.pending.replace(true) {
                    continue;
                }
                let (notify, pending, over) = (subscriber.notify.clone(), subscriber.pending.clone(), subscriber.ended.clone());
                spawn_local(async move {
                    smol::Timer::after(RATE).await;
                    pending.set(false);
                    if !over.get() {
                        notify();
                    }
                });
            }
            if gone {
                dir.subscribers.clear();
            }
            // Ядро стеження зняло: номер `wd` може дістатися іншому каталогу.
            // Каталог без підписників — теж геть (переміщений лишається під
            // стеженням ядра, доки його не знято).
            if ignored || dir.subscribers.is_empty() {
                dirs.remove(&wd);
                if !ignored {
                    // SAFETY: fd живий; wd повернув inotify_add_watch.
                    unsafe { libc::inotify_rm_watch(self.fd.get_ref().as_raw_fd(), wd) };
                }
            }
        }
        // Поза позикою: приймач може зняти й поставити стеження наново.
        for end in ended {
            end();
        }
    }
}

async fn read_events(watcher: Rc<Watcher>) {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        if watcher.fd.readable().await.is_err() {
            return;
        }
        loop {
            // SAFETY: буфер живий і має вказаний розмір.
            let read = unsafe { libc::read(watcher.fd.get_ref().as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            if read <= 0 {
                break;
            }
            let mut at = 0usize;
            let header = std::mem::size_of::<libc::inotify_event>();
            while at + header <= read as usize {
                // SAFETY: ядро пише в буфер цілі записи `inotify_event`.
                let event: libc::inotify_event = unsafe { std::ptr::read_unaligned(buffer[at..].as_ptr().cast()) };
                let name_bytes = &buffer[at + header..at + header + event.len as usize];
                let name = name_bytes.split(|b| *b == 0).next().filter(|n| !n.is_empty()).map(|n| OsString::from_vec(n.to_vec()));
                let gone = event.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED) != 0;
                watcher.event(event.wd, name, gone, event.mask & libc::IN_IGNORED != 0);
                at += header + event.len as usize;
            }
        }
    }
}

/// Стеження, поки живе.
pub struct Guard {
    watcher: Rc<Watcher>,
    wd: i32,
    id: u64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.watcher.remove(self.wd, self.id);
    }
}

/// Стежить за каталогом `dir`: `notify` — не частіше за вікно частоти за будь-якою зміною в
/// ньому, `gone` — один раз, коли каталог видалено чи переміщено (PT-6.8);
/// після нього подій нема. `None` — стежити не вийшло (каталогу нема, нема
/// прав, ліміт inotify).
pub fn dir(dir: &Path, notify: impl Fn() + 'static, gone: impl Fn() + 'static) -> Option<Guard> {
    let watcher = watcher()?;
    let (wd, id) = watcher.add(dir, None, Rc::new(notify), Rc::new(gone))?;
    Some(Guard { watcher, wd, id })
}

/// Стежить за файлом `file` через його каталог: `gone` — один раз, коли
/// стеження каталогу скінчилось (каталог видалено, переміщено, ядро зняло):
/// власник ставить стеження наново за шляхом файла (doc-queue DQ-3.1, R-38).
pub fn file(file: &Path, notify: impl Fn() + 'static, gone: impl Fn() + 'static) -> Option<Guard> {
    let watcher = watcher()?;
    let (dir, name) = (file.parent()?, file.file_name()?.to_os_string());
    let (wd, id) = watcher.add(dir, Some(name), Rc::new(notify), Rc::new(gone))?;
    Some(Guard { watcher, wd, id })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Debug, PartialEq, Eq)]
    enum Heard {
        Changed,
        Gone,
    }

    /// Чекати, поки подій не стане `count` (або вийде час).
    async fn heard(events: &Rc<RefCell<Vec<Heard>>>, count: usize) {
        let start = std::time::Instant::now();
        while events.borrow().len() < count && start.elapsed() < std::time::Duration::from_secs(5) {
            smol::Timer::after(std::time::Duration::from_millis(20)).await;
        }
    }

    /// `rm -rf dir && mkdir dir`: стеженню кінець (`gone`), а не зміна (R-129).
    #[test]
    fn каталог_видалено_і_створено_наново_кінець_стеження() {
        crate::server::run_thread(async {
            let root = mc_vfs::TempDir::new().unwrap();
            let dir = root.path().join("dist");
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("old"), b"x").unwrap();
            let events = Rc::new(RefCell::new(Vec::new()));
            let (changed, gone) = (events.clone(), events.clone());
            let guard = super::dir(&dir, move || changed.borrow_mut().push(Heard::Changed), move || gone.borrow_mut().push(Heard::Gone)).expect("стеження");
            std::fs::remove_dir_all(&dir).unwrap();
            std::fs::create_dir(&dir).unwrap();
            heard(&events, 1).await;
            // Сповіщення про зміни перед видаленням чекали вікна частоти — після кінця
            // вони вже не йдуть.
            smol::Timer::after(super::RATE * 2).await;
            assert_eq!(*events.borrow(), [Heard::Gone]);
            // Новий каталог під тим самим шляхом — нове стеження.
            let fresh = Rc::new(RefCell::new(Vec::new()));
            let (changed, gone) = (fresh.clone(), fresh.clone());
            let _again = super::dir(&dir, move || changed.borrow_mut().push(Heard::Changed), move || gone.borrow_mut().push(Heard::Gone)).expect("стеження");
            std::fs::write(dir.join("new"), b"y").unwrap();
            heard(&fresh, 1).await;
            assert_eq!(*fresh.borrow(), [Heard::Changed]);
            assert_eq!(*events.borrow(), [Heard::Gone], "старий підписник більше нічого не чує");
            drop(guard);
        });
    }

    /// Переміщений каталог — теж кінець стеження.
    #[test]
    fn каталог_переміщено_кінець_стеження() {
        crate::server::run_thread(async {
            let root = mc_vfs::TempDir::new().unwrap();
            let dir = root.path().join("a");
            std::fs::create_dir(&dir).unwrap();
            let events = Rc::new(RefCell::new(Vec::new()));
            let (changed, gone) = (events.clone(), events.clone());
            let _guard = super::dir(&dir, move || changed.borrow_mut().push(Heard::Changed), move || gone.borrow_mut().push(Heard::Gone)).expect("стеження");
            std::fs::rename(&dir, root.path().join("b")).unwrap();
            heard(&events, 1).await;
            std::fs::write(root.path().join("b").join("file"), b"x").unwrap();
            smol::Timer::after(super::RATE * 2).await;
            assert_eq!(*events.borrow(), [Heard::Gone]);
        });
    }
}
