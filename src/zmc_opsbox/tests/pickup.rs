//! Підхоплення сесії (bigjob session-pickup) на справжньому Opsbox: список
//! сесій, точка повернення, операція з питанням, що переживає вікно,
//! відібрання сесії в іншого вікна, закриття покинутої сесії.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

mod common;

use std::rc::Rc;

use futures::StreamExt as _;
use mc_session::{CampLink, Host, Take, TakeError};

struct Opsbox {
    id: String,
}

/// Каталоги прогону — геть, а `serve` прогону гаситься: Opsbox із сесією без
/// вікна чи з Run, що лишив тест (питання пароля без відповіді, OP-10.4),
/// жив би далі.
impl Drop for Opsbox {
    fn drop(&mut self) {
        let run = std::env::temp_dir().join(format!("zmc-run-{}", self.id));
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
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("zmc-state-{}", self.id)));
    }
}

impl Opsbox {
    /// Живі `serve` цього прогону.
    fn serve_pids(&self) -> Vec<u32> {
        let run = std::env::temp_dir().join(format!("zmc-run-{}", self.id));
        let marker = format!("ZMC_TMPDIR={}", run.display());
        let mut pids = Vec::new();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else { continue };
            let environ = std::fs::read(entry.path().join("environ")).unwrap_or_default();
            let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            if environ.split(|b| *b == 0).any(|var| var == marker.as_bytes()) && cmdline.split(|b| *b == 0).any(|arg| arg == b"serve") {
                pids.push(pid);
            }
        }
        pids
    }

    fn new() -> Self {
        let id = format!("pickup-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        Self { id }
    }

    /// З'єднання (з номером сесії — у її потік) і рукостискання від машини
    /// `machine`.
    async fn connect(&self, ex: &smol::LocalExecutor<'_>, resume: Option<u64>, machine: &str) -> (CampLink, common::Wire) {
        let (camp, child, _) = self.connect_watched(ex, resume, machine, mc_proto::BUILD).await;
        (camp, child)
    }

    /// Те саме, ще й зі збіркою, яку клієнт називає, і сигналом кінця з'єднання.
    async fn connect_watched(&self, ex: &smol::LocalExecutor<'_>, resume: Option<u64>, machine: &str, build: &str) -> (CampLink, common::Wire, futures::channel::oneshot::Receiver<()>) {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"));
        command.arg("ensure");
        // Нова сесія — зі збіркою Pult, як у `mc_session` (P-5.5, WB-4.1).
        if resume.is_none() {
            command.args(["--build", build]);
        }
        command
            .env("ZMC_TMPDIR", std::env::temp_dir().join(format!("zmc-run-{}", self.id)))
            .env("XDG_STATE_HOME", std::env::temp_dir().join(format!("zmc-state-{}", self.id)));
        let mut child = common::enter(&mut command, resume);
        let (connection, driver) = child.connection();
        let (ended, end) = futures::channel::oneshot::channel();
        ex.spawn(async move {
            driver.await;
            let _ = ended.send(());
        })
        .detach();
        (CampLink::hello_as(connection, machine, build).await.unwrap(), child, end)
    }
}

async fn sessions(camp: &CampLink) -> Vec<(u64, String, String, bool, u32, i64)> {
    camp.sessions().await.unwrap().into_iter().map(|s| (s.id, s.name, s.machine, s.held, s.operations, s.detached_at)).collect()
}

async fn sleep(ms: u64) {
    smol::Timer::after(std::time::Duration::from_millis(ms)).await;
}

async fn take(camp: &CampLink, how: Take, window: u64) -> Result<(Host, u64, Vec<u8>), TakeError> {
    let taken = camp.take(how, window).await?;
    Ok((taken.host, taken.id, taken.return_point.into_bytes()))
}

/// Перше питання про перезапис з каналу питань операції: номер і відповідь.
async fn conflict_numbered(requests: &mut futures::channel::mpsc::UnboundedReceiver<mc_session::OpAsk>) -> (u64, futures::channel::oneshot::Sender<mc_fileops::Answer>) {
    let wait = async {
        while let Some(ask) = requests.next().await {
            if let mc_session::OpAsk::Ask { request, ask: mc_fileops::Request::Conflict { reply, .. } } = ask {
                return Some((request, reply));
            }
        }
        None
    };
    let timeout = async {
        sleep(5000).await;
        None
    };
    futures::future::select(Box::pin(wait), Box::pin(timeout)).await.factor_first().0.expect("питання про перезапис")
}

async fn conflict(requests: &mut futures::channel::mpsc::UnboundedReceiver<mc_session::OpAsk>) -> futures::channel::oneshot::Sender<mc_fileops::Answer> {
    conflict_numbered(requests).await.1
}

#[test]
fn сесію_підхоплює_нове_вікно() {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-{}", opsbox.id));
    std::fs::create_dir_all(dir.join("to")).unwrap();
    std::fs::write(dir.join("a.txt"), b"new").unwrap();
    std::fs::write(dir.join("to/a.txt"), b"old").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        // Вікно A: сесія з валізою, точкою повернення й копіюванням, що
        // питає про перезапис; вікно зникає посеред питання.
        let (a, a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (session, id, _) = take(&a, Take::New, 1).await.unwrap();
        let (unpacked, _events) = session.valise().unpack("uuid-1", b"", None, "servers");
        unpacked.await.unwrap();
        session.set_return_point("[Panels]\nleft_dir=/tmp\n").await;
        let (progress, _progress) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded();
        let copy = session.operations().copy(
            &[mc_vfs::VfsPath::Local(dir.join("a.txt"))],
            &mc_vfs::VfsPath::Local(dir.join("to")),
            mc_fileops::Mode::Copy,
            &mc_fileops::Masks::default(),
            mc_fileops::Options::default(),
            mc_fileops::Cancel::new(),
            progress,
            requests,
        );
        ex.spawn(copy).detach();
        // Питання лишається без відповіді: вікно зникає посеред нього.
        let _unanswered = conflict(&mut asked).await;
        a_child.cut();
        drop((a, session, _unanswered));

        // Вікно B бачить покинуту сесію в списку.
        let (b, b_child) = opsbox.connect(&ex, None, "desktop").await;
        let mut listed = Vec::new();
        for _ in 0..40 {
            sleep(100).await;
            listed = sessions(&b).await;
            if listed.iter().any(|s| s.0 == id && !s.3) {
                break;
            }
        }
        let found = listed.iter().find(|s| s.0 == id).unwrap_or_else(|| panic!("{listed:?}"));
        assert_eq!((found.1.as_str(), found.2.as_str(), found.3, found.4), ("servers", "laptop", false, 1), "{listed:?}");
        assert!(found.5 > 0, "відколи без вікна");
        b_child.cut();
        drop(b);

        // Вікно C підхоплює: точка повернення, операція з тим самим питанням.
        let (c, _c_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let (picked, _, point) = take(&c, Take::Pickup { id, take: false }, 2).await.unwrap();
        assert_eq!(point, b"[Panels]\nleft_dir=/tmp\n");
        let state = picked.session_state().await.unwrap();
        assert_eq!(state.operations.len(), 1);
        assert_eq!(state.operations[0].kind, mc_session::OperationKind::Copy);
        let (progress, mut progressed) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded();
        let attached = picked.operations().attach(state.operations[0].id, mc_fileops::Cancel::new(), progress, requests);
        ex.spawn(attached).detach();
        // Питання прийшло знову — новому вікну; відповідь доводить копіювання.
        let _ = conflict(&mut asked).await.send(mc_fileops::Overwrite::Yes.into());
        for _ in 0..100 {
            if let Ok(mc_fileops::Progress::Finished { .. }) = progressed.try_recv() {
                break;
            }
            sleep(50).await;
        }
        assert_eq!(std::fs::read(dir.join("to/a.txt")).unwrap(), b"new", "відповідь нового вікна довела копіювання");

        // Вікно D: сесія зайнята вікном C — Busy; з `take` — відбирає.
        let (d, _d_child) = opsbox.connect(&ex, Some(id), "tablet").await;
        let busy = take(&d, Take::Pickup { id, take: false }, 3).await.err().unwrap();
        assert!(matches!(&busy, TakeError::Busy { machine } if machine == "desktop"), "{busy:?}");
        let (_taken, ..) = take(&d, Take::Pickup { id, take: true }, 3).await.unwrap();
        // C після обриву бере сесію знову — вона вже не його.
        let (e, _e_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let taken = take(&e, Take::Resume(id), 2).await.err().unwrap();
        assert!(matches!(taken, TakeError::Taken), "{taken:?}");
        // Старе з'єднання вікна C сесії не закриває (SC-4.5).
        c.close_session(id).await.ok();
        sleep(300).await;
        assert!(sessions(&e).await.iter().any(|s| s.0 == id), "сесію закрило старе з'єднання");
        drop((c, d, e, picked, _taken));
    }));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn покинуту_сесію_закриває_список() {
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (a, a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (session, id, _) = take(&a, Take::New, 1).await.unwrap();
        // Сесію з вікном закрити зі списку не можна: відповідь — не закрито
        // (SPEC transitions TS-10.2).
        let (b, _b_child) = opsbox.connect(&ex, None, "laptop").await;
        assert_eq!(b.close_session(id).await.unwrap(), mc_session::SessionClosed::Held { machine: "laptop".into() }, "чужа сесія з вікном — held");
        sleep(700).await;
        assert!(sessions(&b).await.iter().any(|s| s.0 == id), "сесію з вікном не закрито");
        a_child.cut();
        drop((a, session));
        sleep(700).await;
        assert_eq!(b.close_session(id).await.unwrap(), mc_session::SessionClosed::Closed, "покинута — closed");
        let mut gone = false;
        for _ in 0..40 {
            sleep(100).await;
            if !sessions(&b).await.iter().any(|s| s.0 == id) {
                gone = true;
                break;
            }
        }
        assert!(gone, "покинуту сесію закрито");
    }));
}

