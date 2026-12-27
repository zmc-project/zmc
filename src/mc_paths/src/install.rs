//! Збірка цього процесу (archReview261122 П5, `Install`): де лежить власний
//! бінарник, сусідні бінарники тієї самої збірки й файли пакета. Одне місце
//! замість кожного викликача з `current_exe()` і своїм відкатом.
//!
//! Розкладки три: пакет (`/usr/bin/zmc` і `/usr/share/zmc/…`), каталог
//! версії, який Pult ставить на хост (`~/.local/share/zmc/opsbox/<версія>/`,
//! усе поруч із бінарником, P-9.3), і дерево збірки (`target/<профіль>/`,
//! файли пакета — у сирцях).

use std::path::{Path, PathBuf};

/// Каталог, у якому Pult ставить версії Opsbox на хост (P-9.3).
const PLACED_ROOT: &str = ".local/share/zmc/opsbox";

/// Власний бінарник за шляхом на диску. Після оновлення пакета ядро дає
/// шлях із суфіксом ` (deleted)`: за шляхом без нього вже стоїть нова збірка
/// (DR-389, DR-393) — її й треба запускати.
pub fn exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(match exe.to_str().and_then(|path| path.strip_suffix(" (deleted)")) {
        Some(path) => PathBuf::from(path),
        None => exe,
    })
}

/// Каталог власного бінарника.
pub fn dir() -> Option<PathBuf> {
    exe()?.parent().map(Path::to_path_buf)
}

/// Бінарник `name` тієї самої збірки поруч із власним, якщо він є.
pub fn sibling(name: &str) -> Option<PathBuf> {
    dir().map(|dir| dir.join(name)).filter(|path| path.is_file())
}

/// Бінарник `name` поруч, інакше — ім'я для пошуку в `PATH`.
pub fn sibling_or_path(name: &str) -> PathBuf {
    sibling(name).unwrap_or_else(|| PathBuf::from(name))
}

/// Каталог версії, поставленої Pult на хост, якщо процес запущено з нього.
pub fn placed_dir() -> Option<PathBuf> {
    let dir = dir()?;
    dir.parent().is_some_and(|root| root.ends_with(PLACED_ROOT)).then_some(dir)
}

/// Корінь каталогів версій на хості, якщо процес запущено з одного з них.
pub fn placed_root() -> Option<PathBuf> {
    placed_dir()?.parent().map(Path::to_path_buf)
}

/// Файл чи каталог `name` пакета (DR-145): поруч із бінарником (каталог
/// версії на хості), у `../share/zmc/<name>` (пакет), інакше — `source` у
/// сирцях, звідки зібрано (запуск із `target/`).
pub fn data(name: &str, source: &str) -> PathBuf {
    let dir = dir();
    let beside = dir.as_deref().map(|dir| dir.join(name));
    let packaged = dir.as_deref().and_then(|dir| Some(dir.parent()?.join("share/zmc").join(name)));
    [beside, packaged].into_iter().flatten().find(|path| path.exists()).unwrap_or_else(|| PathBuf::from(source))
}

/// Файл налаштувань `name` пакета — conffile у `/etc/zmc/`, як `/etc/mc/` у MC;
/// запуск не з пакета — `source` у сирцях, а не файл встановленого ZMC.
pub fn conf(name: &str, source: &str) -> PathBuf {
    if dir().is_some_and(|dir| dir == Path::new("/usr/bin")) { Path::new("/etc/zmc").join(name) } else { PathBuf::from(source) }
}

/// Те саме, що `data`, але без відкату на сирці: на хості їх нема.
pub fn data_installed(name: &str) -> Option<PathBuf> {
    let dir = dir()?;
    [dir.join(name), dir.parent()?.join("share/zmc").join(name)].into_iter().find(|path| path.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn власний_бінарник_є() {
        let exe = exe().expect("тест має свій бінарник");
        assert!(!exe.to_string_lossy().ends_with(" (deleted)"));
        assert_eq!(dir().as_deref(), exe.parent());
        assert!(placed_dir().is_none());
        assert_eq!(data("no-such-file", "/src/x"), PathBuf::from("/src/x"));
        assert_eq!(conf("x", "/src/x"), PathBuf::from("/src/x"));
    }
}
