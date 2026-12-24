//! Рушій над підставним бекендом `ops://` (bigjob opsbox-protocol PT-10.6,
//! R-132): скільки викликів до хоста коштує файл. Окремий тестовий бінарник,
//! бо бекенд `ops://` ставиться на процес один раз.

// Тест готує джерело прямим записом.
#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use mc_fileops::{Cancel, Masks, Mode, Options, Request};
use mc_vfs::ops::{BoxFut, FreeFut, OwnerTables, RemoteTarget};
use mc_vfs::{AttributeFailure, Attributes, DirEntry, FileType, Meta, Server, VfsError, VfsPath, WriteMode, Written};

/// Виклик до хоста: що й над яким шляхом.
#[derive(Clone, Debug, PartialEq)]
enum Call {
    Metadata(String),
    Writable(String),
    OpenTarget(String),
    Finish(String, Attributes),
    CreateDir(String),
    SetAttributes(String, Attributes),
    Other(&'static str, String),
}

#[derive(Default)]
struct Host {
    /// Що лежить на хості: шлях — каталог чи файл із розміром.
    entries: HashMap<String, Option<u64>>,
    calls: Vec<Call>,
}

#[derive(Clone, Default)]
struct Mock(Arc<Mutex<Host>>);

fn local(path: &VfsPath) -> String {
    path.as_local().expect("місце хоста — локальне").to_string_lossy().into_owned()
}

fn meta(size: Option<u64>, inode: u64) -> Meta {
    let (file_type, mode) = match size {
        None => (FileType::Dir, 0o040755),
        Some(_) => (FileType::File, 0o100644),
    };
    Meta {
        file_type,
        size: size.unwrap_or(0),
        mode,
        nlink: 1,
        uid: 1000,
        gid: 1000,
        user: None,
        group: None,
        mtime: 0,
        atime: 0,
        ctime: 0,
        inode,
        dev: 7,
        rdev: 0,
        atime_nsec: 0,
        mtime_nsec: 0,
    }
}

impl Mock {
    fn log(&self, call: Call) {
        self.0.lock().unwrap().calls.push(call);
    }

    fn take(&self) -> Vec<Call> {
        std::mem::take(&mut self.0.lock().unwrap().calls)
    }

    fn other<T: Send + 'static>(&self, what: &'static str, path: &VfsPath, value: Result<T, VfsError>) -> BoxFut<T> {
        self.log(Call::Other(what, local(path)));
        Box::pin(async move { value })
    }
}

struct Target {
    mock: Mock,
    path: String,
    written: u64,
}

impl RemoteTarget for Target {
    fn offset(&self) -> u64 {
        0
    }

    fn write(&mut self, chunk: Vec<u8>) -> BoxFut<()> {
        self.written += chunk.len() as u64;
        Box::pin(async { Ok(()) })
    }

    fn finish(self: Box<Self>, attributes: Attributes) -> BoxFut<Written> {
        self.mock.log(Call::Finish(self.path.clone(), attributes));
        self.mock.0.lock().unwrap().entries.insert(self.path.clone(), Some(self.written));
        let written = self.written;
        Box::pin(async move { Ok(Written { touched: true, written, appended: None, error: None, attributes: Vec::new() }) })
    }

    fn abort(self: Box<Self>) -> BoxFut<Written> {
        Box::pin(async { Ok(Written { touched: false, written: 0, appended: None, error: None, attributes: Vec::new() }) })
    }
}

impl mc_vfs::ops::Backend for Mock {
    fn connect(&self, _: &Server, _: mc_vfs::ssh::Questions) -> BoxFut<()> {
        Box::pin(async { Ok(()) })
    }

    fn read_dir(&self, _: &Server, path: &VfsPath) -> BoxFut<Vec<DirEntry>> {
        self.other("read_dir", path, Err(VfsError::Unsupported))
    }

