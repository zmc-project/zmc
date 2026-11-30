//! Табір і хост `ops://` — два Opsbox у тимчасових каталогах (bigjob
//! opsbox-protocol PT-10.1, R-126…R-128). Табір — справжній `zmc-opsbox attach`
//! тесту; його з'єднання з «хостом» — тестовий канал `ZMC_TEST_OPS_LOCAL`:
//! `zmc-opsbox attach` того самого бінарника з каталогами хоста, без SSH.
//! Обрив з'єднання табору з хостом — `kill` цього `attach`.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::rc::Rc;

use futures::StreamExt as _;

/// Каталоги прогону: табір і хост. Drop гасить їхні `serve` і прибирає.
struct Env {
    root: PathBuf,
}

impl Env {
    fn new(name: &str) -> Self {
        let id = format!("ops-{name}-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        let root = std::env::temp_dir().join(format!("zmc-{id}"));
        std::fs::create_dir_all(root.join("files")).unwrap();
        Self { root }
    }

    fn camp(&self) -> PathBuf {
        self.root.join("camp")
    }

    fn host(&self) -> PathBuf {
        self.root.join("host")
    }

    fn files(&self) -> PathBuf {
        self.root.join("files")
    }

    /// Процеси з `ZMC_TMPDIR` = `run` і аргументом `arg`.
    fn pids(run: &Path, arg: &[u8]) -> Vec<String> {
        let marker = format!("ZMC_TMPDIR={}", run.display());
        let mut pids = Vec::new();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let environ = std::fs::read(entry.path().join("environ")).unwrap_or_default();
            let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            if environ.split(|b| *b == 0).any(|var| var == marker.as_bytes()) && cmdline.split(|b| *b == 0).any(|a| a == arg) {
                pids.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        pids
    }

    /// Обрив з'єднання табору з хостом: `attach` хоста — геть.
    fn break_link(&self) -> usize {
        let pids = Self::pids(&self.host().join("run"), b"attach");
        for pid in &pids {
            let _ = std::process::Command::new("kill").arg("-9").arg(pid).status();
        }
        pids.len()
    }

    /// Табір: `attach` з тестовим каналом до хоста (`local`) чи без нього.
    async fn connect(&self, ex: &smol::LocalExecutor<'_>, local: bool) -> (mc_session::CampLink, mc_session::Host, u64, std::process::Child) {
        let camp = self.camp();
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"));
        command
            .arg("attach")
            .env("ZMC_TMPDIR", camp.join("run"))
            .env("XDG_STATE_HOME", camp.join("state"))
            .env("XDG_DATA_HOME", camp.join("data"))
            .env("XDG_CACHE_HOME", camp.join("cache"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        if local {
            command.env("ZMC_TEST_OPS_LOCAL", self.host());
        } else {
            command.env_remove("ZMC_TEST_OPS_LOCAL");
        }
        let mut child = command.spawn().unwrap();
        let stdin = smol::Unblock::new(child.stdin.take().unwrap());
        let stdout = smol::Unblock::new(child.stdout.take().unwrap());
        let (connection, driver) = mc_session::connect_stream(stdout, stdin);
        ex.spawn(driver).detach();
        let link = mc_session::CampLink::hello(connection, "laptop").await.unwrap();
        let taken = link.take(mc_session::Take::New, 1, Rc::new(mc_session::NoAsker)).await.unwrap();
        (link, taken.host, taken.id, child)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        for run in [self.camp().join("run"), self.host().join("run")] {
            for arg in [&b"serve"[..], b"attach"] {
                for pid in Self::pids(&run, arg) {
                    let _ = std::process::Command::new("kill").arg(pid).status();
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn server() -> mc_vfs::Server {
    mc_vfs::Server { user: None, host: "testhost".into(), port: None }
}

fn ops(path: &Path) -> mc_vfs::VfsPath {
    mc_vfs::VfsPath::Ops { server: server(), path: path.to_string_lossy().into_owned() }
}

async fn sleep(ms: u64) {
    smol::Timer::after(std::time::Duration::from_millis(ms)).await;
}

/// Наступна подія з каналу, але не довше `ms`.
async fn next_within<T>(stream: &mut futures::channel::mpsc::UnboundedReceiver<T>, ms: u64) -> Option<T> {
    let next = stream.next();
    let timeout = async {
        sleep(ms).await;
        None
    };
    futures::pin_mut!(next, timeout);
    futures::future::select(next, timeout).await.factor_first().0
}

/// Наступне питання операції — без `Closed` між ними.
async fn ask(asked: &mut futures::channel::mpsc::UnboundedReceiver<mc_session::OpAsk>, ms: u64) -> Option<(u64, mc_fileops::Request)> {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_millis(ms) {
        match next_within(asked, 100).await {
            Some(mc_session::OpAsk::Ask { request, ask }) => return Some((request, ask)),
            Some(mc_session::OpAsk::Closed { .. }) | None => {}
        }
    }
    None
}

/// Обрив з'єднання з хостом посеред копіювання (R-126): операція на хості
/// йде далі, табір підхоплює її на `Resume` — те саме питання приходить знову,
/// відповідь доводить копіювання, кінець один і без помилок.
#[test]
fn обрив_з_хостом_операція_живе_і_підхоплюється() {
    let env = Env::new("op");
    let files = env.files();
    std::fs::create_dir_all(files.join("to")).unwrap();
    std::fs::write(files.join("a.txt"), b"new").unwrap();
    std::fs::write(files.join("to/a.txt"), b"old").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (_link, host, _id, _child) = env.connect(&ex, true).await;
        let (progress, mut progressed) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded();
        let copy = host.operations().copy(
            &[ops(&files.join("a.txt"))],
            &ops(&files.join("to")),
            mc_fileops::Mode::Copy,
            &mc_fileops::Masks::default(),
            mc_fileops::Options::default(),
            mc_fileops::Cancel::new(),
            progress,
            requests,
        );
        ex.spawn(copy).detach();
        // Питання хоста про перезапис — через табір.
        let (first, _unanswered) = ask(&mut asked, 20_000).await.expect("питання про перезапис");
        assert!(env.break_link() > 0, "attach хоста");
        // Обрив не кінчає операції табору: «Errors: 1» нема, а питання тієї
        // самої операції хоста приходить знову, з нового з'єднання.
        let (again, ask_again) = ask(&mut asked, 20_000).await.expect("питання після обриву");
        assert_ne!(first, again);
        let mc_fileops::Request::Conflict { reply, .. } = ask_again else { panic!("не те питання") };
        while let Ok(event) = progressed.try_recv() {
            assert!(!matches!(event, mc_fileops::Progress::Finished { .. }), "кінець до відповіді: {event:?}");
        }
        let _ = reply.send(mc_fileops::Overwrite::Yes.into());
        let mut finished = Vec::new();
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(20) {
            match next_within(&mut progressed, 200).await {
                Some(mc_fileops::Progress::Finished { errors, .. }) => finished.push(errors),
                Some(_) => {}
                None if !finished.is_empty() => break,
                None => {}
            }
        }
        assert_eq!(finished, [0], "один кінець без помилок");
        assert_eq!(std::fs::read(files.join("to/a.txt")).unwrap(), b"new");
    }));
}

/// Хост, до якого не підключитись (R-127): питання «Error» з причиною, далі
/// кінець з однією помилкою.
#[test]
fn хост_без_зв_язку_питання_error_з_причиною() {
    let env = Env::new("error");
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (_link, host, _id, _child) = env.connect(&ex, false).await;
        // Порт, на якому ніхто не слухає: SSH відмовлено одразу.
        let server = mc_vfs::Server { user: None, host: "127.0.0.1".into(), port: Some(1) };
        let path = |p: &str| mc_vfs::VfsPath::Ops { server: server.clone(), path: p.into() };
        let (progress, mut progressed) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded();
        ex.spawn(host.operations().delete(&[path("/nowhere/a"), path("/nowhere/b")], mc_fileops::Cancel::new(), progress, requests)).detach();
        let (_, request) = ask(&mut asked, 30_000).await.expect("питання з причиною");
        let mc_fileops::Request::Error { text, reply } = request else { panic!("не Error") };
        assert!(text.starts_with("Cannot connect to 127.0.0.1:1: "), "{text}");
        let _ = reply.send(mc_fileops::OnError::Skip);
        let mut finished = None;
        while finished.is_none() {
            match next_within(&mut progressed, 10_000).await {
                Some(mc_fileops::Progress::Finished { errors, .. }) => finished = Some(errors),
                Some(_) => {}
                None => break,
            }
        }
        assert_eq!(finished, Some(1));
    }));
}

/// Стеження за каталогом хоста після обриву (R-128): ставиться наново й дає
/// одне `Changed`; далі стежить; каталог видалено — `Gone`.
#[test]
fn стеження_на_хості_переживає_обрив() {
    let env = Env::new("watch");
    let dir = env.files().join("w");
    std::fs::create_dir_all(&dir).unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (_link, host, _id, _child) = env.connect(&ex, true).await;
        // Каталог табору на хості: `Panel.open` і конвеєром `watch` (PT-6.7).
        let mc_session::Found { object: opened, reply } = host.panel().open(&ops(&dir), true);
        let (_watch, mut changes) = opened.watch();
        assert_eq!(reply.await.unwrap().path, ops(&dir), "шлях каталогу — у просторі ops:// табору");
        // Стеження стоїть, коли зміна доходить.
        let mut placed = false;
        for n in 0..50 {
            std::fs::write(dir.join(format!("probe{n}")), b"x").unwrap();
            if next_within(&mut changes, 500).await == Some(mc_session::DirChange::Changed) {
                placed = true;
                break;
            }
        }
        assert!(placed, "стеження на хості");
        while next_within(&mut changes, 800).await.is_some() {}
        assert!(env.break_link() > 0, "attach хоста");
        // Зміни за час обриву невідомі: одне `Changed`, коли стеження стало знову.
        assert_eq!(next_within(&mut changes, 20_000).await, Some(mc_session::DirChange::Changed));
        assert_eq!(next_within(&mut changes, 1500).await, None, "одне Changed");
        std::fs::write(dir.join("after"), b"x").unwrap();
        assert_eq!(next_within(&mut changes, 5000).await, Some(mc_session::DirChange::Changed), "стежить і далі");
        while next_within(&mut changes, 800).await.is_some() {}
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(next_within(&mut changes, 5000).await, Some(mc_session::DirChange::Gone));
    }));
}

