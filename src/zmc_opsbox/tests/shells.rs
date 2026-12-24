//! Shell в Opsbox через справжній `zmc-opsbox` (shell-layer SL-17.2):
//! мітки, міст, історія сесії, прихована команда, набране наперед. Кожен
//! сценарій — свій Opsbox зі своєю домівкою: `.bashrc` і `.inputrc` — частина
//! сценарію.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

mod common;

use std::path::{Path, PathBuf};

use futures::StreamExt as _;
use mc_session::shell::{CommandOutcome, HideOutcome, Refused, ShellEvent, ShellHandle, ShellSpec};


/// Домівка сценарію: `.bashrc` з даним текстом (і `.inputrc`, якщо є).
fn home(root: &Path, bashrc: &str, inputrc: Option<&str>) -> PathBuf {
    let dir = root.join("home");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".bashrc"), bashrc).unwrap();
    if let Some(inputrc) = inputrc {
        std::fs::write(dir.join(".inputrc"), inputrc).unwrap();
    }
    dir
}

/// Вікно входить в Opsbox прогону в `root` з домівкою `home`.
fn enter(root: &Path, home: &Path) -> common::Wire {
    common::enter(std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"))
        .arg("ensure")
        .env("HOME", home)
        .env("ZMC_TMPDIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env_remove("PROMPT_COMMAND")
        .env_remove("HISTFILE"), None)
}

/// Сесія в своєму Opsbox: тіло отримує хост і виконавця.
fn with_host(bashrc: &str, inputrc: Option<&str>, body: impl AsyncFnOnce(mc_session::Host, PathBuf)) {
    let root = common::Scratch::new("shell");
    let home = home(root.path(), bashrc, inputrc);
    let mut child = enter(root.path(), &home);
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

type Events = futures::channel::mpsc::UnboundedReceiver<ShellEvent>;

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

/// Перша подія, що підходить, до межі часу; решта пропускається.
async fn event_where(events: &mut Events, ms: u64, want: impl Fn(&ShellEvent) -> bool) -> Option<ShellEvent> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as u64;
        let event = next(events, left.max(1)).await?;
        if want(&event) {
            return Some(event);
        }
    }
}

/// Запрошення: каталог bash.
async fn prompt(events: &mut Events) -> PathBuf {
    match event_where(events, 20_000, |e| matches!(e, ShellEvent::Prompt { .. })).await {
        Some(ShellEvent::Prompt { cwd, .. }) => cwd,
        other => panic!("нема запрошення: {other:?}"),
    }
}

/// Кінець команди: код і межі виводу.
async fn finished(events: &mut Events) -> (i32, u64, u64) {
    match event_where(events, 20_000, |e| matches!(e, ShellEvent::Finished { .. })).await {
        Some(ShellEvent::Finished { code, from, to, .. }) => (code, from, to),
        other => panic!("команда не скінчилась: {other:?}"),
    }
}

/// Команда пішла (`started` з номером).
async fn cmd(shell: &ShellHandle, line: &str, service: bool) -> bool {
    matches!(shell.command(line, service).await, CommandOutcome::Started(_))
}

/// Команда з Prompt: кінець і нове запрошення.
async fn run(shell: &ShellHandle, events: &mut Events, line: &str, service: bool) -> (i32, u64, u64) {
    assert!(cmd(shell, line, service).await, "{line:?}: Shell не взяв команду");
    let done = finished(events).await;
    prompt(events).await;
    done
}

fn strip(line: &[u8]) -> String {
    let mut out = Vec::new();
    let mut i = 0;
    while i < line.len() {
        if line[i] == 0x1b {
            // CSI — до літери; OSC — до BEL чи ST.
            if line.get(i + 1) == Some(&b']') {
                while i < line.len() && line[i] != 0x07 {
                    i += 1;
                }
                i += 1;
            } else {
                while i < line.len() && !line[i].is_ascii_alphabetic() {
                    i += 1;
                }
                i += 1;
            }
            continue;
        }
        out.push(line[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Прокрутка Shell рядками без SGR.
async fn scrollback(shell: &ShellHandle) -> Vec<String> {
    let lines = shell.lines(0, 1000).await.unwrap().lines;
    lines.iter().map(|line| strip(line).trim_end().to_string()).collect()
}

fn spec(dir: &Path) -> ShellSpec {
    ShellSpec { dir: dir.to_path_buf(), cols: 80, rows: 24, palette: None }
}

/// Прихований `cd` у каталог `path`, як його шле панель (PT-3.25):
/// `Panel.open` і конвеєром `hide` з його `Dir`, без очікування між ними.
fn hide(host: &mc_session::Host, shell: &ShellHandle, path: &Path) -> impl std::future::Future<Output = HideOutcome> + use<> {
    // Запит іде в мить виклику (call-order CO-1.1): порядок `hide` і
    // наступних викликів — порядок викликів, а не опитувань.
    let opened = host.panel().open(&mc_vfs::VfsPath::Local(path.to_path_buf()), true);
    let hidden = shell.hide(&opened.object);
    async move { futures::join!(opened.reply, hidden).1 }
}

/// Простий `.bashrc`: запрошення без зайвого, історія сесії — як є.
const PLAIN: &str = "PS1='$ '\n";

/// Shell стартує, шле запрошення з каталогом; команда мостом дає `started`,
/// `finished` з кодом і межами й лягає в історію валізи вже розширеною;
/// службова команда видна в прокрутці, але не в історії; прихований `cd`
/// міняє каталог, не лишає рядків, не міняє `$?` і не лягає в історію;
/// `cd x && true` дає запрошення з новим каталогом; Ctl-d закриває Shell.
#[test]
fn команди_мостом_історія_і_прихований_cd() {
    with_host(PLAIN, None, async |host, home| {
        let dir = home.join("work");
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        // Runner — заради події `history`: історія сесії без валізи — той
        // самий файл, у який Shell дописує рядки з Prompt.
        let (runner, mut history) = host.runner(0);
        let (shell, id, mut events) = host.shells().open(&spec(&dir)).await.unwrap();
        assert_eq!(id, 1);
        assert_eq!(prompt(&mut events).await.canonicalize().unwrap(), dir.canonicalize().unwrap());
        // Команда з Prompt: `started`, `finished` з кодом і межами виводу.
        assert!(cmd(&shell, "echo a; echo b; exit_code() { return 3; }; exit_code", false).await);
        let started = event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Started { .. })).await;
        let Some(ShellEvent::Started { line, .. }) = started else { panic!("нема started: {started:?}") };
        let (code, from, to) = finished(&mut events).await;
        assert_eq!((code, from, to - from), (3, line, 2), "дві лінії виводу від рядка started");
        prompt(&mut events).await;
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l.contains("$ echo a; echo b;")), "рядок команди в прокрутці: {lines:?}");
        assert_eq!(lines.iter().filter(|l| *l == "a" || *l == "b").count(), 2, "{lines:?}");
        // Історія валізи: `!!` — уже розширений рядок.
        run(&shell, &mut events, "echo x", false).await;
        run(&shell, &mut events, "!!; echo y", false).await;
        assert!(runner.environment().await.is_ok(), "Runner живий");
        let valise = loop {
            match next(&mut history, 10_000).await {
                Some(mc_session::run::RunnerEvent::History(lines)) if lines.iter().any(|l| l == "echo x; echo y") => break lines,
                Some(_) => continue,
                None => panic!("історія валізи не прийшла"),
            }
        };
        assert!(!valise.iter().any(|l| l.starts_with("!!")), "{valise:?}");
        // Службова команда: у прокрутці є, в історії нема.
        run(&shell, &mut events, "echo service-output", true).await;
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l.contains("$ echo service-output")), "{lines:?}");
        let (_, _, _) = run(&shell, &mut events, "false", false).await;
        let before = scrollback(&shell).await;
        // Прихований cd: каталог новий, рядків не додалось, `$?` той самий.
        match hide(&host, &shell, &sub).await {
            HideOutcome::Done { entered: true, prompt } => assert_eq!(prompt.cwd.canonicalize().unwrap(), sub.canonicalize().unwrap()),
            other => panic!("прихований cd: {other:?}"),
        }
        let after = scrollback(&shell).await;
        // Прихований cd не лишає рядків: прокрутка без кінцевого порожнього
        // запрошення та сама (нове запрошення лягло на місце старого).
        let trim = |mut v: Vec<String>| {
            while v.last().is_some_and(|l| l.is_empty() || l == "$") {
                v.pop();
            }
            v
        };
        assert_eq!(trim(after), trim(before), "прихована команда без сліду");
        run(&shell, &mut events, "echo status=$?", false).await;
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l == "status=1"), "{lines:?}");
        // `cd x && true` — запрошення з новим каталогом.
        assert!(cmd(&shell, "cd .. && true", false).await);
        finished(&mut events).await;
        assert_eq!(prompt(&mut events).await.canonicalize().unwrap(), dir.canonicalize().unwrap());
        // Історія: службової команди й `cd` з прихованої нема, `history 1`
        // бачить `echo status=$?`.
        run(&shell, &mut events, "history | tail -n 20", false).await;
        let lines = scrollback(&shell).await;
        // Лише рядки переліку історії (`  N  команда`), не прокрутка, де
        // службова команда видна (SL-4.3).
        let hist: Vec<&String> = lines.iter().filter(|l| l.trim_start().chars().next().is_some_and(|c| c.is_ascii_digit())).collect();
        assert!(!hist.iter().any(|l| l.contains("service-output")), "службова в історії: {hist:?}");
        assert!(!hist.iter().any(|l| l.contains(&format!("cd -- {}", sub.display()))), "прихований cd в історії: {hist:?}");
        // Список сесії бачить Shell вільним у каталозі.
        let list = host.shells().list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].state, mc_session::shell::ShellState::Free);
        assert_eq!(list[0].dir.canonicalize().unwrap(), dir.canonicalize().unwrap());
        // Ctl-d на порожньому Prompt закриває Shell.
        shell.eof().await;
        let exited = event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Exited(_))).await;
        assert!(matches!(exited, Some(ShellEvent::Exited(0))), "{exited:?}");
        assert!(host.shells().list().await.unwrap().is_empty());
    });
}