    fn metadata(&self, _: &Server, path: &VfsPath, _: bool) -> BoxFut<Meta> {
        let path = local(path);
        self.log(Call::Metadata(path.clone()));
        let found = {
            let host = self.0.lock().unwrap();
            host.entries.get(&path).copied().map(|size| meta(size, 100 + host.entries.len() as u64))
        };
        Box::pin(async move { found.ok_or(VfsError::NotFound) })
    }

    fn read_link(&self, _: &Server, path: &VfsPath) -> BoxFut<PathBuf> {
        self.other("read_link", path, Err(VfsError::Unsupported))
    }

    fn read_range(&self, _: &Server, path: &VfsPath, _: u64, _: usize) -> BoxFut<Vec<u8>> {
        self.other("read_range", path, Err(VfsError::Unsupported))
    }

    fn open_target(&self, _: &Server, path: &VfsPath, how: WriteMode, _: bool, _: bool, _: Option<u32>) -> BoxFut<Box<dyn RemoteTarget>> {
        // У каталозі, створеному операцією, — нова ціль (R-11).
        assert!(matches!(how, WriteMode::Replace | WriteMode::Create), "{how:?}");
        let path = local(path);
        self.log(Call::OpenTarget(path.clone()));
        let target: Box<dyn RemoteTarget> = Box::new(Target { mock: self.clone(), path, written: 0 });
        Box::pin(async move { Ok(target) })
    }

    fn create_dir(&self, _: &Server, path: &VfsPath) -> BoxFut<()> {
        let path = local(path);
        self.log(Call::CreateDir(path.clone()));
        self.0.lock().unwrap().entries.insert(path, None);
        Box::pin(async { Ok(()) })
    }

    fn remove_file(&self, _: &Server, path: &VfsPath) -> BoxFut<()> {
        self.other("remove_file", path, Ok(()))
    }

    fn remove_dir(&self, _: &Server, path: &VfsPath) -> BoxFut<()> {
        self.other("remove_dir", path, Ok(()))
    }

    fn rename(&self, _: &Server, from: &VfsPath, _: &VfsPath) -> BoxFut<()> {
        self.other("rename", from, Err(VfsError::CrossDevice))
    }

    fn symlink(&self, _: &Server, _: &str, link: &VfsPath) -> BoxFut<()> {
        self.other("symlink", link, Err(VfsError::Unsupported))
    }

    fn hard_link(&self, _: &Server, _: &VfsPath, to: &VfsPath) -> BoxFut<()> {
        self.other("hard_link", to, Err(VfsError::Unsupported))
    }

    fn undo_append(&self, _: &Server, path: &VfsPath, _: mc_vfs::Anchor) -> BoxFut<()> {
        self.other("undo_append", path, Err(VfsError::Unsupported))
    }

    fn set_attributes(&self, _: &Server, path: &VfsPath, attributes: Attributes) -> BoxFut<Vec<AttributeFailure>> {
        self.log(Call::SetAttributes(local(path), attributes));
        Box::pin(async { Ok(Vec::new()) })
    }

    fn mknod(&self, _: &Server, path: &VfsPath, _: u32, _: u64) -> BoxFut<()> {
        self.other("mknod", path, Err(VfsError::Unsupported))
    }

    fn statfs(&self, _: &Server, _: &VfsPath) -> FreeFut {
        Box::pin(async { None })
    }

    fn tree_size(&self, _: &Server, path: &VfsPath) -> BoxFut<(u64, usize)> {
        self.other("tree_size", path, Err(VfsError::Unsupported))
    }

    fn canonicalize(&self, _: &Server, path: &VfsPath) -> BoxFut<String> {
        let text = local(path);
        self.other("canonicalize", path, Ok(text))
    }

    fn machine_id(&self, _: &Server) -> BoxFut<Option<String>> {
        Box::pin(async { Ok(Some("mock-host".into())) })
    }

