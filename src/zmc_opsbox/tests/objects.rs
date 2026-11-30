//! Сутність — об'єкт (bigjob opsbox-protocol PT-2.28–PT-2.36, PT-10.5) на
//! справжньому Opsbox: дії над знайденим — методи його об'єкта, знаходження,
//! що не вдалося, — об'єкт-відмова.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

use std::rc::Rc;

use mc_session::{CampLink, Host, Take};

struct Opsbox {
    id: String,
}

/// Opsbox прогону гаситься, каталоги — геть (як у `pickup.rs`).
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
        let id = format!("objects-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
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

    /// `attach` (з номером сесії — у її потік) і рукостискання.
    async fn connect(&self, ex: &smol::LocalExecutor<'_>, resume: Option<u64>) -> (CampLink, std::process::Child) {
        self.connect_with(ex, resume, &[]).await
    }

    /// Те саме, зі змінними оточення `env` для Opsbox, що стартує (конфіг
    /// Claude Code, домівка).
    async fn connect_with(&self, ex: &smol::LocalExecutor<'_>, resume: Option<u64>, env: &[(&str, &std::path::Path)]) -> (CampLink, std::process::Child) {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"));
        command.arg("attach");
        if let Some(resume) = resume {
            command.arg(resume.to_string());
        }
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = command
            .env("ZMC_TMPDIR", self.run_dir())
            .env("XDG_STATE_HOME", self.state_dir())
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

async fn sleep(ms: u64) {
    smol::Timer::after(std::time::Duration::from_millis(ms)).await;
}

async fn take(camp: &CampLink, how: Take, window: u64) -> (Host, u64) {
    let taken = camp.take(how, window, Rc::new(mc_session::NoAsker)).await.unwrap();
    (taken.host, taken.id)
}

/// Майбутнє — не довше за `ms` мілісекунд.
async fn within<T>(ms: u64, work: impl std::future::Future<Output = T>) -> Option<T> {
    match futures::future::select(Box::pin(work), Box::pin(sleep(ms))).await {
        futures::future::Either::Left((value, _)) => Some(value),
        futures::future::Either::Right(_) => None,
    }
}

/// R-138, PT-6.27: одноразове копіювання після кінця забуває свій підсумок
/// на `Operation` з відповіді, номера не чекаючи, — у `Session.state` його
/// нема.
#[test]
fn операція_забувається_на_своєму_об_єкті() {
    let opsbox = Opsbox::new();
    let dir = opsbox.dir();
    std::fs::create_dir_all(dir.join("to")).unwrap();
    std::fs::write(dir.join("a"), b"new").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect(&ex, None).await;
        let (host, _) = take(&camp, Take::New, 1).await;
        let (progress, mut progressed) = futures::channel::mpsc::unbounded();
        let (requests, _asked) = futures::channel::mpsc::unbounded();
        let copy = host.operations().copy(
            &[mc_vfs::VfsPath::Local(dir.join("a"))],
            &mc_vfs::VfsPath::Local(dir.join("to")),
            mc_fileops::Mode::Copy,
            &mc_fileops::Masks::default(),
            mc_fileops::Options::default(),
            mc_fileops::Cancel::new(),
            progress,
            requests,
        );
        assert!(within(5000, copy).await.is_some(), "копіювання й забування скінчились");
        let finished = std::iter::from_fn(|| progressed.try_recv().ok()).any(|p| matches!(p, mc_fileops::Progress::Finished { errors: 0, .. }));
        assert!(finished);
        assert_eq!(std::fs::read(dir.join("to/a")).unwrap(), b"new");
        let state = host.session_state().await.unwrap();
        assert!(state.operations.is_empty(), "підсумок забуто: {:?}", state.operations);
    }));
}

/// PT-2.30: `Operations.attach` невідомого номера — об'єкт-відмова, відповідь
/// — `notFound`; методи без результату на ній нічого не роблять, а
/// конвеєр не ламається.
#[test]
fn невідома_операція_об_єкт_відмова() {
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect(&ex, None).await;
        let (host, _) = take(&camp, Take::New, 1).await;
        let (progress, _progressed) = futures::channel::mpsc::unbounded();
        let (requests, _asked) = futures::channel::mpsc::unbounded();
        let (driven, operation) = within(5000, host.operations().follow(424242, mc_fileops::Cancel::new(), progress, requests)).await.expect("відповідь");
        assert_eq!(driven, mc_session::Driven::Missing);
        assert!(within(5000, operation.forget()).await.is_some(), "forget на відмові нічого не робить");
        assert!(host.session_state().await.unwrap().operations.is_empty());
    }));
}

