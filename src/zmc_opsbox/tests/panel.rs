//! Каталог панелі — `Dir` — і «Free VFSs now» (bigjob opsbox-protocol
//! PT-6.19–PT-6.22, PT-3.24, PT-3.25, PT-10.5, R-133) на справжньому Opsbox:
//! стеження стоїть ще до читання, каталог, видалений і створений наново, —
//! кінець стеження й `changed`, прихований `cd` іде конвеєром за `open`;
//! підключення й індекси архівів тримають живі об'єкти сесій, і `Vfs.free()`
//! без параметрів звільняє лише те, чого не тримає ніхто.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

use std::rc::Rc;

use futures::StreamExt as _;
use mc_session::shell::{CommandOutcome, HideOutcome, Refused, ShellEvent, ShellSpec};
use mc_session::{CampLink, DirChange, Found, Host, Take};
use mc_vfs::{VfsError, VfsPath};

struct Opsbox {
    id: String,
}

/// Opsbox прогону гаситься, каталоги — геть (як у `viewer.rs`).
impl Drop for Opsbox {
    fn drop(&mut self) {
        let run = self.run_dir();
        let marker = format!("ZMC_TMPDIR={}", run.display());
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let environ = std::fs::read(entry.path().join("environ")).unwrap_or_default();
            let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            let ours = environ.split(|b| *b == 0).any(|var| var == marker.as_bytes());
            let serve = cmdline.split(|b| *b == 0).any(|arg| arg == b"serve");
            if ours && serve {
                let _ = std::process::Command::new("kill").arg(entry.file_name()).status();
            }
        }
        let _ = std::fs::remove_dir_all(&run);
        let _ = std::fs::remove_dir_all(self.state_dir());
        let _ = std::fs::remove_dir_all(self.dir());
    }
}

impl Opsbox {
    fn new() -> Self {
        let id = format!("panel-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        Self { id }
    }

    fn run_dir(&self) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("zmc-run-{}", self.id))
    }

    fn state_dir(&self) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("zmc-state-{}", self.id))
    }

    /// Файли тесту.
    fn dir(&self) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("zmc-{}", self.id))
    }

    /// `attach` і рукостискання.
    async fn connect(&self, ex: &smol::LocalExecutor<'_>) -> (CampLink, std::process::Child) {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"));
        command.arg("attach");
        let mut child = command
            .env("HOME", self.dir())
            .env("ZMC_TMPDIR", self.run_dir())
            .env("XDG_STATE_HOME", self.state_dir())
            .env_remove("PROMPT_COMMAND")
            .env_remove("HISTFILE")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = smol::Unblock::new(child.stdin.take().unwrap());
        let stdout = smol::Unblock::new(child.stdout.take().unwrap());
        let (connection, driver) = mc_session::connect_stream(stdout, stdin);
        ex.spawn(driver).detach();
        (CampLink::hello_as(connection, "laptop", mc_proto::BUILD).await.unwrap(), child)
    }
}

/// Прогін тесту: Opsbox, сесія і каталог файлів.
fn run(test: impl AsyncFnOnce(Host, std::path::PathBuf)) {
    let opsbox = Opsbox::new();
    let dir = opsbox.dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".bashrc"), "PS1='$ '\n").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, mut child) = opsbox.connect(&ex).await;
        let host = camp.take(Take::New, 1, Rc::new(mc_session::NoAsker)).await.unwrap().host;
        test(host.clone(), dir).await;
        let _ = host.close().await;
        drop(camp);
        let _ = child.kill();
        let _ = child.wait();
    }));
}

/// Архів `name` у `dir` з файлами `files`.
fn tar(dir: &std::path::Path, name: &str, files: &[(&str, &[u8])]) -> std::path::PathBuf {
    let source = dir.join(format!("{name}-src"));
    std::fs::create_dir_all(&source).unwrap();
    let mut command = std::process::Command::new("tar");
    let archive = dir.join(name);
    command.arg("-cf").arg(&archive).arg("-C").arg(&source);
    for (file, data) in files {
        std::fs::write(source.join(file), data).unwrap();
        command.arg(file);
    }
    assert!(command.status().unwrap().success());
    archive
}

