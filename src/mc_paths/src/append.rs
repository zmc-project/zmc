//! Журнали (bigjob place-io OP-1.4): дописування в кінець файла, який
//! пишуть і інші процеси (stderr Opsbox). Без гарантій запису — журнал
//! нічого не замінює і нічиїх даних не несе.

// Один із п'яти дозволених записувачів (`clippy.toml`, OP-1.4).
#![allow(clippy::disallowed_methods)]

use std::path::Path;

/// Журнал `path` на дописування; нема — створюється.
pub fn open(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().create(true).append(true).open(path)
}
