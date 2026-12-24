//! Фасад VFS (I-21.4): одна точка входу для всіх операцій, розвилка на
//! провайдер — за варіантом `VfsPath`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{Attributes, Caps, DirEntry, FileType, Meta, VfsError, VfsPath, VfsResult};

/// Запис документа `inner` (корінь — каталог).
async fn markdown_entry(file: &VfsPath, inner: &str) -> VfsResult<(Meta, crate::markdown::MdEntry)> {
    let doc = crate::open::markdown_snapshot(file).await?;
    let entry = crate::markdown::find(&doc.index, inner).cloned().ok_or(VfsError::NotFound)?;
    Ok((doc.meta.clone(), entry))
}

fn markdown_meta(doc: &Meta, entry: &crate::markdown::MdEntry) -> Meta {
    let perm = doc.mode & 0o666;
    let (file_type, mode) = if entry.is_dir {
        // Каталог розділу проходиться тим, хто може читати документ.
        (FileType::Dir, 0o040000 | perm | ((perm & 0o444) >> 2))
    } else {
        (FileType::File, 0o100000 | perm)
    };
    Meta {
        file_type,
        size: entry.range.len() as u64,
        mode,
        nlink: 1,
        inode: 0,
        dev: 0,
        rdev: 0,
        ..doc.clone()
    }
}

// Гачки рушія операцій (OP-8.5): рушій `mc_fileops` кличе їх для будь-якого
// місця; чим місце особливе — розділами документа Markdown (SPEC §21.5b), —
// знає лише провайдер.

/// Чи можна класти копії в каталог `dir`: у документ Markdown — ні (MD-6.4).
pub async fn prepare_target(dir: &VfsPath) -> VfsResult<()> {
    match dir {
        VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        _ => Ok(()),
    }
}

/// Знімки документів, які бачила людина, між `prepare_move` і `remove_joint`
/// (TS-7.2): непрозорий квиток. Поки він живий, LRU чи Free VFSs now знімка
/// не забирають, і кінець переміщення звіряє файл саме з ним.
#[derive(Default)]
pub struct Joint {
    docs: Vec<(VfsPath, Arc<crate::open::OpenMarkdown>)>,
}

impl Joint {
    /// Знімки ще одного `prepare_move`.
    pub fn join(&mut self, other: Joint) {
        for (file, doc) in other.docs {
            if !self.docs.iter().any(|(known, _)| known == &file) {
                self.docs.push((file, doc));
            }
        }
    }

    fn doc(&self, file: &VfsPath) -> Option<Arc<crate::open::OpenMarkdown>> {
        self.docs.iter().find(|(known, _)| known == file).map(|(_, doc)| doc.clone())
    }
}

/// Чи можна забрати `source` переміщенням — до копії: документ розділу
/// той самий, що в індексі (MD-6.3, MD-9.2); інакше не чіпається ні він,
/// ні ціль. Квиток несе знімок до `remove_joint`.
pub async fn prepare_move(source: &VfsPath) -> VfsResult<Joint> {
    match source {
        VfsPath::Markdown { file, .. } => {
            let doc = crate::open::markdown_unchanged(file).await?;
            Ok(Joint { docs: vec![((**file).clone(), doc)] })
        }
        _ => Ok(Joint::default()),
    }
}

/// Метадані, під якими запис `path` виходить зі свого місця: розділ, і
/// каталог розділу теж, — один файл із правами файла документа (MD-6.1);
/// решта — як є.
pub fn export_meta(path: &VfsPath, meta: Meta) -> Meta {
    match path {
        VfsPath::Markdown { .. } => Meta { file_type: FileType::File, mode: 0o100000 | (meta.mode & 0o666), ..meta },
        _ => meta,
    }
}

/// Ім'я запису `path` у цілі: розділ — без номера, каталог розділу —
/// файлом `.md` (MD-6.2); решта — своє ім'я. `is_dir` — чи запис каталог
/// у своєму місці.
pub fn export_name(path: &VfsPath, is_dir: bool) -> Option<std::ffi::OsString> {
    match path {
        VfsPath::Markdown { inner, .. } if !inner.is_empty() => {
            let name = inner.rsplit('/').next().unwrap_or(inner);
            Some(crate::markdown::export_name(name, is_dir).into())
        }
        _ => path.file_name(),
    }
}

/// Записи, які провайдер видаляє лише разом, одним записом місця, що їх
/// тримає (розділи — одним записом документа, MD-7.3: кожне окреме
/// вирізання міняло б документ під наступним), — і решта, що видаляється
/// поодинці. `path` дає шлях запису `T`.
pub fn split_joint<T>(items: Vec<T>, path: impl Fn(&T) -> &VfsPath) -> (Vec<T>, Vec<T>) {
    items.into_iter().partition(|item| matches!(path(item), VfsPath::Markdown { .. }))
}

/// Видаляє записи, що їх `split_joint` віддав спільними: розділи — геть
/// із їхніх документів (MD-7), каталог розділу — цілком, з підрозділами
/// (MD-7.1); кілька розділів одного документа — один запис документа
/// (MD-7.3); документ, змінений після побудови індексу, не пишеться
/// (MD-9.2). Знімок — з квитка `prepare_move`; без нього (F8) — береться в
/// мить видалення, і відкриття та звірка — один крок.
pub async fn remove_joint(paths: &[VfsPath], joint: &Joint) -> VfsResult<()> {
    let mut by_file: Vec<(VfsPath, Vec<String>)> = Vec::new();
    for path in paths {
        let VfsPath::Markdown { file, inner } = path else {
            return Err(VfsError::Unsupported);
        };
        match by_file.iter_mut().find(|(f, _)| f == &**file) {
            Some((_, inners)) => inners.push(inner.clone()),
            None => by_file.push(((**file).clone(), vec![inner.clone()])),
        }
    }
    for (file, inners) in by_file {
        let doc = match joint.doc(&file) {
            Some(doc) => doc,
            None => crate::open::markdown_unchanged(&file).await?,
        };
        doc.unchanged(&file).await?;
        let mut ranges = Vec::with_capacity(inners.len());
        for inner in &inners {
            ranges.push(crate::markdown::find(&doc.index, inner).ok_or(VfsError::NotFound)?.range.clone());
        }
        let rest = crate::markdown::cut(&doc.doc, &ranges);
        let written = Box::pin(write_all(&file, rest, None)).await;
        crate::open::markdown_forget(&file);
        written?;
    }
    Ok(())
}

fn archive_meta(entry: &crate::ArchiveEntry) -> Meta {
    let file_type = if entry.is_dir {
        FileType::Dir
    } else if entry.is_symlink {
        FileType::Symlink
    } else if let Some((special, _)) = entry.special {
        special
    } else {
        FileType::File
    };
    let type_bits = match file_type {
        FileType::Dir => 0o040000,
        FileType::Symlink => 0o120000,
        FileType::Fifo => 0o010000,
        FileType::CharDev => 0o020000,
        FileType::BlockDev => 0o060000,
        FileType::Socket => 0o140000,
        FileType::File => 0o100000,
    };
    Meta {
        file_type,
        size: entry.size,
        mode: type_bits | (entry.mode & 0o7777),
        nlink: 1,
        uid: 0,
        gid: 0,
        user: None,
        group: None,
        mtime: entry.mtime,
        atime: entry.mtime,
        ctime: entry.mtime,
        inode: 0,
        dev: 0,
        rdev: entry.special.map_or(0, |(_, rdev)| rdev),
        atime_nsec: 0,
        mtime_nsec: 0,
    }
}

