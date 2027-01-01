//! Runner і Parent shell через справжній `zmc-opsbox` (bigjob
//! opsbox-protocol PT-4.3, PT-4.4, PT-4.5): канал Parent — записи, скасоване
//! доповнення не тримає черги Parent, невдалий старт Parent запам'ятовано. Кожен сценарій — свій Opsbox зі своєю
//! домівкою: `.bashrc` — частина сценарію.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

mod common;

use std::path::{Path, PathBuf};

use mc_session::run::Parsed;


/// Сесія в своєму Opsbox з домівкою, де `.bashrc` — `bashrc`.
fn with_host(bashrc: &str, body: impl AsyncFnOnce(mc_session::Host, PathBuf)) {
    let root = common::Scratch::new("runner");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".bashrc"), bashrc).unwrap();
    let mut child = common::enter(std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"))
        .arg("ensure")
        .env("HOME", &home)
        .env("ZMC_TMPDIR", root.path().join("run"))
        .env("XDG_STATE_HOME", root.path().join("state"))
        .env_remove("PROMPT_COMMAND")
        .env_remove("HISTFILE"), None);
    let executor = smol::LocalExecutor::new();
    smol::block_on(executor.run(async {
        let (connection, driver) = child.connection();
        executor.spawn(driver).detach();
        let camp = mc_session::CampLink::hello(connection, "").await.unwrap();
        let taken = camp.take(mc_session::Take::New, 1).await.unwrap();
        body(taken.host.clone(), home.clone()).await;
        taken.host.close().await.unwrap();
        drop(camp);
    }));
    child.cut();
}

/// Процес `pid` живий: є в `/proc` і не зомбі.
fn alive(pid: &str) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat.rsplit_once(')').is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z')),
        Err(_) => false,
    }
}

/// Усі процеси з файла номерів (якщо він є) за 5 с перестають жити.
async fn wait_dead(pids: &Path) {
    let list = std::fs::read_to_string(pids).unwrap_or_default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while list.lines().any(alive) {
        assert!(std::time::Instant::now() < deadline, "форк доповнення живий: {list:?}");
        smol::Timer::after(std::time::Duration::from_millis(50)).await;
    }
}

/// Кинути доповнення через `ms` мс; відповіло раніше — вада сценарію.
async fn cancel_after(runner: &mc_session::run::RunnerHandle, home: &Path, ms: u64) {
    let slow = Box::pin(runner.complete("slowcmd a", 9, home));
    let timer = smol::Timer::after(std::time::Duration::from_millis(ms));
    match futures::future::select(slow, timer).await {
        futures::future::Either::Left((done, _)) => panic!("доповнення відповіло: {:?}", done.map(|c| c.candidates)),
        futures::future::Either::Right((_, slow)) => drop(slow),
    }
}

/// Run з винятком SH-9.4 для `sleep`: розбір програм іде чергою Parent, тож
/// виняток застосовано, лише якщо черга вільна за `START_WAIT` (2 с).
async fn start_run(runner: &mc_session::run::RunnerHandle, home: &Path) -> (bool, std::time::Duration) {
    let spec = mc_session::run::RunSpec {
        cmd: "sleep 0".into(),
        dir: home.to_path_buf(),
        origin: mc_session::run::Origin::Prompt,
        keep_output: true,
        cols: 80,
        rows: 24,
        palette: None,
        prompt: String::new(),
        log_exceptions: vec!["sleep".into()],
        chat: String::new(),
    };
    let started = std::time::Instant::now();
    let (_, _, keep, _) = runner.run(&spec).await.unwrap();
    (keep, started.elapsed())
}

