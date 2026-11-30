//! Тимчасові каталоги процесу (bigjob entities EN-1.3): `TempDir` — каталог
//! 0700 з власником, що прибирає його на `Drop`, і `keep()` для даних
//! людини. Усі вони лежать у корені процесу `tmp-<випадкове>-<pid>` у
//! приватному каталозі користувача; вихід прибирає під коренем усе, крім
//! збереженого.
//!
//! Копія для програми — `TempCopy` (EN-4.1): каталог із власником, а не
//! шлях у реєстрі процесу.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::VfsResult;

/// Корінь тимчасових каталогів процесу: створюється першим каталогом.
/// `tempfile` дає випадкову частину — корінь, що лишився від процесу з тим
/// самим pid, своїм не вважається; pid у кінці каже в `ls`, чий він.
fn root() -> std::io::Result<&'static Path> {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    if let Some(root) = ROOT.get() {
        return Ok(root);
    }
    let base = mc_paths::temp_root_base()?;
    let made = tempfile::Builder::new().prefix("tmp-").suffix(&format!("-{}", std::process::id())).tempdir_in(base)?.keep();
    // Дві нитки створили по кореню разом: зайвий — геть.
    if let Err(made) = ROOT.set(made) {
        std::fs::remove_dir_all(made).ok();
    }
    Ok(ROOT.get().expect("корінь щойно поставлено"))
}

/// Збережені каталоги (`keep`): вихід їх не прибирає.
fn kept() -> &'static Mutex<HashSet<PathBuf>> {
    static KEPT: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    KEPT.get_or_init(Default::default)
}

/// Тимчасовий каталог 0700 з власником: `Drop` прибирає його в пулі потоків
/// (велика копія архіву — не на потоці RPC), `keep()` лишає людині.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new() -> std::io::Result<Self> {
        let path = tempfile::Builder::new().prefix("zmc-").tempdir_in(root()?)?.keep();
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Каталог лишається людині й після виходу: шлях не міняється.
    pub fn keep(self) -> PathBuf {
        if let Ok(mut kept) = kept().lock() {
            kept.insert(self.path.clone());
        }
        let path = self.path.clone();
        std::mem::forget(self);
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        remove_later(std::mem::take(&mut self.path));
    }
}

/// Прибирання каталогу — у фоновому потоці: `remove_dir_all` великої копії
/// триває, а `Drop` буває на потоці RPC.
fn remove_later(dir: PathBuf) {
    static REMOVER: OnceLock<Mutex<std::sync::mpsc::Sender<PathBuf>>> = OnceLock::new();
    let sender = REMOVER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<PathBuf>();
        let spawned = std::thread::Builder::new().name("temp-remove".into()).spawn(move || {
            for dir in rx {
                std::fs::remove_dir_all(dir).ok();
            }
        });
        if let Err(err) = spawned {
            log::error!("temp remover: {err}");
        }
        Mutex::new(tx)
    });
    let queued = sender.lock().map(|tx| tx.send(dir.clone()).is_ok()).unwrap_or(false);
    if !queued {
        std::fs::remove_dir_all(dir).ok();
    }
}

/// Копія для програми (bigjob entities EN-4.1): файл у своєму каталозі
/// 0700, що живе, поки живе копія, або — для локального місця — сам файл
/// без прибирання. Власник копії (реєстр копій сесії Opsbox, вікно Pult)
/// тримає її, і відпускає, коли вона вже не потрібна.
pub struct TempCopy {
    path: PathBuf,
    dir: Option<TempDir>,
}

impl TempCopy {
    /// Новий файл `name` з умістом `data` у своєму каталозі.
    pub fn file(name: &std::ffi::OsStr, data: &[u8]) -> VfsResult<Self> {
        let dir = TempDir::new()?;
        let path = dir.path().join(name);
        mc_paths::scratch::write(&path, data)?;
        Ok(Self { path, dir: Some(dir) })
    }

    /// Копія `path` у каталозі `dir`.
    pub(crate) fn in_dir(dir: TempDir, path: PathBuf) -> Self {
        Self { path, dir: Some(dir) }
    }

    /// Сам локальний файл: копії нема, прибирати нічого.
    pub fn local(path: PathBuf) -> Self {
        Self { path, dir: None }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Копія тимчасова; `false` — це сам файл.
    pub fn temporary(&self) -> bool {
        self.dir.is_some()
    }

    /// Копія лишається людині й після виходу (у ній її дані): шлях той
    /// самий.
    pub fn keep(mut self) -> PathBuf {
        if let Some(dir) = self.dir.take() {
            dir.keep();
        }
        std::mem::take(&mut self.path)
    }
}

/// Вихід із процесу: під коренем — геть усе, крім збереженого (`keep`), не
/// чекаючи фонового прибирання: процес от-от зникне. Корінь зі збереженим
/// лишається.
pub fn clean_temp_root() {
    let Ok(root) = root() else { return };
    let kept = kept().lock().map(|kept| kept.clone()).unwrap_or_default();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !kept.contains(&path) {
                std::fs::remove_dir_all(&path).ok();
            }
        }
    }
    std::fs::remove_dir(root).ok();
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    #[test]
    fn власник_прибирає_каталог() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("f"), "x").unwrap();
        drop(dir);
        for _ in 0..100 {
            if !path.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("каталог не прибрано");
    }

    #[test]
    fn збережене_лишається_тим_самим_шляхом() {
        let copy = TempCopy::file(std::ffi::OsStr::new("дані"), b"x").unwrap();
        let path = copy.path().to_path_buf();
        assert_eq!(copy.keep(), path);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(path.exists(), "збережене не прибирається");
        assert!(kept().lock().unwrap().contains(path.parent().unwrap()));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn корінь_у_приватному_каталозі_з_pid() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().parent().unwrap();
        let name = root.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("tmp-") && name.ends_with(&format!("-{}", std::process::id())), "{name}");
        assert_eq!(root.parent().unwrap(), mc_paths::temp_root_base().unwrap());
    }
}