/// Метадані локального файла в поданні провайдера.
pub fn local_meta(meta: &std::fs::Metadata) -> Meta {
    crate::local::meta_of(meta)
}

/// Каталог, який зараз покаже панель (MD-10.1, SPEC section-write SW-2.1):
/// документ Markdown — яким він є зараз, і знімок реєстру стає ним; решта —
/// як `read_dir`. Кличе лише каталог панелі: будь-яке інше читання каталогу
/// документа, оновивши знімок, підмінило б те, що людина бачила, і F8 звіряв
/// би файл уже з ним (R-23).
pub async fn read_dir_shown(path: &VfsPath) -> VfsResult<Vec<DirEntry>> {
    match path {
        VfsPath::Markdown { file, inner } => {
            let doc = crate::open::markdown_shown(file).await?;
            markdown_dir(&doc, inner)
        },
        _ => read_dir(path).await,
    }
}

/// Записи каталогу `inner` документа `doc`.
fn markdown_dir(doc: &crate::open::OpenMarkdown, inner: &str) -> VfsResult<Vec<DirEntry>> {
    let (meta, index) = (&doc.meta, &doc.index);
    // Розділу нема — «нема такого», розділ-файл — «не каталог», як
    // гілка архіву (I-21.3, R-169).
    if !inner.is_empty() {
        match crate::markdown::find(index, inner) {
            None => return Err(VfsError::NotFound),
            Some(entry) if !entry.is_dir => return Err(VfsError::NotADirectory),
            Some(_) => {}
        }
    }
    Ok(crate::markdown::entries_in(index, inner)
        .into_iter()
        .map(|entry| DirEntry {
            name: entry.name().into(),
            meta: markdown_meta(meta, entry),
            link_target: None,
            link_is_dir: false,
            stale_link: false,
            link_is_exe: false,
        })
        .collect())
}

/// Записи каталогу. Симлінк — з ціллю й тим, чи вона каталог. Документ
/// Markdown — зі знімка, як `metadata` (MD-10.1).
pub async fn read_dir(path: &VfsPath) -> VfsResult<Vec<DirEntry>> {
    // Архів на хості `ops://` читає Opsbox хоста, а не табір (TS-8.1).
    if let (VfsPath::Archive { .. }, Some((server, host))) = (path, crate::ops::on_host(path)) {
        return crate::ops::backend()?.read_dir(&server, &host).await;
    }
    match path {
        VfsPath::Local(dir) => crate::local::read_dir(dir),
        VfsPath::Archive { file, inner } => {
            let (index, _) = crate::open::archive_index(file).await?;
            // Каталогу нема — помилка, а не порожній список: людина інакше не
            // дізналась би, що шляху нема (як у гілці Markdown).
            if !inner.is_empty() && !crate::tar::has_dir(&index, inner) {
                return Err(if index.iter().any(|entry| entry.path == *inner) { VfsError::NotADirectory } else { VfsError::NotFound });
            }
            Ok(crate::entries_in(&index, inner)
                .iter()
                .map(|entry| DirEntry {
                    name: entry.name().into(),
                    meta: archive_meta(entry),
                    link_target: entry.link.as_ref().filter(|_| entry.is_symlink).map(PathBuf::from),
                    link_is_dir: false,
                    stale_link: false,
                    // Ціль у архіві не розв'язується: як у MC, коли `stat` не вдався.
                    link_is_exe: true,
                })
                .collect())
        }
        VfsPath::Markdown { file, inner } => {
            let doc = crate::open::markdown_snapshot(file).await?;
            markdown_dir(&doc, inner)
        },
        VfsPath::Sftp { server, path } => crate::sftp::read_dir(server, path).await,
        VfsPath::Ops { server, path } => crate::ops::backend()?.read_dir(server, &crate::ops::host_local(path)).await,
    }
}

/// `stat` (`follow`) чи `lstat`.
pub async fn metadata(path: &VfsPath, follow: bool) -> VfsResult<Meta> {
    // Архів на хості `ops://` читає Opsbox хоста, а не табір (TS-8.1).
    if let (VfsPath::Archive { .. }, Some((server, host))) = (path, crate::ops::on_host(path)) {
        return crate::ops::backend()?.metadata(&server, &host, follow).await;
    }
    match path {
        VfsPath::Local(p) => {
            let meta = if follow { std::fs::metadata(p)? } else { std::fs::symlink_metadata(p)? };
            Ok(crate::local::meta_of(&meta))
        }
        VfsPath::Archive { file, inner } => {
            if inner.is_empty() {
                let mut meta = Box::pin(metadata(file, true)).await?;
                meta.file_type = FileType::Dir;
                return Ok(meta);
            }
            let (index, _) = crate::open::archive_index(file).await?;
            let parent = inner.rsplit_once('/').map_or("", |(p, _)| p);
            crate::entries_in(&index, parent)
                .iter()
                .find(|e| e.path == *inner)
                .map(archive_meta)
                .ok_or(VfsError::NotFound)
        }
        VfsPath::Markdown { file, inner } => {
            if inner.is_empty() {
                let mut meta = Box::pin(metadata(file, true)).await?;
                meta.file_type = FileType::Dir;
                meta.mode = 0o040000 | (meta.mode & 0o777);
                return Ok(meta);
            }
            let (meta, entry) = markdown_entry(file, inner).await?;
            Ok(markdown_meta(&meta, &entry))
        }
        VfsPath::Sftp { server, path } => crate::sftp::metadata(server, path, follow).await,
        VfsPath::Ops { server, path } => crate::ops::backend()?.metadata(server, &crate::ops::host_local(path), follow).await,
    }
}

pub async fn read_link(path: &VfsPath) -> VfsResult<PathBuf> {
    // Архів на хості `ops://` читає Opsbox хоста, а не табір (TS-8.1).
    if let (VfsPath::Archive { .. }, Some((server, host))) = (path, crate::ops::on_host(path)) {
        return crate::ops::backend()?.read_link(&server, &host).await;
    }
    match path {
        VfsPath::Local(p) => Ok(std::fs::read_link(p)?),
        VfsPath::Archive { file, inner } => {
            let (index, _) = crate::open::archive_index(file).await?;
            index
                .iter()
                .find(|e| e.path == *inner && e.is_symlink)
                .and_then(|e| e.link.clone())
                .map(PathBuf::from)
                .ok_or(VfsError::NotFound)
        }
        VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => crate::sftp::read_link(server, path).await,
        VfsPath::Ops { server, path } => crate::ops::backend()?.read_link(server, &crate::ops::host_local(path)).await,
    }
}

