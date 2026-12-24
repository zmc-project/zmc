//! Файли-замки під `flock` (bigjob place-io OP-1.4): один Opsbox на обліковий
//! запис, одне відкриття з'єднання `ssh` на машину. Вміст замка порожній і не
//! обрізається: замок тримає дескриптор, а не байти.

// Один із п'яти дозволених записувачів (`clippy.toml`, OP-1.4).
#![allow(clippy::disallowed_methods)]

use std::path::Path;

/// Файл-замок `path`, відкритий для `flock`; нема — створюється.
pub fn open(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)
}