#[test]
fn відібране_зєднання_обривається_а_питання_йде_новому_вікну() {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-take-{}", opsbox.id));
    std::fs::create_dir_all(dir.join("to")).unwrap();
    std::fs::write(dir.join("a.txt"), b"new").unwrap();
    std::fs::write(dir.join("to/a.txt"), b"old").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        // Вікно A живе, його копіювання чекає відповіді на питання.
        let (a, _a_child, a_ended) = opsbox.connect_watched(&ex, None, "laptop", mc_proto::BUILD).await;
        let (session, id, _) = take(&a, Take::New, 1).await.unwrap();
        let (progress, _progress) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded();
        let copy = session.operations().copy(
            &[mc_vfs::VfsPath::Local(dir.join("a.txt"))],
            &mc_vfs::VfsPath::Local(dir.join("to")),
            mc_fileops::Mode::Copy,
            &mc_fileops::Masks::default(),
            mc_fileops::Options::default(),
            mc_fileops::Cancel::new(),
            progress,
            requests,
        );
        ex.spawn(copy).detach();
        let _unanswered = conflict(&mut asked).await;
        // Вікно B відбирає сесію: з'єднання A обривається (SC-5.2).
        let (b, _b_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let busy = take(&b, Take::Pickup { id, take: false }, 2).await.err().unwrap();
        assert!(matches!(&busy, TakeError::Busy { machine } if machine == "laptop"), "{busy:?}");
        let (picked, ..) = take(&b, Take::Pickup { id, take: true }, 2).await.unwrap();
        let ended = futures::future::select(a_ended, Box::pin(sleep(5000))).await;
        assert!(matches!(ended, futures::future::Either::Left(_)), "з'єднання A не обірвалось");
        // Питання, що чекало у вікні A, приходить вікну B.
        let state = picked.session_state().await.unwrap();
        let (progress, _progress) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded();
        ex.spawn(picked.operations().attach(state.operations[0].id, mc_fileops::Cancel::new(), progress, requests)).detach();
        let _ = conflict(&mut asked).await.send(mc_fileops::Overwrite::Yes.into());
        for _ in 0..100 {
            if std::fs::read(dir.join("to/a.txt")).unwrap() == b"new" {
                break;
            }
            sleep(50).await;
        }
        assert_eq!(std::fs::read(dir.join("to/a.txt")).unwrap(), b"new");
        drop((a, b, session, picked));
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// SPEC transitions TS-1.5, інваріант вікна: діалог питання, знятий
/// скиданням (канал відповіді кинуто), поки з'єднання ще живе, операцію не
/// перериває — вікно, що підхопило сесію, отримує те саме питання з тим самим
/// номером, і відповідь доводить операцію.
#[test]
fn знятий_діалог_не_перериває_операцію() {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-dismissed-{}", opsbox.id));
    std::fs::create_dir_all(dir.join("to")).unwrap();
    std::fs::write(dir.join("a.txt"), b"new").unwrap();
    std::fs::write(dir.join("to/a.txt"), b"old").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (a, a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (session, id, _) = take(&a, Take::New, 1).await.unwrap();
        let (progress, _progress) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded();
        let copy = session.operations().copy(
            &[mc_vfs::VfsPath::Local(dir.join("a.txt"))],
            &mc_vfs::VfsPath::Local(dir.join("to")),
            mc_fileops::Mode::Copy,
            &mc_fileops::Masks::default(),
            mc_fileops::Options::default(),
            mc_fileops::Cancel::new(),
            progress,
            requests,
        );
        ex.spawn(copy).detach();
        let (number, reply) = conflict_numbered(&mut asked).await;
        // Скидання знімає діалог: канал відповіді кинуто через живе з'єднання.
        drop(reply);
        sleep(300).await;
        assert_eq!(std::fs::read(dir.join("to/a.txt")).unwrap(), b"old", "операція чекає, а не перервана");
        a_child.cut();
        drop((a, session, asked));

        let (b, _b_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let (picked, ..) = take(&b, Take::Pickup { id, take: false }, 2).await.unwrap();
        let state = picked.session_state().await.unwrap();
        assert_eq!(state.operations.len(), 1, "операцію не перервано");
        let (progress, mut progressed) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded();
        ex.spawn(picked.operations().attach(state.operations[0].id, mc_fileops::Cancel::new(), progress, requests)).detach();
        let (again, reply) = conflict_numbered(&mut asked).await;
        assert_eq!(again, number, "те саме питання — той самий номер");
        let _ = reply.send(mc_fileops::Overwrite::Yes.into());
        let mut finished = None;
        for _ in 0..100 {
            if let Ok(mc_fileops::Progress::Finished { errors, .. }) = progressed.try_recv() {
                finished = Some(errors);
                break;
            }
            sleep(50).await;
        }
        assert_eq!(finished, Some(0));
        assert_eq!(std::fs::read(dir.join("to/a.txt")).unwrap(), b"new");
        drop((b, picked));
    }));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opsbox_іншої_збірки_сесії_не_дає() {
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (old, _child, _) = opsbox.connect_watched(&ex, None, "laptop", "0.0.0-other").await;
        let refused = take(&old, Take::New, 1).await.err().unwrap();
        assert!(matches!(refused, TakeError::Version { .. }), "{refused:?}");
    }));
}

#[test]
fn два_документи_після_обриву_беруть_кожен_свій() {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-docs-{}", opsbox.id));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"aaa\n").unwrap();
    std::fs::write(dir.join("b.txt"), b"bbb\n").unwrap();
    let (a, b) = (mc_vfs::VfsPath::Local(dir.join("a.txt")), mc_vfs::VfsPath::Local(dir.join("b.txt")));
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        let (opened_a, _) = open_doc(&host, &a).await;
        let (opened_b, _) = open_doc(&host, &b).await;
        // Номер репліки — у межах документа: у двох файлів він однаковий.
        assert_eq!(opened_a.replica, opened_b.replica);
        first_child.cut();
        drop((first, host, opened_a.document, opened_b.document));
        sleep(500).await;
        // Те саме вікно після обриву: кожна репліка — за пунктом списку
        // (bigjob screen-cache EK-2.1).
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let (host, ..) = take(&again, Take::Resume(id), 1).await.unwrap();
        let wrong = host.documents().attach(opened_b.entry + 100, &clock::Global::new()).await.err().unwrap();
        assert!(matches!(wrong, mc_vfs::VfsError::NotFound), "{wrong:?}");
        let (doc_a, _) = host.documents().attach(opened_a.entry, &clock::Global::new()).await.unwrap();
        let (doc_b, _) = host.documents().attach(opened_b.entry, &clock::Global::new()).await.unwrap();
        let state = host.session_state().await.unwrap();
        let mut paths: Vec<_> = state.entries.iter().map(|entry| entry.place.clone()).collect();
        paths.sort_by_key(|path| path.display());
        assert_eq!(paths, vec![a.clone().into(), b.clone().into()]);
        drop((doc_a, doc_b, again));
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// Ознака запису, що змінилась без Pult (Save As дописався після обриву),
/// приходить у стані повторного підключення, а не лише подією старому
/// приймачу (SPEC one-path OP-3.4). Save As, що завершився, а відповідь
/// загубив обрив: репліка знаходиться за пунктом, а новий шлях — у знімку
/// (OP-3.7).
#[test]
fn після_обриву_ознака_запису_поточна() {
    use mc_session::document::{SaveOptions, Saved};
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-docs-{}", opsbox.id));
    std::fs::create_dir_all(&dir).unwrap();
    let ro = dir.join("ro.txt");
    std::fs::write(&ro, b"ro\n").unwrap();
    std::fs::set_permissions(&ro, std::os::unix::fs::PermissionsExt::from_mode(0o444)).unwrap();
    let path = mc_vfs::VfsPath::Local(ro);
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        let (opened, _events) = open_doc(&host, &path).await;
        // root пише й у файл 0444 — ознака й так «так», перевіряти нічого.
        if opened.writable {
            return;
        }
        let copy = mc_vfs::VfsPath::Local(dir.join("copy.txt"));
        let saved = opened.document.save_as(&copy, 0, &SaveOptions { check_modified: true }).await.unwrap();
        assert!(matches!(saved, Saved::Saved(_)));
        first_child.cut();
        drop((first, host, opened.document));
        sleep(500).await;
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let (host, ..) = take(&again, Take::Resume(id), 1).await.unwrap();
        // Pult не отримав відповіді Save As (OP-3.7): репліка — за пунктом,
        // у знімку — новий шлях.
        let (attached, mut events) = host.documents().attach(opened.entry, &clock::Global::new()).await.unwrap();
        use futures::StreamExt as _;
        let Some(mc_session::document::Event::Snapshot { state, .. }) = events.next().await else { panic!("знімок — першою подією") };
        assert_eq!(state.path, copy.clone().into(), "поточне місце — у знімку");
        assert!(state.writable, "нове місце дає запис");
        drop((attached, again));
    }));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn питання_пароля_run_приходить_вікну_що_відібрало_сесію() {
    use mc_session::run::{Origin, RunEvent, RunSpec};
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let spec = RunSpec {
            cmd: "read -s -p 'Password: ' p; echo \"got $p\"".into(),
            dir: dir.clone(),
            origin: Origin::Prompt,
            keep_output: true,
            cols: 80,
            rows: 24,
            palette: None,
            prompt: String::new(),
            log_exceptions: Vec::new(),
            chat: String::new(),
        };
        // Вікно A: Run питає пароль з термінала (SL-11.4), A не відповідає.
        let (a, _a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host_a, id, _) = take(&a, Take::New, 1).await.unwrap();
        let (runner_a, _) = host_a.runner(0);
        let (_run, run_id, _, mut events) = runner_a.run(&spec).await.unwrap();
        let asked = event_where(&mut events, 10_000, |e| matches!(e, RunEvent::Waiting { .. })).await.expect("питання у вікні A");
        assert!(matches!(asked, RunEvent::Waiting { ref question, secret: true, .. } if question == "Password: "), "{asked:?}");
        // Вікно B відбирає сесію й бере Run: знімок повторює питання йому.
        let (b, _b_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let (host_b, ..) = take(&b, Take::Pickup { id, take: true }, 2).await.unwrap();
        let (runner_b, _) = host_b.runner(0);
        let (run_b, mut events_b) = runner_b.get(run_id).await.unwrap();
        let asked = event_where(&mut events_b, 10_000, |e| matches!(e, RunEvent::Waiting { .. })).await.expect("питання у вікні B");
        assert!(matches!(asked, RunEvent::Waiting { ref question, secret: true, .. } if question == "Password: "), "{asked:?}");
        run_b.input(b"secret\r").await;
        assert!(event_where(&mut events_b, 5000, |e| matches!(e, RunEvent::Finished(_))).await.is_some(), "Run не скінчився");
        let lines = run_b.lines(0, 10).await.unwrap().lines;
        assert!(lines.iter().any(|line| mc_text_strip(line).ends_with(b"got secret")), "{:?}", lines.iter().map(|l| String::from_utf8_lossy(l)).collect::<Vec<_>>());
        drop((a, b, host_a, host_b, runner_a, runner_b));
    }));
}

/// Рядок без керуючих послідовностей.
fn mc_text_strip(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < line.len() {
        if line[i] == 0x1b {
            while i < line.len() && !line[i].is_ascii_alphabetic() {
                i += 1;
            }
            i += 1;
            continue;
        }
        out.push(line[i]);
        i += 1;
    }
    out
}

/// Подія Run, що задовольняє `want`, за `ms` мілісекунд.
async fn event_where(
    events: &mut futures::channel::mpsc::UnboundedReceiver<mc_session::run::RunEvent>,
    ms: u64,
    want: impl Fn(&mc_session::run::RunEvent) -> bool,
) -> Option<mc_session::run::RunEvent> {
    let found = async {
        while let Some(event) = events.next().await {
            if want(&event) {
                return Some(event);
            }
        }
        None
    };
    let timeout = async {
        sleep(ms).await;
        None
    };
    futures::future::select(Box::pin(found), Box::pin(timeout)).await.factor_first().0
}

fn spec(cmd: &str) -> mc_session::run::RunSpec {
    mc_session::run::RunSpec {
        cmd: cmd.into(),
        dir: std::env::temp_dir(),
        origin: mc_session::run::Origin::Prompt,
        keep_output: true,
        cols: 80,
        rows: 24,
        palette: None,
        prompt: String::new(),
        log_exceptions: Vec::new(),
        chat: String::new(),
    }
}

/// SPEC §40.1: новий приймач одразу отримує знімок — Run, що чекає,
/// питає вдруге; Run, що вийшов під час обриву, приходить скінченим.
#[test]
fn новий_приймач_run_отримує_знімок_стану() {
    use mc_session::run::RunEvent;
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (a, _a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host_a, id, _) = take(&a, Take::New, 1).await.unwrap();
        let (runner_a, _) = host_a.runner(0);
        let (_asking, asking_id, _, mut events) = runner_a.run(&spec("read -p 'Name? ' x; echo \"got $x\"")).await.unwrap();
        let waiting = event_where(&mut events, 5000, |e| matches!(e, RunEvent::Waiting { .. })).await;
        assert!(matches!(waiting, Some(RunEvent::Waiting { ref question, .. }) if question == "Name? "), "питання вікну A");
        let (_ended, ended_id, _, _) = runner_a.run(&spec("sleep 1")).await.unwrap();

        let (b, _b_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let (host_b, ..) = take(&b, Take::Pickup { id, take: true }, 2).await.unwrap();
        let (runner_b, _) = host_b.runner(0);
        let (_run, mut events_b) = runner_b.get(asking_id).await.unwrap();
        let waiting = event_where(&mut events_b, 3000, |e| matches!(e, RunEvent::Waiting { .. })).await;
        assert!(matches!(waiting, Some(RunEvent::Waiting { ref question, .. }) if question == "Name? "), "питання — новому вікну");

        sleep(1500).await;
        let (_run, mut events_d) = runner_b.get(ended_id).await.unwrap();
        let finished = event_where(&mut events_d, 3000, |e| matches!(e, RunEvent::Finished(_))).await;
        assert!(matches!(finished, Some(RunEvent::Finished(ref f)) if f.exit.code() == Some(0)), "скінчений приходить скінченим");
        drop((a, b, host_a, host_b, runner_a, runner_b));
    }));
}