/// Переписує файл цілком із пам'яті — запис у місце з однією гарантією
/// (SPEC §45.2): на місці (жорсткі лінки, власник і права лишаються;
/// симлінк веде запис туди, куди вказує), закриття перевіряється, і «нова й
/// повна» звучить лише після `fsync`. Розділ документа — заміною його
/// байтів у документі (MD-8) за квитком `seen` — відбитком, з яким писець
/// узяв ім'я розділу (правило цілі, SPEC section-write SW-1.2); для решти
/// місць `seen` нічого не значить.
///
/// Повертає квиток наступного запису, якщо його дає сама ціль (розділ,
/// SW-1.4); `None` — відбиток записаного дає stat місця.
///
/// Ним пишуть: Save і Save As документа в Opsbox (`mc_opsbox::docs`) і
/// розділ Markdown, що приходить потоком (`Target` розділу). Сервер і хост
/// `ops://` — ціллю (`Target`) з `fsync`. Save block, злиття різниць із його
/// резервною копією, відновлення з неї і зворотний запис копії, відкритої
/// зовнішньою програмою, Pult шле через `Files.write` (`Host::write_stream`)
/// — їх пише насос на хості (bigjob place-io OP-1.9).
pub async fn write_all(path: &VfsPath, data: Vec<u8>, seen: Option<crate::Stamp>) -> VfsResult<Option<crate::Stamp>> {
    // Один насос для всіх видів (TS-6): причина збою — у звіті цілі, як у
    // копіюванні (codeReview261012 R-14).
    let report: Arc<crate::Report> = Arc::default();
    let target = crate::Target::open(path, WriteMode::Replace, TransferOptions { seen, ..TransferOptions::default() }, report.clone()).await?;
    crate::pump(crate::Source::bytes(data), target, &crate::Transfer::quiet().with_sync()).await.map_err(|err| err.error)?;
    Ok(report.stamp())
}

/// Відмова запису в розділ, ім'я якого вже не про той розділ, з яким
/// писець його взяв (MD-9.2, SPEC section-write SW-1.2).
const SECTION_MOVED: &str = "The section is no longer where it was in the document: reopen it from the panel";

/// Чи пише ціль місця `path` за квитком `seen` (правило цілі розділу, SPEC
/// section-write SW-1.2): розділ Markdown — лише в документ того знімка, з
/// якого взято ім'я (час зміни документа — той, що в квитку, і файл досі
/// такий, як знімок), і в розділ під цим іменем того самого розміру; решта
/// місць — так. Відмова має вид `Io`:
/// перезапису над розділом нема (SW-1.3). Кличе її сама ціль у мить запису,
/// а писці, що на «змінено» питають людину, — раніше за своє питання.
pub async fn may_write(path: &VfsPath, seen: Option<crate::Stamp>) -> VfsResult<()> {
    match path {
        VfsPath::Markdown { file, inner } if !inner.is_empty() => section_fits(file, inner, seen).await.map(drop),
        _ => Ok(()),
    }
}

/// Правило цілі розділу `inner` документа `file`: поточний документ і запис
/// розділу в ньому, якщо квиток `seen` підходить.
pub(crate) async fn section_fits(file: &VfsPath, inner: &str, seen: Option<crate::Stamp>) -> VfsResult<(Arc<crate::open::OpenMarkdown>, crate::markdown::MdEntry)> {
    let seen = seen.filter(|seen| *seen != crate::Stamp::GONE).ok_or_else(|| VfsError::Io(SECTION_MOVED.into()))?;
    let doc = crate::open::markdown_current(file).await?;
    if (doc.meta.mtime, doc.meta.mtime_nsec) != (seen.mtime, seen.nsec) {
        return Err(VfsError::Io(crate::open::DOCUMENT_CHANGED.into()));
    }
    let entry = crate::markdown::find(&doc.index, inner)
        .filter(|entry| !entry.is_dir && entry.range.len() as u64 == seen.size)
        .cloned()
        .ok_or_else(|| VfsError::Io(SECTION_MOVED.into()))?;
    // Квиток — з цього знімка; файл досі він, з розміром документа
    // (MD-9.2).
    doc.unchanged(file).await?;
    Ok((doc, entry))
}

/// Квиток наступного запису розділу `inner` після того, як у документ
/// `file` записано `written` і розділ став байтами `section` (SPEC
/// section-write SW-1.4): знімок реєстру — геть і новий з файла (MD-9.3);
/// документ — рівно записаний, а під тим самим іменем — файл-розділ рівно з
/// `section` на тому самому місці, — відбиток цього розділу. Інакше
/// записане розпалось на кілька розділів, змінило ім'я чи стало каталогом,
/// або документ уже змінили — `Stamp::GONE`: наступний запис за ним
/// відмовить.
pub(crate) async fn section_written(file: &VfsPath, inner: &str, written: &[u8], section: std::ops::Range<usize>) -> crate::Stamp {
    crate::open::markdown_forget(file);
    let Ok(doc) = crate::open::markdown_snapshot(file).await else {
        return crate::Stamp::GONE;
    };
    if doc.doc.as_slice() != written {
        // Чужий запис услід за своїм: знімок не того, що людина побачить
        // після свого запису, — геть і він.
        crate::open::markdown_forget(file);
        return crate::Stamp::GONE;
    }
    match crate::markdown::find(&doc.index, inner) {
        Some(entry) if !entry.is_dir && entry.range == section => crate::Stamp::of(&markdown_meta(&doc.meta, entry)),
        _ => crate::Stamp::GONE,
    }
}

/// Користувачі й групи машини, де лежить `path` (TS-9.4): для сервера —
/// з сервера, для хоста `ops://` — з його Opsbox, решта — цієї машини.
pub async fn owner_tables(path: &VfsPath) -> VfsResult<crate::ops::OwnerTables> {
    if let Some(server) = path.server() {
        return match path.outermost() {
            VfsPath::Ops { .. } => crate::ops::backend()?.owner_tables(server).await,
            _ => crate::sftp::id_tables(server).await.map(|tables| (tables.users.clone(), tables.groups.clone())),
        };
    }
    Ok((crate::host::users(), crate::host::groups()))
}

/// Каталог із батьками на будь-якому виді (SPEC transitions TS-9.3): по
/// кроках, як цілі копіювання; наявні батьки — не помилка, а наявний сам
/// каталог — так, як у MC (`mc_mkdir`, `cmd.c:776`).
pub async fn create_dir_all(path: &VfsPath) -> VfsResult<()> {
    let mut missing = Vec::new();
    let mut at = Some(path.clone());
    while let Some(dir) = at {
        match metadata(&dir, true).await {
            Ok(meta) if meta.is_dir() => break,
            // На самому шляху вже щось лежить — «вже є», як `mkdir` (CE-4.3,
            // R-65); «не каталог» — про проміжний складник.
            Ok(_) if dir == *path => return Err(VfsError::AlreadyExists),
            Ok(_) => return Err(VfsError::NotADirectory),
            Err(VfsError::NotFound) => {
                at = dir.parent();
                missing.push(dir);
            }
            Err(err) => return Err(err),
        }
    }
    if missing.is_empty() {
        return Err(VfsError::AlreadyExists);
    }
    for dir in missing.iter().rev() {
        match Box::pin(create_dir(dir)).await {
            // Хтось створив його між перевіркою й створенням — далі.
            Err(VfsError::AlreadyExists) if dir != path => {}
            done => done?,
        }
    }
    Ok(())
}

pub async fn create_dir(path: &VfsPath) -> VfsResult<()> {
    match path {
        VfsPath::Local(p) => Ok(std::fs::create_dir(p)?),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => crate::sftp::create_dir(server, path).await,
        VfsPath::Ops { server, path } => crate::ops::backend()?.create_dir(server, &crate::ops::host_local(path)).await,
    }
}