/// Набране під час `sleep 1` приходить подією `typeahead`, а readline його
/// не отримує; ввід у вільний Shell вертається одразу; доповнення мостом і
/// його скасування; `parse`, `var`, `expand`.
#[test]
fn набране_наперед_доповнення_і_запити() {
    let bashrc = "PS1='$ '\n_slow() { sleep 30; COMPREPLY=(never); }\ncomplete -F _slow slowcmd\nexport ZMC_TEST_VAR=hello\n";
    with_host(bashrc, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        // Вільний Shell: ввід — назад Pult, у pty не йде.
        shell.input(b"xyz").await;
        let back = event_where(&mut events, 5000, |e| matches!(e, ShellEvent::Typeahead { .. })).await;
        // Набране вільному Shell — клавіші наступної команди (SL-5.8a).
        assert!(matches!(back, Some(ShellEvent::Typeahead { ref bytes, typed: 3 }) if bytes == b"xyz"), "{back:?}");
        // Під час команди набране лишається в черзі термінала, і `__zmc_pre`
        // забирає його (SL-3.9).
        assert!(cmd(&shell, "sleep 1", false).await);
        event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Started { .. })).await.expect("started");
        shell.input(b"ls\r").await;
        finished(&mut events).await;
        // Набране наперед — одною подією після нового запрошення (PT-3.13).
        prompt(&mut events).await;
        let typeahead = event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Typeahead { .. })).await;
        // Термінал перетворює CR на LF (`icrnl`).
        // Непрочитане програмою — текст, не клавіші (SL-5.8).
        assert!(matches!(typeahead, Some(ShellEvent::Typeahead { ref bytes, typed: 0 }) if bytes == b"ls\n" || bytes == b"ls\r"), "{typeahead:?}");
        // readline набраного не бачив: наступна команда — звичайна.
        run(&shell, &mut events, "echo after", false).await;
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l == "after"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("$ ls")), "readline отримав набране: {lines:?}");
        // Доповнення мостом.
        let completion = shell.complete("ech", 3, &home).await.expect("доповнення");
        assert!(completion.candidates.iter().any(|c| c == "echo"), "{completion:?}");
        // Скасування: кинуте майбутнє вбиває підоболонку, Shell лишається
        // вільним і відповідає далі.
        let slow = Box::pin(shell.complete("slowcmd a", 9, &home));
        let timer = smol::Timer::after(std::time::Duration::from_millis(500));
        match futures::future::select(slow, timer).await {
            futures::future::Either::Left((done, _)) => panic!("повільне доповнення відповіло: {done:?}"),
            // Кинуте майбутнє — скасований запит.
            futures::future::Either::Right((_, slow)) => drop(slow),
        }
        let started = std::time::Instant::now();
        assert!(shell.parse("echo ok").await.unwrap(), "Shell після скасування відповідає");
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "відповідь не чекала повільного доповнення");
        assert!(!shell.parse("echo 'a").await.unwrap());
        assert_eq!(shell.var("ZMC_TEST_VAR").await.unwrap().as_deref(), Some("hello"));
        assert_eq!(shell.var("ZMC_NO_SUCH_VAR").await.unwrap(), None);
        assert_eq!(shell.expand("~/x").await.unwrap(), format!("{}/x", home.display()));
        assert_eq!(shell.expand("$ZMC_TEST_VAR/y").await.unwrap(), "hello/y");
        // Зайнятий Shell запитів не бере й команду не приймає.
        assert!(cmd(&shell, "sleep 2", false).await);
        event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Started { .. })).await.expect("started");
        assert_eq!(shell.command("echo no", false).await, CommandOutcome::Refused(Refused::Busy));
        assert_eq!(shell.parse("echo x").await, Err(Refused::Busy), "зайнятий — відмова з причиною");
        let list = host.shells().list().await.unwrap();
        assert_eq!((list[0].state, list[0].last.line.as_str(), list[0].last.finished), (mc_session::shell::ShellState::Busy, "sleep 2", None));
        // Зайнятий закривається лише силою.
        assert!(shell.close(false).await.unwrap(), "зайнятий — без force не закривається");
        finished(&mut events).await;
        prompt(&mut events).await;
        assert!(!shell.close(false).await.unwrap());
        let exited = event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Exited(_))).await;
        assert!(exited.is_some(), "{exited:?}");
    });
}

/// codeReview261027 R-24: з `HISTCONTROL=erasedups` повтор команди лягає в
/// історію валізи останнім, як записав би bash, а службова команда, яку вже
/// виконували з Prompt, у історії bash не лишається.
#[test]
fn erasedups_історія() {
    with_host("PS1='$ '\nHISTCONTROL=ignoreboth:erasedups\n", None, async |host, home| {
        let (runner, mut history) = host.runner(0);
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "echo m", false).await;
        run(&shell, &mut events, "echo l", false).await;
        run(&shell, &mut events, "echo m", false).await;
        assert!(runner.environment().await.is_ok(), "Runner живий");
        let valise = loop {
            match next(&mut history, 10_000).await {
                Some(mc_session::run::RunnerEvent::History(lines)) if lines.iter().filter(|l| *l == "echo m").count() == 2 => break lines,
                Some(_) => continue,
                None => panic!("повтор не ліг в історію валізи"),
            }
        };
        assert_eq!(valise.last().map(String::as_str), Some("echo m"), "{valise:?}");
        // Службова — та сама команда, що вже є: з історії bash зникає.
        run(&shell, &mut events, "echo l", true).await;
        run(&shell, &mut events, "history 2", false).await;
        let lines = scrollback(&shell).await;
        let hist: Vec<&String> = lines.iter().filter(|l| l.trim_start().chars().next().is_some_and(|c| c.is_ascii_digit())).collect();
        let tail: Vec<&&String> = hist.iter().rev().take(2).collect();
        assert!(tail.len() == 2 && tail[0].ends_with("history 2") && tail[1].ends_with("echo m"), "службова лишилась в історії bash: {hist:?}");
    });
}