/// R-139, PT-5.14, PT-12.29: своя сесія закривається на `Session` — `closed`
/// лише після закриття, повтор — `gone`; сесію, яку підхопило інше вікно,
/// старий об'єкт сесії не закриває.
#[test]
fn своя_сесія_закривається_на_session() {
    use mc_session::SessionClose;
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        // Ще одна сесія тримає Opsbox живим: без сесій він виходить сам.
        let (keep, _keep_child) = opsbox.connect(&ex, None).await;
        let (_kept, _) = take(&keep, Take::New, 9).await;
        let (a, _a_child) = opsbox.connect(&ex, None).await;
        let (host, id) = take(&a, Take::New, 1).await;
        assert_eq!(host.close().await.unwrap(), SessionClose::Closed);
        let listed = keep.sessions().await.unwrap();
        assert!(!listed.iter().any(|s| s.id == id), "відповідь — після закриття");
        assert_eq!(host.close().await.unwrap(), SessionClose::Gone, "повтор — gone");

        // Сесію B підхоплює інше вікно: старий об'єкт сесії її не закриває.
        let (b, _b_child) = opsbox.connect(&ex, None).await;
        let (old, id) = take(&b, Take::New, 2).await;
        let (c, _c_child) = opsbox.connect(&ex, Some(id)).await;
        let (_new, _) = take(&c, Take::Pickup { id, take: true }, 3).await;
        let closed = within(5000, old.close()).await.expect("відповідь чи обрив");
        assert!(!matches!(closed, Ok(SessionClose::Closed)), "{closed:?}");
        let listed = keep.sessions().await.unwrap();
        assert!(listed.iter().any(|s| s.id == id && s.held), "сесія жива в нового вікна");
    }));
}

/// R-141, PT-5.15: `packBashHistory` на `Unpacked` читає робочу копію саме
/// цієї валізи; `changed` на `Unpacked` доходить до приймача іншої сесії
/// тієї самої валізи. PT-2.30: валіза, що не розпакувалась, — об'єкт-відмова,
/// і `packBashHistory` на ньому відповідає тією самою помилкою.
#[test]
fn розпакована_валіза_об_єкт() {
    use futures::StreamExt as _;
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (a, _a_child) = opsbox.connect(&ex, None).await;
        let (host_a, _) = take(&a, Take::New, 1).await;
        let (b, _b_child) = opsbox.connect(&ex, None).await;
        let (host_b, _) = take(&b, Take::New, 2).await;
        let (c, _c_child) = opsbox.connect(&ex, None).await;
        let (host_c, _) = take(&c, Take::New, 3).await;
        let (unpacked, _a_events) = host_a.valise().unpack("objects-one", b"echo one\n", None, "one");
        assert_eq!(unpacked.await.unwrap(), b"echo one\n");
        let (unpacked, mut b_events) = host_b.valise().unpack("objects-one", b"", None, "one");
        unpacked.await.unwrap();
        let (unpacked, _c_events) = host_c.valise().unpack("objects-two", b"echo two\n", None, "two");
        unpacked.await.unwrap();
        assert_eq!(host_a.valise().pack_bash_history().await.unwrap().as_deref(), Some(&b"echo one\n"[..]));
        assert_eq!(host_c.valise().pack_bash_history().await.unwrap().as_deref(), Some(&b"echo two\n"[..]), "своя валіза, не перша");
        host_a.valise().changed("hotlist", b"ENTRY \"x\" URL \"/x\"\n").await;
        let changed = within(5000, b_events.next()).await.flatten();
        assert!(matches!(changed, Some(mc_session::valise::Event::Changed { ref file, ref content }) if file == "hotlist" && content.starts_with(b"ENTRY")), "зміна дійшла до іншої сесії валізи");

        // Валіза, що не розпакувалась: та сама помилка на її об'єкті.
        let (d, _d_child) = opsbox.connect(&ex, None).await;
        let (host_d, _) = take(&d, Take::New, 4).await;
        let (unpacked, _d_events) = host_d.valise().unpack("../bad", b"", None, "bad");
        let refused = host_d.valise().pack_bash_history();
        let unpack_err = unpacked.await.expect_err("валізу з таким UUID не розпаковано");
        let pack_err = refused.await.expect_err("об'єкт-відмова");
        assert_eq!(pack_err.to_string(), unpack_err);
    }));
}