/// R-115, PT-4.4: доповнення Parent, скасоване до номера форку (Parent ще в
/// `_comp_load`) і після нього, — дерево форку вбито, а старт Run не чекає
/// доповнення зі `sleep 60`: виняток Runs застосовано.
#[test]
fn скасоване_доповнення_parent_не_тримає_старту_run() {
    let bashrc = "PS1='$ '\n_comp_load() { sleep 0.5; complete -F _slow \"$2\"; }\n_slow() { echo $BASHPID >> ~/slow.pids; sleep 60; COMPREPLY=(never); }\n";
    with_host(bashrc, async |host, home| {
        let (runner, _) = host.runner(0);
        assert!(runner.environment().await.is_ok(), "Parent стартував");
        // Скасоване до номера форку.
        cancel_after(&runner, &home, 200).await;
        let (keep, took) = start_run(&runner, &home).await;
        assert!(!keep && took < std::time::Duration::from_secs(2), "старт Run чекав доповнення: keep {keep}, {took:?}");
        wait_dead(&home.join("slow.pids")).await;
        // Скасоване після номера: специфікація вже є, форк рахує.
        cancel_after(&runner, &home, 500).await;
        assert!(std::fs::read_to_string(home.join("slow.pids")).is_ok_and(|pids| !pids.trim().is_empty()), "форк рахував");
        let (keep, took) = start_run(&runner, &home).await;
        assert!(!keep && took < std::time::Duration::from_secs(2), "старт Run чекав доповнення: keep {keep}, {took:?}");
        wait_dead(&home.join("slow.pids")).await;
        // Канал Parent цілий: відповіді свої.
        assert_eq!(runner.parse("echo 'a").await.unwrap(), Parsed::Incomplete("echo 'a".into()));
        assert_eq!(runner.parse("echo ok").await.unwrap(), Parsed::Complete("echo ok".into()));
    });
}

/// SPEC prompt-commitment PC-4 (R-277, R-278, R-482): рядок з Prompt
/// розбирає bash Parent — розширення історії над історією валізи, повнота
/// вже розширеного рядка, `:p`, помилка розширення з текстом bash; пробіл
/// попереду лишається (R-56); з `set +H` розширення нема, як у bash людини.
#[test]
fn розширення_історії_робить_parent() {
    with_host("PS1='$ '\nshopt -s extglob\n", async |host, home| {
        let (runner, _) = host.runner(0);
        assert!(try_run(&runner, &home, "echo one two").await.is_ok());
        // Запис історії йде своєю чергою Parent.
        smol::Timer::after(std::time::Duration::from_millis(300)).await;
        let parse = async |line: &str| runner.parse(line).await.unwrap();
        assert_eq!(parse("echo !$").await, Parsed::Complete("echo two".into()));
        assert_eq!(parse("echo !!$").await, Parsed::Complete("echo two".into()), "слово без двокрапки (R-277)");
        assert_eq!(parse(" ls !^").await, Parsed::Complete(" ls one".into()));
        assert_eq!(parse("!!:p").await, Parsed::Print("echo one two".into()));
        assert_eq!(parse("echo a:pb").await, Parsed::Complete("echo a:pb".into()), "буквальне :p");
        assert_eq!(parse("echo '!!' 'a").await, Parsed::Incomplete("echo '!!' 'a".into()));
        assert_eq!(parse("for x in !*; do").await, Parsed::Incomplete("for x in one two; do".into()));
        for literal in ["echo ${!arr[@]}", "ls [!a]* !(x)", "echo $! x!=y", "[ ! -f x ]"] {
            assert_eq!(parse(literal).await, Parsed::Complete(literal.into()), "винятки bash для свого вводу");
        }
        assert_eq!(parse("echo '!!' \"it's\" !$").await, Parsed::Complete("echo '!!' \"it's\" two".into()), "одинарні лапки шануються");
        assert_eq!(parse("make # build\nmake install \\").await, Parsed::Incomplete("make # build\nmake install \\".into()), "коментар — до переводу рядка (R-481)");
        match parse("echo !nope").await {
            Parsed::Failed(text) => assert!(text.contains("history expansion failed"), "{text}"),
            other => panic!("{other:?}"),
        }
        match parse("echo !!:s/zz").await {
            Parsed::Failed(_) => {}
            other => panic!("незакінчений :s (R-278): {other:?}"),
        }
    });
    with_host("PS1='$ '\nset +H\n", async |host, home| {
        let (runner, _) = host.runner(0);
        assert!(try_run(&runner, &home, "echo one").await.is_ok());
        smol::Timer::after(std::time::Duration::from_millis(300)).await;
        assert_eq!(runner.parse("echo !!").await.unwrap(), Parsed::Complete("echo !!".into()));
    });
}