/// SL-3.6: `.bashrc` зі спільною історією (`history -a; history -c; history
/// -r`), між прихованими `cd` інший термінал дописує у файл історії — в
/// історію валізи йдуть лише рядки з Prompt, кожен раз.
#[test]
fn спільна_історія_не_йде_у_валізу() {
    let bashrc = "PS1='$ '\nHISTFILE=~/shared_history\nPROMPT_COMMAND='history -a; history -c; history -r'\n";
    with_host(bashrc, None, async |host, home| {
        let sub = home.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let (runner, mut history) = host.runner(0);
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "echo X", false).await;
        let foreign = |line: &str| {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().append(true).create(true).open(home.join("shared_history")).unwrap();
            writeln!(file, "{line}").unwrap();
        };
        foreign("foreign1");
        assert!(matches!(hide(&host, &shell, &sub).await, HideOutcome::Done { entered: true, .. }));
        foreign("foreign2");
        assert!(matches!(hide(&host, &shell, &home).await, HideOutcome::Done { entered: true, .. }));
        run(&shell, &mut events, "echo Y", false).await;
        assert!(runner.environment().await.is_ok(), "Runner живий");
        let valise = loop {
            match next(&mut history, 10_000).await {
                Some(mc_session::run::RunnerEvent::History(lines)) if lines.iter().any(|l| l == "echo Y") => break lines,
                Some(_) => continue,
                None => panic!("рядок з Prompt не ліг в історію валізи"),
            }
        };
        assert!(!valise.iter().any(|l| l.starts_with("foreign")), "чужі рядки у валізі: {valise:?}");
        assert_eq!(valise.iter().filter(|l| *l == "echo X").count(), 1, "{valise:?}");
    });
}

/// SL-17.2, R-64: `.bashrc` з рядковим `PROMPT_COMMAND='history -a;'` —
/// мітки є, Shell стартує; на bash до 5.1 код людини відкинуто й
/// попередження одне на сесію (DR-295), на новішому — жодного. Run: `ls` у
/// колонки, як у терміналі.
#[test]
fn рядковий_prompt_command_і_ls_у_колонки() {
    with_host("PS1='$ '\nPROMPT_COMMAND='history -a;'\n", None, async |host, home| {
        let out = std::process::Command::new("bash").args(["-c", "echo ${BASH_VERSINFO[0]} ${BASH_VERSINFO[1]}"]).output().unwrap();
        let version: Vec<u32> = String::from_utf8_lossy(&out.stdout).split_whitespace().filter_map(|v| v.parse().ok()).collect();
        let old = matches!(version.as_slice(), [major, minor] if (*major, *minor) < (5, 1));
        let mut warnings = 0;
        for _ in 0..2 {
            let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
            loop {
                match event_where(&mut events, 20_000, |e| matches!(e, ShellEvent::Prompt { .. } | ShellEvent::Warning(_))).await {
                    Some(ShellEvent::Warning(_)) => warnings += 1,
                    Some(_) => break,
                    None => panic!("Shell не стартував"),
                }
            }
            let (code, ..) = run(&shell, &mut events, "echo marks", false).await;
            assert_eq!(code, 0);
            shell.eof().await;
            event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Exited(_))).await.expect("вийшов");
        }
        assert_eq!(warnings, usize::from(old), "попередження про старий bash: {version:?}");
        // Run: `ls` у колонки (термінал 80 знаків).
        let dir = home.join("cols");
        std::fs::create_dir_all(&dir).unwrap();
        for index in 0..12 {
            std::fs::write(dir.join(format!("file-{index:02}")), "").unwrap();
        }
        let (runner, _) = host.runner(0);
        let spec = mc_session::run::RunSpec {
            cmd: "ls".into(),
            dir: dir.clone(),
            origin: mc_session::run::Origin::Prompt,
            keep_output: true,
            cols: 80,
            rows: 24,
            palette: None,
            prompt: String::new(),
            log_exceptions: Vec::new(),
            chat: String::new(),
        };
        let (run, _, _, mut events) = runner.run(&spec).await.unwrap();
        loop {
            match next(&mut events, 20_000).await {
                Some(mc_session::run::RunEvent::Finished(_)) => break,
                Some(_) => continue,
                None => panic!("ls не скінчився"),
            }
        }
        let lines = run.lines(0, 50).await.unwrap().lines;
        let text: Vec<String> = lines.iter().map(|l| strip(l).trim_end().to_string()).filter(|l| !l.is_empty()).collect();
        assert!(text.len() < 12 && text.first().is_some_and(|l| l.matches("file-").count() > 1), "ls не в колонки: {text:?}");
    });
}

/// Pult бере Shells, щойно під'єднався, — раніше, ніж розпаковано валізу.
/// Shell, відкритий після розпакування, однаково стартує з історією валізи, і
/// рядок з Prompt лягає саме в неї (SL-3.6).
#[test]
fn історія_валізи_розпакованої_після_shells() {
    with_host(PLAIN, None, async |host, home| {
        let (unpacked, _valise_events) = host.valise().unpack("uuid-history", b"echo from-valise\n", None, "history");
        unpacked.await.unwrap();
        let (runner, mut history) = host.runner(0);
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "history", false).await;
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l.ends_with("echo from-valise")), "Shell без історії валізи: {lines:?}");
        run(&shell, &mut events, "echo to-valise", false).await;
        assert!(runner.environment().await.is_ok(), "Runner живий");
        loop {
            match next(&mut history, 10_000).await {
                Some(mc_session::run::RunnerEvent::History(lines)) if lines.iter().any(|l| l == "echo to-valise") => {
                    assert!(lines.iter().any(|l| l == "echo from-valise"), "{lines:?}");
                    break;
                }
                Some(_) => continue,
                None => panic!("рядок з Prompt не ліг в історію валізи"),
            }
        }
    });
}

/// `.bashrc` із власними `PROMPT_COMMAND` (масив) і `PS1`, що його складає,
/// — мітки є; питання програми в Shell видно подією `waiting`.
#[test]
fn власний_prompt_command_і_питання() {
    let bashrc = "__mine() { PS1=\"[$?] \\\\w> \"; }\nPROMPT_COMMAND=(__mine)\nread_q() { read -s -p 'Password: ' p; echo \"len ${#p}\"; }\n";
    with_host(bashrc, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        let cwd = prompt(&mut events).await;
        assert_eq!(cwd.canonicalize().unwrap(), home.canonicalize().unwrap());
        let (code, ..) = run(&shell, &mut events, "exit_code() { return 7; }; exit_code", false).await;
        assert_eq!(code, 7);
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l.starts_with("[7] ")), "PROMPT_COMMAND людини бачить той самий $?: {lines:?}");
        // Питання-секрет у зайнятому Shell.
        assert!(cmd(&shell, "read_q", false).await);
        let asked = event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Waiting { .. })).await;
        assert!(matches!(asked, Some(ShellEvent::Waiting { ref question, secret: true }) if question == "Password: "), "{asked:?}");
        shell.input(b"abc\r").await;
        finished(&mut events).await;
        prompt(&mut events).await;
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l.ends_with("len 3")), "{lines:?}");
        // Рядковий PROMPT_COMMAND, присвоєний у сесії (bash ≥ 5.1 міняє
        // елемент 0): мітки лишаються.
        run(&shell, &mut events, "PROMPT_COMMAND='true'", false).await;
        let (code, ..) = run(&shell, &mut events, "echo still", false).await;
        assert_eq!(code, 0);
    });
}