/// Чи індекс архіву `archive` серед активних VFS Opsbox.
async fn active(host: &Host, archive: &std::path::Path) -> bool {
    let shown = archive.display().to_string();
    host.vfs().active().await.unwrap().iter().any(|path| path.starts_with(&shown))
}

/// Кинутий об'єкт відпускається в Opsbox не одразу (повідомлення `Release`):
/// «Free VFSs now» і список — доки архів не зникне чи не вийде час.
async fn freed(host: &Host, archive: &std::path::Path) -> bool {
    for _ in 0..50 {
        host.vfs().free().await;
        if !active(host, archive).await {
            return true;
        }
        smol::Timer::after(std::time::Duration::from_millis(100)).await;
    }
    false
}

/// PT-6.22: `Vfs.free()` з відкритим `ViewFile` в архіві індексу не звільняє;
/// після кидка `ViewFile` — звільняє. Так само вузол (`Node`) в архіві тримає
/// його індекс, поки живий.
#[test]
fn free_звільняє_лише_неутримане() {
    run(async |host, dir| {
        let archive = tar(&dir, "a.tar", &[("note.txt", b"one\ntwo\n")]);
        let member = VfsPath::Archive { file: Box::new(VfsPath::Local(archive.clone())), inner: "note.txt".into() };
        let Found { object: view, reply } = host.viewer().open(&member);
        assert_eq!(reply.await.unwrap().size, 8);
        host.vfs().free().await;
        assert!(active(&host, &archive).await, "файл переглядача тримає індекс");
        assert_eq!(view.read(4, 4).await.unwrap(), b"two\n".to_vec());
        drop(view);
        assert!(freed(&host, &archive).await, "після кидка ViewFile індекс звільнено");
        // Вузол в архіві: індекс тримає сам вузол, без відкритого читання.
        let Found { object: node, reply } = host.files().node(&member, true);
        assert_eq!(reply.await.unwrap().size, 8);
        host.vfs().free().await;
        assert!(active(&host, &archive).await, "вузол тримає індекс");
        drop(node);
        assert!(freed(&host, &archive).await, "після кидка Node індекс звільнено");
    });
}

fn local(path: &std::path::Path) -> VfsPath {
    VfsPath::Local(path.to_path_buf())
}

/// Наступна подія до межі часу.
async fn next<T>(events: &mut futures::channel::mpsc::UnboundedReceiver<T>, ms: u64) -> Option<T> {
    let event = events.next();
    let timer = smol::Timer::after(std::time::Duration::from_millis(ms));
    futures::pin_mut!(event, timer);
    match futures::future::select(event, timer).await {
        futures::future::Either::Left((event, _)) => event,
        futures::future::Either::Right(_) => None,
    }
}

/// Перша подія Shell, що підходить, до межі часу.
async fn shell_event(events: &mut futures::channel::mpsc::UnboundedReceiver<ShellEvent>, want: impl Fn(&ShellEvent) -> bool) -> ShellEvent {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as u64;
        match next(events, left.max(1)).await {
            Some(event) if want(&event) => return event,
            Some(_) => {}
            None => panic!("події нема"),
        }
    }
}

/// PT-6.20: стеження стоїть ще до читання — файл, створений між відповіддю
/// `open` і `watch`, приймач бачить першою подією `changed`; `list` на тому
/// самому `Dir` його вже має.
#[test]
fn стеження_до_читання() {
    run(async |host, dir| {
        let watched = dir.join("w");
        std::fs::create_dir_all(&watched).unwrap();
        let Found { object: opened, reply } = host.panel().open(&local(&watched), true);
        assert!(reply.await.unwrap().entries.is_empty());
        std::fs::write(watched.join("new"), b"x").unwrap();
        // Opsbox устигає почути зміну (тиша — 300 мс) раніше, ніж прийде `watch`.
        smol::Timer::after(std::time::Duration::from_millis(800)).await;
        let (_watch, mut changes) = opened.watch();
        assert_eq!(next(&mut changes, 5000).await, Some(DirChange::Changed));
        let names: Vec<_> = opened.list().await.unwrap().entries.into_iter().map(|entry| entry.name).collect();
        assert_eq!(names, ["new"]);
    });
}