    fn writable(&self, _: &Server, path: &VfsPath) -> BoxFut<mc_vfs::Writable> {
        self.log(Call::Writable(local(path)));
        Box::pin(async { Ok(mc_vfs::Writable::Yes) })
    }

    fn owner_tables(&self, _: &Server) -> BoxFut<OwnerTables> {
        Box::pin(async { Ok((Vec::new(), Vec::new())) })
    }
}

/// Копіювання `source` у корінь хоста; помилок не має бути.
fn copy(source: PathBuf) {
    let (ptx, prx) = futures::channel::mpsc::unbounded();
    let (rtx, mut rrx) = futures::channel::mpsc::unbounded::<Request>();
    let options = Options { confirm_overwrite: false, ..Options::default() };
    let target = VfsPath::Ops { server: Server::parse("h").unwrap(), path: "/".into() };
    let task = mc_fileops::copy(vec![VfsPath::Local(source)], target, Mode::Copy, Masks::default(), options, Cancel::new(), ptx, rtx);
    let answering = async move {
        if let Some(request) = rrx.next().await {
            panic!("питання рушія: {request:?}");
        }
    };
    futures::executor::block_on(async { futures::join!(task, answering) });
    let progress: Vec<_> = futures::executor::block_on(prx.collect::<Vec<_>>());
    assert!(progress.iter().any(|p| matches!(p, mc_fileops::Progress::Finished { errors: 0, .. })), "{progress:?}");
}

/// PT-10.6: дерево зі ста файлів у новий каталог на хості — на файл рівно
/// `open_target` і `finish` з атрибутами, без `metadata`, `writable` і
/// окремих атрибутів; створений каталог — один `set_attributes`. Поверх
/// наявного дерева — ще одна `metadata` на файл.
#[test]
fn файл_на_ops_один_обіг() {
    let mock = Mock::default();
    mock.0.lock().unwrap().entries.insert("/".into(), None);
    mc_vfs::ops::install(Box::new(mock.clone()));
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("tree");
    std::fs::create_dir(&source).unwrap();
    for n in 0..100 {
        std::fs::write(source.join(format!("f{n:03}")), format!("файл {n}")).unwrap();
    }

    copy(source.clone());
    let calls = mock.take();
    let on_file = |calls: &[Call], name: &str| calls.iter().filter(|call| format!("{call:?}").contains(&format!("\"/tree/{name}\""))).cloned().collect::<Vec<_>>();
    for n in 0..100 {
        let name = format!("f{n:03}");
        let file = format!("/tree/{name}");
        let calls = on_file(&calls, &name);
        assert_eq!(calls.len(), 2, "{name}: {calls:?}");
        assert_eq!(calls[0], Call::OpenTarget(file.clone()));
        let Call::Finish(_, attributes) = &calls[1] else { panic!("{name}: {calls:?}") };
        assert!(attributes.times.is_some() && attributes.mode.is_some(), "Preserve — атрибутами в кінці запису: {attributes:?}");
    }
    let dirs: Vec<_> = calls.iter().filter(|call| matches!(call, Call::SetAttributes(..))).collect();
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    assert!(matches!(dirs[0], Call::SetAttributes(path, _) if path == "/tree"));
    assert!(!calls.iter().any(|call| matches!(call, Call::Writable(_))), "{calls:?}");

    copy(source);
    let calls = mock.take();
    for n in 0..100 {
        let name = format!("f{n:03}");
        let file = format!("/tree/{name}");
        let calls = on_file(&calls, &name);
        assert_eq!(calls.len(), 3, "{name}: {calls:?}");
        assert_eq!(calls[0], Call::Metadata(file.clone()));
        assert_eq!(calls[1], Call::OpenTarget(file.clone()));
        assert!(matches!(&calls[2], Call::Finish(path, _) if *path == file));
    }
    assert!(!calls.iter().any(|call| matches!(call, Call::SetAttributes(..) | Call::Writable(_))), "{calls:?}");
}