/// Run рядка `cmd` у `home`: помилка запуску — як є.
async fn try_run(runner: &mc_session::run::RunnerHandle, home: &Path, cmd: &str) -> Result<u64, mc_vfs::VfsError> {
    let spec = mc_session::run::RunSpec {
        cmd: cmd.into(),
        dir: home.to_path_buf(),
        origin: mc_session::run::Origin::Prompt,
        keep_output: true,
        cols: 80,
        rows: 24,
        palette: None,
        prompt: String::new(),
        log_exceptions: Vec::new(),
        chat: String::new(),
    };
    runner.run(&spec).await.map(|(_, id, _, _)| id)
}

/// Помилка — `NotStarted` з текстом, що містить `part`.
#[track_caller]
fn not_started<T: std::fmt::Debug>(result: Result<T, mc_vfs::VfsError>, part: &str) {
    match result {
        Err(mc_vfs::VfsError::NotStarted(reason)) => assert!(reason.contains(part), "причина: {reason}"),
        other => panic!("не notStarted: {other:?}"),
    }
}

/// R-116, PT-4.5: `.bashrc`, що чекає вводу (як `exec zsh` чи `read` зі
/// stdin), не дає мітки готовності. Перший запит чекає 15 с, наступні
/// відмовляють одразу тією самою причиною — і `complete`, `environment`,
/// `parse`, і `run`. Після зміни `shellrc` (розпакування валізи) Parent
/// стартує знову.
#[test]
fn невдалий_старт_parent_запамятовано() {
    with_host("read -r _\n", async |host, home| {
        let (runner, _) = host.runner(0);
        let first = std::time::Instant::now();
        not_started(runner.environment().await, "was not ready in 15 s");
        assert!(first.elapsed() >= std::time::Duration::from_secs(10), "перший запит не чекав старту: {:?}", first.elapsed());
        let again = std::time::Instant::now();
        not_started(runner.environment().await, "was not ready");
        not_started(runner.complete("ech", 3, &home).await.map(|c| c.candidates), "was not ready");
        not_started(runner.parse("echo 'a").await, "was not ready");
        not_started(try_run(&runner, &home, "true").await, "was not ready");
        assert!(again.elapsed() < std::time::Duration::from_secs(2), "відмова не одразу: {:?}", again.elapsed());
        // Те, з чого Parent стартує, змінилось: `.bashrc` виправлено, а
        // `shellrc` валізи нове — Parent піднімається наново.
        std::fs::write(home.join(".bashrc"), "PS1='$ '\nzmc_fixed=yes\n").unwrap();
        let (unpacked, _events) = host.valise().unpack("runner-test-valise", b"", Some(b"zmc_rc=1\n"), "test");
        unpacked.await.unwrap();
        let vars = runner.environment().await.expect("Parent стартував після зміни shellrc");
        assert!(vars.iter().any(|(name, value)| name == "zmc_fixed" && value == "yes"), "{vars:?}");
        assert_eq!(runner.parse("echo ok").await.unwrap(), Parsed::Complete("echo ok".into()));
        assert!(try_run(&runner, &home, "true").await.is_ok());
    });
}

/// R-116, PT-4.5: bash, що вийшов до мітки готовності, — причина з кодом
/// виходу, одразу, без 15 с.
#[test]
fn parent_вийшов_до_мітки() {
    with_host("exit 3\n", async |host, home| {
        let (runner, _) = host.runner(0);
        let started = std::time::Instant::now();
        not_started(runner.environment().await, "exited with code 3");
        not_started(runner.complete("ech", 3, &home).await.map(|c| c.candidates), "exited with code 3");
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    });
}