/// PT-6.8, PT-6.20, R-129: `rm -rf dir && mkdir dir` — кінець стеження
/// (`gone`), а `list` на старому `Dir` — `changed`: новий каталог під тим
/// самим шляхом не перечитується як той самий. Каталог, що не відкрився, —
/// об'єкт-відмова з тією самою помилкою.
#[test]
fn каталог_наново_gone_і_changed() {
    run(async |host, dir| {
        let watched = dir.join("dist");
        std::fs::create_dir_all(&watched).unwrap();
        std::fs::write(watched.join("old"), b"x").unwrap();
        let Found { object: opened, reply } = host.panel().open(&local(&watched), true);
        let (_watch, mut changes) = opened.watch();
        assert_eq!(reply.await.unwrap().entries.len(), 1);
        std::fs::remove_dir_all(&watched).unwrap();
        std::fs::create_dir(&watched).unwrap();
        assert_eq!(next(&mut changes, 5000).await, Some(DirChange::Gone));
        assert!(matches!(opened.list().await, Err(VfsError::Changed(_))));
        // Новий каталог — нове відкриття.
        let again = host.panel().open(&local(&watched), true);
        assert!(again.reply.await.unwrap().entries.is_empty());
        let missing = host.panel().open(&local(&dir.join("nowhere")), true);
        assert_eq!(missing.reply.await.err(), Some(VfsError::NotFound));
        assert_eq!(missing.object.list().await.err(), Some(VfsError::NotFound));
    });
}

/// PT-3.24, PT-3.25, R-15: `hide` конвеєром на `open` каталогу, якого нема, —
/// `noDir`, bash на місці; `open` великого каталогу, `hide` на його `Dir` і
/// одразу `command`, без очікування між ними, — команда виконується вже в
/// новому каталозі: `hide` став у чергу мосту в мить надходження, хоч каталог
/// ще читався.
#[test]
fn прихований_cd_конвеєром() {
    run(async |host, dir| {
        let (shell, _, mut events) = host.shells().open(&ShellSpec { dir: dir.clone(), cols: 80, rows: 24, palette: None }).await.unwrap();
        shell_event(&mut events, |e| matches!(e, ShellEvent::Prompt { .. })).await;
        let missing = host.panel().open(&local(&dir.join("nowhere")), true);
        let hidden = shell.hide(&missing.object);
        assert!(missing.reply.await.is_err());
        assert!(matches!(hidden.await, HideOutcome::Refused(Refused::NoDir)));
        assert!(matches!(shell.command("pwd > ~/before.out", false).await, CommandOutcome::Started(_)));
        shell_event(&mut events, |e| matches!(e, ShellEvent::Finished { .. })).await;
        shell_event(&mut events, |e| matches!(e, ShellEvent::Prompt { .. })).await;
        assert_eq!(std::fs::read_to_string(dir.join("before.out")).unwrap().trim(), dir.to_string_lossy(), "bash на місці");
        // Каталог, що читається довго: тисячі записів, `lstat` кожного.
        let big = dir.join("big");
        std::fs::create_dir_all(&big).unwrap();
        for n in 0..20_000 {
            std::fs::File::create(big.join(format!("f{n:05}"))).unwrap();
        }
        let opened = host.panel().open(&local(&big), true);
        let hidden = shell.hide(&opened.object);
        let started = shell.command("pwd > ~/pwd.out", false);
        let (listing, hidden, started) = futures::join!(opened.reply, hidden, started);
        assert_eq!(listing.unwrap().entries.len(), 20_000);
        assert!(matches!(hidden, HideOutcome::Done { entered: true, .. }), "{hidden:?}");
        assert!(matches!(started, CommandOutcome::Started(_)), "{started:?}");
        shell_event(&mut events, |e| matches!(e, ShellEvent::Finished { .. })).await;
        assert_eq!(std::fs::read_to_string(dir.join("pwd.out")).unwrap().trim(), big.to_string_lossy());
    });
}