/// PT-4.9 (Дрібне розділу 13 PRD): Run, що перестав чекати вводу, поки
/// приймача не було, новому приймачу дає `answered` після `started` — питання
/// старого з'єднання зникає. Повтор `Runner.run` з тим самим ключем (PT-4.2) —
/// той самий Run, рядок не виконується вдруге; ключ — у `RunInfo`.
#[test]
fn знімок_run_каже_відповіли_і_ключ_не_запускає_вдруге() {
    use mc_session::run::RunEvent;
    let opsbox = Opsbox::new();
    let marker = std::env::temp_dir().join(format!("zmc-key-{}", opsbox.id));
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (a, _a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, _, _) = take(&a, Take::New, 1).await.unwrap();
        let (runner, _) = host.runner(0);
        let (_reading, reading_id, _, mut events) = runner.run(&spec("read -t 1 x; sleep 30")).await.unwrap();
        let waiting = event_where(&mut events, 5000, |e| matches!(e, RunEvent::Waiting { .. })).await;
        assert!(waiting.is_some(), "Run чекає вводу");
        // Приймача нема: читання кінчається без нього.
        drop(events);
        sleep(1500).await;
        let (_run, mut events) = runner.get(reading_id).await.unwrap();
        let mut seen = Vec::new();
        while let Some(event) = event_where(&mut events, 500, |_| true).await {
            seen.push(event);
        }
        assert!(matches!(seen.as_slice(), [RunEvent::Started { .. }, RunEvent::Answered]), "{seen:?}");

        let key = mc_session::next_key();
        let line = format!("echo x >> {}", marker.display());
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let (_, first, _) = runner.run_into(key, &spec(&line), &[], tx).await.unwrap();
        sleep(500).await;
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let (_, again, _) = runner.run_into(key, &spec(&line), &[], tx).await.unwrap();
        assert_eq!(again, first, "повтор ключа — той самий Run");
        sleep(500).await;
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x\n", "рядок виконано раз");
        let infos = runner.list().await.unwrap();
        assert_eq!(infos.iter().filter(|info| info.key == key).map(|info| info.id).collect::<Vec<_>>(), [first]);
        drop((a, host, runner));
    }));
    let _ = std::fs::remove_file(&marker);
}

/// OP-8.13 маршрутом підхоплення (codeReview261011 R-14): Run з
/// терміналом скінчився, поки вікно було відключене; вікно, що підхопило
/// сесію пізніше за 5 с, бере Run і бачить його останній екран, а не
/// порожній термінал.
#[test]
fn підхоплена_сесія_бачить_останній_екран_скінченого_run() {
    use futures::StreamExt as _;
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (a, a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host_a, id, _) = take(&a, Take::New, 1).await.unwrap();
        let (runner_a, _) = host_a.runner(0);
        let spec = spec("sleep 1; printf 'PICKED-SCREEN\\n'");
        let (_run, run_id, _, _events) = runner_a.run(&spec).await.unwrap();
        // Вікно A зникло, Run скінчився без нього.
        a_child.cut();
        drop((a, host_a, runner_a));
        sleep(7000).await;
        let (b, _b_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let (host_b, ..) = take(&b, Take::Pickup { id, take: true }, 2).await.unwrap();
        let (runner_b, _) = host_b.runner(0);
        let (run_b, _events_b) = runner_b.get(run_id).await.unwrap();
        run_b.resize(40, 5).await;
        let (mut frames, attach) = run_b.attach(None);
        ex.spawn(attach).detach();
        let frame = smol::future::or(async { frames.next().await.map(|(frame, _)| frame) }, async {
            sleep(3000).await;
            None
        })
        .await
        .expect("кадр скінченого Run");
        assert!(frame.lines.iter().any(|line| line.text.contains("PICKED-SCREEN")), "{:?}", frame.lines);
        drop((b, host_b, runner_b, run_b));
    }));
}

/// Opsbox прогону: процес `serve`, що працює з каталогом сесій цього тесту.
fn opsbox_pid(opsbox: &Opsbox) -> Option<u32> {
    let mark = format!("zmc-run-{}", opsbox.id);
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let environ = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
        let serve = cmdline.split(|b| *b == 0).any(|arg| arg == b"serve");
        let ours = String::from_utf8_lossy(&environ).contains(&mark);
        (serve && ours).then_some(pid)
    })
}

fn open_fds(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/fd")).map_or(0, |dir| dir.count())
}

/// SPEC §40.2: скінчений Run не тримає ні PTY, ні пайпів, ні емулятора
/// — сотні команд не з'їдають дескрипторів Opsbox.
#[test]
fn скінчені_runs_не_тримають_дескрипторів() {
    use mc_session::run::RunEvent;
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, ..) = take(&camp, Take::New, 1).await.unwrap();
        let (runner, _) = host.runner(0);
        let run_one = async || {
            let (_run, _, _, mut events) = runner.run(&spec("true")).await.unwrap();
            event_where(&mut events, 5000, |e| matches!(e, RunEvent::Finished(_))).await.expect("кінець Run");
        };
        run_one().await;
        run_one().await;
        sleep(6000).await;
        let pid = opsbox_pid(&opsbox).expect("процес Opsbox");
        let before = open_fds(pid);
        for _ in 0..150 {
            run_one().await;
        }
        // Важке відпускається одразу на кінці (OP-8.13); запас — на вихід процесів.
        sleep(6000).await;
        let after = open_fds(pid);
        assert!(after <= before + 10, "дескриптори Opsbox: {before} → {after}");
        drop((camp, host, runner));
    }));
}

/// Зміна на диску, що не читається текстом, під час обриву: репліка, що
/// підключається, дізнається про неї зі знімка (OP-3.8). Стан повний
/// (EN-9.2): причина — у кожному знімку, доки зміну не прочитано; не
/// повторювати повідомлення — справа репліки Pult.
#[test]
fn після_обриву_нечитна_зміна_у_знімку() {
    use futures::StreamExt as _;
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-unread-{}", opsbox.id));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("u.txt");
    std::fs::write(&file, b"ok\n").unwrap();
    let path = mc_vfs::VfsPath::Local(file.clone());
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        let (opened, _events) = open_doc(&host, &path).await;
        first_child.cut();
        drop((first, host, opened.document));
        // Під час обриву файл став не UTF-8: стеження Opsbox це бачить.
        std::fs::write(&file, b"bad\xff\n").unwrap();
        let snapshot = async |host: &Host| {
            let (attached, mut events) = host.documents().attach(opened.entry, &clock::Global::new()).await.unwrap();
            let Some(mc_session::document::Event::Snapshot { state, .. }) = events.next().await else { panic!("знімок — першою подією") };
            drop(attached);
            state.unreadable
        };
        let mut unreadable = None;
        for _ in 0..30 {
            sleep(200).await;
            let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
            let (host, ..) = take(&again, Take::Resume(id), 1).await.unwrap();
            unreadable = snapshot(&host).await;
            drop((host, again));
            if unreadable.is_some() {
                break;
            }
        }
        assert!(unreadable.is_some(), "причина — у знімку");
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let (host, ..) = take(&again, Take::Resume(id), 1).await.unwrap();
        assert_eq!(snapshot(&host).await, unreadable, "і вдруге — стан повний");
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// OP-8.13: Run з терміналом скінчився давніше, ніж за 5 с; полотно,
/// під'єднане тепер, отримує його останній екран, а не порожній термінал
/// 2×1.
#[test]
fn полотно_скінченого_run_бачить_останній_екран() {
    use mc_session::run::RunEvent;
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, ..) = take(&camp, Take::New, 1).await.unwrap();
        let (runner, _) = host.runner(0);
        let spec = spec("printf 'last-screen-mark'");
        let (run, _, _, mut events) = runner.run(&spec).await.unwrap();
        assert!(event_where(&mut events, 10_000, |e| matches!(e, RunEvent::Finished(_))).await.is_some(), "Run скінчився");
        sleep(6000).await;
        let (mut frames, attached) = run.attach(None);
        attached.await;
        let frame = async { frames.next().await };
        let timeout = async {
            sleep(3000).await;
            None
        };
        let frame = futures::future::select(Box::pin(frame), Box::pin(timeout)).await.factor_first().0;
        let (frame, _) = frame.expect("кадр прийшов");
        assert!(frame.cols >= 2 && frame.rows > 1, "розмір — екран, а не 2×1: {}×{}", frame.cols, frame.rows);
        let text: String = frame.lines.iter().map(|line| line.text.as_str()).collect();
        assert!(text.contains("last-screen-mark"), "останній екран: {text:?}");
    }));
}

/// archReview261011 §9.7: мітка chat Run доходить до вікна, що підхопило
/// сесію, — список Runs несе її.
#[test]
fn мітка_chat_переживає_підхоплення() {
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (a, _a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host_a, id, _) = take(&a, Take::New, 1).await.unwrap();
        let (runner_a, _) = host_a.runner(0);
        let spec = mc_session::run::RunSpec { chat: "proj\0sess\0title".into(), ..spec("sleep 5") };
        let (_run, run_id, _, _events) = runner_a.run(&spec).await.unwrap();
        let (b, _b_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let (host_b, ..) = take(&b, Take::Pickup { id, take: true }, 2).await.unwrap();
        let (runner_b, _) = host_b.runner(0);
        let list = runner_b.list().await.unwrap();
        let info = list.iter().find(|info| info.id == run_id).expect("Run у списку");
        assert_eq!(info.chat, "proj\0sess\0title");
        drop((a, host_a, runner_a, b, host_b, runner_b));
    }));
}

/// archReview261011 §9.8: бюджет Runs забуває скінчені — вікно дізнається
/// подією й прибирає їх зі свого списку.
#[test]
fn забуті_runs_приходять_подією() {
    use futures::StreamExt as _;
    use mc_session::run::{RunEvent, RunnerEvent};
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, ..) = take(&camp, Take::New, 1).await.unwrap();
        // Межа логів — кілька байтів: кожен новий Run забуває старіші скінчені.
        let (runner, mut runner_events) = host.runner(8);
        let (_first, first, _, mut events) = runner.run(&spec("echo 0123456789abcdef")).await.unwrap();
        event_where(&mut events, 5000, |e| matches!(e, RunEvent::Finished(_))).await.expect("кінець першого");
        let (_second, _, _, _events) = runner.run(&spec("echo second")).await.unwrap();
        let forgotten = smol::future::or(
            async {
                while let Some(event) = runner_events.next().await {
                    if let RunnerEvent::Forgotten(ids) = event {
                        return Some(ids);
                    }
                }
                None
            },
            async {
                sleep(5000).await;
                None
            },
        )
        .await;
        assert_eq!(forgotten, Some(vec![first]), "перший Run забуто — і вікно про це знає");
        drop((camp, host, runner));
    }));
}

/// Відкритий документ для тестів: пункт, поля відкриття разом зі знімком
/// стану.
#[allow(dead_code)]
struct Doc {
    entry: u64,
    document: mc_session::document::Document,
    replica: u16,
    buffer_id: u64,
    text: String,
    ops: Vec<text::Operation>,
    writable: bool,
    unreadable: Option<String>,
}

async fn open_doc(host: &mc_session::Host, path: &mc_vfs::VfsPath) -> (Doc, futures::channel::mpsc::UnboundedReceiver<mc_session::document::Event>) {
    let mc_session::Found { object, reply } = host.documents().add(&path.clone().into(), mc_session::document::EntryHow::Edit);
    let (entry, _) = reply.await.unwrap();
    let (opened, document, _sender, events) = object.open("", 0).await.unwrap();
    let doc = Doc {
        entry,
        document,
        replica: opened.replica,
        buffer_id: opened.buffer_id,
        text: opened.text,
        ops: opened.ops,
        writable: opened.state.writable,
        unreadable: opened.state.unreadable,
    };
    (doc, events)
}

