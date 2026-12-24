//! Спільне для тестів через справжній `zmc-opsbox`.

// Кожен тест бере звідси своє.
#![allow(dead_code)]

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Каталог сценарію: сокети (`run`), стан (`state`), домівка й решта — під
/// ним. Зникає разом зі значенням, хоч би як скінчився тест, але лише після
/// того, як вийшли всі процеси прогону: Opsbox, що ще завершується, інакше
/// створив би `run` наново вже після прибирання.
pub struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    pub fn new(kind: &str) -> Self {
        Scratch { dir: tempfile::Builder::new().prefix(&format!("zmc-{kind}-")).tempdir().unwrap() }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let mark = format!("ZMC_TMPDIR={}", self.path().join("run").display()).into_bytes();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) && alive_with(&mark) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Чи живе процес, у чиєму оточенні є змінна `mark` (`ІМ'Я=значення`).
/// Оточення зомбі порожнє, тож він не рахується.
fn alive_with(mark: &[u8]) -> bool {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|entry| {
        std::fs::read(entry.path().join("environ")).is_ok_and(|environ| environ.split(|byte| *byte == 0).any(|var| var == mark))
    })
}

/// Сокет, куди ввійшло вікно тесту.
pub struct Wire {
    stream: Option<mc_session::socket::Stream>,
    /// Той самий сокет, доки живе з'єднання.
    raw: Weak<UnixStream>,
}

/// Вікно приходить до Opsbox, як Pult: `command` — `zmc-opsbox ensure` з
/// оточенням тесту, `resume` — своя сесія.
pub fn enter(command: &mut std::process::Command, resume: Option<u64>) -> Wire {
    use mc_session::socket;
    let out = command.stdin(std::process::Stdio::null()).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let path = String::from_utf8(out.stdout).unwrap();
    let stream = smol::block_on(async {
        let knock = socket::knock(Path::new(path.trim()), socket::LOCAL_KNOCK).await;
        let (socket::Knock::Same(stream) | socket::Knock::Other(stream)) = knock else { panic!("Opsbox мовчить") };
        socket::enter(stream, resume).await.unwrap()
    });
    Wire { stream: Some(stream), raw: Weak::new() }
}

impl Wire {
    pub fn connection(&mut self) -> (mc_session::Connection, mc_session::Driver) {
        let (reader, writer, raw) = self.halves();
        let (connection, driver) = mc_session::connect_stream(reader, writer);
        (connection, Box::pin(async move {
            driver.await;
            drop(raw);
        }))
    }

    /// Обидві половини сокета і він сам: його тримає драйвер з'єднання.
    pub fn halves(&mut self) -> (impl futures::AsyncRead + Unpin + 'static, impl futures::AsyncWrite + Unpin + 'static, Arc<UnixStream>) {
        let stream = self.stream.take().unwrap();
        let raw = Arc::new(stream.get_ref().try_clone().unwrap());
        self.raw = Arc::downgrade(&raw);
        let (reader, writer) = futures::AsyncReadExt::split(stream);
        (reader, writer, raw)
    }

    /// Обрив з'єднання.
    pub fn cut(&self) {
        if let Some(raw) = self.raw.upgrade() {
            let _ = raw.shutdown(std::net::Shutdown::Both);
        }
    }
}
