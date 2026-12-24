//! Валіза на диску Pult (P-12.1, SPEC §38 SC-2.4): каталог на цій машині —
//! сама валіза чи кеш валізи за поінтером. Розкладку файлів знає лише
//! `mc_valise` (OP-8.2); валізу пише лише Pult, табір до неї не ходить
//! (P-10.4).

use std::path::{Path, PathBuf};

/// Валіза на диску цієї машини: каталог валізи чи кеш поінтера.
#[derive(Clone)]
pub struct Store(PathBuf);

impl Store {
    pub fn local(dir: PathBuf) -> Self {
        Self(dir)
    }

    /// Каталог валізи (кешу поінтера).
    pub fn dir(&self) -> &Path {
        &self.0
    }

    /// Файл валізи; `None` — його нема.
    pub fn read(&self, file: &str) -> Result<Option<Vec<u8>>, String> {
        match std::fs::read(self.0.join(file)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Файл валізи цілком: тимчасовий поруч, потім `rename` (P-12.2).
    /// Каталогу самої валізи запис не створює: валізу, перейменовану чи
    /// видалену іншим вікном, він не воскрешає напівпорожнім каталогом
    /// (valise-file VF-1.1, R-18); підкаталоги всередині — так.
    pub fn write(&self, file: &str, bytes: Vec<u8>) -> Result<(), String> {
        if !self.0.is_dir() {
            return Err("the valise is gone".into());
        }
        let path = self.0.join(file);
        if let Some(parent) = path.parent().filter(|parent| *parent != self.0) {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        crate::write_atomic(&path, &bytes).map_err(|err| err.to_string())
    }

    /// Прибрати файл валізи; якого нема — не помилка.
    pub fn remove(&self, file: &str) -> Result<(), String> {
        match std::fs::remove_file(self.0.join(file)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err.to_string()),
            _ => Ok(()),
        }
    }

    /// Кеш валізи `name` машини `machine` (VL-6.1):
    /// `$XDG_CACHE_HOME/zmc/valises/<машина>/<валіза>/`.
    pub fn cache(machine: &str, name: &str) -> Self {
        Self(mc_paths::cache_dir().join("valises").join(machine.replace('/', "_")).join(name))
    }

    /// Кеш поінтера — архівом `tar`, без `chats/` (DR-148): так він іде в
    /// оригінал.
    pub fn pack(&self) -> Result<Vec<u8>, String> {
        tar(&["-cf".as_ref(), "-".as_ref(), "--exclude=./chats".as_ref(), "-C".as_ref(), self.0.as_os_str(), ".".as_ref()], None)
    }

    /// Вміст кешу поінтера — архів `archive` оригіналу замість того, що там
    /// було (VL-6.1): розпаковується поруч і стає на місце одним `rename`.
    pub fn replace_with(&self, archive: Vec<u8>) -> Result<(), String> {
        let fresh = self.0.with_extension("fetching");
        let _ = std::fs::remove_dir_all(&fresh);
        std::fs::create_dir_all(&fresh).map_err(|err| err.to_string())?;
        tar(&["-xf".as_ref(), "-".as_ref(), "-C".as_ref(), fresh.as_os_str()], Some(archive))?;
        let _ = std::fs::remove_dir_all(&self.0);
        std::fs::rename(&fresh, &self.0).map_err(|err| err.to_string())
    }
}

/// `tar` цієї машини з `args`; `input` — у stdin. Повертає stdout.
fn tar(args: &[&std::ffi::OsStr], input: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
    use std::io::Write as _;
    let mut child = std::process::Command::new("tar")
        .args(args)
        .stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| format!("tar: {err}"))?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().ok_or("tar: no stdin")?;
        std::thread::spawn(move || stdin.write_all(&input));
    }
    let output = child.wait_with_output().map_err(|err| format!("tar: {err}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!("tar: {}", String::from_utf8_lossy(&output.stderr).trim()))
    }
}
