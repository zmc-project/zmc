//! Спільне для тестів через справжній `zmc-opsbox attach`.

use std::path::Path;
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