/// R-132, PT-6.18, PT-10.6: дії табору над шляхом хоста — `Node` хоста
/// (`ops_client`): перейменування, атрибути масками й видалення; копіювання
/// дерева в новий каталог хоста — вміст, права й час на місці; запис, якому
/// хост відмовив, — питання «Cannot create target file» з причиною, ціль не
/// створено.
#[test]
fn дії_й_копіювання_на_хост_через_node() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let env = Env::new("node");
    let files = env.files();
    std::fs::write(files.join("a"), b"a").unwrap();
    std::fs::create_dir_all(files.join("src/sub")).unwrap();
    for (name, mode) in [("src/one", 0o640), ("src/sub/two", 0o604)] {
        std::fs::write(files.join(name), name.as_bytes()).unwrap();
        std::fs::set_permissions(files.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
    }
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (_link, host, _id, _child) = env.connect(&ex, true).await;
        host.files().rename(&ops(&files.join("a")), &ops(&files.join("b"))).await.unwrap();
        assert!(!files.join("a").exists() && files.join("b").exists());
        let masks = mc_vfs::Attributes { mode: Some(mc_vfs::ModeMasks { and: 0o7777, or: 0o111 }), ..mc_vfs::Attributes::default() };
        let (meta, failures) = host.files().set_attributes(&ops(&files.join("b")), &masks).await.unwrap();
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(meta.mode & 0o111, 0o111);
        host.files().remove(&ops(&files.join("b"))).await.unwrap();
        assert!(!files.join("b").exists());

        let copy = |sources: Vec<mc_vfs::VfsPath>, target: mc_vfs::VfsPath| {
            let (progress, progressed) = futures::channel::mpsc::unbounded();
            let (requests, asked) = futures::channel::mpsc::unbounded();
            let task = host.operations().copy(&sources, &target, mc_fileops::Mode::Copy, &mc_fileops::Masks::default(), mc_fileops::Options::default(), mc_fileops::Cancel::new(), progress, requests);
            ex.spawn(task).detach();
            (progressed, asked)
        };
        let finished = async |progressed: &mut futures::channel::mpsc::UnboundedReceiver<mc_fileops::Progress>| loop {
            match next_within(progressed, 20_000).await {
                Some(mc_fileops::Progress::Finished { errors, .. }) => break Some(errors),
                Some(_) => {}
                None => break None,
            }
        };
        std::fs::create_dir_all(files.join("dst")).unwrap();
        let (mut progressed, _asked) = copy(vec![mc_vfs::VfsPath::Local(files.join("src"))], ops(&files.join("dst")));
        assert_eq!(finished(&mut progressed).await, Some(0));
        for (name, mode) in [("one", 0o640), ("sub/two", 0o604)] {
            let (from, to) = (files.join("src").join(name), files.join("dst/src").join(name));
            assert_eq!(std::fs::read(&to).unwrap(), std::fs::read(&from).unwrap());
            let meta = std::fs::metadata(&to).unwrap();
            assert_eq!(meta.permissions().mode() & 0o7777, mode, "{name}: права — атрибутами в кінці запису");
            assert_eq!(meta.mtime(), std::fs::metadata(&from).unwrap().mtime(), "{name}: час");
        }

        if std::fs::metadata("/proc/self").is_ok_and(|meta| meta.uid() == 0) {
            return;
        }
        std::fs::create_dir_all(files.join("closed")).unwrap();
        std::fs::set_permissions(files.join("closed"), std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::write(files.join("big"), vec![7u8; 3 << 20]).unwrap();
        let (mut progressed, mut asked) = copy(vec![mc_vfs::VfsPath::Local(files.join("big"))], ops(&files.join("closed")));
        let (_, request) = ask(&mut asked, 20_000).await.expect("питання про відмову");
        let mc_fileops::Request::Error { text, reply } = request else { panic!("не Error") };
        assert!(text.starts_with("Cannot create target file"), "{text}");
        assert!(text.ends_with(&mc_vfs::VfsError::PermissionDenied.to_string()), "{text}");
        let _ = reply.send(mc_fileops::OnError::Skip);
        assert_eq!(finished(&mut progressed).await, Some(1));
        assert!(!files.join("closed/big").exists());
        std::fs::set_permissions(files.join("closed"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }));
}

