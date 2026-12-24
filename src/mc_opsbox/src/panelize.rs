//! Панелізація (F-4.8) на хості: імена → записи панелізованого списку.
//! Перенесено з `mc_panel::prepare_panelize`: `lstat` кожного імені й
//! розпізнавання `файл:рядок:…` потребують файлової системи хоста.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use mc_textfile::position::{Position, split_position};
use mc_vfs::{DirEntry, VfsError, VfsPath, VfsResult};

/// Запис списку: `entry.name` — шлях від кореня.
pub struct Item {
    pub entry: DirEntry,
    pub position: Option<Position>,
}

/// `do_external_panelize`: імена від `cwd` (`./` на початку відкидається);
/// абсолютні — від `/` (`panel_panelize_absolutize_if_needed`); яких нема —
/// пропускаються (`handle_path`). Позиції — лише у виводі локальних команд.
/// Запис, який не вдалось перевірити (сервер не відповідає), — помилка всього
/// виклику (PT-6.9): «файла нема» і «не знаю» не зливаються.
pub fn panelize(cwd: &VfsPath, names: Vec<OsString>) -> VfsResult<(VfsPath, Vec<Item>)> {
    // Імена — байтами, як на диску (SPEC path-forms PF-4.3, R-10).
    let names: Vec<OsString> = names
        .into_iter()
        .map(|n| match n.as_bytes().strip_prefix(b"./") {
            Some(rest) => OsStr::from_bytes(rest).to_os_string(),
            None => n,
        })
        .filter(|n| !n.is_empty())
        .collect();
    let absolute = names.first().is_some_and(|n| n.as_bytes().starts_with(b"/"));
    // Абсолютні імена — від кореня тієї машини, де панель (TS-9.1): на
    // сервері й хості `ops://` — їхнього, а не склеєні з каталогом.
    let root = match cwd {
        VfsPath::Local(_) | VfsPath::Archive { .. } | VfsPath::Markdown { .. } if absolute => VfsPath::Local(PathBuf::from("/")),
        VfsPath::Sftp { .. } | VfsPath::Ops { .. } if absolute => cwd.with_path_on_machine(Path::new("/")),
        other => other.clone(),
    };
    let local_root = root.as_local().map(Path::to_path_buf);
    let mut items = Vec::new();
    for line in names {
        let (name, position) = match &local_root {
            // Позицію `файл:рядок:…` шукають у тексті імені, закодованому
            // оборотно, і ім'я вертають тими самими байтами. Існування — лише
            // від кореня списку, а не від каталогу процесу Opsbox (R-415).
            Some(dir) => {
                let (name, position) = split_position(&mc_vfs::name::encode(line.as_bytes()), |name| {
                    dir.join(relative(&mc_vfs::name::to_path(name).into_os_string())).symlink_metadata().is_ok()
                });
                (mc_vfs::name::to_path(&name).into_os_string(), position)
            }
            None => (line, None),
        };
        if let Some(entry) = entry(&root, name)? {
            items.push(Item { entry, position });
        }
    }
    Ok((root, items))
}

/// Ім'я без `/` на початку: від кореня списку.
fn relative(name: &OsStr) -> &OsStr {
    let bytes = name.as_bytes();
    let start = bytes.iter().position(|b| *b != b'/').unwrap_or(bytes.len());
    OsStr::from_bytes(bytes.get(start..).unwrap_or_default())
}

/// `reload_panelized`: записи наново; зниклі випадають, решта помилок — як у
/// [`panelize`].
pub fn restat(root: &VfsPath, names: Vec<(OsString, Option<Position>)>) -> VfsResult<Vec<Item>> {
    let mut items = Vec::new();
    for (name, position) in names {
        if let Some(entry) = entry(root, name)? {
            items.push(Item { entry, position });
        }
    }
    Ok(items)
}

/// Запис за іменем від `root`; `None` — його нема. Локальний файл, якого не
/// вдалось прочитати, теж випадає, як у MC (`mc_lstat` у `reload_panelized`):
/// машина тут — своя. На сервері, хості `ops://` чи в архіві «нема» — лише
/// `NotFound` і `NotADirectory`; решта — помилка (PT-6.9).
fn entry(root: &VfsPath, name: OsString) -> VfsResult<Option<DirEntry>> {
    let path = root.join(relative(&name));
    match &path {
        VfsPath::Local(local) => Ok(mc_vfs::local_entry(name, local)),
        _ => match mc_vfs::block_on(mc_vfs::entry(name, &path)) {
            Ok(entry) => Ok(Some(entry)),
            Err(VfsError::NotFound | VfsError::NotADirectory) => Ok(None),
            Err(err) => Err(err),
        },
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    fn tar(dir: &Path, name: &str, member: &str) -> PathBuf {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src").join(member), b"x").unwrap();
        let tar = dir.join(name);
        assert!(std::process::Command::new("tar").arg("-cf").arg(&tar).arg("-C").arg(dir.join("src")).arg(member).status().unwrap().success());
        tar
    }

    /// Запис, якого нема, випадає; машина, якої не перевірити, — помилка
    /// виклику з видом (R-130).
    #[test]
    fn нема_випадає_інша_помилка_весь_виклик() {
        let dir = mc_vfs::TempDir::new().unwrap();
        let archive = tar(dir.path(), "a.tar", "here.txt");
        let root = VfsPath::Archive { file: Box::new(VfsPath::Local(archive)), inner: String::new() };
        let items = restat(&root, vec![("here.txt".into(), None), ("gone.txt".into(), None)]).unwrap();
        assert_eq!(items.iter().map(|item| item.entry.name.clone()).collect::<Vec<_>>(), ["here.txt"]);
        let (_, items) = panelize(&root, vec!["here.txt".into(), "gone.txt".into()]).unwrap();
        assert_eq!(items.len(), 1);
        // Хост `ops://`, з яким нема зв'язку: не «файла нема», а помилка.
        let server = mc_vfs::Server { user: None, host: "nowhere".into(), port: None };
        let root = VfsPath::Ops { server, path: "/".into() };
        assert!(restat(&root, vec![("a".into(), None)]).is_err());
        assert!(panelize(&root, vec!["a".into()]).is_err());
    }

    /// R-10, R-415: ім'я не в UTF-8 не губиться, позиція — і в ньому;
    /// `x:12` без файла `x` у корені списку — не позиція.
    #[test]
    fn байти_імені_й_позиція() {
        let dir = mc_vfs::TempDir::new().unwrap();
        let odd = OsStr::from_bytes(b"caf\xe9");
        std::fs::write(dir.path().join(odd), b"x").unwrap();
        let root = VfsPath::Local(dir.path().to_path_buf());
        let mut line = odd.to_os_string();
        line.push(":12:text");
        let (_, items) = panelize(&root, vec![OsStr::from_bytes(b"./caf\xe9").into(), line, "x:12".into()]).unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| item.entry.name == odd));
        assert_eq!(items[1].position.as_ref().map(|p| p.line), Some(12));
    }

    /// Локальний файл, якого нема, випадає, як у MC.
    #[test]
    fn локальний_зниклий_випадає() {
        let dir = mc_vfs::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a"), b"x").unwrap();
        let root = VfsPath::Local(dir.path().to_path_buf());
        let items = restat(&root, vec![("a".into(), None), ("b".into(), None)]).unwrap();
        assert_eq!(items.len(), 1);
    }
}