pub async fn remove_file(path: &VfsPath) -> VfsResult<()> {
    match path {
        VfsPath::Local(p) => Ok(std::fs::remove_file(p)?),
        VfsPath::Markdown { .. } => remove_joint(std::slice::from_ref(path), &Joint::default()).await,
        VfsPath::Archive { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => crate::sftp::remove_file(server, path).await,
        VfsPath::Ops { server, path } => crate::ops::backend()?.remove_file(server, &crate::ops::host_local(path)).await,
    }
}

pub async fn remove_dir(path: &VfsPath) -> VfsResult<()> {
    match path {
        VfsPath::Local(p) => Ok(std::fs::remove_dir(p)?),
        VfsPath::Markdown { .. } => remove_joint(std::slice::from_ref(path), &Joint::default()).await,
        VfsPath::Archive { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => crate::sftp::remove_dir(server, path).await,
        VfsPath::Ops { server, path } => crate::ops::backend()?.remove_dir(server, &crate::ops::host_local(path)).await,
    }
}

/// Перейменування в межах одного провайдера; інакше — `CrossDevice`.
pub async fn rename(from: &VfsPath, to: &VfsPath) -> VfsResult<()> {
    match (from, to) {
        (VfsPath::Local(a), VfsPath::Local(b)) => Ok(std::fs::rename(a, b)?),
        (VfsPath::Sftp { server: sa, path: a }, VfsPath::Sftp { server: sb, path: b }) if sa == sb => {
            crate::sftp::rename(sa, a, b).await
        }
        (VfsPath::Ops { server: sa, path: a }, VfsPath::Ops { server: sb, path: b }) if sa == sb => {
            crate::ops::backend()?.rename(sa, &crate::ops::host_local(a), &crate::ops::host_local(b)).await
        }
        (VfsPath::Archive { .. } | VfsPath::Markdown { .. }, _) | (_, VfsPath::Archive { .. } | VfsPath::Markdown { .. }) => Err(VfsError::Unsupported),
        _ => Err(VfsError::CrossDevice),
    }
}

/// Симлінк `link`, що веде на `target` (текст цілі як є).
pub async fn symlink(target: &Path, link: &VfsPath) -> VfsResult<()> {
    match link {
        VfsPath::Local(p) => Ok(std::os::unix::fs::symlink(target, p)?),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => crate::sftp::symlink(server, &target.to_string_lossy(), path).await,
        VfsPath::Ops { server, path } => crate::ops::backend()?.symlink(server, &target.to_string_lossy(), &crate::ops::host_local(path)).await,
    }
}

pub async fn hard_link(from: &VfsPath, to: &VfsPath) -> VfsResult<()> {
    match (from, to) {
        (VfsPath::Local(a), VfsPath::Local(b)) => Ok(std::fs::hard_link(a, b)?),
        (VfsPath::Sftp { server: sa, path: a }, VfsPath::Sftp { server: sb, path: b }) if sa == sb => {
            crate::sftp::hard_link(sa, a, b).await
        }
        (VfsPath::Ops { server: sa, path: a }, VfsPath::Ops { server: sb, path: b }) if sa == sb => {
            crate::ops::backend()?.hard_link(sa, &crate::ops::host_local(a), &crate::ops::host_local(b)).await
        }
        (VfsPath::Archive { .. } | VfsPath::Markdown { .. }, _) | (_, VfsPath::Archive { .. } | VfsPath::Markdown { .. }) => Err(VfsError::Unsupported),
        _ => Err(VfsError::CrossDevice),
    }
}

/// Права (`chmod`, лише біти `07777`).
pub async fn set_mode(path: &VfsPath, mode: u32) -> VfsResult<()> {
    match path {
        VfsPath::Local(p) => crate::local::set_mode(p, mode),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => {
            let mut attrs = crate::sftp::attrs();
            attrs.permissions = Some(mode & 0o7777);
            crate::sftp::set_attrs(server, path, attrs).await
        }
        VfsPath::Ops { .. } => ops_step(path, Attributes { mode: Some(crate::ModeMasks::exact(mode)), ..Attributes::default() }).await,
    }
}

/// Повтор Append після збою (SPEC §45.2, R-01): зняти дописаний шматок —
/// обрізати ціль до розміру `anchor`, знятого з дескриптора, у який
/// дописано. Відкривається без обрізання, тотожність звіряється з
/// відкритим; ціль стала іншим файлом — помилка, а не обрізання.
pub async fn undo_append(path: &VfsPath, anchor: crate::Anchor) -> VfsResult<()> {
    match path {
        VfsPath::Local(p) => crate::target::undo_append(p, anchor),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => crate::sftp::undo_append(server, path, anchor).await,
        VfsPath::Ops { server, path } => crate::ops::backend()?.undo_append(server, &crate::ops::host_local(path), anchor).await,
    }
}

/// Власник і група (`lchown`); `None` — не міняти.
pub async fn set_owner(path: &VfsPath, uid: Option<u32>, gid: Option<u32>) -> VfsResult<()> {
    match path {
        VfsPath::Local(p) => crate::local::set_owner(p, uid, gid),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => {
            // SFTP міняє uid і gid лише парою.
            let meta = crate::sftp::metadata(server, path, false).await?;
            let mut attrs = crate::sftp::attrs();
            attrs.uid = Some(uid.unwrap_or(meta.uid));
            attrs.gid = Some(gid.unwrap_or(meta.gid));
            crate::sftp::set_attrs(server, path, attrs).await
        }
        VfsPath::Ops { .. } => ops_step(path, Attributes { uid, gid, ..Attributes::default() }).await,
    }
}

/// Часи доступу й зміни; SFTP знає лише секунди.
pub async fn set_times(path: &VfsPath, times: crate::Times) -> VfsResult<()> {
    match path {
        VfsPath::Local(p) => crate::local::set_times(p, times),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        VfsPath::Sftp { server, path } => {
            let mut attrs = crate::sftp::attrs();
            attrs.atime = Some(times.atime.max(0) as u32);
            attrs.mtime = Some(times.mtime.max(0) as u32);
            crate::sftp::set_attrs(server, path, attrs).await
        }
        VfsPath::Ops { .. } => ops_step(path, Attributes::times(times)).await,
    }
}

/// Один крок атрибутів на хості `ops://`: його збій — помилка кроку.
async fn ops_step(path: &VfsPath, attributes: Attributes) -> VfsResult<()> {
    match Box::pin(set_attributes(path, attributes)).await?.pop() {
        Some(failure) => Err(failure.error),
        None => Ok(()),
    }
}

/// Власник, права, часи одним викликом у порядку I-12.23 (bigjob
/// opsbox-protocol PT-6.15): кожен крок пробується й тоді, коли попередній
/// не вдався (VO-5.8); збої — переліком. Права масками беруть поточні права
/// (за симлінком, як `chmod`), лише коли `and` не 0. Хост `ops://` ставить
/// усе сам одним викликом; його помилка — відмова всього виклику (вузла
/// нема чи він інший, PT-2.34).
pub async fn set_attributes(path: &VfsPath, attributes: Attributes) -> VfsResult<Vec<crate::AttributeFailure>> {
    use crate::{AttributeFailure, AttributeStep};
    if let VfsPath::Ops { server, path } = path {
        return crate::ops::backend()?.set_attributes(server, &crate::ops::host_local(path), attributes).await;
    }
    let mut failures = Vec::new();
    if attributes.has_owner()
        && let Err(error) = set_owner(path, attributes.uid, attributes.gid).await
    {
        failures.push(AttributeFailure { step: AttributeStep::Owner, error });
    }
    if let Some(masks) = attributes.mode {
        let mode = match masks.and {
            0 => Ok(masks.or & 0o7777),
            _ => metadata(path, true).await.map(|meta| masks.apply(meta.mode)),
        };
        if let Err(error) = match mode {
            Ok(mode) => set_mode(path, mode).await,
            Err(err) => Err(err),
        } {
            failures.push(AttributeFailure { step: AttributeStep::Mode, error });
        }
    }
    if let Some(times) = attributes.times
        && let Err(error) = set_times(path, times).await
    {
        failures.push(AttributeFailure { step: AttributeStep::Times, error });
    }
    Ok(failures)
}

/// Спецфайл (`mknod`): FIFO, сокет чи пристрій з тим самим типом (`mode`) і
/// номером (`rdev`). Уміють локальний і `ops://` (VO-2.4).
pub async fn mknod(path: &VfsPath, mode: u32, rdev: u64) -> VfsResult<()> {
    match path {
        VfsPath::Local(p) => crate::local::mknod(p, mode, rdev),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } | VfsPath::Sftp { .. } => Err(VfsError::Unsupported),
        VfsPath::Ops { server, path } => crate::ops::backend()?.mknod(server, &crate::ops::host_local(path), mode, rdev).await,
    }
}

/// Вільне й загальне місце (F-1.14).
pub async fn statfs(path: &VfsPath) -> Option<(u64, u64)> {
    match path {
        VfsPath::Local(p) => crate::local::statfs(p),
        VfsPath::Archive { file, .. } | VfsPath::Markdown { file, .. } => Box::pin(statfs(file)).await,
        VfsPath::Sftp { server, path } => crate::sftp::statfs(server, path).await.ok().flatten(),
        VfsPath::Ops { server, path } => match crate::ops::backend() {
            Ok(backend) => backend.statfs(server, &crate::ops::host_local(path)).await,
            Err(_) => None,
        },
    }
}

/// Що вміє провайдер шляху (I-21.5) — відповіді на питання рушію й
/// вікна (SPEC §41.3).
pub fn caps(path: &VfsPath) -> Caps {
    match path {
        VfsPath::Local(_) => Caps { write: true, local: true, inodes: true, special: true, same_ids: true, rename_replaces: true },
        VfsPath::Archive { .. } => Caps { write: false, local: false, inodes: false, special: false, same_ids: false, rename_replaces: false },
        // Розділ пишеться разом із документом: у документі на диску чи
        // сервері — так, в архіві — ні (MD-2.2).
        VfsPath::Markdown { file, .. } => Caps { write: caps(file).write, local: false, inodes: false, special: false, same_ids: false, rename_replaces: false },
        // Числові uid і gid цієї машини на сервері належать іншим людям.
        VfsPath::Sftp { .. } => Caps { write: true, local: false, inodes: false, special: false, same_ids: false, rename_replaces: false },
        // Хост `ops://` — інша машина, але локальна ФС для свого Opsbox.
        VfsPath::Ops { .. } => Caps { write: true, local: false, inodes: true, special: true, same_ids: false, rename_replaces: true },
    }
}

/// Чи можна писати в місце — відповідь до запису (SPEC §45.2,
/// `writable_destination`, `copy.c:1408`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writable {
    Yes,
    /// Певна відмова: запис не почнеться.
    No,
    /// Перевірити нема як (SFTP без `access()`): вирішить відкриття цілі,
    /// і його збій — «не почато».
    Unknown,
}