/// `.inputrc` з `editing-mode vi` — міст працює; `PROMPT_COMMAND='history
/// -a'` людини не створює `~/.history`, а `!!` у свіжому Shell — остання
/// команда валізи.
#[test]
fn vi_режим_і_історія_людини() {
    let bashrc = "PS1='$ '\nPROMPT_COMMAND='history -a'\n";
    with_host(bashrc, Some("set editing-mode vi\n"), async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "echo vi-works", false).await;
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l == "vi-works"), "{lines:?}");
        // Esc перед командою (R-64): набраний під час програми, він не
        // ламає мосту — наступна команда йде, як завжди.
        assert!(cmd(&shell, "sleep 1", false).await);
        event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Started { .. })).await.expect("started");
        shell.input(b"\x1b").await;
        finished(&mut events).await;
        prompt(&mut events).await;
        run(&shell, &mut events, "echo after-esc", false).await;
        let lines = scrollback(&shell).await;
        assert!(lines.iter().any(|l| l == "after-esc"), "міст після Esc: {lines:?}");
        assert!(!home.join(".history").exists(), "history -a пише в ~/.history");
        shell.eof().await;
        event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Exited(_))).await.expect("вийшов");
        // Свіжий Shell: `!!` — остання команда з історії валізи.
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "!!", false).await;
        let lines = scrollback(&shell).await;
        assert_eq!(lines.iter().filter(|l| *l == "after-esc").count(), 1, "{lines:?}");
        // Bash друкує розширений рядок перед виконанням.
        assert!(lines.iter().any(|l| l == "echo after-esc"), "розширене `!!` у прокрутці: {lines:?}");
    });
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
        assert!(std::time::Instant::now() < deadline, "процес доповнення живий: {list:?}");
        smol::Timer::after(std::time::Duration::from_millis(50)).await;
    }
}

/// R-25, PT-3.15: поки bash вантажить специфікацію (`_comp_load` довше за
/// 150 мс), Opsbox повторює послідовність, і вона лягає в чергу pty не раз; bash
/// обслуговує запит один раз — одна відповідь, один фоновий розрахунок, і
/// доповнення не порожнє. Міст після цього цілий.
#[test]
fn повтор_послідовності_одна_відповідь() {
    let bashrc = "PS1='$ '\n_comp_load() { sleep 1; complete -F _heavy \"$2\"; }\n_heavy() { echo run >> ~/heavy.runs; COMPREPLY=(alpha beta); }\n";
    with_host(bashrc, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        let completion = shell.complete("heavycmd ", 9, &home).await.expect("доповнення");
        assert_eq!(completion.candidates, vec!["alpha".to_string(), "beta".to_string()]);
        smol::Timer::after(std::time::Duration::from_millis(500)).await;
        let runs = std::fs::read_to_string(home.join("heavy.runs")).unwrap();
        assert_eq!(runs.lines().count(), 1, "фонових розрахунків: {runs:?}");
        assert!(!shell.parse("echo 'a").await.unwrap());
        assert!(shell.parse("echo ok").await.unwrap());
    });
}

/// R-104, PT-3.16: доповнення, скасоване до запису `pid`, — дерево вбито, а
/// наступний `parse` чекає лише до номера, не кінця доповнення; доповнення з
/// `sleep 60` у специфікації, яке ніхто не скасовує, не тримає Enter: хід
/// кінчається на записі `pid`.
#[test]
fn доповнення_не_тримає_мосту() {
    let bashrc = "PS1='$ '\n_comp_load() { sleep 0.5; complete -F _slow \"$2\"; }\n_slow() { echo $BASHPID >> ~/slow.pids; sleep 60; COMPREPLY=(never); }\n";
    with_host(bashrc, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        // Скасоване до номера: bash ще в `_comp_load`.
        let slow = Box::pin(shell.complete("slowcmd a", 9, &home));
        let timer = smol::Timer::after(std::time::Duration::from_millis(200));
        match futures::future::select(slow, timer).await {
            futures::future::Either::Left((done, _)) => panic!("доповнення відповіло: {done:?}"),
            futures::future::Either::Right((_, slow)) => drop(slow),
        }
        let started = std::time::Instant::now();
        assert!(!shell.parse("echo 'a").await.unwrap(), "parse після скасованого доповнення відповідає");
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "parse чекав кінця доповнення: {:?}", started.elapsed());
        wait_dead(&home.join("slow.pids")).await;
        // Не скасоване: специфікація вже є, номер — одразу; Enter (`parse`)
        // іде, поки доповнення рахує.
        let slow = Box::pin(shell.complete("slowcmd a", 9, &home));
        let enter = Box::pin(async {
            smol::Timer::after(std::time::Duration::from_millis(500)).await;
            let started = std::time::Instant::now();
            let complete = shell.parse("echo 'a").await.unwrap();
            (complete, started.elapsed())
        });
        match futures::future::select(slow, enter).await {
            futures::future::Either::Left((done, _)) => panic!("доповнення зі sleep 60 скінчилось: {done:?}"),
            futures::future::Either::Right(((complete, took), slow)) => {
                assert!(!complete);
                assert!(took < std::time::Duration::from_secs(2), "Enter чекав доповнення: {took:?}");
                assert!(std::fs::read_to_string(home.join("slow.pids")).is_ok_and(|pids| !pids.trim().is_empty()), "доповнення рахувало");
                drop(slow);
            }
        }
        wait_dead(&home.join("slow.pids")).await;
        assert!(shell.parse("echo ok").await.unwrap());
    });
}

/// R-68: обірваний запис у FIFO мосту і запис пастки після нього (що лишав
/// `SIGTERM` посеред старого запису), поки доповнення рахує, не зсувають його
/// відповіді й наступних; `SIGTERM` фоновому доповненню в різні миті —
/// наступні запити відповідають своїм і одразу, а файлів відповідей не
/// лишається.
#[test]
fn обірваний_запис_і_скасування_не_зсувають_мосту() {
    use std::io::Write as _;
    let bashrc = "PS1='$ '\n_big() { COMPREPLY=($(seq -f 'cand%05g' 1 3000)); }\ncomplete -F _big bigcmd\n_late() { sleep 1; COMPREPLY=(one two); }\ncomplete -F _late latecmd\nexport ZMC_TEST_VAR=hello\n";
    with_host(bashrc, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "echo \"$__zmc_dir\" > ~/zmc-dir", false).await;
        let dir = PathBuf::from(std::fs::read_to_string(home.join("zmc-dir")).unwrap().trim());
        // Сміття у FIFO, поки доповнення рахує: старий вид (поле без кінця й
        // відповідь пастки) і обірваний запис із записом `killed` після нього.
        let late = Box::pin(shell.complete("latecmd ", 8, &home));
        let garbage = Box::pin(async {
            smol::Timer::after(std::time::Duration::from_millis(300)).await;
            let mut fifo = std::fs::OpenOptions::new().write(true).open(dir.join("reply")).unwrap();
            fifo.write_all(b"5\x00{\"cand5\x00{\"error\":\"killed\"}\x00").unwrap();
            fifo.write_all(b"6\x00reply\x0050\x00{\"cand\x006\x00killed\x000\x00\x00").unwrap();
            smol::Timer::after(std::time::Duration::from_secs(3)).await;
        });
        let started = std::time::Instant::now();
        match futures::future::select(late, garbage).await {
            futures::future::Either::Left((completion, _)) => {
                let candidates = completion.expect("доповнення").candidates;
                assert_eq!(candidates, vec!["one".to_string(), "two".to_string()]);
            }
            futures::future::Either::Right(_) => panic!("доповнення не відповіло після сміття у FIFO: {:?}", started.elapsed()),
        }
        assert_eq!(shell.var("ZMC_TEST_VAR").await.unwrap().as_deref(), Some("hello"));
        for step in 0..20u64 {
            let big = Box::pin(shell.complete("bigcmd c", 8, &home));
            let timer = smol::Timer::after(std::time::Duration::from_millis(step * 3));
            if let futures::future::Either::Right((_, big)) = futures::future::select(big, timer).await {
                drop(big);
            }
        }
        let started = std::time::Instant::now();
        assert_eq!(shell.var("ZMC_TEST_VAR").await.unwrap().as_deref(), Some("hello"));
        assert!(!shell.parse("echo 'a").await.unwrap());
        let completion = shell.complete("bigcmd c", 8, &home).await.expect("доповнення");
        assert_eq!(completion.candidates.len(), 3000);
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
        smol::Timer::after(std::time::Duration::from_millis(500)).await;
        let left: Vec<String> = std::fs::read_dir(&dir).unwrap().filter_map(|entry| entry.ok()).map(|entry| entry.file_name().to_string_lossy().into_owned()).filter(|name| name.starts_with("answer.")).collect();
        assert!(left.is_empty(), "лишились файли відповідей: {left:?}");
    });
}

