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
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Що рядок запуску пише в stderr, коли lscode на хості нема (LC-2.6).
pub const NOT_INSTALLED: &str = "zmc: lscode is not installed";

/// Рядок `sh -c` запуску lscode в корені `root`.
pub fn launch_line(root: &Path) -> String {
    format!(
        "{}cd {} && {{ command -v lscode >/dev/null 2>&1 || {{ echo '{NOT_INSTALLED}' >&2; exit 127; }}; }} && exec lscode",
        &*SHELL_PRELUDE,
        quote(&root.to_string_lossy())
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
    }
}