/// Частина III бігджобу entities (§0.4, EN-8, EN-9, EN-10): сесія Pult
/// переживає обрив.
/// - Kill операції під час обриву стоїть у черзі сесії й іде першим на
///   поверненні: операції більше нема (лише підсумок «перервано»);
/// - закриття пункту зміненого документа під час обриву — теж у черзі:
///   після повернення пункту нема;
/// - Save As, що завершився, а відповідь «загубилась»: вікно тримає пункт,
///   `held` знаходить його за номером і не закриває.
#[test]
fn сесія_переживає_обрив() {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-live-{}", opsbox.id));
    std::fs::create_dir_all(dir.join("to")).unwrap();
    std::fs::write(dir.join("a.txt"), b"new").unwrap();
    std::fs::write(dir.join("to/a.txt"), b"old").unwrap();
    std::fs::write(dir.join("doc.txt"), b"doc\n").unwrap();
    std::fs::write(dir.join("kept.txt"), b"kept\n").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        let session = mc_session::Session::new();
        session.bind(host, id);
        let events = session.events().unwrap();
        // Прив'язка, що слухає до кінця з'єднання (як валіза): переприв'язка
        // її не чекає (codeReview261012 R-03).
        let first_bind = session.keep(std::rc::Rc::new(|_: &mc_session::Session| Box::pin(futures::future::pending::<()>()) as futures::future::LocalBoxFuture<'static, ()>));
        drop(first_bind);
        // Копіювання чекає відповіді на «File exists».
        let start = mc_session::OpStart::Copy {
            sources: vec![mc_vfs::VfsPath::Local(dir.join("a.txt"))],
            target: mc_vfs::VfsPath::Local(dir.join("to")),
            mode: mc_fileops::Mode::Copy,
            masks: mc_fileops::Masks::default(),
            options: mc_fileops::Options::default(),
        };
        let mut started = session.start_operation(start, "Copy: test", false);
        ex.spawn(std::mem::replace(&mut started.drive, Box::pin(async {}))).detach();
        let _unanswered = conflict(&mut started.requests).await;
        // Змінений документ і документ, чий Save As «загубив» відповідь.
        let open = async |name: &str| {
            let mc_session::document::Added::Fresh(key) = session.add_entry(&mc_vfs::VfsPath::Local(dir.join(name)).into(), mc_session::document::EntryHow::Edit).reply.await.unwrap() else { panic!("новий пункт") };
            let opened = session.open_document(&key, "", 0).await.unwrap();
            (key, opened)
        };
        let (doc_key, (_doc, _opened, _doc_events)) = open("doc.txt").await;
        let (_kept_key, (kept, _kept_opened, _kept_events)) = open("kept.txt").await;
        let moved = mc_vfs::VfsPath::Local(dir.join("moved.txt"));
        let saved = kept.save_as(&moved, 0, &mc_session::document::SaveOptions { check_modified: true }).await.unwrap();
        assert!(matches!(saved, mc_session::document::Saved::Saved(_)));
        // Обрив.
        first_child.cut();
        drop(first);
        session.unbind();
        started.mirror.abort();
        doc_key.close(true, None).await;
        sleep(300).await;
        // Повернення у свою сесію.
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let (host, ..) = take(&again, Take::Resume(id), 1).await.unwrap();
        spawn_session_events(&ex, events);
        session.rebind(host, id).await;
        let mut state = session.session_state().await.unwrap();
        for _ in 0..50 {
            if state.operations.iter().all(|op| op.summary.is_some()) {
                break;
            }
            sleep(100).await;
            state = session.session_state().await.unwrap();
        }
        assert!(state.operations.iter().all(|op| op.summary.is_some_and(|(_, aborted)| aborted)), "Kill дійшов: {:?}", state.operations);
        let paths: Vec<_> = state.entries.iter().map(|entry| entry.place.clone()).collect();
        assert_eq!(paths, vec![moved.clone().into()], "змінений закрито чергою, Save As — живий на новому шляху");
        assert_eq!(std::fs::read(dir.join("to/a.txt")).unwrap(), b"old", "перервана операція не переписала ціль");
        drop((kept, again));
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// Буфер тесту як постачальник дзеркала документа (SPEC transitions
/// TS-13.1).
struct TestBuffer(std::rc::Rc<std::cell::RefCell<text::Buffer>>);

impl mc_session::document::DocSource for TestBuffer {
    fn version(&self) -> Option<clock::Global> {
        Some(self.0.borrow().version())
    }

    fn unsent(&self, seen: &clock::Global) -> Vec<text::Operation> {
        self.0
            .borrow()
            .operations()
            .values()
            .filter(|op| {
                let timestamp = match op {
                    text::Operation::Edit(edit) => edit.timestamp,
                    text::Operation::Undo(undo) => undo.timestamp,
                };
                !seen.observed(timestamp)
            })
            .cloned()
            .collect()
    }
}

/// codeReview261012 R-01, SPEC transitions TS-13.1: правка, набрана під час
/// обриву, після повернення дзеркало досилає само новим об'єктом документа,
/// а запис чекає воріт і пише основну копію з правкою.
#[test]
fn правка_під_час_обриву_доходить() {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-unsent-{}", opsbox.id));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("doc.txt"), b"doc\n").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        let session = mc_session::Session::new();
        session.bind(host, id);
        spawn_session_work(&ex, &session);
        let path = mc_vfs::VfsPath::Local(dir.join("doc.txt"));
        let mc_session::document::Added::Fresh(key) = session.add_entry(&path.clone().into(), mc_session::document::EntryHow::Edit).reply.await.unwrap() else { panic!("новий пункт") };
        let (mirror, opened, _events) = session.open_document(&key, "", 0).await.unwrap();
        let mut buffer = text::Buffer::new_normalized(
            clock::ReplicaId::new(opened.replica),
            text::BufferId::new(opened.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(opened.text.as_str()),
        );
        buffer.apply_ops(opened.ops.iter().cloned());
        let buffer = std::rc::Rc::new(std::cell::RefCell::new(buffer));
        mirror.set_source(std::rc::Rc::new(TestBuffer(buffer.clone())));
        // Обрив; правка — лише в буфері Pult: дзеркало її не шле.
        first_child.cut();
        drop(first);
        session.unbind();
        let op = buffer.borrow_mut().edit([(0..0, "offline ")]);
        mirror.edit(&[op], 0).await;
        // Повернення: дзеркало підключається саме й досилає невідіслане.
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let (host, ..) = take(&again, Take::Resume(id), 1).await.unwrap();
        session.rebind(host, id).await;
        let options = mc_session::document::SaveOptions { check_modified: true };
        assert!(matches!(mirror.save(&options).await.unwrap(), mc_session::document::Saved::Saved(_)));
        assert_eq!(std::fs::read(dir.join("doc.txt")).unwrap(), b"offline doc\n", "правку з обриву записано");
        drop(again);
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// Сесійні події тесту: майбутні, які сесія просить крутити (`Spawn`).
fn spawn_session_work(ex: &smol::LocalExecutor<'_>, session: &mc_session::Session) {
    spawn_session_events(ex, session.events().unwrap());
}

/// Майбутні `Spawn` крутяться разом: прив'язка, що слухає до кінця
/// з'єднання, решти не тримає (як `cx.spawn` у Pult).
fn spawn_session_events(ex: &smol::LocalExecutor<'_>, events: futures::channel::mpsc::UnboundedReceiver<mc_session::SessionEvent>) {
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

async fn wait_gone(path: &std::path::Path) -> bool {
    for _ in 0..50 {
        if !path.exists() {
            return true;
        }
        sleep(100).await;
    }
    false
}

/// Частина IV бігджобу entities (EN-4, EN-5): об'єкти живуть сесію.
/// - команда фільтрованого перегляду переживає обрив: вивід повний, кінець
///   приходить у той самий канал; вивід після повернення знаходиться наново
///   `Filter.output` (PT-6.24, PT-6.25); `forget` прибирає файл виводу;
///   команда, забута під час обриву, забувається на поверненні на об'єкті,
///   знайденому `getFilter` (PT-5.13);
/// - копія вікна, відпущена під час обриву, зникає на поверненні; копія, яку
///   вікно тримає, — живе;
/// - невдале повернення копії Run (член архіву) — подією, копію лишено.
#[test]
fn копії_й_фільтр_переживають_обрив() {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-copies-{}", opsbox.id));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/member.txt"), b"member\n").unwrap();
    assert!(std::process::Command::new("tar").arg("-cf").arg(dir.join("a.tar")).arg("-C").arg(dir.join("src")).arg("member.txt").status().unwrap().success());
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        use futures::StreamExt as _;
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        let session = mc_session::Session::new();
        session.bind(host, id);
        spawn_session_work(&ex, &session);
        let _runner = session.start_runner(1 << 20);
        // Команда фільтрованого перегляду, що йде через обрив.
        let mc_session::launch::Filtered { mirror: filter, output, events: mut filtered, .. } = session.run_filtered("for i in 1 2 3 4; do echo line$i; sleep 0.4; done", &dir, Vec::new()).await.unwrap();
        // Друга команда: її переглядач закриють під час обриву.
        let closed = session.run_filtered("sleep 30", &dir, Vec::new()).await.unwrap().mirror;
        // Копії вікна: одну тримаємо, другу відпустимо під час обриву.
        let held = session.temp_copy(std::ffi::OsStr::new("held"), b"held", false).await.unwrap();
        let dropped = session.temp_copy(std::ffi::OsStr::new("dropped"), b"dropped", false).await.unwrap();
        let dropped_path = dropped.path().to_path_buf();
        assert!(matches!(filtered.next().await, Some(mc_session::launch::FilterEvent::Grew(_))));
        // Обрив.
        first_child.cut();
        drop(first);
        session.unbind();
        drop(dropped);
        closed.forget();
        sleep(300).await;
        assert!(dropped_path.exists(), "без з'єднання копія чекає черги");
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let (host, ..) = take(&again, Take::Resume(id), 1).await.unwrap();
        session.rebind(host, id).await;
        // Кінець — у той самий канал, вивід повний.
        let mut finished = None;
        let timeout = std::time::Instant::now();
        while finished.is_none() && timeout.elapsed() < std::time::Duration::from_secs(10) {
            if let Some(mc_session::launch::FilterEvent::Finished { end, .. }) = filtered.next().await {
                finished = Some(end);
            }
        }
        assert_eq!(finished, Some(mc_session::launch::FilterEnd::Exited(0)), "кінець команди після обриву");
        // Файл виводу старого з'єднання мертвий; вивід — знайдений наново.
        assert!(matches!(output.read(0, 0).await, Err(mc_vfs::VfsError::Lost(_))), "файл виводу старого з'єднання");
        let mc_session::Found { object: output, reply } = filter.output();
        assert_eq!(reply.await.unwrap().size, 24);
        assert_eq!(output.read(0, 0).await.unwrap(), b"line1\nline2\nline3\nline4\n".to_vec());
        // Забута під час обриву команда — забута на поверненні.
        let viewer = session.viewer();
        assert_eq!(viewer.get_filter(closed.id()).output().reply.await.err(), Some(mc_vfs::VfsError::NotFound), "забута під час обриву команда");
        assert!(wait_gone(&dropped_path).await, "відпущена під час обриву копія зникла на поверненні");
        assert!(held.path().exists(), "копія, яку вікно тримає, живе");
        filter.forget();
        let mut gone = false;
        for _ in 0..50 {
            if output.read(0, 0).await == Err(mc_vfs::VfsError::NotFound) {
                gone = true;
                break;
            }
            sleep(100).await;
        }
        assert!(gone, "forget прибирає файл виводу");
        assert_eq!(viewer.get_filter(filter.id()).output().reply.await.err(), Some(mc_vfs::VfsError::NotFound), "забутої команди нема");
        // Копія члена архіву для Run: Run змінює її, повернути в архів не можна.
        let member = mc_vfs::VfsPath::Archive { file: Box::new(mc_vfs::VfsPath::Local(dir.join("a.tar"))), inner: "member.txt".into() };
        let copy = session.local_copy(&member, mc_session::CopyPolicy::AtEnd).await.unwrap();
        let copied = copy.path().to_path_buf();
        let cmd = format!("sleep 0.2; echo changed >> {}", copied.display());
        let (_run, _, _, mut events) = session.run(&spec(&cmd), vec![copy]).await.unwrap();
        let returned = event_where(&mut events, 10000, |event| matches!(event, mc_session::run::RunEvent::CopiesReturned(_))).await;
        let Some(mc_session::run::RunEvent::CopiesReturned(failures)) = returned else { panic!("невдале повернення копії Run — подією") };
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].place, member);
        assert!(std::fs::read_to_string(&failures[0].kept).unwrap().contains("changed"), "копію лишено людині");
        std::fs::remove_dir_all(failures[0].kept.parent().unwrap()).ok();
        drop((held, again));
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// bigjob screen-cache EK-5: Opsbox упав і піднявся — сесія повертається
/// з диска. Своє вікно отримує `Restored`; список відкритих файлів, точка
/// повернення й незбережене на місці, процесів сесії нема. Друга сесія з
/// тим самим файлом після перезапуску знову в тому самому буфері.
#[test]
fn сесія_переживає_перезапуск_opsbox() {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-restart-{}", opsbox.id));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"aaa\n").unwrap();
    std::fs::write(dir.join("b.txt"), b"bbb\n").unwrap();
    let (a, b) = (mc_vfs::VfsPath::Local(dir.join("a.txt")), mc_vfs::VfsPath::Local(dir.join("b.txt")));
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        host.set_return_point("active=left\nscreen=file:1\n").await;
        let (opened_a, _) = open_doc(&host, &a).await;
        let (opened_b, _) = open_doc(&host, &b).await;
        let mut buffer = text::Buffer::new_normalized(
            clock::ReplicaId::new(opened_a.replica),
            text::BufferId::new(opened_a.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(opened_a.text.as_str()),
        );
        let op = buffer.edit([(0..0, "edited ")]);
        opened_a.document.edit(&[op], &[0]).await;
        // Друге вікно з тим самим файлом.
        let (second, _second_child) = opsbox.connect(&ex, None, "desktop").await;
        let (host2, id2, _) = take(&second, Take::New, 2).await.unwrap();
        let (other_a, _) = open_doc(&host2, &a).await;
        // Записи на диск — чергою, без fsync: дати їй дійти.
        sleep(500).await;
        // Opsbox падає.
        for pid in opsbox.serve_pids() {
            let _ = std::process::Command::new("kill").arg("-9").arg(pid.to_string()).status();
        }
        first_child.cut();
        drop((first, second, host, host2, opened_a.document, opened_b.document, other_a.document));
        sleep(500).await;
        // Те саме вікно повертається: `ensure` піднімає новий Opsbox.
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let taken = again.take(Take::Resume(id), 1).await.unwrap();
        assert_eq!(taken.kind, mc_session::TakeKind::Restored, "процесів сесії вже нема");
        assert_eq!(taken.return_point, "active=left\nscreen=file:1\n");
        // Shells загинули разом зі старим Opsbox: перший відкриє вікно (SL-14.1).
        let session = mc_session::Session::new();
        session.bind(taken.host.clone(), id);
        assert!(session.adopt().await, "Shells у піднятій сесії нема");
        let entries = taken.host.documents().list().await.unwrap();
        let places: Vec<_> = entries.iter().map(|entry| (entry.entry, entry.place.clone(), entry.dirty)).collect();
        assert_eq!(places, vec![(opened_a.entry, a.clone().into(), true), (opened_b.entry, b.clone().into(), false)]);
        assert_eq!(entries[0].others, 1, "буфер чернетки — і в пункті другої сесії");
        let (reopened, _) = open_doc(&taken.host, &a).await;
        assert_eq!(reopened.entry, opened_a.entry, "той самий пункт");
        let mut text = text::Buffer::new_normalized(
            clock::ReplicaId::new(reopened.replica),
            text::BufferId::new(reopened.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(reopened.text.as_str()),
        );
        text.apply_ops(reopened.ops.iter().cloned());
        assert_eq!(text.text(), "edited aaa\n", "незбережене пережило перезапуск");
        // Друга сесія — у списку незайнятих, з новим номером нових сесій більшим.
        let listed = sessions(&again).await;
        assert!(listed.iter().any(|s| s.0 == id2 && !s.3), "{listed:?}");
        let (fresh, _fresh_child) = opsbox.connect(&ex, None, "laptop").await;
        let (_, new_id, _) = take(&fresh, Take::New, 3).await.unwrap();
        assert!(new_id > id2, "номер нової сесії більший за прочитані");
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// R-09, P-4.6: сокет Opsbox зник, а сам Opsbox живий — у ньому сесія без
/// вікна. Наступне вікно запускає новий Opsbox, і той вбиває попередника, а
/// вже потім піднімає сесії з диска: Opsbox прогону один, сесія повертається
/// з того, що попередник записав до `SIGTERM`, а нова сесія не дістає номера
/// старої.
#[test]
fn новий_opsbox_вбиває_попередника_без_сокета() {
    let opsbox = Opsbox::new();
    let state = std::env::temp_dir().join(format!("zmc-state-{}", opsbox.id)).join("zmc");
    let pid_file = || std::fs::read_to_string(state.join("opsbox.pid")).unwrap().trim().parse::<u32>().unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        host.set_return_point("active=left\n").await;
        // Записи на диск — чергою, без fsync: дати їй дійти.
        sleep(500).await;
        // Вікно зникає: сесія живе без нього (P-4.7).
        first_child.cut();
        drop((first, host));
        let old = opsbox.serve_pids();
        assert_eq!(old.len(), 1, "{old:?}");
        assert_eq!(pid_file(), old[0]);
        std::fs::remove_file(state.join("opsbox.sock")).unwrap();
        // Сокет не відповідає — `ensure` запускає новий Opsbox.
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let now = opsbox.serve_pids();
        assert_eq!(now.len(), 1, "один Opsbox: {old:?} → {now:?}");
        assert_ne!(now, old, "попередника вбито");
        assert_eq!(pid_file(), now[0]);
        let taken = again.take(Take::Resume(id), 1).await.unwrap();
        assert_eq!(taken.kind, mc_session::TakeKind::Restored, "сесію піднято з диска");
        assert_eq!(taken.return_point, "active=left\n");
        let listed = sessions(&again).await;
        assert_eq!(listed.iter().filter(|s| s.0 == id).count(), 1, "{listed:?}");
        let (fresh, _fresh_child) = opsbox.connect(&ex, None, "desktop").await;
        let (_, new_id, _) = take(&fresh, Take::New, 2).await.unwrap();
        assert!(new_id > id, "номер нової сесії більший за прочитані");
    }));
}

/// R-12 (261124), P-4.6: pid-файл пережив перезавантаження, і його номер
/// дістався процесу людини. Новий Opsbox попередником його не вважає: процес
/// живий після старту, а pid-файл називає вже новий Opsbox.
#[test]
fn застарілий_pid_файл_не_вбиває_чужий_процес() {
    let opsbox = Opsbox::new();
    let state = std::env::temp_dir().join(format!("zmc-state-{}", opsbox.id)).join("zmc");
    std::fs::create_dir_all(&state).unwrap();
    let mut stranger = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    std::fs::write(state.join("opsbox.pid"), format!("{}\n", stranger.id())).unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (link, _child) = opsbox.connect(&ex, None, "laptop").await;
        take(&link, Take::New, 1).await.unwrap();
    }));
    assert!(stranger.try_wait().unwrap().is_none(), "процес людини живий");
    let now = opsbox.serve_pids();
    let named = std::fs::read_to_string(state.join("opsbox.pid")).unwrap().trim().parse::<u32>().unwrap();
    assert_eq!(now, vec![named]);
    stranger.kill().ok();
    stranger.wait().ok();
}