/// Кінець команди за межу часу: код.
async fn finished_within(events: &mut Events, ms: u64) -> Option<i32> {
    match event_where(events, ms, |e| matches!(e, ShellEvent::Finished { .. })).await {
        Some(ShellEvent::Finished { code, .. }) => Some(code),
        _ => None,
    }
}

/// Команда пішла (мітка `C`): ввід тепер іде програмі.
async fn started(shell: &ShellHandle, events: &mut Events, line: &str) {
    assert!(cmd(shell, line, false).await, "{line:?}: Shell не взяв команду");
    assert!(event_where(events, 10_000, |e| matches!(e, ShellEvent::Started { .. })).await.is_some(), "{line:?}: нема started");
}

/// Вставка, більша за буфер pty: рядки-коментарі, тож просочене bash не
/// виконав би.
fn big_paste() -> Vec<u8> {
    let mut out = Vec::new();
    let mut n = 0u32;
    while out.len() < 300_000 {
        out.extend_from_slice(format!("#{n:0>98}\n").as_bytes());
        n += 1;
    }
    out
}

/// PT-10.8 (PT-2.38, PT-2.39): Ctl-c на `sleep 100` — `SIGINT`, код 130;
/// програма в сирому режимі отримує Ctl-c байтом 0x03; вставка, більша за
/// буфер pty, програмі, що спершу спить, доходить цілою й по порядку; поки
/// pty повний і запис потоку стоїть, Ctl-c перериває програму.
#[test]
fn ввід_потоком_і_ctrl_c() {
    with_host(PLAIN, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        let interrupt = || shell.signal(mc_session::run::Signal::Interrupt);
        // Ctl-c — сигнал.
        started(&shell, &mut events, "sleep 100").await;
        smol::Timer::after(std::time::Duration::from_millis(300)).await;
        interrupt().await;
        assert_eq!(finished_within(&mut events, 5_000).await, Some(130), "sleep не перервано");
        prompt(&mut events).await;
        // Сирий режим: Ctl-c — байт.
        started(&shell, &mut events, "stty raw -echo; dd bs=1 count=1 2>/dev/null | od -An -tx1 > ~/raw.out; stty sane").await;
        smol::Timer::after(std::time::Duration::from_millis(500)).await;
        interrupt().await;
        assert_eq!(finished_within(&mut events, 5_000).await, Some(0), "сирий режим перервано");
        prompt(&mut events).await;
        assert_eq!(std::fs::read_to_string(home.join("raw.out")).unwrap().trim(), "03");
        // Вставка програмі, що спершу спить: ціла й по порядку.
        let paste = big_paste();
        started(&shell, &mut events, &format!("stty raw -echo; sleep 1; head -c {} > ~/paste.out; stty sane", paste.len())).await;
        let writes = futures::future::join_all(paste.chunks(4096).map(|chunk| shell.input(chunk)));
        let (_, code) = futures::join!(writes, finished_within(&mut events, 20_000));
        assert_eq!(code, Some(0));
        prompt(&mut events).await;
        assert!(std::fs::read(home.join("paste.out")).unwrap() == paste, "вставка не ціла");
        // Pty повний, запис потоку стоїть — Ctl-c не чекає за ним.
        started(&shell, &mut events, "sleep 100").await;
        let writes = futures::future::join_all(paste.chunks(4096).map(|chunk| shell.input(chunk)));
        let stuck = async {
            smol::Timer::after(std::time::Duration::from_millis(500)).await;
            interrupt().await;
            finished_within(&mut events, 3_000).await
        };
        let (_, code) = futures::join!(writes, stuck);
        assert_eq!(code, Some(130), "Ctl-c чекав за потоком вводу");
        prompt(&mut events).await;
    });
}

/// Події за `ms` мс, що підходять.
async fn events_within(events: &mut Events, ms: u64, want: impl Fn(&ShellEvent) -> bool) -> Vec<ShellEvent> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    let mut out = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as u64;
        if left == 0 {
            return out;
        }
        match next(events, left).await {
            Some(event) if want(&event) => out.push(event),
            Some(_) => {}
            None => return out,
        }
    }
}

fn is_command(event: &ShellEvent) -> bool {
    matches!(event, ShellEvent::Started { .. } | ShellEvent::Finished { .. })
}

/// PT-3.26: рядок, у якому bash нічого не виконав (коментар, пробіли,
/// синтаксична помилка), — `notRun` зі станом запрошення, без `started` і
/// `finished`, і Shell одразу вільний.
#[test]
fn рядок_без_команди_notrun() {
    with_host(PLAIN, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        for line in ["# x", "   ", "echo x )"] {
            match shell.command(line, false).await {
                CommandOutcome::NotRun { prompt, from, to } => {
                    assert_eq!(prompt.cwd.canonicalize().unwrap(), home.canonicalize().unwrap());
                    assert!(to >= from, "{line:?}: межі {from}..{to}");
                }
                other => panic!("{line:?}: {other:?}"),
            }
            let seen = events_within(&mut events, 300, |e| is_command(e) || matches!(e, ShellEvent::Prompt { .. })).await;
            assert!(seen.is_empty(), "{line:?}: події {seen:?}");
        }
        let (code, ..) = run(&shell, &mut events, "echo free", false).await;
        assert_eq!(code, 0);
        let list = host.shells().list().await.unwrap();
        assert_eq!(list[0].last.line, "echo free", "notRun останньою командою не став");
    });
}

/// R-28 (SL-4.2, SL-4.6): невдале розширення історії, `!!:p` і
/// `histverify` у `.bashrc` — bash не виконує рядка й не дає мітки `C`;
/// хід кінчається `notRun`, і Shell не висить.
#[test]
fn розширення_історії_без_виконання_не_вішає_shell() {
    let bashrc = "PS1='$ '\nshopt -s histverify histreedit\n";
    with_host(bashrc, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "echo first", false).await;
        for line in ["!nosuchevent", "!!:p"] {
            let outcome = smol::future::or(async { Some(shell.command(line, false).await) }, async {
                smol::Timer::after(std::time::Duration::from_secs(10)).await;
                None
            })
            .await;
            match outcome {
                Some(CommandOutcome::NotRun { .. }) => {}
                other => panic!("{line:?}: {other:?}"),
            }
        }
        // `!!` з мосту при `histverify` людини виконується одразу.
        let (code, ..) = run(&shell, &mut events, "!!", false).await;
        assert_eq!(code, 0);
    });
}