type RunEvents = futures::channel::mpsc::UnboundedReceiver<mc_session::run::RunEvent>;

/// Кінець Run за межу часу: код.
async fn run_finished(events: &mut RunEvents, ms: u64) -> Option<i32> {
    use futures::StreamExt as _;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let event = events.next();
        let timer = smol::Timer::after(left.max(std::time::Duration::from_millis(1)));
        futures::pin_mut!(event, timer);
        match futures::future::select(event, timer).await {
            futures::future::Either::Left((Some(mc_session::run::RunEvent::Finished(done)), _)) => return done.exit.code(),
            futures::future::Either::Left((Some(_), _)) => continue,
            _ => return None,
        }
    }
}

fn run_spec(home: &Path, cmd: &str) -> mc_session::run::RunSpec {
    mc_session::run::RunSpec {
        cmd: cmd.into(),
        dir: home.to_path_buf(),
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

/// Run рядка `cmd`: об'єкт і події; чекає `started`.
async fn start(runner: &mc_session::run::RunnerHandle, home: &Path, cmd: &str) -> (mc_session::run::RunHandle, RunEvents) {
    use futures::StreamExt as _;
    let (handle, _, _, mut events) = runner.run(&run_spec(home, cmd)).await.unwrap();
    loop {
        match events.next().await {
            Some(mc_session::run::RunEvent::Started { .. }) => break,
            Some(_) => continue,
            None => panic!("{cmd:?}: Run не стартував"),
        }
    }
    (handle, events)
}

/// Вставка, більша за буфер pty: рядки-коментарі.
fn big_paste() -> Vec<u8> {
    let mut out = Vec::new();
    let mut n = 0u32;
    while out.len() < 300_000 {
        out.extend_from_slice(format!("#{n:0>98}\n").as_bytes());
        n += 1;
    }
    out
}

/// PT-10.8 (PT-2.38, PT-2.39) для Run: Ctl-c на `sleep 100` — `SIGINT`, код
/// 130; сирий режим — байт 0x03; вставка, більша за буфер pty, програмі, що
/// спершу спить, — ціла й по порядку; Ctl-c не чекає за повним потоком.
#[test]
fn ввід_потоком_і_ctrl_c_у_run() {
    with_host("PS1='$ '\n", async |host, home| {
        let (runner, _) = host.runner(0);
        let interrupt = mc_session::run::Signal::Interrupt;
        let (run, mut events) = start(&runner, &home, "sleep 100").await;
        smol::Timer::after(std::time::Duration::from_millis(300)).await;
        run.signal(interrupt).await;
        assert_eq!(run_finished(&mut events, 5_000).await, Some(130), "sleep не перервано");
        let (run, mut events) = start(&runner, &home, "stty raw -echo; dd bs=1 count=1 2>/dev/null | od -An -tx1 > ~/raw.out; stty sane").await;
        smol::Timer::after(std::time::Duration::from_millis(500)).await;
        run.signal(interrupt).await;
        assert_eq!(run_finished(&mut events, 5_000).await, Some(0), "сирий режим перервано");
        assert_eq!(std::fs::read_to_string(home.join("raw.out")).unwrap().trim(), "03");
        let paste = big_paste();
        let (run, mut events) = start(&runner, &home, &format!("stty raw -echo; sleep 1; head -c {} > ~/paste.out; stty sane", paste.len())).await;
        let writes = futures::future::join_all(paste.chunks(4096).map(|chunk| run.input(chunk)));
        let (_, code) = futures::join!(writes, run_finished(&mut events, 20_000));
        assert_eq!(code, Some(0));
        assert!(std::fs::read(home.join("paste.out")).unwrap() == paste, "вставка не ціла");
        let (run, mut events) = start(&runner, &home, "sleep 100").await;
        let writes = futures::future::join_all(paste.chunks(4096).map(|chunk| run.input(chunk)));
        let stuck = async {
            smol::Timer::after(std::time::Duration::from_millis(500)).await;
            run.signal(interrupt).await;
            run_finished(&mut events, 3_000).await
        };
        let (_, code) = futures::join!(writes, stuck);
        assert_eq!(code, Some(130), "Ctl-c чекав за потоком вводу");
    });
}

/// Чи прийде `Suspended` за `ms` мс.
async fn suspended(events: &mut RunEvents, ms: u64) -> bool {
    use futures::StreamExt as _;
    let found = async {
        while let Some(event) = events.next().await {
            if matches!(event, mc_session::run::RunEvent::Suspended) {
                return true;
            }
        }
        false
    };
    smol::future::or(found, async {
        smol::Timer::after(std::time::Duration::from_millis(ms)).await;
        false
    })
    .await
}

/// SH-4.10: Ctl-z у Run. Програма, що віддала термінал і чекає на `fg`, як
/// Claude Code, прокидається сама, а вікно дістає `Suspended`; програма, для
/// якої Ctl-z — звичайна клавіша, нічого не помічає; під вкладеним bash усе
/// лишається йому: `fg` повертає програму.
#[test]
fn ctrl_z_у_run_не_лишає_програму_чекати_fg() {
    with_host("PS1='$ '\n", async |host, home| {
        let (runner, _) = host.runner(0);
        let suspend = mc_session::run::Signal::Suspend;
        // `up` — програма вже тримає клавіатуру; `woke` — дістала SIGCONT.
        let begin = "trap 'echo >> ~/woke; woke=1' CONT\nstty raw -echo\necho > ~/up\ndd bs=1 count=1 2>/dev/null | od -An -tx1 > ~/key\n";
        std::fs::write(home.join("waits.sh"), format!("{begin}stty sane\nkill -TSTP 0\nwhile [[ -z $woke ]]; do sleep 0.05; done\nexit 7\n")).unwrap();
        std::fs::write(home.join("undo.sh"), format!("{begin}dd bs=1 count=1 2>/dev/null >/dev/null\nstty sane\nexit 8\n")).unwrap();
        let up = home.join("up");
        let woke = home.join("woke");

        let (run, mut events) = start(&runner, &home, "bash ~/waits.sh").await;
        assert!(eventually(5_000, || up.exists()).await);
        run.signal(suspend).await;
        assert!(suspended(&mut events, 3_000).await, "вікно не дізналось");
        assert_eq!(run_finished(&mut events, 5_000).await, Some(7), "програма чекає на fg");
        std::fs::remove_file(&up).unwrap();
        std::fs::remove_file(&woke).unwrap();

        let (run, mut events) = start(&runner, &home, "bash ~/undo.sh").await;
        assert!(eventually(5_000, || up.exists()).await);
        run.signal(suspend).await;
        assert!(!suspended(&mut events, 1_000).await, "Ctl-z — клавіша програми");
        assert_eq!(std::fs::read_to_string(home.join("key")).unwrap().trim(), "1a");
        run.input(b"q").await;
        assert_eq!(run_finished(&mut events, 5_000).await, Some(8));
        assert!(!woke.exists(), "зайвий SIGCONT");
        std::fs::remove_file(&up).unwrap();

        let (run, mut events) = start(&runner, &home, "command bash --norc -i").await;
        run.input(b"bash ~/waits.sh\n").await;
        assert!(eventually(5_000, || up.exists()).await);
        run.signal(suspend).await;
        assert!(!suspended(&mut events, 1_000).await, "над програмою є оболонка");
        assert!(!woke.exists(), "програму розбуджено повз оболонку");
        run.input(b"fg\n").await;
        assert!(eventually(5_000, || woke.exists()).await, "fg не повернув програми");
        run.input(b"exit 9\n").await;
        assert_eq!(run_finished(&mut events, 5_000).await, Some(9));
    });
}

/// Серія шматків вводу з номерами — рядки `0000`, `0001`, …, і Ctl-d у
/// кінці (як `eof` Shell, байт 0x04 у pty).
fn numbered(count: usize) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = (0..count).map(|n| format!("{n:04}\n").into_bytes()).collect();
    out.push(vec![0x04]);
    out
}

/// Байти дійшли рівно в порядку посилання; ні — перший рядок не на місці.
fn assert_in_order(got: &[u8], want: &[u8], what: &str) {
    if got == want {
        return;
    }
    let got = String::from_utf8_lossy(got);
    let want = String::from_utf8_lossy(want);
    let at = got.lines().zip(want.lines()).position(|(a, b)| a != b);
    panic!("{what}: порядок порушено (рядок {at:?}), дійшло {} байтів із {}: {:?}", got.len(), want.len(), got.lines().take(40).collect::<Vec<_>>());
}

/// Порядок вводу в першу мить (помічене на кроці 10) для Run: об'єкт вводу
/// береться конвеєром (`Run.input`), і серія `write` без очікування йде, поки
/// його ще нема, — одразу після `run` і одразу після нового `Runner.get` (так
/// само бере ввід дзеркало на переприв'язці). `cat` отримує байти рівно в
/// порядку посилання, Ctl-d — після всіх.
#[test]
fn ввід_у_першу_мить_по_порядку_у_run() {
    with_host("PS1='$ '\n", async |host, home| {
        let (runner, _) = host.runner(0);
        let chunks = numbered(300);
        let want = chunks[..chunks.len() - 1].concat();
        for round in 0..5 {
            let out = format!("run-{round}.out");
            let (run, _, _, mut events) = runner.run(&run_spec(&home, &format!("cat > ~/{out}"))).await.unwrap();
            let writes = futures::future::join_all(chunks.iter().map(|chunk| run.input(chunk)));
            let (_, code) = futures::join!(writes, run_finished(&mut events, 10_000));
            assert_eq!(code, Some(0), "cat не скінчився на Ctl-d, коло {round}");
            assert_in_order(&std::fs::read(home.join(&out)).unwrap(), &want, &format!("cat одразу після run, коло {round}"));
            let out = format!("run-get-{round}.out");
            let (_first, id, _, mut events) = runner.run(&run_spec(&home, &format!("cat > ~/{out}"))).await.unwrap();
            run_started(&mut events).await;
            let (run, mut events) = runner.get(id).await.unwrap();
            let writes = futures::future::join_all(chunks.iter().map(|chunk| run.input(chunk)));
            let (_, code) = futures::join!(writes, run_finished(&mut events, 10_000));
            assert_eq!(code, Some(0), "cat не скінчився на Ctl-d, коло {round}");
            assert_in_order(&std::fs::read(home.join(&out)).unwrap(), &want, &format!("cat одразу після Runner.get, коло {round}"));
        }
    });
}

/// Подія `started` Run.
async fn run_started(events: &mut RunEvents) {
    use futures::StreamExt as _;
    loop {
        match events.next().await {
            Some(mc_session::run::RunEvent::Started { .. }) => return,
            Some(_) => continue,
            None => panic!("Run не стартував"),
        }
    }
}

/// R-57 (doc-line DL-1.1): `clear` після довгого виводу — на екрані після
/// виходу один рядок, тож запис Run лишається, хоч прокрутка над екраном
/// повна.
#[test]
fn clear_після_виводу_не_губить_запису() {
    with_host("PS1='$ '\n", async |host, home| {
        let (runner, _) = host.runner(0);
        let (run, mut events) = start(&runner, &home, "seq 100; clear; echo done").await;
        assert_eq!(run_finished(&mut events, 10_000).await, Some(0));
        let found = run.lines(0, 200).await.unwrap();
        let (lines, total) = (found.lines, found.end);
        let text: Vec<String> = lines.iter().map(|line| String::from_utf8_lossy(line).into_owned()).collect();
        assert!(text.iter().any(|line| line.contains("done")), "запис Run: {total} {text:?}");
    });
}

/// R-43 (DR-431): знімок скінченого Run — у номерах файла виводу. Порожні
/// рядки у файлі злились в один, а кожен непорожній рядок знімка за своїм
/// номером дає з `Run.lines` той самий текст.
#[test]
fn знімок_скінченого_run_у_номерах_файла() {
    with_host("PS1='$ '\n", async |host, home| {
        use futures::StreamExt as _;
        let (runner, _) = host.runner(0);
        let (run, mut events) = start(&runner, &home, "printf 'a\\n\\n\\n\\nb\\n\\n\\n\\nc\\n'").await;
        assert_eq!(run_finished(&mut events, 10_000).await, Some(0));
        let (mut frames, attached) = run.attach(None);
        let (first, ()) = futures::join!(frames.next(), attached);
        let (frame, ack) = first.expect("знімок");
        let _ = ack.send(());
        let rows: Vec<_> = frame.lines.iter().filter(|line| !line.text.trim().is_empty()).map(|line| (line.line, line.text.trim_end().to_string())).collect();
        assert!(rows.iter().any(|(_, text)| text == "c"), "{rows:?}");
        for (line, text) in &rows {
            let found = run.lines(*line, 1).await.unwrap();
            let got = found.lines.first().map(|l| String::from_utf8_lossy(l).into_owned()).unwrap_or_default();
            assert_eq!(got.trim_end(), text, "рядок {line}: {rows:?}");
        }
    });
}

/// Дочекатися, поки `check` справдиться, за межу часу.
async fn eventually(ms: u64, check: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while !check() {
        if std::time::Instant::now() > deadline {
            return false;
        }
        smol::Timer::after(std::time::Duration::from_millis(20)).await;
    }
    true
}

/// RH-1.5, R-116: закриття Runs відпускає Run, що працює: вікну його вже не
/// видно (`list`), а на його кінці Opsbox забуває Run разом із файлом виводу.
#[test]
fn закриття_runs_забуває_run_на_кінці() {
    with_host("PS1='$ '\n", async |host, home| {
        use futures::StreamExt as _;
        let (runner, _) = host.runner(0);
        let (_run, _, _, mut events) = runner.run(&run_spec(&home, "trap '' HUP; sleep 1; echo done")).await.unwrap();
        let log = loop {
            match events.next().await {
                Some(mc_session::run::RunEvent::Started { log, .. }) => break log,
                Some(_) => continue,
                None => panic!("Run не стартував"),
            }
        };
        assert!(log.exists(), "файл виводу є від старту: {log:?}");
        runner.close_runs(&[]).await;
        assert!(runner.list().await.unwrap().is_empty(), "відпущений Run вікну не видно");
        assert!(run_finished(&mut events, 10_000).await.is_some(), "кінець відпущеного Run");
        assert!(eventually(2_000, || !log.exists()).await, "файл виводу відпущеного Run забуто на його кінці");
    });
}

/// RH-1.5, R-396, SH-4.8: бюджет — і на кінці Run, а не лише на старті
/// наступного: Run, що скінчився понад бюджет, забувається, щойно скінчився
/// новіший.
#[test]
fn бюджет_runs_на_кінці_run() {
    with_host("PS1='$ '\n", async |host, home| {
        use futures::StreamExt as _;
        let (runner, mut runner_events) = host.runner(1);
        let (_a, mut a_events) = start(&runner, &home, "sleep 0.3; seq 2000").await;
        let (_b, mut b_events) = start(&runner, &home, "sleep 0.6").await;
        let a_id = runner.list().await.unwrap().iter().map(|info| info.id).min().unwrap();
        assert_eq!(run_finished(&mut a_events, 10_000).await, Some(0));
        assert_eq!(run_finished(&mut b_events, 10_000).await, Some(0));
        let deadline = smol::Timer::after(std::time::Duration::from_secs(3));
        let forgotten = async {
            while let Some(event) = runner_events.next().await {
                if let mc_session::run::RunnerEvent::Forgotten(ids) = event
                    && ids.contains(&a_id)
                {
                    return true;
                }
            }
            false
        };
        futures::pin_mut!(forgotten, deadline);
        let got = matches!(futures::future::select(forgotten, deadline).await, futures::future::Either::Left((true, _)));
        assert!(got, "Run понад бюджет забуто без нового запуску");
    });
}