/// Транскрипт chat `session` каталогу `dir` у конфігу Claude Code `config`:
/// з відповіддю агента, щоб chat не був порожнім.
fn transcript(config: &std::path::Path, dir: &std::path::Path, session: &str) -> std::path::PathBuf {
    let folder = config.join("projects").join(mc_agent::claude::encode(dir));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(format!("{session}.jsonl"));
    let lines = [
        serde_json::json!({"type": "user", "cwd": dir, "message": {"role": "user", "content": [{"type": "text", "text": "hello"}]}}),
        serde_json::json!({"type": "assistant", "cwd": dir, "message": {"content": [{"type": "text", "text": "hi"}]}}),
    ];
    std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    path
}

/// R-140, PT-6.28: `Chat.delete` chat, записаного в реєстрі живих сесій, —
/// `live`, транскрипт на місці, `strip` теж відмовляє; закритий chat —
/// видалено. Об'єкт `Chat` приходить зі списком `chats`.
#[test]
fn chat_перевіряє_живість_у_мить_дії() {
    let opsbox = Opsbox::new();
    let config = opsbox.dir().join("claude");
    let dir = opsbox.dir().join("project");
    std::fs::create_dir_all(config.join("sessions")).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let open = transcript(&config, &dir, "s-open");
    let closed = transcript(&config, &dir, "s-closed");
    // Живий chat — цей процес тесту з його часом старту (як пише Claude Code).
    let me = std::process::id();
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let started = stat.rsplit_once(')').unwrap().1.split_whitespace().nth(19).unwrap().to_string();
    std::fs::write(config.join("sessions").join(format!("{me}.json")), format!(r#"{{"pid":{me},"sessionId":"s-open","cwd":"/x","procStart":"{started}"}}"#)).unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect_with(&ex, None, &[("CLAUDE_CONFIG_DIR", &config)]).await;
        let (host, _) = take(&camp, Take::New, 1).await;
        let chats = host.claude().chats(&dir).await.unwrap();
        let chat = |session: &str| chats.iter().find(|chat| chat.session == session).unwrap_or_else(|| panic!("{session}: {chats:?}")).chat.clone();
        let refused = chat("s-open").delete().await;
        assert!(matches!(refused, Err(mc_vfs::VfsError::Live(_))), "{refused:?}");
        assert!(open.exists(), "відкритий chat не чіпано");
        let refused = chat("s-open").strip(true).await;
        assert!(matches!(refused, Err(mc_vfs::VfsError::Live(_))), "{refused:?}");
        chat("s-closed").delete().await.unwrap();
        assert!(!closed.exists(), "закритий chat видалено");
    }));
}

/// R-38, CS-4.4: Claude Code Opsbox шукає в оточенні Parent shell, де
/// стартує chat, а не свого процесу: `PATH` і `CLAUDE_CONFIG_DIR` з
/// `~/.bashrc` діють, а `CLAUDE_CONFIG_DIR` процесу Opsbox — ні.
#[test]
fn claude_в_оточенні_parent_shell() {
    use std::os::unix::fs::PermissionsExt as _;
    let opsbox = Opsbox::new();
    let home = opsbox.dir().join("home");
    let bin = home.join("node/bin");
    let config = home.join("claude-bashrc");
    let wrong = opsbox.dir().join("claude-opsbox");
    let dir = opsbox.dir().join("project");
    for path in [&bin, &config, &wrong, &dir] {
        std::fs::create_dir_all(path).unwrap();
    }
    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(home.join(".bashrc"), format!("export PATH='{}':\"$PATH\"\nexport CLAUDE_CONFIG_DIR='{}'\n", bin.display(), config.display())).unwrap();
    transcript(&config, &dir, "s-bashrc");
    transcript(&wrong, &dir, "s-opsbox");
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect_with(&ex, None, &[("HOME", &home), ("CLAUDE_CONFIG_DIR", &wrong)]).await;
        let (host, _) = take(&camp, Take::New, 1).await;
        assert_eq!(host.claude().available().await.unwrap(), Some(claude.clone()));
        let chats = host.claude().chats(&dir).await.unwrap();
        let sessions: Vec<&str> = chats.iter().map(|chat| chat.session.as_str()).collect();
        assert_eq!(sessions, ["s-bashrc"]);
    }));
}

