//! Панелізація (F-4.8) на хості: імена → записи панелізованого списку.
//! Перенесено з `mc_panel::prepare_panelize`: `lstat` кожного імені й
//! розпізнавання `файл:рядок:…` потребують файлової системи хоста.

use std::ffi::OsString;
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
pub fn panelize(cwd: &VfsPath, names: Vec<String>) -> VfsResult<(VfsPath, Vec<Item>)> {
    let names: Vec<String> = names
        .into_iter()
        .map(|n| n.strip_prefix("./").map(str::to_string).unwrap_or(n))
        .filter(|n| !n.is_empty())
        .collect();
    let absolute = names.first().is_some_and(|n| n.starts_with('/'));
    // Абсолютні імена — від кореня тієї машини, де панель (TS-9.1): на
    // сервері й хості `ops://` — їхнього, а не склеєні з каталогом.
    let root = match cwd {
        VfsPath::Local(_) | VfsPath::Archive { .. } | VfsPath::Markdown { .. } if absolute => VfsPath::Local(PathBuf::from("/")),
        VfsPath::Sftp { .. } | VfsPath::Ops { .. } if absolute => cwd.with_path_on_machine(Path::new("/")),
        other => other.clone(),
    };
    let local_root = root.as_local().map(Path::to_path_buf);
    let mut items = Vec::new();
    for line in &names {
        let (name, position) = match &local_root {
            Some(dir) => split_position(line, |name| {
                dir.join(name.trim_start_matches('/')).symlink_metadata().is_ok()
                    || Path::new(name).symlink_metadata().is_ok()
            }),
            None => (line.clone(), None),
        };
        if let Some(entry) = entry(&root, OsString::from(name))? {
            items.push(Item { entry, position });
        }
    }
    Ok((root, items))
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
    let path = root.join(name.to_string_lossy().trim_start_matches('/'));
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