/// Чи можна записати `path`: наявний файл — право писати його, новий —
/// право створити його в каталозі. Симлінк — за тим, куди він веде, як
/// і запис.
pub async fn writable(path: &VfsPath) -> Writable {
    match path {
        VfsPath::Local(local) => crate::local::writable(local),
        VfsPath::Archive { .. } => Writable::No,
        VfsPath::Markdown { file, .. } => Box::pin(writable(file)).await,
        // Сервер дає лише біти прав і числові uid та gid — без груп людини,
        // ACL і ознаки root; певної відмови з них нема.
        VfsPath::Sftp { .. } => Writable::Unknown,
        VfsPath::Ops { server, path } => match crate::ops::backend() {
            Ok(backend) => backend.writable(server, &crate::ops::host_local(path)).await.unwrap_or(Writable::Unknown),
            Err(_) => Writable::Unknown,
        },
    }
}

/// Як скопіювати дерево на сервері (VO-4.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeCopy {
    Copy { follow_links: bool, preserve: bool },
    /// `mv`: і між файловими системами сервера переносить дерево цілком, а
    /// джерело прибирає сам.
    Move,
}

/// Дерево `source` можна скопіювати на самому сервері (той самий сервер
/// SFTP, що виконує команди; цілі ще нема): записів і байтів у ньому.
/// `None` — копіювати звичайно (SPEC §41.3).
pub async fn tree_on_server(source: &VfsPath, target: &VfsPath, control: &crate::Control) -> Option<(usize, u64)> {
    let (VfsPath::Sftp { server: from, .. }, VfsPath::Sftp { server: to, .. }) = (source, target) else {
        return None;
    };
    if from != to || metadata(target, false).await.is_ok() || !crate::sftp::can_exec(from).await {
        return None;
    }
    let control = control.clone();
    let (bytes, count) = tree_size(source, Arc::new(move || control.is_cancelled())).await.unwrap_or((0, 1));
    Some((count.max(1), bytes))
}

/// `cp -R` чи `mv` на сервері (SPEC §41.2): Suspend чекає
/// перед командою, скасування рве її, Skip — перед нею пропускає дерево.
pub async fn copy_tree_on_server(source: &VfsPath, target: &VfsPath, how: TreeCopy, control: &crate::Control) -> VfsResult<()> {
    let (VfsPath::Sftp { server, path: from }, VfsPath::Sftp { path: to, .. }) = (source, target) else {
        return Err(VfsError::Unsupported);
    };
    control.check().await?;
    let command = tree_command(from, to, how);
    let cancel = control.clone();
    crate::sftp::exec_checked(server, &command, Arc::new(move || cancel.is_cancelled())).await
}

/// Команда дерева на сервері, що ніколи не кладе дерево всередину цілі
/// (VO-4.7): результат не залежить від того, чи ціль уже є, тож Retry після
/// обірваної спроби робить те саме, що й перша. `cp -R src/. tgt` (POSIX)
/// створює ціль, а наявну — дописує вмістом джерела; `mv -T` (GNU coreutils,
/// BusyBox) переносить рівно в `tgt`, а наявний непорожній каталог дає
/// помилку `mv`.
fn tree_command(from: &str, to: &str, how: TreeCopy) -> String {
    let to = crate::sftp::shell_quote(to);
    match how {
        TreeCopy::Move => format!("mv -T -- {} {to}", crate::sftp::shell_quote(from)),
        TreeCopy::Copy { follow_links, preserve } => {
            let flags = if follow_links { "-RL" } else { "-R" };
            let preserve = if preserve { " -p" } else { "" };
            let from = crate::sftp::shell_quote(&format!("{}/.", from.trim_end_matches('/')));
            format!("cp {flags}{preserve} -- {from} {to}")
        }
    }
}

