//! Корпус потоків (TM-7.1): записані байти програм у
//! `tests/streams/*.bin`, поруч — очікуваний стан (`*.expect`): сітка текстом
//! зі стилями, події, відповіді, логічні рядки. Тести — на трейт: кожна
//! реалізація крейта проходить ті самі потоки без правок.
//!
//! Записати потоки наново (на цій машині, з її програмами):
//! `cargo test -p mc_term --test corpus -- --ignored record`;
//! переписати очікуване з першої реалізації крейта: `MC_TERM_BLESS=1 cargo test -p mc_term --test corpus`.
//! Самі перевірки — у `mc_term::conformance` (TM-7.1).

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use mc_term::conformance::{COLS, ROWS, streams, streams_dir};

#[test]
fn кожен_потік_корпусу() {
    let streams = streams();
    assert!(!streams.is_empty(), "корпус порожній");
    if std::env::var_os("MC_TERM_BLESS").is_some() {
        let (_, make) = mc_term::emulators()[0];
        for stream in &streams {
            let bytes = std::fs::read(stream).unwrap();
            #[allow(clippy::disallowed_methods)]
            std::fs::write(stream.with_extension("expect"), mc_term::conformance::run(make, &bytes, bytes.len())).unwrap();
        }
        return;
    }
    let mut failed = Vec::new();
    for (name, make) in mc_term::emulators() {
        for stream in &streams {
            if let Err(err) = mc_term::conformance::corpus_stream(name, make, stream) {
                failed.push(format!("{name}: {}: {err}", stream.display()));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Фільтр, що лише записує байти: так Terminal віддає сирий потік.
#[derive(Default)]
struct Tape(RefCell<Vec<u8>>);

impl mc_term::FeedFilter for Tape {
    fn step(&self, rest: &[u8], _: mc_term::View) -> mc_term::Step {
        self.0.borrow_mut().extend_from_slice(rest);
        mc_term::Step::Feed(rest.len())
    }
}

struct Quiet;

impl mc_term::ScreenListener for Quiet {
    fn changed(&self) {}
    fn title(&self, _: String) {}
    fn bell(&self) {}
    fn clipboard(&self, _: String) {}
    fn exited(&self, _: i32) {}
}

/// Сценарій запису: скрипт bash, середовище й клавіші з паузою перед кожною;
/// `kill` — через стільки мілісекунд після клавіш програму вбито, щоб потік
/// скінчився посеред її роботи, на її екрані.
struct Scenario {
    name: &'static str,
    script: &'static str,
    env: &'static [(&'static str, &'static str)],
    keys: &'static [(u64, &'static [u8])],
    kill: Option<u64>,
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "ls-color",
        script: "d=$(mktemp -d) && cd \"$d\" && mkdir dir && touch plain run.sh a.tar.gz && chmod +x run.sh && ln -s plain link && ln -s nowhere broken && ls --color=always -F; cd /; rm -rf \"$d\"",
        env: &[],
        keys: &[],
        kill: None,
    },
    Scenario { name: "less", script: "seq -f 'line %g' 1 100 | less", env: &[("LESSHISTFILE", "-")], keys: &[(500, b"G"), (300, b"k")], kill: Some(300) },
    Scenario {
        name: "vim",
        script: "exec vi -u NONE -N",
        env: &[],
        keys: &[(500, b"ihello world\x1b"), (200, b":set number\r"), (200, b"o\xc3\xa9\xe4\xbd\xa0\x1b"), (200, b"i")],
        kill: Some(300),
    },
    // Лише один процес: список процесів машини в корпусі ні до чого.
    Scenario { name: "top", script: "sleep 30 & exec top -d 0.3 -p $!", env: &[], keys: &[], kill: Some(1200) },
    Scenario { name: "colors", script: "python3 \"$ZMC_REPO/script/term-colors.py\" page", env: &[], keys: &[], kill: None },
    Scenario {
        name: "wrap-wide",
        script: "printf 'abc%.0s' $(seq 30); printf '\\n'; printf '漢字かな交じり%.0s' $(seq 8); printf '\\n'; printf 'x%.0s' $(seq 79); printf '漢\\n'; printf '🙂 emoji\\n'",
        env: &[],
        keys: &[],
        kill: None,
    },
    Scenario { name: "combining", script: "printf 'e\\xcc\\x81 a\\xcc\\x88 n\\xcc\\x83\\n'; printf '\\xe1\\x84\\x80\\xe1\\x85\\xa1 ok\\n'", env: &[], keys: &[], kill: None },
    Scenario {
        name: "queries",
        script: "stty -echo; printf '\\033]4;1;?\\007\\033]10;?\\007\\033]11;?\\033\\\\\\033[c\\033[5n\\033[6n\\033[18t\\033[14t'; sleep 0.3; stty echo; echo done",
        env: &[],
        keys: &[],
        kill: None,
    },
    Scenario {
        name: "osc",
        script: "printf '\\033]0;title zero\\007\\033]2;title two\\033\\\\\\033]7;file://host/tmp/dir\\007\\033]52;c;aGVsbG8=\\007\\033]8;;https://example.org\\033\\\\link\\033]8;;\\033\\\\ \\007bell\\n'",
        env: &[],
        keys: &[],
        kill: None,
    },
    Scenario {
        name: "bash-marks",
        // Неінтерактивний bash прибирає PS1 із середовища — тож через `exec`.
        script: "PS1='\\[\\e]133;A\\a\\]$ \\[\\e]133;B\\a\\]' exec bash --norc --noprofile -i",
        env: &[("PS0", "\\e]133;C\\a"), ("PROMPT_COMMAND", "printf '\\e]133;D;%s\\a' $?"), ("HISTFILE", "/dev/null")],
        keys: &[(500, b"echo hi\r"), (300, b"false\r"), (300, b"exit\r")],
        kill: None,
    },
];

#[test]
#[ignore]
fn record() {
    let only = std::env::var("MC_TERM_RECORD").ok();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    std::fs::create_dir_all(streams_dir()).unwrap();
    for scenario in SCENARIOS {
        if only.as_deref().is_some_and(|only| only != scenario.name) {
            continue;
        }
        let tape = Rc::new(Tape::default());
        let mut env: Vec<(String, String)> = vec![("TERM".into(), "xterm-256color".into()), ("LANG".into(), "C.UTF-8".into()), ("LC_ALL".into(), "C.UTF-8".into()), ("ZMC_REPO".into(), repo.display().to_string())];
        env.extend(scenario.env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let command = mc_term::Command { program: "bash".into(), args: vec!["-c".into(), scenario.script.into()], dir: std::env::temp_dir(), env, cols: COLS, rows: ROWS };
        let filter: Rc<dyn mc_term::FeedFilter> = tape.clone();
        let options = mc_term::Options { listener: Rc::new(Quiet), filter: Some(filter), palette: None };
        let executor = smol::LocalExecutor::new();
        smol::block_on(executor.run(async {
            let (terminal, events, drive) = mc_term::Terminal::spawn(command, options).unwrap();
            executor.spawn(drive).detach();
            for (pause, keys) in scenario.keys {
                smol::Timer::after(Duration::from_millis(*pause)).await;
                terminal.write(keys);
            }
            if let Some(pause) = scenario.kill {
                smol::Timer::after(Duration::from_millis(pause)).await;
                terminal.signal(libc::SIGKILL);
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let event = smol::future::or(async { events.recv().await.ok() }, async {
                    smol::Timer::at(deadline).await;
                    None
                })
                .await;
                match event {
                    Some(mc_term::terminal::Event::Exited(_)) => break,
                    Some(_) => {}
                    None => panic!("{}: не скінчився", scenario.name),
                }
            }
        }));
        #[allow(clippy::disallowed_methods)]
        std::fs::write(streams_dir().join(format!("{}.bin", scenario.name)), tape.0.borrow().as_slice()).unwrap();
    }
}