/// R-15, P-5.5: на сокеті Opsbox іншої збірки, у ньому сесія без вікна. Для
/// нового вікна це те саме, що Opsbox нема: `ensure` запускає `serve` своєї
/// збірки, той зупиняє попередника за pid-файлом і піднімає сесії з диска, і
/// вікно отримує нову сесію. Іншу збірку називає підставний сокет перед
/// справжнім Opsbox: сам Opsbox збірку не підробляє.
#[test]
fn opsbox_іншої_збірки_заміщає_нове_вікно() {
    let opsbox = Opsbox::new();
    let state = std::env::temp_dir().join(format!("zmc-state-{}", opsbox.id)).join("zmc");
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        host.set_return_point("active=left\n").await;
        sleep(500).await;
        first_child.cut();
        drop((first, host));
        let old = opsbox.serve_pids();
        assert_eq!(old.len(), 1, "{old:?}");
        // Сокет старого Opsbox відповідає іншою збіркою; pid-файл і далі
        // називає його.
        std::fs::remove_file(state.join("opsbox.sock")).unwrap();
        let other = std::os::unix::net::UnixListener::bind(state.join("opsbox.sock")).unwrap();
        std::thread::spawn(move || {
            use std::io::Write as _;
            for mut stream in other.incoming().flatten() {
                let _ = stream.write_all(b"zmc-opsbox 0.0.0-other\n");
            }
        });
        let (fresh, _fresh_child) = opsbox.connect(&ex, None, "desktop").await;
        let now = opsbox.serve_pids();
        assert_eq!(now.len(), 1, "один Opsbox: {old:?} → {now:?}");
        assert_ne!(now, old, "старий Opsbox завершено");
        let (_, new_id, _) = take(&fresh, Take::New, 2).await.unwrap();
        assert!(new_id > id, "нова сесія");
        let listed = sessions(&fresh).await;
        assert!(listed.iter().any(|s| s.0 == id), "сесію старого піднято з диска: {listed:?}");
        // Своя сесія після обриву — у тому Opsbox, що є: тепер це новий.
        let (again, _child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let taken = again.take(Take::Resume(id), 1).await.unwrap();
        assert_eq!(taken.kind, mc_session::TakeKind::Restored);
        assert_eq!(taken.return_point, "active=left\n");
    }));
}

/// R-28, P-5.5, WB-4.1: вікно, що пережило оновлення пакета, іде по нову
/// сесію, а бінарник Opsbox на диску вже новий. Такий `ensure` Opsbox іншої
/// збірки не заміщає: вікно під'єднується до нього, і процес Opsbox (зі Shells і Runs інших
/// вікон) живе далі. Збірку Pult і старого Opsbox називає підставний сокет.
#[test]
fn вікно_іншої_збірки_не_заміщає_opsbox() {
    let opsbox = Opsbox::new();
    let state = std::env::temp_dir().join(format!("zmc-state-{}", opsbox.id)).join("zmc");
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, _first_child) = opsbox.connect(&ex, None, "laptop").await;
        take(&first, Take::New, 1).await.unwrap();
        let old = opsbox.serve_pids();
        assert_eq!(old.len(), 1, "{old:?}");
        std::fs::remove_file(state.join("opsbox.sock")).unwrap();
        let other = std::os::unix::net::UnixListener::bind(state.join("opsbox.sock")).unwrap();
        std::thread::spawn(move || {
            use std::io::Write as _;
            for mut stream in other.incoming().flatten() {
                let _ = stream.write_all(b"zmc-opsbox 0.0.0-other\n");
            }
        });
        let _ = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"))
            .args(["ensure", "--build", "0.0.0-other"])
            .env("ZMC_TMPDIR", std::env::temp_dir().join(format!("zmc-run-{}", opsbox.id)))
            .env("XDG_STATE_HOME", std::env::temp_dir().join(format!("zmc-state-{}", opsbox.id)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(opsbox.serve_pids(), old, "Opsbox не заміщено");
        drop(first);
    }));
}

/// Файли `.draft` під каталогом стану прогону.
fn drafts(opsbox: &Opsbox) -> usize {
    fn walk(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| {
            let path = entry.path();
            if path.is_dir() { walk(&path) } else { usize::from(path.extension().is_some_and(|ext| ext == "draft")) }
        }).sum()
    }
    walk(&std::env::temp_dir().join(format!("zmc-state-{}", opsbox.id)))
}