/// Каталог `path` можна видалити на самому сервері (`rm -rf`): скільки в ньому
/// записів. `None` — видаляти звичайно.
/// Пристрій і inode файла на сервері SFTP, за симлінком (SPEC §45.3):
/// `stat -L -c '%d %i'` (GNU), а не вийшло — `stat -L -f '%d %i'` (BSD,
/// macOS). Шлях екранується для оболонки сервера. Сервер без exec чи
/// відповідь, що не розбирається, — `None`: прийнята межа, тотожність тоді
/// за `realpath`.
pub async fn server_identity(path: &VfsPath) -> Option<(u64, u64)> {
    let VfsPath::Sftp { server, path: remote } = path else { return None };
    if !crate::sftp::can_exec(server).await {
        return None;
    }
    let quoted = crate::sftp::shell_quote(remote);
    for format in ["-c", "-f"] {
        let command = format!("stat -L {format} '%d %i' -- {quoted}");
        let Ok((0, out, _)) = crate::sftp::exec(server, &command).await else { continue };
        let text = String::from_utf8_lossy(&out);
        let mut fields = text.split_whitespace().map(str::parse::<u64>);
        if let (Some(Ok(dev)), Some(Ok(ino)), None) = (fields.next(), fields.next(), fields.next()) {
            return Some((dev, ino));
        }
    }
    None
}

pub async fn remove_tree_on_server(path: &VfsPath, control: &crate::Control) -> Option<usize> {
    let VfsPath::Sftp { server, .. } = path else { return None };
    if !crate::sftp::can_exec(server).await {
        return None;
    }
    let control = control.clone();
    let (_, count) = tree_size(path, Arc::new(move || control.is_cancelled())).await.unwrap_or((0, 1));
    Some(count.max(1))
}

/// `rm -rf` на сервері; помилка — та, що дав сервер.
pub async fn remove_tree(path: &VfsPath, control: &crate::Control) -> VfsResult<()> {
    let VfsPath::Sftp { server, path: remote } = path else {
        return Err(VfsError::Unsupported);
    };
    control.check().await?;
    let command = format!("rm -rf -- {}", crate::sftp::shell_quote(remote));
    let cancel = control.clone();
    crate::sftp::exec_checked(server, &command, Arc::new(move || cancel.is_cancelled())).await
}

/// Як писати в наявну ціль: відповідь на «File exists».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    /// Переписати з нуля.
    Replace,
    /// Дописати джерело в кінець цілі (Append).
    Append,
    /// Докачати: джерело від довжини цілі — в її кінець (Reget).
    Resume,
    /// Нова ціль: ім'я вже зайняте — `AlreadyExists`, наявний файл не
    /// чіпається (`O_EXCL`, як `new_dst` coreutils, `copy.c:956`). Так
    /// пишеться ціль у каталозі, який створила сама операція (R-11).
    Create,
}

/// Що вміє передача (VO-2.5): клон блоків і резерв місця — лише в маршруті
/// «локальний → локальний», інші їх ігнорують.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferOptions {
    pub clone: bool,
    pub preallocate: bool,
    /// Права нової цілі в мить створення (R-28): права джерела без
    /// відкладених бітів, як `dst_mode & ~omitted_permissions` coreutils
    /// (`copy.c:952`) і `mc_open (…, src_mode)` MC (`file.c:2634`); umask
    /// накладає система. `None` — 0666, як `creat`.
    pub create_mode: Option<u32>,
    /// Атрибути, які ціль ставить після закриття в порядку I-12.23
    /// (bigjob opsbox-protocol PT-6.18): для хоста `ops://` — у кінці
    /// запису (`ByteSink.end`), для решти — `set_attributes` після закриття.
    pub attributes: Attributes,
    /// Квиток писця — відбиток місця, з яким він узяв ім'я (SPEC
    /// section-write SW-1.1): ціль розділу Markdown без нього не пише
    /// (SW-1.2); решта видів його не дивиться.
    pub seen: Option<crate::Stamp>,
}

/// Чекає `future` на поточному потоці — для фонових потоків, що вже є
/// (читання каталогу панеллю, файлові операції).
pub fn block_on<T>(future: impl Future<Output = T>) -> T {
    futures::executor::block_on(future)
}

/// Запис локального шляху так, як його бачить провайдер local (`lstat` і
/// ціль симлінка) — для панелізації, де імена беруться не з `read_dir`.
pub fn local_entry(name: std::ffi::OsString, path: &Path) -> Option<DirEntry> {
    crate::local::entry(name, path)
}

/// Запис за повним шляхом так, як його дав би `read_dir` батька: `lstat`,
/// ціль симлінка, чи вона каталог (панелізація результатів пошуку).
pub async fn entry(name: std::ffi::OsString, path: &VfsPath) -> VfsResult<DirEntry> {
    if let VfsPath::Local(local) = path {
        return crate::local::entry(name, local).ok_or(VfsError::NotFound);
    }
    let meta = metadata(path, false).await?;
    let (link_target, link_is_dir, stale_link, link_is_exe) = if meta.is_symlink() {
        let target = read_link(path).await.ok();
        let resolved = metadata(path, true).await;
        let is_dir = resolved.as_ref().is_ok_and(|m| m.file_type == FileType::Dir);
        let is_exe = resolved.as_ref().map_or(true, |m| m.mode & 0o111 != 0);
        (target, is_dir, resolved.is_err(), is_exe)
    } else {
        (None, false, false, false)
    };
    Ok(DirEntry {
        name,
        meta,
        link_target,
        link_is_dir,
        stale_link,
        link_is_exe,
    })
}

/// Шлях без симлінків і `..` — однаковий для всіх шляхів до того самого
/// каталогу (захист від циклів при обході з переходом за симлінками).
pub async fn canonicalize(path: &VfsPath) -> VfsResult<VfsPath> {
    match path {
        VfsPath::Local(p) => Ok(VfsPath::Local(std::fs::canonicalize(p)?)),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => Ok(path.clone()),
        VfsPath::Sftp { server, path } => Ok(VfsPath::Sftp {
            server: server.clone(),
            path: crate::sftp::canonicalize(server, path).await?,
        }),
        VfsPath::Ops { server, path } => Ok(VfsPath::Ops {
            server: server.clone(),
            path: crate::ops::backend()?.canonicalize(server, &crate::ops::host_local(path)).await?,
        }),
    }
}

/// Рекурсивний розмір каталогу (F-2.17). Ітеративно (I-12.19); на сервері —
/// `du` там само, без тисяч запитів по мережі.
/// Чи файл розріджений (EN-2.1): на диску — `is_sparse`, на хості `ops://`
/// — його ж відповіддю; решта видів дірок не знає.
pub async fn is_sparse(path: &VfsPath) -> VfsResult<bool> {
    match path {
        VfsPath::Local(local) => {
            // Не звичайний файл (FIFO заблокував би відкриття) — не розріджений.
            if !std::fs::metadata(local)?.is_file() {
                return Ok(false);
            }
            use std::os::unix::fs::OpenOptionsExt as _;
            let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(local)?;
            let meta = file.metadata()?;
            Ok(crate::target::is_sparse(&file, &meta))
        }
        VfsPath::Ops { server, path } => crate::ops::backend()?.is_sparse(server, &crate::ops::host_local(path)).await,
        _ => Ok(false),
    }
}

pub async fn dir_size(path: &VfsPath) -> VfsResult<u64> {
    tree_size(path, Arc::new(|| false)).await.map(|(bytes, _)| bytes)
}