/// R-134, PT-6.24: файл переглядача на хості `ops://` — `ViewFile` табору
/// переказує виклики `ViewFile` хоста, відкритому один раз: сторінки, рядки,
/// пошук і новий розмір рахує хост; підмінений файл — `changed` з хоста.
/// Обрив з хостом — `Lost`, і знаходження наново дає той самий файл.
#[test]
fn переглядач_файла_хоста() {
    use std::io::Write as _;
    let env = Env::new("view");
    let files = env.files();
    let text: String = (1..=50_000).map(|i| format!("рядок {i}\n")).collect();
    std::fs::write(files.join("t.txt"), &text).unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (_link, host, _id, _child) = env.connect(&ex, true).await;
        let path = ops(&files.join("t.txt"));
        let mc_session::Found { object: view, reply } = host.viewer().open(&path);
        let probe = reply.await.unwrap();
        assert_eq!(probe.size, text.len() as u64);
        assert_eq!(probe.head.len() as u64, mc_viewer::PAGE);
        let offset = view.line_offset(40_000).await.unwrap();
        assert_eq!(view.read(offset, 17).await.unwrap(), "рядок 40000\n".as_bytes());
        assert_eq!(view.line_of(offset).await.unwrap(), 39_999);
        let options = mc_textfile::search::SearchOptions::default();
        let found = view.search("рядок 49999", &options, 0, probe.size, "").await.unwrap().unwrap();
        assert_eq!(view.line_of(found.start).await.unwrap(), 49_998);
        // Файл виріс на місці — новий розмір, без `changed`.
        std::fs::OpenOptions::new().append(true).open(files.join("t.txt")).unwrap().write_all(b"tail\n").unwrap();
        assert_eq!(view.probe().await.unwrap().size, text.len() as u64 + 5);
        // Обрив з хостом: файл хоста скінчився разом із з'єднанням.
        assert!(env.break_link() > 0);
        sleep(300).await;
        assert!(matches!(view.read(0, 10).await, Err(mc_vfs::VfsError::Lost(_))));
        let again = host.viewer().open(&path);
        assert_eq!(again.reply.await.unwrap().size, text.len() as u64 + 5);
        // Підмінений файл — `changed` з хоста.
        std::fs::write(files.join("new.txt"), b"other\n").unwrap();
        std::fs::rename(files.join("new.txt"), files.join("t.txt")).unwrap();
        assert!(matches!(again.object.read(0, 10).await, Err(mc_vfs::VfsError::Changed(_))));
    }));
}
