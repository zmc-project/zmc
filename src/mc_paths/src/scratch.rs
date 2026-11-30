//! Робочі файли процесу в його тимчасовому каталозі (bigjob place-io
//! OP-1.4): вивід Run, вивід фільтра й пейджера, тимчасові копії, знімок
//! екрана для звірки. Без гарантій запису (`fsync` нема): процес, що впав,
//! їх однаково не дочитає. Права — 0600: вміст людини не читає ніхто інший,
//! навіть коли каталог спільний.

// Один із п'яти дозволених записувачів (`clippy.toml`, OP-1.4).
#![allow(clippy::disallowed_methods)]

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

/// Новий робочий файл `path` (наявний — обрізається) на запис.
pub fn create(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)
}

/// Робочий файл `path` з умістом `bytes`.
pub fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    create(path)?.write_all(bytes)
}

/// Замінити `path` умістом `bytes` одним `rename`: читач бачить старий
/// файл чи новий цілком, але не обрізаний. Повертає новий файл на дописування
/// з кінця (вивід Run пише далі в нього).
pub fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<std::fs::File> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}.new", std::process::id()));
    let temp = std::path::PathBuf::from(temp);
    let written = (|| {
        let mut file = create(&temp)?;
        file.write_all(bytes)?;
        std::fs::rename(&temp, path)?;
        Ok(file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

#[cfg(test)]
mod tests {
    #[test]
    fn заміна_пише_далі_в_новий() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1.log");
        super::write(&path, b"old old old").unwrap();
        let mut file = super::replace(&path, b"tail").unwrap();
        file.write_all(b"+more").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"tail+more");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "тимчасового не лишилось");
    }
}
