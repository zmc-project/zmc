//! Відкриття документа програмою, яку система пов'язує з його типом
//! (B-001, `doc/tasks/B-001.md`): як Enter у Explorer, Dolphin, Nautilus.
//!
//! Тип і програма — системні: `xdg-mime` (shared-mime-info, `mimeapps.list`),
//! ті самі, що в інших програмах. Своїх асоціацій нема. Коли система типу не
//! впізнала (`application/octet-stream`), тип береться з `file --mime-type`.
//! Нема програми — нічого, без повідомлення.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Вивід команди першим рядком, без пробілів довкола; порожній — `None`.
fn first_line(program: &str, args: &[&std::ffi::OsStr]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// Тип файла за системою: `xdg-mime query filetype`.
fn system_type(path: &Path) -> Option<String> {
    first_line("xdg-mime", &["query".as_ref(), "filetype".as_ref(), path.as_os_str()])
}

/// Тип файла за вмістом: `file --mime-type -b`.
fn content_type(path: &Path) -> Option<String> {
    first_line("file", &["--mime-type".as_ref(), "-b".as_ref(), "-L".as_ref(), path.as_os_str()])
}

/// Файл `.desktop` типової програми для типу: `xdg-mime query default`, потім
/// пошук у каталогах `applications` XDG.
fn default_app(mime: &str) -> Option<PathBuf> {
    let id = first_line("xdg-mime", &["query".as_ref(), "default".as_ref(), mime.as_ref()])?;
    desktop_file(&id)
}

/// Каталоги `applications`: `$XDG_DATA_HOME`, потім `$XDG_DATA_DIRS`.
fn application_dirs() -> Vec<PathBuf> {
    let home = std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share")
    });
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    std::iter::once(home)
        .chain(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from))
        .map(|d| d.join("applications"))
        .collect()
}

/// Файл за ідентифікатором програми: `kde4-foo.desktop` лежить і як
/// `kde4/foo.desktop` (Desktop Entry Specification).
fn desktop_file(id: &str) -> Option<PathBuf> {
    let nested = id.replacen('-', "/", 1);
    application_dirs()
        .into_iter()
        .flat_map(|dir| [dir.join(id), dir.join(&nested)])
        .find(|path| path.is_file())
}

/// Програма, що відкриє файл: за системним типом, а для невпізнаного —
/// за типом із вмісту.
pub fn app_for(path: &Path) -> Option<PathBuf> {
    let mime = system_type(path);
    if let Some(app) = mime.as_deref().and_then(default_app) {
        return Some(app);
    }
    if mime.as_deref().is_some_and(|m| m != "application/octet-stream") {
        return None;
    }
    content_type(path).as_deref().and_then(default_app)
}

/// Відкриває файл пов'язаною програмою, окремим процесом поза терміналом
/// ZMC. `false` — програми нема. Блокує, поки питає систему: кликати не з
/// потоку інтерфейсу.
pub fn open(path: &Path) -> bool {
    let Some(app) = app_for(path) else {
        return false;
    };
    let launched = Command::new("gio")
        .arg("launch")
        .arg(&app)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match launched {
        // Чекаємо в окремому потоці, щоб не лишати зомбі.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
}
