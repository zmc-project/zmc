//! Видалення в кошик (B-213, DR-521) за специфікацією freedesktop Trash 1.0:
//! файл переїжджає `rename` у `files/` кошика, а поруч у `info/` лягає
//! `ім'я.trashinfo` з шляхом і часом — так його бачать і повертають кошики
//! робочого столу. Кошик — той, що на тій самій файловій системі: домашній
//! (`$XDG_DATA_HOME/Trash`) чи в корені розділу (`.Trash/$uid` адміністратора
//! або `.Trash-$uid`). Копіювати в кошик з іншого розділу не можна: тоді
//! помилка, і людина вирішує — Skip чи видалити назовсім (Alt-F8).
//!
//! Шляхи тут — локальні шляхи хоста, на якому працює Opsbox: файл на хості
//! `ops://` іде в кошик того хоста його Opsbox.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use futures::channel::mpsc::UnboundedSender;
use mc_vfs::{VfsError, VfsPath};

use crate::asker::Asker;
use crate::engine::{error_text, shown};
use crate::{Cancel, OnError, Progress, Request};

/// Кожен запис — у кошик цілком, каталог теж: перенесення оборотне, тож
/// питання про непорожній каталог, як у видаленні, тут нема.
pub async fn trash(targets: Vec<VfsPath>, cancel: Cancel, progress: UnboundedSender<Progress>, requests: UnboundedSender<Request>) {
    let send = |event: Progress| {
        let _ = progress.unbounded_send(event);
    };
    let mut asker = Asker::new(requests, cancel.clone());
    send(Progress::Total(targets.len()));
    for (index, target) in targets.iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        cancel.next_item();
        let done = index + 1;
        let moved = asker
            .retry(
                |err| error_text("Cannot move to trash", target, err),
                || async {
                    match target.as_local() {
                        Some(path) => move_to_trash(path).map_err(VfsError::from),
                        None => Err(VfsError::Unsupported),
                    }
                },
                |err| send(Progress::Failed { path: shown(target), error: err.to_string() }),
            )
            .await;
        match moved {
            Ok(()) => send(Progress::Item { path: shown(target), done }),
            Err(OnError::Abort) => break,
            Err(_) => {}
        }
        cancel.wait_while_suspended();
    }
    send(asker.verdict());
}

/// Кошик для файла `path`: каталог кошика і корінь, від якого пишеться шлях у
/// `.trashinfo` (`None` — повний шлях).
fn trash_for(path: &Path) -> io::Result<(PathBuf, Option<PathBuf>)> {
    let dev = std::fs::symlink_metadata(path)?.dev();
    let uid = unsafe { libc::getuid() };
    let home = home_trash()?;
    // Домашній кошик — якщо він на тому самому розділі, що й файл.
    let home_dev = std::fs::metadata(nearest_existing(&home)).map(|meta| meta.dev());
    if home_dev.is_ok_and(|home_dev| home_dev == dev) {
        return Ok((home, None));
    }
    let top = top_dir(path, dev)?;
    // `$topdir/.Trash` адміністратора: каталог (не посилання) з sticky-бітом.
    let admin = top.join(".Trash");
    if std::fs::symlink_metadata(&admin).is_ok_and(|meta| meta.is_dir() && meta.permissions().mode() & 0o1000 != 0) {
        let own = admin.join(uid.to_string());
        if ensure_private_dir(&own, uid).is_ok() {
            return Ok((own, Some(top)));
        }
    }
    let own = top.join(format!(".Trash-{uid}"));
    ensure_private_dir(&own, uid).map_err(|err| io::Error::new(err.kind(), format!("No trash on this filesystem: {err}")))?;
    Ok((own, Some(top)))
}

/// `$XDG_DATA_HOME/Trash`, без нього — `~/.local/share/Trash`.
fn home_trash() -> io::Result<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME").filter(|dir| Path::new(dir).is_absolute()).map(PathBuf::from);
    let data = match data {
        Some(data) => data,
        None => std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")).ok_or_else(|| io::Error::other("HOME is not set"))?,
    };
    Ok(data.join("Trash"))
}

/// Найближчий наявний предок: домашнього кошика може ще не бути.
fn nearest_existing(path: &Path) -> &Path {
    path.ancestors().find(|dir| dir.exists()).unwrap_or(Path::new("/"))
}

