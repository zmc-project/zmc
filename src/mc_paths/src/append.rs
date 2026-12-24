//! Журнали (bigjob place-io OP-1.4): дописування в кінець файла, який
//! пишуть і інші процеси (stderr Opsbox, кілька вікон Pult). Без гарантій
//! запису — журнал нічого не замінює і нічиїх даних не несе.
//!
//! Тут же журнал процесу (P-4.4, P-4.4a): записи `log` — рядками в stderr, а
//! stderr — у файл журналу, який переходить у `<ім'я>.1`, коли виростає.

// Один із п'яти дозволених записувачів (`clippy.toml`, OP-1.4).
#![allow(clippy::disallowed_methods)]

use std::io::Write as _;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// Журнал `path` на дописування; нема — створюється лише для власника: у
/// журналах — команди й шляхи людини.
pub fn open(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path)
}

/// Журнал, більший за це, на найближчій перевірці стає `<ім'я>.1`: два файли
/// тримають кілька днів роботи, а диск не росте без краю.
const ROTATE_AT: u64 = 16 << 20;
const CHECK_EVERY: Duration = Duration::from_secs(60);

/// Найвищий рівень записів своїх крейтів (`mc_*`, `zmc*`) і решти.
static OURS: AtomicUsize = AtomicUsize::new(log::LevelFilter::Info as usize);
static OTHERS: AtomicUsize = AtomicUsize::new(log::LevelFilter::Warn as usize);

struct Journal;

fn ours(target: &str) -> bool {
    target.starts_with("mc_") || target.starts_with("zmc")
}

impl log::Log for Journal {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        let max = if ours(metadata.target()) { &OURS } else { &OTHERS };
        metadata.level() as usize <= max.load(Ordering::Relaxed)
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            write_line(record.level(), record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

/// Рядок «час pid рівень [джерело] текст» — одним `write_all`: рядки потоків і
/// процесів, що пишуть той самий файл, не перемішуються. Pid розводить вікна
/// Pult, які пишуть один журнал.
fn write_line(level: log::Level, target: &str, message: &std::fmt::Arguments) {
    let line = format!("{} {} {:<5} [{target}] {message}\n", now(), std::process::id(), level);
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

/// Журнал процесу: записи `log` — у stderr, panic — туди ж із backtrace.
/// Рівень — `info` для своїх крейтів і `warn` для решти; `RUST_LOG` з назвою
/// рівня ставить його всім. Удруге (тести в одному процесі) — нічого.
pub fn install_logger() {
    static LOG: Journal = Journal;
    if let Some(level) = std::env::var("RUST_LOG").ok().and_then(|value| value.trim().parse::<log::LevelFilter>().ok()) {
        OURS.store(level as usize, Ordering::Relaxed);
        OTHERS.store(level as usize, Ordering::Relaxed);
    }
    if log::set_logger(&LOG).is_err() {
        return;
    }
    log::set_max_level(log::LevelFilter::Trace);
    // Backtrace — завжди, не лише з `RUST_BACKTRACE`: падіння в роботі людини
    // повторити наново нема як, і журнал — усе, що від нього лишається.
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let backtrace = std::backtrace::Backtrace::force_capture();
        write_line(log::Level::Error, "zmc::panic", &format_args!("thread '{}' {info}\n{backtrace}", thread.name().unwrap_or("?")));
    }));
}