/// Сесія, піднята з диска, закривається як жива (bigjob screen-cache EK-4.4)
/// і зі списку (F8), і простоєм: каталог сесії й чернетка файла, що стояв
/// лише в ній, зникають; буфер, який тримає й друга сесія, лишається з
/// правками.
#[test]
fn сесія_з_диска_закривається_списком_цілком() {
    сесія_з_диска_закривається(false);
}

#[test]
fn сесія_з_диска_закривається_простоєм_цілком() {
    сесія_з_диска_закривається(true);
}

fn сесія_з_диска_закривається(idle: bool) {
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-reclose-{}", opsbox.id));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"aaa\n").unwrap();
    std::fs::write(dir.join("b.txt"), b"bbb\n").unwrap();
    let (a, b) = (mc_vfs::VfsPath::Local(dir.join("a.txt")), mc_vfs::VfsPath::Local(dir.join("b.txt")));
    let edit = |doc: &Doc| {
        let mut buffer = text::Buffer::new_normalized(
            clock::ReplicaId::new(doc.replica),
            text::BufferId::new(doc.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(doc.text.as_str()),
        );
        buffer.edit([(0..0, "edited ")])
    };
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (first, first_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&first, Take::New, 1).await.unwrap();
        let (opened_a, _) = open_doc(&host, &a).await;
        let (opened_b, _) = open_doc(&host, &b).await;
        opened_a.document.edit(&[edit(&opened_a)], &[0]).await;
        opened_b.document.edit(&[edit(&opened_b)], &[0]).await;
        let (second, second_child) = opsbox.connect(&ex, None, "desktop").await;
        let (host2, id2, _) = take(&second, Take::New, 2).await.unwrap();
        let (other_b, _) = open_doc(&host2, &b).await;
        sleep(1500).await;
        assert_eq!(drafts(&opsbox), 2, "чернетки a і b");
        for pid in opsbox.serve_pids() {
            let _ = std::process::Command::new("kill").arg("-9").arg(pid.to_string()).status();
        }
        first_child.cut();
        second_child.cut();
        drop((first, second, host, host2, opened_a.document, opened_b.document, other_b.document));
        sleep(500).await;
        let sessions_dir = std::env::temp_dir().join(format!("zmc-state-{}", opsbox.id)).join("zmc/sessions");
        if idle {
            // Простою — на секунду менше за добу (P-4.7).
            let conf = sessions_dir.join(id.to_string()).join("session.conf");
            let text = std::fs::read_to_string(&conf).unwrap();
            let text: String = text.lines().map(|line| if line.starts_with("idle=") { "idle=86399\n".to_string() } else { format!("{line}\n") }).collect();
            std::fs::write(&conf, text).unwrap();
        }
        // Новий Opsbox піднімає обидві сесії з диска; першу закриває список
        // чи простій.
        let (again, _child) = opsbox.connect(&ex, None, "laptop").await;
        if !idle {
            let listed = sessions(&again).await;
            assert!(listed.iter().any(|s| s.0 == id) && listed.iter().any(|s| s.0 == id2), "{listed:?}");
            assert_eq!(again.close_session(id).await.unwrap(), mc_session::SessionClosed::Closed, "покинута — closed");
        }
        assert!(wait_gone(&sessions_dir.join(id.to_string())).await, "каталог сесії зник");
        // Номер закритої сесії процес пам'ятає з причиною (PT-5.4).
        let why = if idle { mc_session::SessionEnd::Idle } else { mc_session::SessionEnd::ClosedFromList };
        let (late, _late_child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let refused = take(&late, Take::Resume(id), 1).await.err().unwrap();
        assert!(matches!(refused, TakeError::Ended(got) if got == why), "{refused:?}");
        let (late, _late_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let refused = take(&late, Take::Pickup { id, take: false }, 3).await.err().unwrap();
        assert!(matches!(refused, TakeError::Ended(got) if got == why), "{refused:?}");
        assert!(sessions_dir.join(id2.to_string()).exists(), "каталог другої сесії на місці");
        assert_eq!(drafts(&opsbox), 1, "чернетка a зникла, b — лишилась");
        let (resumed, _resumed_child) = opsbox.connect(&ex, Some(id2), "desktop").await;
        let (taken_host, _, _) = take(&resumed, Take::Resume(id2), 2).await.unwrap();
        let (reopened, _) = open_doc(&taken_host, &b).await;
        let mut text = text::Buffer::new_normalized(
            clock::ReplicaId::new(reopened.replica),
            text::BufferId::new(reopened.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(reopened.text.as_str()),
        );
        text.apply_ops(reopened.ops.iter().cloned());
        assert_eq!(text.text(), "edited bbb\n", "правки b на місці");
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// Заглушка з'єднання для тестів обриву (PT-10.1, `link`): `on` — байти в
/// цей бік не доходять. Читання відкидає прочитане (відповідь Opsbox
/// «загубилась»), запис ковтає написане (запит «не дійшов»); кінець потоку —
/// як був, тож обрив клієнт бачить.
struct Muted<T> {
    inner: T,
    on: Rc<std::cell::Cell<bool>>,
}

impl<T: futures::AsyncRead + Unpin> futures::AsyncRead for Muted<T> {
    fn poll_read(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut [u8]) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        loop {
            let read = std::task::ready!(std::pin::Pin::new(&mut this.inner).poll_read(cx, buf))?;
            if read == 0 || !this.on.get() {
                return std::task::Poll::Ready(Ok(read));
            }
        }
    }
}

impl<T: futures::AsyncWrite + Unpin> futures::AsyncWrite for Muted<T> {
    fn poll_write(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        if this.on.get() {
            return std::task::Poll::Ready(Ok(buf.len()));
        }
        std::pin::Pin::new(&mut this.inner).poll_write(cx, buf)
    }

    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_close(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_close(cx)
    }
}

/// З'єднання тесту обриву: Opsbox з домівкою `home`, заглушки відповідей
/// (`deaf`) і запитів (`mute`).
struct Link {
    camp: CampLink,
    child: common::Wire,
    deaf: Rc<std::cell::Cell<bool>>,
    mute: Rc<std::cell::Cell<bool>>,
}

impl Link {
    /// Обрив: клієнт це бачить.
    async fn cut(self, session: &mc_session::Session) {
        self.child.cut();
        drop(self.camp);
        sleep(300).await;
        session.unbind();
    }
}

impl Opsbox {
    async fn link(&self, ex: &smol::LocalExecutor<'_>, resume: Option<u64>, home: &std::path::Path) -> Link {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"));
        command.arg("ensure");
        if resume.is_none() {
            command.args(["--build", mc_proto::BUILD]);
        }
        command
            .env("HOME", home)
            .env_remove("PROMPT_COMMAND")
            .env_remove("HISTFILE")
            .env("ZMC_TMPDIR", std::env::temp_dir().join(format!("zmc-run-{}", self.id)))
            .env("XDG_STATE_HOME", std::env::temp_dir().join(format!("zmc-state-{}", self.id)));
        let mut child = common::enter(&mut command, resume);
        let (reader, writer, raw) = child.halves();
        let (deaf, mute) = (Rc::new(std::cell::Cell::new(false)), Rc::new(std::cell::Cell::new(false)));
        let stdin = Muted { inner: writer, on: mute.clone() };
        let stdout = Muted { inner: reader, on: deaf.clone() };
        let (connection, driver) = mc_session::connect_stream(stdout, stdin);
        ex.spawn(async move {
            driver.await;
            drop(raw);
        })
        .detach();
        let camp = CampLink::hello_as(connection, "laptop", mc_proto::BUILD).await.unwrap();
        Link { camp, child, deaf, mute }
    }

    /// Домівка тестів обриву: простий `.bashrc` для Shells.
    fn home(&self) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!("zmc-home-{}", self.id));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".bashrc"), "PS1='$ '\n").unwrap();
        home
    }
}

/// Сесія тесту обриву: нова сесія на з'єднанні, прив'язана, з Runner.
async fn bound_session(ex: &smol::LocalExecutor<'_>, link: &Link) -> (mc_session::Session, u64) {
    let (host, id, _) = take(&link.camp, Take::New, mc_session::window_number()).await.unwrap();
    let session = mc_session::Session::new();
    session.bind(host, id);
    spawn_session_work(ex, &session);
    drop(session.start_runner(0));
    (session, id)
}

/// Повернення у свою сесію на новому з'єднанні.
async fn resume(opsbox: &Opsbox, ex: &smol::LocalExecutor<'_>, session: &mc_session::Session, id: u64, home: &std::path::Path) -> Link {
    let link = opsbox.link(ex, Some(id), home).await;
    let (host, ..) = take(&link.camp, Take::Resume(id), mc_session::window_number()).await.unwrap();
    session.rebind(host, id).await;
    link
}

