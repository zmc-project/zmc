//! Рядок запуску lscode на хості табору (SPEC lscode LC-2.3): `PATH` з
//! каталогами інструментів — не самому lscode, а індексаторам, яких він
//! кличе (rust-analyzer з `~/.cargo/bin`), `cd` у корінь проєкту (корінь для
//! lscode — каталог, з якого його запущено, контракт §1.1) і `exec lscode`.

use std::path::Path;

/// Каталоги, яких часто нема в `PATH` неінтерактивного shell (LC-2.3).
pub const EXTRA_PATH: &[&str] = &[".cargo/bin", "go/bin", ".local/bin"];

/// Шматок shell на хості табору: `PATH` з каталогами `EXTRA_PATH` за
/// спільним правилом `PATH` (без порожніх елементів).
pub static SHELL_PRELUDE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!("{}zmc_path \"$HOME/.cargo/bin\" \"$HOME/go/bin\" \"$HOME/.local/bin\"; ", mc_paths::searchpath::SH_PREPEND)
});

/// Одинарні лапки shell.
pub fn quote(text: &str) -> String {
    mc_paths::shell::quote(text)
}

/// Що рядок запуску пише в stderr, коли lscode на хості нема (LC-2.6).
pub const NOT_INSTALLED: &str = "zmc: lscode is not installed";

/// Рядок `sh -c` запуску lscode в корені `root`: корінь — байтами (PF-3.3,
/// R-469).
pub fn launch_line(root: &Path) -> String {
    format!(
        "{}cd {} && {{ command -v lscode >/dev/null 2>&1 || {{ echo '{NOT_INSTALLED}' >&2; exit 127; }}; }} && exec lscode",
        *SHELL_PRELUDE,
        mc_paths::shell::quote_bytes(std::os::unix::ffi::OsStrExt::as_bytes(root.as_os_str()))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn рядок_запуску_синтаксис_sh() {
        let line = launch_line(Path::new("/tmp/a b'c"));
        let status = std::process::Command::new("sh").args(["-n", "-c", &line]).status().unwrap();
        assert!(status.success());
        assert!(line.contains("cd '/tmp/a b'\\''c' && "));
        assert!(line.ends_with("&& exec lscode"));
        // R-469: корінь з ім'ям не в UTF-8 — тими самими байтами.
        use std::os::unix::ffi::OsStrExt as _;
        let line = launch_line(Path::new(std::ffi::OsStr::from_bytes(b"/tmp/caf\xe9")));
        assert!(line.contains("cd '/tmp/caf'\"$(printf '\\351')\" && "), "{line}");
    }
}