/// R-135 (SL-3.8): рядок, на якому bash чекає
/// продовження (PS2), а перевірка повноти визнала повним, — хід без мітки;
/// Ctl-c доходить до bash, і хід кінчається `notRun`, а Shell вільний.
#[test]
fn продовження_ps2_перериває_ctrl_c() {
    with_host(PLAIN, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        let line = "echo \"$(echo 'a\"b')\" \\";
        let outcome = shell.command(line, false);
        let interrupt = async {
            smol::Timer::after(std::time::Duration::from_millis(500)).await;
            shell.signal(mc_session::run::Signal::Interrupt).await;
            smol::Timer::after(std::time::Duration::from_secs(15)).await;
        };
        match smol::future::or(async { Some(outcome.await) }, async {
            interrupt.await;
            None
        })
        .await
        {
            Some(CommandOutcome::NotRun { .. } | CommandOutcome::Started(_)) => {}
            other => panic!("{other:?}"),
        }
        let (code, ..) = run(&shell, &mut events, "echo free", false).await;
        assert_eq!(code, 0);
    });
}

/// R-15, R-16, R-99: `hide` і одразу `command` — команда виконується після
/// нового запрошення; два `hide` поспіль — відповіді в порядку, кожна зі
/// своїм каталогом, і подій `prompt` нема.
#[test]
fn прихований_cd_у_черзі() {
    with_host(PLAIN, None, async |host, home| {
        let (a, b) = (home.join("a"), home.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        let (first, second) = futures::join!(hide(&host, &shell, &a), hide(&host, &shell, &b));
        match (first, second) {
            (HideOutcome::Done { entered: true, prompt: pa }, HideOutcome::Done { entered: true, prompt: pb }) => {
                assert_eq!((pa.cwd, pb.cwd), (a.clone(), b.clone()));
            }
            other => panic!("{other:?}"),
        }
        let prompts = events_within(&mut events, 500, |e| matches!(e, ShellEvent::Prompt { .. } | ShellEvent::Place { .. })).await;
        assert!(prompts.is_empty(), "прихований cd дав події: {prompts:?}");
        let (hidden, started) = futures::join!(hide(&host, &shell, &a), shell.command("pwd > ~/pwd.out", false));
        assert!(matches!(hidden, HideOutcome::Done { entered: true, .. }), "{hidden:?}");
        assert!(matches!(started, CommandOutcome::Started(_)), "{started:?}");
        finished(&mut events).await;
        prompt(&mut events).await;
        assert_eq!(std::fs::read_to_string(home.join("pwd.out")).unwrap().trim(), a.to_string_lossy());
    });
}

/// R-105, PT-3.10, PT-3.24: `hide` у каталог-симлінк — `entered`, каталог —
/// логічний шлях; у каталог, якого нема, — `noDir`; у видалений після
/// відкриття — не `entered`; bash на місці; каталог bash, видалений
/// командою, лишається тим самим логічним шляхом.
#[test]
fn логічний_каталог() {
    with_host(PLAIN, None, async |host, home| {
        let real = home.join("real");
        let link = home.join("link");
        std::fs::create_dir_all(real.join("gone")).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        match hide(&host, &shell, &link).await {
            HideOutcome::Done { entered: true, prompt } => assert_eq!(prompt.cwd, link),
            other => panic!("{other:?}"),
        }
        // Той самий каталог під іншим ім'ям: ім'я — те, що просили, і
        // «увійшов» — за текстом (PC-7.1, R-129); і назад.
        match hide(&host, &shell, &real).await {
            HideOutcome::Done { entered: true, prompt } => assert_eq!(prompt.cwd, real),
            other => panic!("{other:?}"),
        }
        match hide(&host, &shell, &link).await {
            HideOutcome::Done { entered: true, prompt } => assert_eq!(prompt.cwd, link),
            other => panic!("{other:?}"),
        }
        // Каталог, якого нема, не відкривається: `noDir`, bash на місці
        // (PT-3.24).
        assert!(matches!(hide(&host, &shell, &home.join("nowhere")).await, HideOutcome::Refused(Refused::NoDir)));
        // Відкритий, але видалений до `cd`, — `cd` не вдався, bash на місці.
        let doomed = home.join("doomed");
        std::fs::create_dir_all(&doomed).unwrap();
        let opened = host.panel().open(&mc_vfs::VfsPath::Local(doomed.clone()), true);
        opened.reply.await.unwrap();
        std::fs::remove_dir(&doomed).unwrap();
        match shell.hide(&opened.object).await {
            HideOutcome::Done { entered: false, prompt } => assert_eq!(prompt.cwd, link),
            other => panic!("{other:?}"),
        }
        let gone = link.join("gone");
        assert!(matches!(hide(&host, &shell, &gone).await, HideOutcome::Done { entered: true, .. }));
        assert!(cmd(&shell, &format!("rmdir {}", real.join("gone").display()), false).await);
        finished(&mut events).await;
        assert_eq!(prompt(&mut events).await, gone, "видалений каталог — той самий логічний шлях");
        let list = host.shells().list().await.unwrap();
        assert_eq!(list[0].dir, gone);
    });
}

/// PC-8, R-130, R-279: людина вимкнула `promptvars` — мітки тримаються,
/// команда мостом має початок, кінець і нове запрошення.
#[test]
fn promptvars_вимкнено() {
    with_host("PS1='$ '\nshopt -u promptvars\n", None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        assert!(cmd(&shell, "true", false).await);
        finished(&mut events).await;
        assert_eq!(prompt(&mut events).await, home);
        assert!(cmd(&shell, "cd /", false).await);
        finished(&mut events).await;
        assert_eq!(prompt(&mut events).await, PathBuf::from("/"));
    });
}

/// R-02, R-67: `resize` на менше після виводу на весь екран, потім `hide` —
/// у прокрутці одне запрошення, вивід цілий; `hide` при запрошенні в
/// нижньому рядку не прокручує screen.
#[test]
fn прихований_cd_унизу_і_після_resize() {
    with_host(PLAIN, None, async |host, home| {
        let sub = home.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "seq 1 30", false).await;
        // Запрошення в нижньому рядку: прихований `cd` не прокручує screen —
        // нове запрошення там само, у нижньому рядку, а не рядком вище.
        let before = scrollback(&shell).await;
        match hide(&host, &shell, &sub).await {
            HideOutcome::Done { entered: true, prompt } => assert_eq!(prompt.place.row, 23, "екран прокрутився"),
            other => panic!("{other:?}"),
        }
        let after = scrollback(&shell).await;
        let trim = |mut v: Vec<String>| {
            while v.last().is_some_and(|l| l.is_empty() || l == "$") {
                v.pop();
            }
            v
        };
        assert_eq!(trim(after), trim(before));
        // Менший screen, потім прихований `cd`.
        shell.resize(80, 10).await;
        smol::Timer::after(std::time::Duration::from_millis(500)).await;
        assert!(matches!(hide(&host, &shell, &home).await, HideOutcome::Done { entered: true, .. }));
        let lines = scrollback(&shell).await;
        for n in 1..=30 {
            assert!(lines.iter().any(|l| *l == n.to_string()), "рядка {n} нема: {lines:?}");
        }
        assert_eq!(lines.iter().filter(|l| *l == "$").count(), 1, "запрошень: {lines:?}");
    });
}

/// PT-3.11: запрошення у два рядки після виводу на весь screen (перевід рядка
/// в запрошенні прокручує екран), потім функція мосту (readline перемальовує
/// лише нижній рядок, без мітки `A`) і прихований `cd` — у прокрутці одне
/// запрошення, верхнього рядка старого не лишилось.
#[test]
fn прихований_cd_дворядкового_запрошення() {
    with_host("PS1='top\\n$ '\n", None, async |host, home| {
        let sub = home.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "seq 1 30", false).await;
        assert!(shell.parse("echo x").await.unwrap());
        let trim = |mut v: Vec<String>| {
            while v.last().is_some_and(|l| l.is_empty() || l == "$" || l == "top") {
                v.pop();
            }
            v
        };
        let before = scrollback(&shell).await;
        assert!(matches!(hide(&host, &shell, &sub).await, HideOutcome::Done { entered: true, .. }));
        assert!(shell.parse("echo y").await.unwrap());
        assert!(matches!(hide(&host, &shell, &home).await, HideOutcome::Done { entered: true, .. }));
        let after = scrollback(&shell).await;
        assert_eq!(trim(after.clone()), trim(before), "{after:?}");
        assert_eq!(after.iter().filter(|l| *l == "top").count(), 2, "запрошень: {after:?}");
    });
}