/// Корінь розділу, на якому лежить запис: найвищий предок на тому самому
/// пристрої.
fn top_dir(path: &Path, dev: u64) -> io::Result<PathBuf> {
    let mut top = path.parent().unwrap_or(Path::new("/")).to_path_buf();
    while let Some(parent) = top.parent() {
        if std::fs::metadata(parent)?.dev() != dev {
            break;
        }
        top = parent.to_path_buf();
    }
    Ok(top)
}

/// Каталог кошика користувача: створюється з правами 0700; наявний має бути
/// каталогом (не посиланням) цього користувача.
fn ensure_private_dir(dir: &Path, uid: u32) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(dir)?;
            if !meta.is_dir() || meta.uid() != uid {
                return Err(io::Error::other(format!("{} is not a trash directory", dir.display())));
            }
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

/// Перенесення одного запису: спершу `.trashinfo` з `O_EXCL` (так ім'я в
/// кошику не займе ніхто інший), далі `rename`; не вийшло — `.trashinfo`
/// геть.
pub(crate) fn move_to_trash(path: &Path) -> io::Result<()> {
    let name = path.file_name().ok_or_else(|| io::Error::other("Cannot move to trash: no file name"))?.to_os_string();
    let (trash, top) = trash_for(path)?;
    let (files, info) = (trash.join("files"), trash.join("info"));
    for dir in [&files, &info] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let shown_path = match &top {
        Some(top) => path.strip_prefix(top).map_or_else(|_| path.to_path_buf(), Path::to_path_buf),
        None => path.to_path_buf(),
    };
    let text = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", encode(shown_path.as_os_str()), deletion_date());
    for n in 1..=10_000u32 {
        let candidate = if n == 1 { name.clone() } else { numbered(&name, n) };
        if std::fs::symlink_metadata(files.join(&candidate)).is_ok() {
            continue;
        }
        let mut info_name = candidate.clone();
        info_name.push(".trashinfo");
        let info_path = info.join(&info_name);
        match mc_paths::atomic::create_new(&info_path, text.as_bytes(), 0o600) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
        if let Err(err) = std::fs::rename(path, files.join(&candidate)) {
            let _ = std::fs::remove_file(&info_path);
            return Err(err);
        }
        return Ok(());
    }
    Err(io::Error::other("Cannot move to trash: no free name"))
}

/// `ім'я.N` — як кошики робочого столу розводять однакові імена.
fn numbered(name: &OsStr, n: u32) -> OsString {
    let mut out = name.to_os_string();
    out.push(format!(".{n}"));
    out
}

/// Шлях у `.trashinfo` — байтами з `%XX` для всього, крім безпечних знаків і
/// `/` (RFC 2396, як пише його GIO).
fn encode(path: &OsStr) -> String {
    let mut out = String::new();
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Місцевий час `YYYY-MM-DDThh:mm:ss`.
fn deletion_date() -> String {
    // SAFETY: `time` і `localtime_r` пишуть лише в наші змінні.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;

    #[test]
    fn шлях_кодується() {
        assert_eq!(encode(OsStr::new("/tmp/a b/ф%.txt")), "/tmp/a%20b/%D1%84%25.txt");
    }

    #[test]
    fn файл_і_каталог_у_домашній_кошик() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        // SAFETY: тест у своєму процесі; змінну читає лише `home_trash`.
        unsafe { std::env::set_var("XDG_DATA_HOME", &data) };
        let file = dir.path().join("a b.txt");
        std::fs::write(&file, "x").unwrap();
        move_to_trash(&file).unwrap();
        // Те саме ім'я вдруге — `ім'я.2`.
        std::fs::write(&file, "y").unwrap();
        move_to_trash(&file).unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(sub.join("deep")).unwrap();
        move_to_trash(&sub).unwrap();
        let trash = data.join("Trash");
        assert!(!file.exists() && !sub.exists());
        assert_eq!(std::fs::read_to_string(trash.join("files/a b.txt")).unwrap(), "x");
        assert_eq!(std::fs::read_to_string(trash.join("files/a b.txt.2")).unwrap(), "y");
        assert!(trash.join("files/sub/deep").is_dir());
        let info = std::fs::read_to_string(trash.join("info/a b.txt.trashinfo")).unwrap();
        assert!(info.starts_with(&format!("[Trash Info]\nPath={}\nDeletionDate=", encode(file.as_os_str()))), "{info}");
    }
}