/// stderr цього процесу — у журнал `path` (P-4.4a), який стерегтиме `keep`.
pub fn redirect_stderr(path: &Path) -> std::io::Result<()> {
    let file = open(path)?;
    // SAFETY: `dup2` лише переставляє дескриптор 2 на відкритий файл.
    if unsafe { libc::dup2(file.as_raw_fd(), 2) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Стерегти розмір журналу `path`, у який іде stderr: раз на хвилину більший
/// за `ROTATE_AT` стає `<ім'я>.1`, а stderr — новим файлом. Якщо stderr не
/// цей файл (процес запустили з термінала), нічого не робить.
pub fn keep(path: PathBuf) {
    if !stderr_is(&path) {
        return;
    }
    let _ = std::thread::Builder::new().name("journal".into()).spawn(move || {
        loop {
            std::thread::sleep(CHECK_EVERY);
            rotate(&path);
        }
    });
}

/// Дескриптор 2 — той самий файл, що `path`.
fn stderr_is(path: &Path) -> bool {
    let (Ok(meta), Some((dev, ino))) = (std::fs::metadata(path), stderr_id()) else { return false };
    meta.dev() == dev && meta.ino() == ino
}

fn stderr_id() -> Option<(u64, u64)> {
    // SAFETY: `fstat` пише лише в нашу структуру.
    let stat = unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        (libc::fstat(2, &mut stat) == 0).then_some(stat)?
    };
    Some((stat.st_dev, stat.st_ino))
}

/// Великий журнал — у `<ім'я>.1`; журнал, який уже переставив інший процес
/// (вікна Pult пишуть один файл), — відкрити наново, а не переставляти вдруге.
fn rotate(path: &Path) {
    if stderr_is(path) {
        if std::fs::metadata(path).is_ok_and(|meta| meta.len() < ROTATE_AT) {
            return;
        }
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        if std::fs::rename(path, old).is_err() {
            return;
        }
    }
    let _ = redirect_stderr(path);
}

/// Місцевий час рядка: `2026-12-03T22:07:00`.
fn now() -> String {
    // SAFETY: `time` і `localtime_r` пишуть лише в наші змінні.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Тест у дочірньому процесі: журнал переставляє його stderr.
    fn child(test: &str, mode: &str, path: &Path) {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env("ZMC_JOURNAL_CHILD", mode)
            .env("ZMC_JOURNAL_PATH", path)
            .env_remove("RUST_LOG")
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn child_mode() -> Option<(String, PathBuf)> {
        Some((std::env::var("ZMC_JOURNAL_CHILD").ok()?, std::env::var_os("ZMC_JOURNAL_PATH")?.into()))
    }

    /// P-4.4a: записи своїх крейтів — від `info`, чужих — від `warn`; panic —
    /// у журнал із backtrace, у якому названо функцію.
    #[test]
    fn journal_takes_moves_and_panics() {
        if let Some((_, path)) = child_mode() {
            redirect_stderr(&path).unwrap();
            install_logger();
            log::info!(target: "zmc::moves", "Panels: f3 → mc::View");
            log::info!(target: "gpui", "noise");
            let _ = std::thread::Builder::new().name("worker".into()).spawn(|| panic!("boom")).unwrap().join();
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pult.log");
        child("append::tests::journal_takes_moves_and_panics", "panic", &path);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(" INFO  [zmc::moves] Panels: f3 → mc::View\n"), "{text}");
        assert!(!text.contains("noise"), "{text}");
        assert!(text.contains(" ERROR [zmc::panic] thread 'worker' panicked at"), "{text}");
        assert!(text.contains("boom"), "{text}");
        assert!(text.contains("journal_takes_moves_and_panics"), "backtrace без імен: {text}");
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// Великий журнал стає `.1`, а наступний рядок іде вже в новий файл.
    #[test]
    fn big_journal_rotates() {
        if let Some((_, path)) = child_mode() {
            redirect_stderr(&path).unwrap();
            install_logger();
            let block = vec![b'x'; 1 << 20];
            for _ in 0..(ROTATE_AT >> 20) {
                std::io::stderr().write_all(&block).unwrap();
            }
            rotate(&path);
            log::warn!(target: "zmc::test", "after");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opsbox.log");
        child("append::tests::big_journal_rotates", "rotate", &path);
        let old = std::fs::metadata(dir.path().join("opsbox.log.1")).unwrap();
        assert!(old.len() >= ROTATE_AT);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with(" WARN  [zmc::test] after\n"), "{text}");
        assert_eq!(text.lines().count(), 1);
    }
}
