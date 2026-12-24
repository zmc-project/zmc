//! Де Opsbox тримає своє на хості (P-4.4): сокет і pid-файл — у каталозі
//! стану, поруч із сесіями, які вони стережуть; службові файли Runners і
//! Shells — у `/tmp/zmc-<uid>/opsbox/`, а не в `$XDG_RUNTIME_DIR`, який
//! systemd-logind прибирає разом з останньою сесією користувача.

use std::path::PathBuf;

fn dir() -> std::io::Result<PathBuf> {
    mc_paths::opsbox_dir()
}

/// Ідентифікатор валізи — лише зі знаків UUID: він стає частиною шляху.
fn checked(id: &str) -> std::io::Result<&str> {
    if !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        Ok(id)
    } else {
        Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad valise id"))
    }
}

/// Сокет Opsbox облікового запису (P-4.4).
pub fn socket() -> PathBuf {
    mc_paths::opsbox_socket()
}

/// Pid Opsbox, що займає сокет (P-4.6): за ним наступник знаходить
/// попередника, чий сокет не відповідає.
pub fn pid_file() -> PathBuf {
    state_dir().join("opsbox.pid")
}

/// Каталог стану на хості: `$XDG_STATE_HOME/zmc`, інакше `~/.local/state/zmc`.
pub fn state_dir() -> PathBuf {
    mc_paths::state_dir()
}

/// Робочі копії валізи в таборі (P-11.3): `$XDG_STATE_HOME/zmc/valises/<uuid>/`.
pub fn valise_dir(id: &str) -> std::io::Result<PathBuf> {
    let dir = state_dir().join("valises").join(checked(id)?);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Журнал Opsbox.
pub fn log() -> std::io::Result<PathBuf> {
    let dir = state_dir();
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("opsbox.log"))
}

/// Каталог службових файлів Runners і Shells під спільним `flock` на все
/// життя Opsbox. systemd-tmpfiles чистить `/tmp` за віком (Debian — 10
/// днів), а каталог під замком `flock` пропускає з усім вмістом: скрипти,
/// які Shell пише раз на сесію, і FIFO мосту, яких тижнями ніхто не
/// торкається, лишаються (R-32, DR-416). Замок тримає повернений файл.
pub fn hold_shells() -> Option<std::fs::File> {
    use std::os::fd::AsRawFd as _;
    let dir = std::fs::File::open(dir().ok()?).ok()?;
    // SAFETY: дескриптор живий, поки живий `dir`.
    (unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_SH) } == 0).then_some(dir)
}

/// Службові файли Runners і Shells минулого Opsbox — геть: він був один на
/// обліковий запис, і його процесів уже нема (P-4.3).
pub fn clear_shells() {
    if let Ok(dir) = dir() {
        let _ = std::fs::remove_dir_all(dir.join("shells"));
        let _ = std::fs::remove_dir_all(dir.join("runner"));
    }
}

/// Файли Runner і Shells сесії (`runner/<сесія>/`): знімок Parent shell,
/// скрипти, вивід Runs (SPEC §37 SH-3, SH-4.7), каталоги Shells (shell-layer
/// SL-3). Приватні.
pub fn runner_dir(session: u64) -> std::io::Result<PathBuf> {
    let runners = dir()?.join("runner");
    mc_paths::ensure_private_dir(&runners)?;
    let dir = runners.join(session.to_string());
    mc_paths::ensure_private_dir(&dir)?;
    Ok(dir)
}
