//! Типи `mc_fileops` ↔ структури схеми: хід операції, відомості про файл,
//! відповіді на питання.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use mc_fileops::{OnError, Overwrite, Progress, Recursive};

use crate::opsbox_capnp as schema;

fn raw(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

fn path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}

pub fn write_progress(mut out: schema::progress::Builder, event: &Progress) {
    match event {
        Progress::Total(n) => out.set_total(*n as u64),
        Progress::TotalBytes(n) => out.set_total_bytes(*n),
        Progress::Started { source, target, bytes } => {
            let mut started = out.init_started();
            started.set_source(raw(source));
            started.set_target(raw(target));
            started.set_bytes(*bytes);
        }
        Progress::Bytes { file, overall } => {
            let mut bytes = out.init_bytes();
            bytes.set_file(*file);
            bytes.set_overall(*overall);
        }
        Progress::Item { path, done } => {
            let mut item = out.init_item();
            item.set_path(raw(path));
            item.set_done(*done as u64);
        }
        Progress::Failed { path, error } => {
            let mut failed = out.init_failed();
            failed.set_path(raw(path));
            failed.set_error(error);
        }
        Progress::Finished { errors, aborted, skipped } => {
            let mut finished = out.init_finished();
            finished.set_errors(*errors as u64);
            finished.set_aborted(*aborted);
            finished.set_skipped(*skipped);
        }
    }
}

pub fn write_info(mut out: schema::file_info::Builder, info: &mc_fileops::FileInfo) {
    out.set_path(raw(&info.path));
    out.set_size(info.size);
    out.set_mtime(info.mtime);
    out.set_is_dir(info.is_dir);
}

pub fn read_info(input: schema::file_info::Reader) -> capnp::Result<mc_fileops::FileInfo> {
    Ok(mc_fileops::FileInfo {
        path: path(input.get_path()?),
        size: input.get_size(),
        mtime: input.get_mtime(),
        is_dir: input.get_is_dir(),
    })
}

pub fn overwrite_from(value: schema::Overwrite) -> Overwrite {
    use schema::Overwrite as O;
    match value {
        O::Yes => Overwrite::Yes,
        O::No => Overwrite::No,
        O::Append => Overwrite::Append,
        O::Reget => Overwrite::Reget,
        O::All => Overwrite::All,
        O::Older => Overwrite::Older,
        O::None => Overwrite::None,
        O::Smaller => Overwrite::Smaller,
        O::SizeDiffers => Overwrite::SizeDiffers,
        O::Abort => Overwrite::Abort,
    }
}

pub fn on_error_from(value: schema::OnError) -> OnError {
    match value {
        schema::OnError::Retry => OnError::Retry,
        schema::OnError::Skip => OnError::Skip,
        schema::OnError::IgnoreAll => OnError::IgnoreAll,
        schema::OnError::Abort => OnError::Abort,
    }
}

/// Вид питання задачі на дроті (SPEC §45.3).
pub fn query_kind_to(kind: mc_fileops::QueryKind) -> u8 {
    match kind {
        mc_fileops::QueryKind::Incomplete => 0,
        mc_fileops::QueryKind::ReadOnly => 1,
        mc_fileops::QueryKind::Failed => 2,
    }
}

pub fn query_kind_from(kind: u8) -> mc_fileops::QueryKind {
    match kind {
        0 => mc_fileops::QueryKind::Incomplete,
        2 => mc_fileops::QueryKind::Failed,
        _ => mc_fileops::QueryKind::ReadOnly,
    }
}

pub fn recursive_from(value: schema::Recursive) -> Recursive {
    match value {
        schema::Recursive::Yes => Recursive::Yes,
        schema::Recursive::No => Recursive::No,
        schema::Recursive::All => Recursive::All,
        schema::Recursive::None => Recursive::None,
        schema::Recursive::Abort => Recursive::Abort,
    }
}