/// Майбутні, які сесія просить крутити (`Spawn`): черга звільнень.
fn spawn_session_work(ex: &smol::LocalExecutor<'_>, session: &mc_session::Session) {
    let events = session.events().unwrap();
    ex.spawn(async move {
        use futures::StreamExt as _;
        let mut events = events.fuse();
        let mut running = futures::stream::FuturesUnordered::new();
        loop {
            futures::select! {
                event = events.next() => match event {
                    Some(mc_session::SessionEvent::Spawn(work)) => running.push(work),
                    Some(_) => {}
                    None => break,
                },
                _ = running.select_next_some() => {}
                complete => break,
            }
        }
    })
    .detach();
}

/// Прив'язана сесія вікна `window` на новому з'єднанні.
async fn bound(opsbox: &Opsbox, ex: &smol::LocalExecutor<'_>, window: u64) -> (mc_session::Session, Host, CampLink, std::process::Child) {
    let (camp, child) = opsbox.connect(ex, None).await;
    let (host, id) = take(&camp, Take::New, window).await;
    let session = mc_session::Session::new();
    session.bind(host.clone(), id);
    spawn_session_work(ex, &session);
    (session, host, camp, child)
}

fn spec(cmd: &str) -> mc_session::run::RunSpec {
    mc_session::run::RunSpec {
        cmd: cmd.into(),
        dir: std::env::temp_dir(),
        origin: mc_session::run::Origin::Prompt,
        keep_output: false,
        cols: 80,
        rows: 24,
        palette: None,
        prompt: String::new(),
        log_exceptions: Vec::new(),
        chat: String::new(),
    }
}

async fn wait_gone(path: &std::path::Path) -> bool {
    for _ in 0..50 {
        if !path.exists() {
            return true;
        }
        sleep(100).await;
    }
    false
}

/// R-137, PT-2.35, PT-4.11, PT-6.26: копія іншої сесії в `Runner.run` і
/// `runFiltered` — `notFound`, запуск не стартує, а запобіжники відпускають
/// копії кожну в свою сесію. Своя копія переходить до Run, і `release` на ній
/// після цього нічого не робить. `getCopy` невідомого номера — об'єкт-відмова,
/// `release` на якому нічого не робить.
#[test]
fn копія_іншої_сесії_в_запуску_notfound() {
    let opsbox = Opsbox::new();
    let dir = opsbox.dir();
    std::fs::create_dir_all(&dir).unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        use futures::StreamExt as _;
        let (a, _host_a, _camp_a, _a_child) = bound(&opsbox, &ex, 1).await;
        let (b, host_b, _camp_b, _b_child) = bound(&opsbox, &ex, 2).await;
        drop(b.start_runner(0));
        let foreign = a.temp_copy(std::ffi::OsStr::new("foreign"), b"a", false).await.unwrap();
        let own = b.temp_copy(std::ffi::OsStr::new("own"), b"b", false).await.unwrap();
        let (foreign_path, own_path) = (foreign.path().to_path_buf(), own.path().to_path_buf());
        let refused = b.run(&spec("true"), vec![own, foreign]).await;
        assert!(matches!(refused, Err(mc_vfs::VfsError::NotFound)), "{:?}", refused.err());
        assert!(b.runner().unwrap().list().await.unwrap().is_empty(), "Run не стартував");
        assert!(wait_gone(&own_path).await, "своя копія відпущена в свою сесію");
        assert!(wait_gone(&foreign_path).await, "чужа — у свою");

        let foreign = a.temp_copy(std::ffi::OsStr::new("foreign"), b"a", false).await.unwrap();
        let foreign_path = foreign.path().to_path_buf();
        let refused = b.run_filtered("true", &dir, vec![foreign]).await;
        assert!(matches!(refused, Err(mc_vfs::VfsError::NotFound)), "{:?}", refused.err().map(|e| e.to_string()));
        assert!(wait_gone(&foreign_path).await, "чужа копія фільтра відпущена в свою сесію");

        // Своя копія — Run; `release` переданої нічого не робить.
        let (info, copy) = host_b.files().temp_file(std::ffi::OsStr::new("data"), b"data", false).await.unwrap();
        let out = dir.join("out");
        let cmd = format!("sleep 0.5; cat {} > {}", info.path.display(), out.display());
        let (events, mut received) = futures::channel::mpsc::unbounded();
        let runner = b.runner().unwrap();
        runner.run_into(mc_session::next_key(), &spec(&cmd), std::slice::from_ref(&copy), events).await.unwrap();
        let mut request = copy.release_request();
        request.get().set_keep(false);
        request.send().promise.await.unwrap();
        let finished = within(10000, async {
            while let Some(event) = received.next().await {
                if let mc_session::run::RunEvent::Finished(finished) = event {
                    return Some(finished.exit);
                }
            }
            None
        })
        .await
        .flatten();
        assert_eq!(finished, Some(0));
        assert_eq!(std::fs::read(&out).unwrap(), b"data", "копія жила в Run після release");
        // Та сама копія вже не вікна: другий запуск з нею — `notFound`.
        let (events, _received) = futures::channel::mpsc::unbounded();
        let again = runner.run_into(mc_session::next_key(), &spec("true"), &[copy], events).await;
        assert!(matches!(again, Err(mc_vfs::VfsError::NotFound)), "{:?}", again.err().map(|e| e.to_string()));

        let unknown = host_b.files().get_copy(424242);
        let mut request = unknown.release_request();
        request.get().set_keep(false);
        assert!(within(5000, request.send().promise).await.expect("відповідь").is_ok(), "release невідомої копії нічого не робить");
    }));
}