/// Байти й кількість записів, що не каталоги, у дереві `path` — для
/// прогресу копіювання. `cancelled` перериває довгий `du` на сервері.
pub async fn tree_size(path: &VfsPath, cancelled: Arc<dyn Fn() -> bool + Send + Sync>) -> VfsResult<(u64, usize)> {
    // Архів на хості `ops://` читає Opsbox хоста, а не табір (TS-8.1).
    if let (VfsPath::Archive { .. }, Some((server, host))) = (path, crate::ops::on_host(path)) {
        return crate::ops::backend()?.tree_size(&server, &host).await;
    }
    match path {
        VfsPath::Local(root) => {
            let (mut total, mut count) = (0u64, 0usize);
            let mut stack = vec![root.clone()];
            while let Some(path) = stack.pop() {
                if cancelled() {
                    return Err(VfsError::Cancelled);
                }
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.is_dir() {
                    if let Ok(read_dir) = std::fs::read_dir(&path) {
                        stack.extend(read_dir.flatten().map(|e| e.path()));
                    }
                } else {
                    total += meta.len();
                    count += 1;
                }
            }
            Ok((total, count))
        }
        VfsPath::Archive { file, inner } => {
            let (index, _) = crate::open::archive_index(file).await?;
            let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
            let files = index.iter().filter(|e| !e.is_dir && e.path.starts_with(&prefix));
            Ok(files.fold((0, 0), |(bytes, count), e| (bytes + e.size, count + 1)))
        }
        // Розділ, і каталог теж, копіюється одним файлом (MD-6.1).
        VfsPath::Markdown { .. } => Ok((metadata(path, false).await?.size, 1)),
        VfsPath::Ops { server, path } => crate::ops::backend()?.tree_size(server, &crate::ops::host_local(path)).await,
        VfsPath::Sftp { server, path: remote } => {
            // Те саме правило, що локально (HR-2.1, R-79); запасний обхід —
            // коли команди нема чи вона не вміє (R-212).
            let command = crate::sftp::tree_size_command(&crate::sftp::shell_quote(remote));
            match crate::sftp::exec_with(server, &command, cancelled.clone()).await {
                Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
                Ok((_, out, _)) => {
                    if let Some(size) = crate::sftp::parse_tree_size(&out) {
                        return Ok(size);
                    }
                }
                _ => {}
            }
            // Без shell (лише SFTP) чи без `find -printf` — обхід через SFTP.
            let (mut total, mut count) = (0u64, 0usize);
            let mut stack = vec![path.clone()];
            while let Some(dir) = stack.pop() {
                if cancelled() {
                    return Err(VfsError::Cancelled);
                }
                for entry in read_dir(&dir).await.unwrap_or_default() {
                    if entry.meta.is_dir() {
                        stack.push(dir.join(&entry.name));
                    } else {
                        total += entry.meta.size;
                        count += 1;
                    }
                }
            }
            Ok((total, count))
        }
    }
}