/// R-74, PT-3.17: програма бере альтернативний екран одразу після мітки `C`
/// (`vim`) — межі виводу від рядка мітки на основному екрані, а не від верху
/// прокрутки. Мітка й `?1049h` мають прийти в одному шматку: обидві — у `PS0`,
/// одним записом bash, тож від швидкості читання pty тест не залежить; вихід
/// з альтернативного екрана — після паузи, в іншому шматку.
#[test]
fn мітка_перед_альтернативним_екраном() {
    with_host(PLAIN, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        let (_, from1, to1) = run(&shell, &mut events, "echo a", false).await;
        assert_eq!(to1 - from1, 1);
        let (_, from2, to2) = run(&shell, &mut events, r"PS0+=$'\e[?1049h'", false).await;
        assert_eq!(to2, from2, "команда без виводу");
        assert!(cmd(&shell, r"sleep 0.3; printf '\e[?1049l'; PS0=${PS0%$'\e[?1049h'}; echo b", false).await);
        let started = event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Started { .. })).await;
        let Some(ShellEvent::Started { line, .. }) = started else { panic!("нема started: {started:?}") };
        let (code, from3, to3) = finished(&mut events).await;
        prompt(&mut events).await;
        assert_eq!(code, 0);
        // Між командами — рядок запрошення з командою, як між першими двома.
        assert_eq!((line, from3, to3), (to2 + (from2 - to1), to2 + (from2 - to1), to2 + (from2 - to1) + 1), "межі виводу після альтернативного екрана");
        let lines = shell.lines(from3, 1).await.unwrap().lines;
        assert_eq!(lines.iter().map(|l| strip(l).trim_end().to_string()).collect::<Vec<_>>(), ["b"], "рядок виводу");
    });
}

/// Дрібне R-99: перемальовування з тим самим місцем (після запиту мосту) —
/// подій нема; після `resize`, що зсунув запрошення, — `place`.
#[test]
fn place_лише_на_зміну_місця() {
    with_host(PLAIN, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        run(&shell, &mut events, "seq 1 8", false).await;
        assert!(shell.parse("echo x").await.unwrap());
        let seen = events_within(&mut events, 300, |e| matches!(e, ShellEvent::Prompt { .. } | ShellEvent::Place { .. })).await;
        assert!(seen.is_empty(), "перемальовування дало події: {seen:?}");
        shell.resize(80, 4).await;
        let place = event_where(&mut events, 5_000, |e| matches!(e, ShellEvent::Place { .. })).await;
        assert!(matches!(place, Some(ShellEvent::Place { place: p, .. }) if p.row == 3), "{place:?}");
    });
}

/// R-103: набране під час `sleep 1` і в проміжку від `D` до `B` (повільний
/// `PROMPT_COMMAND`) — одна подія `typeahead` у порядку набору.
#[test]
fn набране_наперед_одною_подією() {
    let bashrc = "PS1='$ '\n__slow_pc() { [[ -f ~/slow ]] && sleep 1; :; }\nPROMPT_COMMAND=(__slow_pc)\n";
    with_host(bashrc, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        std::fs::write(home.join("slow"), b"").unwrap();
        assert!(cmd(&shell, "sleep 1", false).await);
        event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Started { .. })).await.expect("started");
        shell.input(b"a").await;
        shell.input(b"b").await;
        finished(&mut events).await;
        shell.input(b"c").await;
        shell.input(b"d").await;
        let typed = events_within(&mut events, 3_000, |e| matches!(e, ShellEvent::Typeahead { .. })).await;
        // `ab` програма не прочитала, `cd` набрано після кінця (SL-5.8a).
        assert!(matches!(typed.as_slice(), [ShellEvent::Typeahead { bytes, typed: 2 }] if bytes == b"abcd"), "{typed:?}");
    });
}

/// R-107: невідомий вид запиту — `unknown`, у bash не пишеться; FIFO
/// відповіді зламано — `noAnswer`.
#[test]
fn відмови_мосту_з_причиною() {
    with_host(PLAIN, None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        assert_eq!(shell.request("nosuch", &[]).await, Err(Refused::Unknown));
        assert!(shell.parse("echo ok").await.unwrap());
        run(&shell, &mut events, "echo \"$__zmc_dir\" > ~/zmc-dir", false).await;
        let dir = PathBuf::from(std::fs::read_to_string(home.join("zmc-dir")).unwrap().trim());
        std::fs::remove_file(dir.join("reply")).unwrap();
        std::fs::write(dir.join("reply"), b"").unwrap();
        assert_eq!(shell.parse("echo ok").await, Err(Refused::NoAnswer));
    });
}

/// R-07, PT-3.9: `.bashrc`, що висить, — `failed(noPrompt)` за 15 с, без
/// `exited`; `.bashrc` з `exit 3` — `failed(exitedEarly 3)`; запити до Shell,
/// що не стартував, — `gone`.
#[test]
fn shell_не_стартував() {
    use mc_session::shell::ShellFailure;
    with_host("sleep 30\n", None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        let started = std::time::Instant::now();
        let parse = shell.parse("echo x");
        let failed = event_where(&mut events, 25_000, |e| matches!(e, ShellEvent::Failed(_) | ShellEvent::Exited(_))).await;
        assert!(matches!(failed, Some(ShellEvent::Failed(ShellFailure::NoPrompt))), "{failed:?}");
        assert!(started.elapsed() >= std::time::Duration::from_secs(10), "{:?}", started.elapsed());
        assert_eq!(parse.await, Err(Refused::Gone));
        assert!(host.shells().list().await.unwrap().is_empty());
    });
    with_host("exit 3\n", None, async |host, home| {
        let (_shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        let failed = event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Failed(_) | ShellEvent::Exited(_))).await;
        assert!(matches!(failed, Some(ShellEvent::Failed(ShellFailure::ExitedEarly(3)))), "{failed:?}");
    });
}

/// R-07: bash нема (`PATH` без нього) — помилка `open` з видом `notFound`.
#[test]
fn bash_нема() {
    let root = common::Scratch::new("shell");
    let home = home(root.path(), PLAIN, None);
    let mut child = common::enter(std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"))
        .arg("ensure")
        .env("HOME", &home)
        .env("PATH", "/nonexistent")
        .env("ZMC_TMPDIR", root.path().join("run"))
        .env("XDG_STATE_HOME", root.path().join("state")), None);
    let executor = smol::LocalExecutor::new();
    smol::block_on(executor.run(async {
        let (connection, driver) = child.connection();
        executor.spawn(driver).detach();
        let camp = mc_session::CampLink::hello(connection, "").await.unwrap();
        let taken = camp.take(mc_session::Take::New, 1).await.unwrap();
        let opened = taken.host.shells().open(&spec(&home)).await;
        assert!(matches!(opened, Err(mc_vfs::VfsError::NotFound)), "{:?}", opened.map(|(_, id, _)| id));
        taken.host.close().await.unwrap();
        drop(camp);
    }));
    child.cut();
}