/// EN-4.4a, PT-12.19: копія робочого столу пише назад `rewrite` з
/// `unchanged` на вузлі, знайденому до читання. Свій запис оновлює вузол,
/// тож наступне збереження проходить; зміну місця іншим процесом Opsbox
/// відмовляє `Changed`, і місце не переписано; `force` пише поверх, а
/// наступний запис звіряється вже із записаним.
#[test]
fn копія_робочого_столу_не_переписує_змінене_місце() {
    let opsbox = Opsbox::new();
    let dir = opsbox.dir();
    std::fs::create_dir_all(&dir).unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (session, _host, _camp, _child) = bound(&opsbox, &ex, 1).await;
        let place = dir.join("f");
        std::fs::write(&place, b"old").unwrap();
        let copy = Rc::new(mc_session::PultCopy::download(std::ffi::OsStr::new("f"), mc_vfs::VfsPath::Local(place.clone()), &session).await.unwrap());
        assert_eq!(std::fs::read(copy.path().fs_path()).unwrap(), b"old");
        assert_eq!(session.put_back(&copy, b"one".to_vec(), false).await, Ok(()));
        assert_eq!(session.put_back(&copy, b"two".to_vec(), false).await, Ok(()), "свій запис оновив вузол");
        assert_eq!(std::fs::read(&place).unwrap(), b"two");
        // Інший процес переписав місце на місці.
        sleep(20).await;
        std::fs::write(&place, b"colleague").unwrap();
        assert!(matches!(session.put_back(&copy, b"mine".to_vec(), false).await, Err(mc_vfs::VfsError::Changed(_))));
        assert_eq!(std::fs::read(&place).unwrap(), b"colleague", "чужа зміна лишається");
        // Підмінений файл (новий inode) — так само, а `force` пише поверх.
        std::fs::write(dir.join("g"), b"renamed").unwrap();
        std::fs::rename(dir.join("g"), &place).unwrap();
        assert!(matches!(session.put_back(&copy, b"mine".to_vec(), false).await, Err(mc_vfs::VfsError::Changed(_))));
        assert_eq!(session.put_back(&copy, b"mine".to_vec(), true).await, Ok(()));
        assert_eq!(std::fs::read(&place).unwrap(), b"mine");
        assert_eq!(session.put_back(&copy, b"again".to_vec(), false).await, Ok(()), "після force звірка — із записаним");
        assert_eq!(std::fs::read(&place).unwrap(), b"again");
    }));
}