/// R-114, PT-4.6: запит `Runner.run` дійшов, а відповідь загубилась в обриві
/// — запуск чекає переприв'язки й після неї стає дзеркалом того самого Run,
/// без помилки; рядок виконано раз.
#[test]
fn запуск_чия_відповідь_загубилась_стає_дзеркалом() {
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    let marker = home.join("ran");
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, id) = bound_session(&ex, &link).await;
        link.deaf.set(true);
        let launch = ex.spawn(session.run(&spec(&format!("echo x >> {}; sleep 30", marker.display())), Vec::new()));
        sleep(1500).await;
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x\n", "Run пішов");
        link.cut(&session).await;
        let _link = resume(&opsbox, &ex, &session, id, &home).await;
        let (_mirror, run, _, mut events) = launch.await.expect("запуск став дзеркалом, а не помилкою");
        let started = event_where(&mut events, 3000, |e| matches!(e, mc_session::run::RunEvent::Started { .. })).await;
        assert!(started.is_some(), "знімок того самого Run — у канал запуску");
        let runs = session.runner().unwrap().list().await.unwrap();
        assert_eq!(runs.iter().map(|info| info.id).collect::<Vec<_>>(), [run], "один Run");
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x\n", "рядок виконано раз");
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// R-04, PT-3.18: обрив з відкритими Shells — після повернення дзеркало
/// підключається само: команда йде, події й кадри доходять; Shell, що
/// вийшов під час обриву, дає `Ended` з причиною.
#[test]
fn shells_переживають_обрив() {
    use mc_session::shell::{CommandOutcome, ShellEvent, ShellSpec};
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, id) = bound_session(&ex, &link).await;
        let spec = ShellSpec { dir: home.clone(), cols: 80, rows: 24, palette: None };
        let (live, live_id, mut live_events) = session.open_shell(&spec).await.unwrap();
        let (dying, _, mut dying_events) = session.open_shell(&spec).await.unwrap();
        for events in [&mut live_events, &mut dying_events] {
            assert!(next_where(events, 20_000, |e| matches!(e, ShellEvent::Prompt { .. })).await.is_some(), "запрошення");
        }
        let mut frames = live.canvas(None);
        assert!(matches!(dying.command("sleep 1; exit", false).await, CommandOutcome::Started(_)));
        link.cut(&session).await;
        while frames.try_recv().is_ok() {}
        sleep(1500).await;
        let _link = resume(&opsbox, &ex, &session, id, &home).await;
        let ended = next_where(&mut dying_events, 5000, |e| matches!(e, ShellEvent::Ended(_))).await;
        assert!(matches!(ended, Some(ShellEvent::Ended(ref reason)) if reason == mc_session::shell::ENDED_DISCONNECTED), "{ended:?}");
        let outcome = live.command("echo back", false).await;
        assert!(matches!(outcome, CommandOutcome::Started(_)), "команда після повернення: {outcome:?}");
        assert!(next_where(&mut live_events, 10_000, |e| matches!(e, ShellEvent::Finished { code: 0, .. })).await.is_some(), "події доходять");
        let frame = futures::future::select(Box::pin(frames.next()), Box::pin(sleep(5000))).await;
        assert!(matches!(frame, futures::future::Either::Left((Some(_), _))), "кадри доходять");
        let shells: Vec<u64> = session.shells_list().await.unwrap().iter().map(|info| info.id).collect();
        assert_eq!(shells, [live_id], "лишився один Shell");
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// R-124, R-125, PT-6.2, PT-6.3: копіювання, чий запит не дійшов, — після
/// повернення `Finished` з помилкою «не дійшло»; копіювання, чия відповідь
/// загубилась, — та сама операція за ключем, питання приходить знову;
/// Suspend, натиснутий без з'єднання, доходить на підключенні.
#[test]
fn операції_після_обриву_звіряються_ключем() {
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    let dir = home.join("ops");
    std::fs::create_dir_all(dir.join("to")).unwrap();
    for name in ["a", "b"] {
        std::fs::write(dir.join(name), b"new").unwrap();
        std::fs::write(dir.join("to").join(name), b"old").unwrap();
    }
    std::fs::write(dir.join("c"), b"new").unwrap();
    let copy = |name: &str| mc_session::OpStart::Copy {
        sources: vec![mc_vfs::VfsPath::Local(dir.join(name))],
        target: mc_vfs::VfsPath::Local(dir.join("to")),
        mode: mc_fileops::Mode::Copy,
        masks: mc_fileops::Masks::default(),
        options: mc_fileops::Options::default(),
    };
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, id) = bound_session(&ex, &link).await;
        // A: номер відомий, чекає «File exists»; Suspend — без з'єднання.
        let mut a = session.start_operation(copy("a"), "Copy: a", false);
        ex.spawn(std::mem::replace(&mut a.drive, Box::pin(async {}))).detach();
        let _a_unanswered = conflict(&mut a.requests).await;
        // B: запит дійшов, відповідь — ні.
        link.deaf.set(true);
        let mut b = session.start_operation(copy("b"), "Copy: b", false);
        ex.spawn(std::mem::replace(&mut b.drive, Box::pin(async {}))).detach();
        sleep(500).await;
        // C: запит не дійшов (відповіді й далі не доходять: потік від
        // Opsbox уже без меж кадрів).
        link.mute.set(true);
        let mut c = session.start_operation(copy("c"), "Copy: c", false);
        ex.spawn(std::mem::replace(&mut c.drive, Box::pin(async {}))).detach();
        sleep(300).await;
        link.cut(&session).await;
        a.mirror.cancel().set_suspended(true);
        let _link = resume(&opsbox, &ex, &session, id, &home).await;
        // C: «не дійшло» — питанням помилки без Retry (Skip, Abort), далі
        // кінець з помилкою.
        let failed = async {
            while let Some(ask) = c.requests.next().await {
                if let mc_session::OpAsk::Ask { ask: mc_fileops::Request::Query { kind: mc_fileops::QueryKind::Failed, text, reply }, .. } = ask {
                    let _ = reply.send(1);
                    return Some(text);
                }
            }
            None
        };
        let text = futures::future::select(Box::pin(failed), Box::pin(async { sleep(5000).await; None })).await.factor_first().0;
        assert_eq!(text.as_deref(), Some(mc_session::OPERATION_NOT_REACHED));
        let finished = async {
            while let Some(progress) = c.progress.next().await {
                if let mc_fileops::Progress::Finished { errors, .. } = progress {
                    return Some(errors);
                }
            }
            None
        };
        assert_eq!(futures::future::select(Box::pin(finished), Box::pin(async { sleep(5000).await; None })).await.factor_first().0, Some(1));
        // B: та сама операція за ключем, питання — знову.
        let _b_again = conflict(&mut b.requests).await;
        assert!(b.mirror.id().is_some(), "дзеркало знайшло свою операцію");
        let state = session.session_state().await.unwrap();
        assert_eq!(state.operations.len(), 2, "A і B, без другої B і без C: {:?}", state.operations);
        // A: Suspend дійшов.
        let mut suspended = false;
        for _ in 0..30 {
            let state = session.session_state().await.unwrap();
            suspended = state.operations.iter().any(|op| Some(op.id) == a.mirror.id() && op.suspended);
            if suspended {
                break;
            }
            sleep(100).await;
        }
        assert!(suspended, "Suspend без з'єднання дійшов на підключенні");
        assert!(!dir.join("to/c").exists(), "C не виконувалась");
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// R-138, PT-6.27: підсумок скінченої операції, забутий вікном без
/// з'єднання, Opsbox забуває на першому підключенні — дзеркало вікно вже
/// кинуло, його тримає сесія.
#[test]
fn забування_операції_без_з_єднання_доходить() {
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    let dir = home.join("forget");
    std::fs::create_dir_all(dir.join("to")).unwrap();
    std::fs::write(dir.join("a"), b"new").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, id) = bound_session(&ex, &link).await;
        let start = mc_session::OpStart::Copy {
            sources: vec![mc_vfs::VfsPath::Local(dir.join("a"))],
            target: mc_vfs::VfsPath::Local(dir.join("to")),
            mode: mc_fileops::Mode::Copy,
            masks: mc_fileops::Masks::default(),
            options: mc_fileops::Options::default(),
        };
        let mut started = session.start_operation(start, "Copy: a", false);
        ex.spawn(std::mem::replace(&mut started.drive, Box::pin(async {}))).detach();
        let finished = async {
            while let Some(progress) = started.progress.next().await {
                if let mc_fileops::Progress::Finished { errors, .. } = progress {
                    return Some(errors);
                }
            }
            None
        };
        assert_eq!(futures::future::select(Box::pin(finished), Box::pin(async { sleep(5000).await; None })).await.factor_first().0, Some(0));
        assert_eq!(session.session_state().await.unwrap().operations.len(), 1, "підсумок чекає вікна");
        link.cut(&session).await;
        // Вікно застосувало підсумок без з'єднання й кинуло дзеркало.
        started.mirror.forget().await;
        drop(started);
        let _link = resume(&opsbox, &ex, &session, id, &home).await;
        let mut left = usize::MAX;
        for _ in 0..30 {
            left = session.session_state().await.unwrap().operations.len();
            if left == 0 {
                break;
            }
            sleep(100).await;
        }
        assert_eq!(left, 0, "forget без з'єднання дійшов на підключенні");
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// Подія Shell, що задовольняє `want`, за `ms` мілісекунд.
async fn next_where(events: &mut futures::channel::mpsc::UnboundedReceiver<mc_session::shell::ShellEvent>, ms: u64, want: impl Fn(&mc_session::shell::ShellEvent) -> bool) -> Option<mc_session::shell::ShellEvent> {
    let found = async {
        while let Some(event) = events.next().await {
            if want(&event) {
                return Some(event);
            }
        }
        None
    };
    futures::future::select(Box::pin(found), Box::pin(async {
        sleep(ms).await;
        None
    }))
    .await
    .factor_first()
    .0
}

/// R-119, PT-5.1: пункт закрито у фазі `Bound`, а з'єднання вже мертве
/// (запит не дійшов) — закриття лишається в черзі звільнень і доходить на
/// кроці 1 переприв'язки: після повернення пункту в списку сесії нема.
#[test]
fn закриття_пункту_на_мертвому_зєднанні_доходить() {
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    std::fs::write(home.join("doc.txt"), b"doc\n").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, id) = bound_session(&ex, &link).await;
        let place: mc_vfs::DocPlace = mc_vfs::VfsPath::Local(home.join("doc.txt")).into();
        let mc_session::document::Added::Fresh(key) = session.add_entry(&place, mc_session::document::EntryHow::Edit).reply.await.unwrap() else { panic!("новий пункт") };
        assert_eq!(session.session_state().await.unwrap().entries.len(), 1);
        link.mute.set(true);
        ex.spawn(key.close(true, None)).detach();
        sleep(300).await;
        link.cut(&session).await;
        let _link = resume(&opsbox, &ex, &session, id, &home).await;
        let entries = session.session_state().await.unwrap().entries;
        assert!(entries.is_empty(), "пункт закрито чергою після повернення: {:?}", entries.iter().map(|e| e.place.clone()).collect::<Vec<_>>());
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// PT-5.13, PT-4.11: копія, яку вікно лишило людині (`keep`) без з'єднання,
/// відпускається на кроці 1 переприв'язки на копії, знайденій за номером
/// (`Files.getCopy`), — файл лишається, а звірка `held` його не чіпає; копія,
/// створена до обриву, переходить до Run, запущеного після повернення.
#[test]
fn копії_після_обриву_знаходяться_за_номером() {
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, id) = bound_session(&ex, &link).await;
        let kept = session.temp_copy(std::ffi::OsStr::new("kept"), b"kept", false).await.unwrap();
        let held = session.temp_copy(std::ffi::OsStr::new("held"), b"held", false).await.unwrap();
        let held_path = held.path().to_path_buf();
        link.cut(&session).await;
        let kept_path = kept.keep();
        let _link = resume(&opsbox, &ex, &session, id, &home).await;
        assert_eq!(session.id(), Some(id), "переприв'язка дійшла до кінця");
        sleep(300).await;
        assert!(kept_path.exists(), "копію лишено людині чергою звільнень, held її не прибрав");
        assert!(held_path.exists(), "утримана копія живе");
        let out = home.join("out");
        let cmd = format!("cat {} > {}", held_path.display(), out.display());
        let (_run, _, _, mut events) = session.run(&spec(&cmd), vec![held]).await.unwrap();
        let finished = event_where(&mut events, 10000, |event| matches!(event, mc_session::run::RunEvent::Finished(_))).await;
        assert!(finished.is_some(), "Run скінчився");
        assert_eq!(std::fs::read(&out).unwrap(), b"held", "копія з попереднього з'єднання перейшла до Run");
        assert!(wait_gone(&held_path).await, "копію прибрав Run на своєму кінці");
        std::fs::remove_dir_all(kept_path.parent().unwrap()).ok();
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// R-120, PT-5.2: правки, що пішли в мертве з'єднання на двох обривах
/// поспіль, після кожного повернення доходять зі своїми мітками кроків —
/// кроки не злились, і Undo скасовує лише останній.
#[test]
fn правки_двох_обривів_не_зливаються() {
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    std::fs::write(home.join("doc.txt"), b"doc\n").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let mut link = opsbox.link(&ex, None, &home).await;
        let (session, id) = bound_session(&ex, &link).await;
        let path = mc_vfs::VfsPath::Local(home.join("doc.txt"));
        let mc_session::document::Added::Fresh(key) = session.add_entry(&path.clone().into(), mc_session::document::EntryHow::Edit).reply.await.unwrap() else { panic!("новий пункт") };
        let (mirror, opened, _events) = session.open_document(&key, "", 0).await.unwrap();
        let mut buffer = text::Buffer::new_normalized(
            clock::ReplicaId::new(opened.replica),
            text::BufferId::new(opened.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(opened.text.as_str()),
        );
        buffer.apply_ops(opened.ops.iter().cloned());
        let buffer = std::rc::Rc::new(std::cell::RefCell::new(buffer));
        mirror.set_source(std::rc::Rc::new(TestBuffer(buffer.clone())));
        for (step, word) in [(1, "one "), (2, "two ")] {
            // Ворота відчинено, а запит не доходить: правка «пішла».
            link.mute.set(true);
            let op = buffer.borrow_mut().edit([(0..0, word)]);
            mirror.edit(&[op], step).await;
            sleep(200).await;
            link.cut(&session).await;
            link = resume(&opsbox, &ex, &session, id, &home).await;
            for _ in 0..50 {
                if mirror.is_open() {
                    break;
                }
                sleep(100).await;
            }
            assert!(mirror.is_open(), "дзеркало підключилось");
        }
        let undone = mirror.undo(false).await.unwrap().expect("є що скасовувати");
        buffer.borrow_mut().apply_ops(undone.ops);
        let options = mc_session::document::SaveOptions { check_modified: true };
        assert!(matches!(mirror.save(&options).await.unwrap(), mc_session::document::Saved::Saved(_)));
        assert_eq!(std::fs::read(home.join("doc.txt")).unwrap(), b"one doc\n", "Undo скасував лише правку другого обриву");
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// call-order CO-5.2, DJ-3.4: запит іде в мить виклику, а не на першому
/// опитуванні відповіді. Дві правки, яких ніхто не чекає, і Undo за ними:
/// Undo, дочеканий першим, бачить обидві правки й скасовує другу.
#[test]
fn undo_за_правками_без_очікування_по_порядку() {
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    std::fs::write(home.join("doc.txt"), b"doc\n").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, _id) = bound_session(&ex, &link).await;
        let path = mc_vfs::VfsPath::Local(home.join("doc.txt"));
        let mc_session::document::Added::Fresh(key) = session.add_entry(&path.clone().into(), mc_session::document::EntryHow::Edit).reply.await.unwrap() else { panic!("новий пункт") };
        let (mirror, opened, _events) = session.open_document(&key, "", 0).await.unwrap();
        let mut buffer = text::Buffer::new_normalized(
            clock::ReplicaId::new(opened.replica),
            text::BufferId::new(opened.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(opened.text.as_str()),
        );
        buffer.apply_ops(opened.ops.iter().cloned());
        let buffer = std::rc::Rc::new(std::cell::RefCell::new(buffer));
        mirror.set_source(std::rc::Rc::new(TestBuffer(buffer.clone())));
        let one = buffer.borrow_mut().edit([(0..0, "one ")]);
        let first = mirror.edit(&[one], 1);
        let two = buffer.borrow_mut().edit([(0..0, "two ")]);
        let second = mirror.edit(&[two], 2);
        let undo = mirror.undo(false);
        let undone = undo.await.unwrap().expect("правки дійшли раніше за Undo");
        first.await;
        second.await;
        buffer.borrow_mut().apply_ops(undone.ops);
        let options = mc_session::document::SaveOptions { check_modified: true };
        assert!(matches!(mirror.save(&options).await.unwrap(), mc_session::document::Saved::Saved(_)));
        assert_eq!(std::fs::read(home.join("doc.txt")).unwrap(), b"one doc\n", "Undo скасував другу правку");
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// call-order CO-2.1, CO-5.2: ввід дзеркала Shell нічого не повертає й іде
/// в мить виклику — шматки, послані поспіль без жодного очікування, і Ctl-d
/// за ними доходять до `cat` рівно в порядку посилання.
#[test]
fn ввід_дзеркала_shell_по_порядку() {
    use mc_session::shell::{CommandOutcome, ShellEvent, ShellSpec};
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, _id) = bound_session(&ex, &link).await;
        let spec = ShellSpec { dir: home.clone(), cols: 80, rows: 24, palette: None };
        let (shell, _, mut events) = session.open_shell(&spec).await.unwrap();
        assert!(next_where(&mut events, 20_000, |e| matches!(e, ShellEvent::Prompt { .. })).await.is_some(), "запрошення");
        let chunks: Vec<Vec<u8>> = (0..300).map(|n| format!("{n:04}\n").into_bytes()).collect();
        let want = chunks.concat();
        assert!(matches!(shell.command("cat > ~/mirror.out", false).await, CommandOutcome::Started(_)));
        for chunk in &chunks {
            shell.input(chunk);
        }
        shell.eof();
        let finished = next_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Finished { .. })).await;
        assert!(matches!(finished, Some(ShellEvent::Finished { code: 0, .. })), "cat скінчився на Ctl-d: {finished:?}");
        let got = std::fs::read(home.join("mirror.out")).unwrap();
        assert!(got == want, "порядок вводу: дійшло {} байтів із {}", got.len(), want.len());
    }));
    std::fs::remove_dir_all(&home).ok();
}