pub fn read_progress(input: schema::progress::Reader) -> capnp::Result<Progress> {
    use schema::progress::Which;
    Ok(match input.which()? {
        Which::Total(n) => Progress::Total(n as usize),
        Which::TotalBytes(n) => Progress::TotalBytes(n),
        Which::Started(started) => Progress::Started {
            source: path(started.get_source()?),
            target: path(started.get_target()?),
            bytes: started.get_bytes(),
        },
        Which::Bytes(bytes) => Progress::Bytes {
            file: bytes.get_file(),
            overall: bytes.get_overall(),
        },
        Which::Item(item) => Progress::Item {
            path: path(item.get_path()?),
            done: item.get_done() as usize,
        },
        Which::Failed(failed) => Progress::Failed {
            path: path(failed.get_path()?),
            error: crate::convert::text(failed.get_error()?)?,
        },
        Which::Finished(finished) => Progress::Finished {
            errors: finished.get_errors() as usize,
            aborted: finished.get_aborted(),
            skipped: finished.get_skipped(),
        },
    })
}

pub fn overwrite_to(value: Overwrite) -> schema::Overwrite {
    use schema::Overwrite as O;
    match value {
        Overwrite::Yes => O::Yes,
        Overwrite::No => O::No,
        Overwrite::Append => O::Append,
        Overwrite::Reget => O::Reget,
        Overwrite::All => O::All,
        Overwrite::Older => O::Older,
        Overwrite::None => O::None,
        Overwrite::Smaller => O::Smaller,
        Overwrite::SizeDiffers => O::SizeDiffers,
        Overwrite::Abort => O::Abort,
    }
}

pub fn on_error_to(value: OnError) -> schema::OnError {
    match value {
        OnError::Retry => schema::OnError::Retry,
        OnError::Skip => schema::OnError::Skip,
        OnError::IgnoreAll => schema::OnError::IgnoreAll,
        OnError::Abort => schema::OnError::Abort,
    }
}

pub fn recursive_to(value: Recursive) -> schema::Recursive {
    match value {
        Recursive::Yes => schema::Recursive::Yes,
        Recursive::No => schema::Recursive::No,
        Recursive::All => schema::Recursive::All,
        Recursive::None => schema::Recursive::None,
        Recursive::Abort => schema::Recursive::Abort,
    }
}

/// Пари для порівняння вмісту (OP-8.1): ім'я й спільний розмір.
pub fn write_compare_items(mut out: capnp::struct_list::Builder<schema::compare_item::Owned>, items: &[(OsString, u64)]) {
    for (index, (name, size)) in items.iter().enumerate() {
        let mut item = out.reborrow().get(index as u32);
        item.set_name(name.as_bytes());
        item.set_size(*size);
    }
}

pub fn read_compare_items(input: capnp::struct_list::Reader<schema::compare_item::Owned>) -> capnp::Result<Vec<(OsString, u64)>> {
    input.iter().map(|item| Ok((OsString::from_vec(item.get_name()?.to_vec()), item.get_size()))).collect()
}

/// Імена як байти ФС — без вимоги UTF-8.
pub fn write_names(mut out: capnp::data_list::Builder, names: &[OsString]) {
    for (index, name) in names.iter().enumerate() {
        out.set(index as u32, name.as_bytes());
    }
}

pub fn read_names(input: capnp::data_list::Reader) -> capnp::Result<Vec<OsString>> {
    input.iter().map(|name| Ok(OsString::from_vec(name?.to_vec()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Кінець операції несе свідомий пропуск через дріт (TA-5.3): без нього
    /// вікно зняло б позначки з пропущеного.
    #[test]
    fn кінець_операції_несе_пропуск() {
        let mut message = capnp::message::Builder::new_default();
        write_progress(message.init_root::<schema::progress::Builder>(), &Progress::Finished { errors: 2, aborted: false, skipped: true });
        let reader = message.get_root_as_reader::<schema::progress::Reader>().unwrap();
        assert!(matches!(read_progress(reader).unwrap(), Progress::Finished { errors: 2, aborted: false, skipped: true }));
    }
}