/// R-106, PT-3.14: команда скінчилась без приймача (з'єднання обірвано) —
/// новий приймач отримує `started` і `finished` з її номером; набране
/// наперед без приймача приходить новому.
#[test]
fn знімок_після_обриву() {
    let root = common::Scratch::new("shell");
    let home = home(root.path(), PLAIN, None);
    let spawn = |resume: Option<u64>| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"));
        command.arg("ensure");
        command
            .env("HOME", &home)
            .env("ZMC_TMPDIR", root.path().join("run"))
            .env("XDG_STATE_HOME", root.path().join("state"))
            .env_remove("PROMPT_COMMAND")
            .env_remove("HISTFILE");
        common::enter(&mut command, resume)
    };
    let executor = smol::LocalExecutor::new();
    let connect = async |child: &mut common::Wire| {
        let (connection, driver) = child.connection();
        executor.spawn(driver).detach();
        mc_session::CampLink::hello(connection, "").await.unwrap()
    };
    let mut first = spawn(None);
    let mut second = None;
    smol::block_on(executor.run(async {
        let camp = connect(&mut first).await;
        let taken = camp.take(mc_session::Take::New, 1).await.unwrap();
        let session = taken.id;
        let (shell, shell_id, mut events) = taken.host.shells().open(&spec(&home)).await.unwrap();
        prompt(&mut events).await;
        let number = match shell.command("sleep 1; echo done", false).await {
            CommandOutcome::Started(number) => number,
            other => panic!("{other:?}"),
        };
        shell.input(b"typed").await;
        // Запис потоку кінчається, щойно вікно потоку має місце, а не коли
        // Opsbox його взяв: дати дійти.
        smol::Timer::after(std::time::Duration::from_millis(300)).await;
        // Обрив посеред команди.
        first.cut();
        drop((camp, taken.host, shell, events));
        smol::Timer::after(std::time::Duration::from_secs(3)).await;
        let mut child = spawn(Some(session));
        let camp = connect(&mut child).await;
        second = Some(child);
        let taken = camp.take(mc_session::Take::Resume(session), 1).await.unwrap();
        let list = taken.host.shells().list().await.unwrap();
        assert_eq!((list[0].last.number, list[0].last.finished.map(|f| f.0)), (number, Some(0)));
        let (_shell, mut events) = taken.host.shells().get(shell_id).await.unwrap();
        let got = events_within(&mut events, 2_000, |e| is_command(e) || matches!(e, ShellEvent::Typeahead { .. })).await;
        assert!(
            matches!(got.as_slice(), [ShellEvent::Started { number: a, .. }, ShellEvent::Finished { number: b, code: 0, .. }, ShellEvent::Typeahead { bytes, .. }] if *a == number && *b == number && bytes == b"typed"),
            "{got:?}"
        );
        taken.host.close().await.unwrap();
    }));
    first.cut();
    if let Some(child) = second {
        child.cut();
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// PT-2.13: повтор `Shell.command` з тим самим ключем рядка вдруге не
/// виконує, а відповідає номером тієї самої команди; ключ — в останній
/// команді списку. Повтор `Shells.open` з тим самим ключем віддає той самий
/// Shell, і список має його ключ.
#[test]
fn повтор_ключа_не_виконує_вдруге() {
    with_host(PLAIN, None, async |host, home| {
        let open_key = mc_session::next_key();
        let (events_tx, mut events) = futures::channel::mpsc::unbounded();
        let (shell, id) = host.shells().open_keyed(open_key, &spec(&home), events_tx).await.unwrap();
        prompt(&mut events).await;
        // Повтор — той самий Shell новому приймачу: події тепер ідуть туди,
        // знімок дає запрошення.
        let (again_tx, mut events) = futures::channel::mpsc::unbounded();
        let (_same, same_id) = host.shells().open_keyed(open_key, &spec(&home), again_tx).await.unwrap();
        assert_eq!(same_id, id, "повтор open — той самий Shell");
        prompt(&mut events).await;
        assert_eq!(host.shells().list().await.unwrap().len(), 1);
        let marker = home.join("count");
        let line = format!("echo x >> {}", marker.display());
        let key = mc_session::next_key();
        let first = shell.command_keyed(key, &line, false).await;
        let CommandOutcome::Started(number) = first else { panic!("{first:?}") };
        finished(&mut events).await;
        prompt(&mut events).await;
        let repeat = shell.command_keyed(key, &line, false).await;
        assert_eq!(repeat, CommandOutcome::Started(number), "повтор — та сама команда");
        smol::Timer::after(std::time::Duration::from_millis(500)).await;
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x\n", "рядок виконано раз");
        let list = host.shells().list().await.unwrap();
        assert_eq!((list[0].key, list[0].last.key, list[0].last.number), (open_key, key, number));
    });
}

/// Серія шматків вводу з номерами — рядки `0000`, `0001`, …: по них видно,
/// чи хоч один став не на своє місце.
fn numbered(count: usize) -> Vec<Vec<u8>> {
    (0..count).map(|n| format!("{n:04}\n").into_bytes()).collect()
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

/// Порядок вводу в першу мить (помічене на кроці 10): об'єкт вводу береться
/// конвеєром (`Shell.input`), і серія `write` без очікування йде, поки його
/// ще нема. Одразу після `open` — набраним наперед у порядку набору; одразу
/// після нового `Shells.get` (так само бере ввід дзеркало на переприв'язці) —
/// програмі `cat`, байт у байт, і `eof` після всіх шматків.
#[test]
fn ввід_у_першу_мить_по_порядку() {
    with_host(PLAIN, None, async |host, home| {
        let chunks = numbered(300);
        let want = chunks.concat();
        for round in 0..3 {
            let (shell, id, mut events) = host.shells().open(&spec(&home)).await.unwrap();
            let writes = futures::future::join_all(chunks.iter().map(|chunk| shell.input(chunk)));
            let typed = async {
                let mut got = Vec::new();
                while got.len() < want.len() {
                    match event_where(&mut events, 20_000, |e| matches!(e, ShellEvent::Typeahead { .. })).await {
                        Some(ShellEvent::Typeahead { bytes, .. }) => got.extend_from_slice(&bytes),
                        _ => break,
                    }
                }
                got
            };
            let (_, got) = futures::join!(writes, typed);
            assert_in_order(&got, &want, &format!("набране наперед одразу після open, коло {round}"));
            let mut shell = shell;
            for again in 0..5 {
                let out = format!("order-{round}-{again}.out");
                started(&shell, &mut events, &format!("cat > ~/{out}")).await;
                let (handle, received) = host.shells().get(id).await.unwrap();
                (shell, events) = (handle, received);
                let writes = futures::future::join_all(chunks.iter().map(|chunk| shell.input(chunk)));
                let eof = shell.eof();
                let (_, _, code) = futures::join!(writes, eof, finished_within(&mut events, 10_000));
                assert_eq!(code, Some(0), "cat не скінчився на eof, коло {round}.{again}");
                prompt(&mut events).await;
                assert_in_order(&std::fs::read(home.join(&out)).unwrap(), &want, &format!("cat одразу після Shells.get, коло {round}.{again}"));
            }
            shell.close(true).await.unwrap();
        }
    });
}

/// R-33: Shell, закритий людиною ще до першого запрошення, — `exited`, а не
/// невдалий старт: вікно йде звичайним шляхом закриття (PT-3.21).
#[test]
fn закритий_на_старті_shell_виходить() {
    with_host("sleep 30\n", None, async |host, home| {
        let (shell, _, mut events) = host.shells().open(&spec(&home)).await.unwrap();
        // `.bashrc` ще спить: bash стартує.
        let _ = next(&mut events, 500).await;
        assert!(!shell.close(false).await.unwrap(), "Shell, що стартує, не зайнятий");
        let end = event_where(&mut events, 10_000, |e| matches!(e, ShellEvent::Failed(_) | ShellEvent::Exited(_))).await;
        assert!(matches!(end, Some(ShellEvent::Exited(_))), "{end:?}");
    });
}

/// R-136: Shell у каталозі-симлінку стартує з логічним шляхом — перше
/// запрошення несе його, а не ціль симлінка (PT-3.10).
#[test]
fn старт_у_логічному_каталозі() {
    with_host(PLAIN, None, async |host, home| {
        let real = home.join("real");
        let link = home.join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (_shell, _, mut events) = host.shells().open(&spec(&link)).await.unwrap();
        assert_eq!(prompt(&mut events).await, link);
    });
}
