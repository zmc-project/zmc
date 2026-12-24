//! Запис файла цілком (fixPlan Г6): одне місце для конфігів, hotlist,
//! filepos, валіз, чернеток, скриптів Opsbox і транскриптів Claude Code —
//! службових файлів, що мусять пережити збій (bigjob place-io OP-1.4).
//!
//! Тимчасовий файл поруч (та сама ФС — `rename` атомарний) створюється з
//! правами 0600: поки права оригіналу не перенесено, закритий вміст не
//! читає ніхто. Далі — власник (вдається лише root) і права оригіналу, а
//! новому файлу — `0666 & !umask`, як `std::fs::write`. `rename` на місце:
//! перерваний запис не лишає ні обрізаного файла, ні змапленого процесами
//! inode, обрізаного посередині (шим у tmux). Симлінк лишається симлінком —
//! пишеться файл, на який він веде, і битий теж: файл з'являється там, куди
//! веде посилання. Файл, якого не можна писати (людина поставила 0444),
//! підміною не переписується — відмова (SPEC §45.2). Невдалий запис прибирає
//! тимчасовий файл. Перед `rename` — `fsync`: інакше збій живлення лишає на
//! місці файла порожній, якому вже відданий старий вміст.

// Тут — один із п'яти дозволених записувачів (`clippy.toml`, OP-1.4): решта
// коду пише службові файли лише через цей модуль.
#![allow(clippy::disallowed_methods)]

use std::io::{self, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;

pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, bytes, 0o666 & !umask())
}

/// `write_atomic` для закритого вмісту (логін, чернетки): новий файл — 0600.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, bytes, 0o600)
}

/// Новий службовий файл, якого ще нема (`O_EXCL`), з правами `mode`: ім'я
/// займає той, хто створив файл першим (`.trashinfo` кошика, B-213). Файл є —
/// `AlreadyExists`; невдалий запис прибирає створене.
pub fn create_new(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written
}

/// Наявний файл — зі своїми правами, новий — з `new_mode`.
fn write_with(path: &Path, bytes: &[u8], new_mode: u32) -> io::Result<()> {
    let path = follow_links(path);
    if path.exists() && !can_write(&path) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} is read-only", path.display())));
    }
    let name = path.file_name().ok_or_else(|| io::Error::other("no file name"))?;
    let mut temp = std::ffi::OsString::from(".");
    temp.push(name);
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = path.with_file_name(temp);
    let result = (|| {
        let original = std::fs::metadata(&path).ok();
        let _ = std::fs::remove_file(&temp);
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match original {
            Some(meta) => {
                let _ = std::os::unix::fs::chown(&temp, Some(meta.uid()), Some(meta.gid()));
                std::fs::set_permissions(&temp, meta.permissions())?;
            }
            None => std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(new_mode))?,
        }
        std::fs::rename(&temp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Шлях за симлінками, і битими теж: куди веде посилання, туди й пишемо.
fn follow_links(path: &Path) -> std::path::PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::read_link(&current) {
            Ok(target) => current = current.parent().map_or(target.clone(), |dir| dir.join(&target)),
            Err(_) => return current,
        }
    }
    current
}

/// Право писати файл (`access(W_OK)`).
fn can_write(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: рядок C живий на час виклику.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// Поточна umask — з `/proc/self/status`: `umask(2)` її лише ставить, а
/// підміна на мить зачепила б файли інших потоків.
pub fn umask() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let value = status.lines().find_map(|line| line.strip_prefix("Umask:"))?;
            u32::from_str_radix(value.trim(), 8).ok()
        })
        .unwrap_or(0o022)
}

/// Тимчасовий шлях, яким `write_atomic` пише `path` (для тестів).
#[cfg(test)]
fn temp_of(path: &Path) -> std::path::PathBuf {
    let name = path.file_name().unwrap();
    let mut temp = std::ffi::OsString::from(".");
    temp.push(name);
    temp.push(format!(".{}.tmp", std::process::id()));
    path.with_file_name(temp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn битий_симлінк_лишається_посиланням() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("conf");
        std::os::unix::fs::symlink("real.conf", &link).unwrap();
        write_atomic(&link, b"x").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read(dir.path().join("real.conf")).unwrap(), b"x");
    }

    #[test]
    fn лише_для_читання_не_переписується() {
        use std::os::unix::fs::PermissionsExt as _;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("conf");
        std::fs::write(&file, b"old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(write_atomic(&file, b"new").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
    }

    #[test]
    fn права_оригіналу_й_симлінк() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.conf");
        std::fs::write(&file, "старе").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("link.conf");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        write_atomic(&link, "нове".as_bytes()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "нове");
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
        assert!(!temp_of(&file).exists());
        let fresh = dir.path().join("новий");
        write_atomic(&fresh, b"x").unwrap();
        assert_eq!(std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o666 & !umask());
    }
}
