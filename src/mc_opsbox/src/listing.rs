//! Каталог панелі (P-6.1): читає Opsbox, показує Pult.

use std::path::{Component, Path, PathBuf};

use mc_vfs::{DirEntry, Meta, VfsError, VfsPath};

/// Прочитаний каталог.
pub struct Listing {
    /// Шлях, яким каталог прочитано: канонізований.
    pub path: VfsPath,
    pub entries: Vec<DirEntry>,
    /// stat `..` (колонка дати); лише для локального каталогу.
    pub parent: Option<Meta>,
    pub free: Option<(u64, u64)>,
    /// Чому показано не все (ліміти архіву, I-21.19).
    pub notice: Option<String>,
}

/// `read_dir` із `lstat` кожного запису (I-9.3), вільне місце, примітка.
/// Каталог панелі — єдиний, хто оновлює знімок документа Markdown
/// (`read_dir_shown`, MD-10.1).
/// Блокує: викликати в пулі потоків.
pub fn read(path: &VfsPath, follow_links: bool) -> Result<Listing, VfsError> {
    let path = match path {
        VfsPath::Local(local) => VfsPath::Local(panel_path(local, follow_links)),
        other => other.clone(),
    };
    let (entries, free, notice) = mc_vfs::block_on(async {
        let entries = mc_vfs::read_dir_shown(&path).await?;
        let notice = match &path {
            VfsPath::Archive { file, .. } => mc_vfs::archive_index(file).await.ok().and_then(|(_, t)| t),
            _ => None,
        };
        Ok::<_, VfsError>((entries, mc_vfs::statfs(&path).await, notice))
    })?;
    // `dir_get_dotdot_stat` (`dir.c:199`): у `..` справжній stat батька.
    let parent = path
        .as_local()
        .and_then(|dir| std::fs::metadata(dir.join("..")).ok())
        .map(|meta| mc_vfs::local_meta(&meta));
    Ok(Listing {
        path,
        entries,
        parent,
        free,
        notice,
    })
}

/// Шлях каталогу панелі: логічний (`.` і `..` прибрано лексично) з «Cd
/// follows links», справжній (симлінки розкрито) без неї. Відносний — від
/// домівки: у Opsbox власного поточного каталогу людини нема.
pub fn panel_path(path: &Path, follow_links: bool) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())).join(path)
    };
    if !follow_links {
        return absolute.canonicalize().unwrap_or(absolute);
    }
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    // Нічого не лишилось (`/..`) — корінь.
    if out.components().next().is_none() {
        out.push("/");
    }
    out
}