/// R-121, PT-5.3: F2, Alt-e (сторінка), правка й F2 одним пакетом, без
/// очікування відповідей, — записи по одному в порядку надходження: другий
/// не каже «modified in the meantime» і пише нову сторінку з правкою;
/// сторінка, змінена під час першого запису, ним не відкочується.
#[test]
fn записи_документа_йдуть_по_одному() {
    use mc_session::document::{SaveOptions, Saved};
    let opsbox = Opsbox::new();
    let dir = std::env::temp_dir().join(format!("zmc-writes-{}", opsbox.id));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("doc.txt"), b"doc\n").unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, ..) = take(&camp, Take::New, 1).await.unwrap();
        let path = mc_vfs::VfsPath::Local(dir.join("doc.txt"));
        let (doc, _events) = open_doc(&host, &path).await;
        let mut buffer = text::Buffer::new_normalized(clock::ReplicaId::new(doc.replica), text::BufferId::new(doc.buffer_id).unwrap(), text::LineEnding::Unix, text::Rope::from(doc.text.as_str()));
        buffer.apply_ops(doc.ops.iter().cloned());
        let options = SaveOptions { check_modified: true };
        let op = buffer.edit([(0..0, "ї ")]);
        // Запит іде в мить виклику (O-1.4a): порядок викликів — порядок запитів.
        let first = doc.document.save(&options);
        let charset = doc.document.set_charset("CP1251");
        let edited = doc.document.edit(&[op], &[1]);
        let second = doc.document.save(&options);
        let (first, charset, _, second) = futures::join!(first, charset, edited, second);
        charset.expect("CP1251 — відома кодова сторінка");
        assert!(matches!(first, Ok(Saved::Saved(_))), "{first:?}");
        assert!(matches!(second, Ok(Saved::Saved(_))), "другий запис — після першого: {second:?}");
        assert_eq!(std::fs::read(dir.join("doc.txt")).unwrap(), b"\xbf doc\n", "другий запис — нова сторінка з правкою");
        assert!(matches!(doc.document.save(&options).await, Ok(Saved::Saved(_))));
        assert_eq!(std::fs::read(dir.join("doc.txt")).unwrap(), b"\xbf doc\n", "сторінку перший запис не відкотив");
    }));
    std::fs::remove_dir_all(&dir).ok();
}

/// R-122, R-123, R-139, PT-5.4, PT-5.5, PT-5.14: `closeSession` своєї
/// сесії, яку з'єднання тримає, — `held` (своя закривається на `Session`);
/// `Session.close` відповідає `closed` після закриття, повтор — `gone`;
/// номер закритої сесії `Resume` і `Pickup` отримують `ended` з причиною;
/// після перезапуску Opsbox номер невідомий — `noSession`.
#[test]
fn закрита_сесія_каже_причину() {
    use mc_session::{SessionClose, SessionClosed, SessionEnd};
    let opsbox = Opsbox::new();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        // Ще одна сесія тримає Opsbox живим: без сесій він виходить сам.
        let (keep, _keep_child) = opsbox.connect(&ex, None, "laptop").await;
        let (_kept, ..) = take(&keep, Take::New, 9).await.unwrap();
        let (a, _a_child) = opsbox.connect(&ex, None, "laptop").await;
        let (host, id, _) = take(&a, Take::New, 1).await.unwrap();
        assert_eq!(a.close_session(id).await.unwrap(), SessionClosed::Held { machine: "laptop".into() }, "своя з вікном номером не закривається");
        assert_eq!(host.close().await.unwrap(), SessionClose::Closed, "своя — закрито");
        assert!(!sessions(&a).await.iter().any(|s| s.0 == id), "відповідь — після закриття");
        assert_eq!(host.close().await.unwrap(), SessionClose::Gone, "повтор — gone");
        assert_eq!(a.close_session(id).await.unwrap(), SessionClosed::Gone, "повтор номером — gone");
        let (b, _b_child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let refused = take(&b, Take::Resume(id), 1).await.err().unwrap();
        assert!(matches!(refused, TakeError::Ended(SessionEnd::ClosedByWindow)), "{refused:?}");
        let (c, _c_child) = opsbox.connect(&ex, Some(id), "desktop").await;
        let refused = take(&c, Take::Pickup { id, take: false }, 2).await.err().unwrap();
        assert!(matches!(refused, TakeError::Ended(SessionEnd::ClosedByWindow)), "{refused:?}");
        // Перезапуск: новий процес номера не знає.
        for pid in opsbox.serve_pids() {
            let _ = std::process::Command::new("kill").arg("-9").arg(pid.to_string()).status();
        }
        for _ in 0..50 {
            if opsbox.serve_pids().is_empty() {
                break;
            }
            sleep(100).await;
        }
        let (d, _d_child) = opsbox.connect(&ex, Some(id), "laptop").await;
        let refused = take(&d, Take::Resume(id), 1).await.err().unwrap();
        assert!(matches!(refused, TakeError::NoSession), "{refused:?}");
    }));
}

/// Виклик `zmc-cmd` до сокета сесії (CI-3.6–CI-3.9): статус і повідомлення.
async fn zmc_cmd(socket: std::path::PathBuf, command: &'static str, args: &'static [&'static str]) -> (u8, String) {
    smol::unblock(move || {
        use std::io::{BufRead as _, Write as _};
        let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        let mut frame = Vec::new();
        for item in ["zmc/1", command].into_iter().chain(args.iter().copied()) {
            frame.extend_from_slice(item.as_bytes());
            frame.push(0);
        }
        frame.push(0);
        stream.write_all(&frame).unwrap();
        let mut line = String::new();
        std::io::BufReader::new(stream).read_line(&mut line).unwrap();
        let (status, message) = line.trim_end_matches('\n').split_once(' ').unwrap();
        (status.parse().unwrap(), message.to_string())
    })
    .await
}

/// Поки умова не справдиться, але не довше за `ms`.
async fn until(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    while !done() {
        if start.elapsed() > std::time::Duration::from_millis(ms) {
            return false;
        }
        sleep(50).await;
    }
    true
}

/// R-108, PT-7.1–PT-7.5: виклик `zmc-cmd`, переказаний вікну перед обривом,
/// — одна відповідь після повернення, команда виконана раз; без приймача —
/// статус 1 одразу; підхоплення іншим вікном — статус 1 з причиною.
#[test]
fn виклик_zmc_cmd_переживає_обрив_вікна() {
    use mc_session::commands::{Call, CallReply};
    let opsbox = Opsbox::new();
    let home = opsbox.home();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let link = opsbox.link(&ex, None, &home).await;
        let (session, id) = bound_session(&ex, &link).await;
        let (socket, mut calls) = session.command_calls();
        let socket = socket.await.unwrap();
        // Вікно: прийняті виклики — у журнал, відповідь дає тест.
        let received: Rc<std::cell::RefCell<Vec<Call>>> = Rc::default();
        let journal = received.clone();
        ex.spawn(async move {
            while let Some(call) = calls.next().await {
                journal.borrow_mut().push(call);
            }
        })
        .detach();
        let first = ex.spawn(zmc_cmd(socket.clone(), "Cd", &["/tmp"]));
        assert!(until(5000, || received.borrow().len() == 1).await, "виклик дійшов до вікна");
        link.cut(&session).await;
        let (status, message) = zmc_cmd(socket.clone(), "Reread", &[]).await;
        assert_eq!((status, message.as_str()), (1, "The window of this session is not connected; the command did not run"));
        let _link = resume(&opsbox, &ex, &session, id, &home).await;
        sleep(500).await;
        assert_eq!(received.borrow().len(), 1, "повтор номера вдруге не виконується");
        let call = received.borrow_mut().pop().unwrap();
        assert_eq!((call.command.as_str(), call.args.as_slice()), ("Cd", ["/tmp".to_string()].as_slice()));
        call.reply.send(CallReply { message: "done".into(), ..CallReply::default() });
        let answered = futures::future::select(first, Box::pin(sleep(5000))).await;
        let futures::future::Either::Left((answer, _)) = answered else { panic!("відповіді нема") };
        assert_eq!(answer, (0, "done".to_string()), "одна відповідь після повернення");
        // Підхоплення іншим вікном: виклик старого — статус 1 з причиною.
        let second = ex.spawn(zmc_cmd(socket.clone(), "Reread", &[]));
        assert!(until(5000, || received.borrow().len() == 1).await, "другий виклик дійшов до вікна");
        let other = opsbox.link(&ex, Some(id), &home).await;
        take(&other.camp, Take::Pickup { id, take: true }, 77).await.unwrap();
        let answered = futures::future::select(second, Box::pin(sleep(5000))).await;
        let futures::future::Either::Left((answer, _)) = answered else { panic!("відповіді нема") };
        assert_eq!(answer, (1, "The window that received the command left the session before answering".to_string()));
    }));
    std::fs::remove_dir_all(&home).ok();
}