/// Запис у місце (SPEC §45.2): на місці, як типовий режим MC.
#[cfg(test)]
mod write_tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    fn write(path: &Path, text: &str) {
        block_on(write_all(&VfsPath::Local(path.to_path_buf()), text.as_bytes().to_vec(), None)).unwrap();
    }

    #[test]
    fn жорсткий_лінк_цілий_і_бачить_новий_вміст() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("один");
        std::fs::write(&path, "старе").unwrap();
        std::fs::hard_link(&path, dir.path().join("два")).unwrap();
        write(&path, "нове");
        assert_eq!(std::fs::metadata(&path).unwrap().nlink(), 2);
        assert_eq!(std::fs::read_to_string(dir.path().join("два")).unwrap(), "нове");
    }

    #[test]
    fn права_й_симлінк_лишаються() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("скрипт");
        std::fs::write(&target, "старе").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = dir.path().join("лінк");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write(&link, "нове");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "нове");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
    }

    /// 261009 WGF #42: битий симлінк лишається посиланням — файл з'являється
    /// там, куди воно веде.
    #[test]
    fn битий_симлінк_лишається_посиланням() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("лінк");
        std::os::unix::fs::symlink("нема", &link).unwrap();
        write(&link, "нове");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(dir.path().join("нема")).unwrap(), "нове");
    }

    /// SPEC transitions TS-7.2: знімок документа, який бачила людина, — у
    /// квитку `prepare_move`; Free VFSs now між ним і `remove_joint` більше
    /// не дає хибного «Document has changed».
    #[test]
    fn квиток_переміщення_тримає_знімок() {
        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("doc.md");
        std::fs::write(&doc, "# One\nперший\n# Two\nдругий\n").unwrap();
        let file = VfsPath::Local(doc.clone());
        let root = VfsPath::Markdown { file: Box::new(file.clone()), inner: String::new() };
        let entries = block_on(read_dir(&root)).unwrap();
        let first = entries.iter().find(|entry| entry.name.to_string_lossy().contains("One")).unwrap();
        let section = root.join(&first.name);
        let ticket = block_on(prepare_move(&section)).unwrap();
        crate::free_archives();
        block_on(remove_joint(std::slice::from_ref(&section), &ticket)).unwrap();
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# Two\nдругий\n");
        // Без квитка знімок, звільнений Free VFSs now, уже не той, що бачила
        // людина: документ не пишеться.
        let entries = block_on(read_dir(&root)).unwrap();
        let section = root.join(&entries[0].name);
        drop(block_on(prepare_move(&section)).unwrap());
        drop(ticket);
        crate::free_archives();
        assert!(block_on(remove_joint(std::slice::from_ref(&section), &Joint::default())).is_err());
    }

    /// Документ із розділами `# A` і `# B` і його корінь.
    fn sections(dir: &Path) -> (std::path::PathBuf, VfsPath) {
        let doc = dir.join("doc.md");
        std::fs::write(&doc, "# A\nперший\n# B\nдругий\n").unwrap();
        let root = VfsPath::Markdown { file: Box::new(VfsPath::Local(doc.clone())), inner: String::new() };
        (doc, root)
    }

    /// Квиток розділу `name`, як його бере писець: метадані розділу.
    fn ticket(root: &VfsPath, name: &str) -> Option<crate::Stamp> {
        Some(crate::Stamp::of(&block_on(metadata(&root.join(name), true)).unwrap()))
    }

    /// SPEC section-write SW-1.4 (R-24): записане, що розпалось на два
    /// розділи, дає зіпсований квиток, і наступний запис за ним відмовляє,
    /// а не пише весь текст у першу частину.
    #[test]
    fn розпад_розділу_псує_квиток() {
        let dir = tempfile::tempdir().unwrap();
        let (doc, root) = sections(dir.path());
        let section = root.join("01 A.md");
        let next = block_on(write_all(&section, "# A\nперший\n# Next\nще\n".as_bytes().to_vec(), ticket(&root, "01 A.md"))).unwrap();
        assert_eq!(next, Some(crate::Stamp::GONE));
        let written = std::fs::read_to_string(&doc).unwrap();
        assert_eq!(written, "# A\nперший\n# Next\nще\n# B\nдругий\n");
        let err = block_on(write_all(&section, "# A\nперший\n# Next\nще і ще\n".as_bytes().to_vec(), next)).unwrap_err();
        assert!(err.to_string().contains("no longer where it was"), "{err}");
        assert!(matches!(block_on(may_write(&section, next)), Err(VfsError::Io(_))));
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), written, "документ не змінено");
    }

    /// SW-1.4: записане лишилось розділом під своїм іменем — квиток від цілі,
    /// і наступний запис за ним проходить; перевід рядка MD-8.2 — теж розділ.
    #[test]
    fn цілий_розділ_дає_квиток() {
        let dir = tempfile::tempdir().unwrap();
        let (doc, root) = sections(dir.path());
        let section = root.join("01 A.md");
        let next = block_on(write_all(&section, "# A\nновий".as_bytes().to_vec(), ticket(&root, "01 A.md"))).unwrap();
        assert_eq!(next, ticket(&root, "01 A.md"));
        block_on(write_all(&section, "# A\nще новіший\n".as_bytes().to_vec(), next)).unwrap();
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# A\nще новіший\n# B\nдругий\n");
    }

    /// SW-1.1: без квитка розділ не пишеться («Overwrite it? Yes»,
    /// запис за шляхом).
    #[test]
    fn розділ_без_квитка_не_пишеться() {
        let dir = tempfile::tempdir().unwrap();
        let (doc, root) = sections(dir.path());
        block_on(read_dir_shown(&root)).unwrap();
        assert!(block_on(write_all(&root.join("02 B.md"), "# B\nx\n".as_bytes().to_vec(), None)).is_err());
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# A\nперший\n# B\nдругий\n");
    }

    /// SW-1.2 (R-433): знімок, якого вже нема в реєстрі, результату запису
    /// не міняє — незмінений документ пишеться за квитком, змінений — ні.
    #[test]
    fn квиток_без_знімка_в_реєстрі() {
        let dir = tempfile::tempdir().unwrap();
        let (doc, root) = sections(dir.path());
        let seen = ticket(&root, "02 B.md");
        crate::open::markdown_forget(&VfsPath::Local(doc.clone()));
        block_on(write_all(&root.join("02 B.md"), "# B\nнове\n".as_bytes().to_vec(), seen)).unwrap();
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# A\nперший\n# B\nнове\n");

        let seen = ticket(&root, "02 B.md");
        crate::open::markdown_forget(&VfsPath::Local(doc.clone()));
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&doc, "# A\nчуже\n# B\nнове\n").unwrap();
        let err = block_on(write_all(&root.join("02 B.md"), "# B\nмоє\n".as_bytes().to_vec(), seen)).unwrap_err();
        assert_eq!(err.to_string(), "Document has changed");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# A\nчуже\n# B\nнове\n");
    }

    /// SW-2.1 (R-23): знімок оновлює лише каталог панелі — `read_dir` і
    /// `metadata` читають той, що людина бачила, і F8 звіряє файл саме з ним.
    #[test]
    fn знімок_оновлює_лише_панель() {
        let dir = tempfile::tempdir().unwrap();
        let (doc, root) = sections(dir.path());
        // Панель тримає документ (EN-1.4): LRU паралельних тестів його не бере.
        let _panel = crate::hold(&root);
        block_on(read_dir_shown(&root)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&doc, "# A\nперший\n# C\nчуже\n# B\nдругий\n").unwrap();
        let names: Vec<_> = block_on(read_dir(&root)).unwrap().into_iter().map(|entry| entry.name).collect();
        assert_eq!(names, ["01 A.md", "02 B.md"], "read_dir — зі знімка");
        let err = block_on(remove_joint(&[root.join("02 B.md")], &Joint::default())).unwrap_err();
        assert_eq!(err.to_string(), "Document has changed");
        let names: Vec<_> = block_on(read_dir_shown(&root)).unwrap().into_iter().map(|entry| entry.name).collect();
        assert_eq!(names, ["01 A.md", "02 C.md", "03 B.md"], "панель бачить документ, яким він є");
    }

    /// SPEC transitions TS-9.3: F7 — з батьками на будь-якому виді, а наявний
    /// каталог — помилка, як у MC.
    #[test]
    fn каталог_з_батьками_а_наявний_помилка() {
        let dir = tempfile::tempdir().unwrap();
        let deep = VfsPath::Local(dir.path().join("a/b/c"));
        block_on(create_dir_all(&deep)).unwrap();
        assert!(dir.path().join("a/b/c").is_dir());
        assert_eq!(block_on(create_dir_all(&deep)), Err(VfsError::AlreadyExists));
        std::fs::write(dir.path().join("f"), "").unwrap();
        assert_eq!(block_on(create_dir_all(&VfsPath::Local(dir.path().join("f/x")))), Err(VfsError::NotADirectory));
        // F7 на місці файла — «вже є», як `mkdir` (CE-4.3, R-65).
        assert_eq!(block_on(create_dir_all(&VfsPath::Local(dir.path().join("f")))), Err(VfsError::AlreadyExists));
    }

    #[test]
    fn порожній_вміст_очищує_файл() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "старе").unwrap();
        write(&path, "");
        assert_eq!(std::fs::read(&path).unwrap(), b"");
    }

    #[test]
    fn файл_у_каталозі_без_права_запису_зберігається() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("ro");
        std::fs::create_dir(&sub).unwrap();
        let path = sub.join("f");
        std::fs::write(&path, "старе").unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
        write(&path, "нове");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "нове");
    }
}


/// Команда дерева на сервері не вкладає дерево в ціль (VO-4.7, R-07):
/// перевіряється тим самим `sh`, що й на сервері, на локальних каталогах.
#[cfg(test)]
mod tree_command_tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    fn run(command: &str) -> bool {
        std::process::Command::new("sh").arg("-c").arg(command).status().unwrap().success()
    }

    fn source(dir: &Path) -> String {
        let src = dir.join("джерело");
        std::fs::create_dir_all(src.join("під")).unwrap();
        std::fs::write(src.join("під/файл"), "дані").unwrap();
        std::fs::write(src.join("верх"), "верх").unwrap();
        src.to_str().unwrap().to_string()
    }

    #[test]
    fn копія_і_повтор_над_недописаною_ціллю_дають_те_саме_дерево() {
        let dir = tempfile::tempdir().unwrap();
        let src = source(dir.path());
        let tgt = dir.path().join("ціль");
        let how = TreeCopy::Copy { follow_links: false, preserve: false };
        let command = tree_command(&src, tgt.to_str().unwrap(), how);
        assert!(run(&command));
        assert_eq!(std::fs::read_to_string(tgt.join("під/файл")).unwrap(), "дані");
        // Недописана обірваною спробою ціль: повтор дописує її, а не
        // кладе дерево всередину.
        std::fs::remove_file(tgt.join("під/файл")).unwrap();
        std::fs::remove_file(tgt.join("верх")).unwrap();
        assert!(run(&command));
        assert_eq!(std::fs::read_to_string(tgt.join("під/файл")).unwrap(), "дані");
        assert_eq!(std::fs::read_to_string(tgt.join("верх")).unwrap(), "верх");
        assert!(!tgt.join("джерело").exists());
    }

    #[test]
    fn перенесення_не_кладе_дерево_в_наявну_ціль() {
        let dir = tempfile::tempdir().unwrap();
        let src = source(dir.path());
        let tgt = dir.path().join("ціль");
        std::fs::create_dir_all(tgt.join("під")).unwrap();
        let command = tree_command(&src, tgt.to_str().unwrap(), TreeCopy::Move);
        assert!(!run(&command));
        assert!(!tgt.join("джерело").exists());
        assert!(Path::new(&src).join("під/файл").exists());
        std::fs::remove_dir_all(&tgt).unwrap();
        assert!(run(&command));
        assert_eq!(std::fs::read_to_string(tgt.join("під/файл")).unwrap(), "дані");
        assert!(!Path::new(&src).exists());
    }
}
