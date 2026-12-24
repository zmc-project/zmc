//! Провайдер local (I-21.9): звичайна ФС через `std::fs` і POSIX-виклики,
//! яких у ній нема.

use std::ffi::OsString;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::Path;

use crate::{DirEntry, FileType, Meta, VfsError, VfsResult};

pub(crate) fn meta_of(meta: &std::fs::Metadata) -> Meta {
    let ft = meta.file_type();
    let file_type = if ft.is_symlink() {
        FileType::Symlink
    } else if ft.is_dir() {
        FileType::Dir
    } else if ft.is_fifo() {
        FileType::Fifo
    } else if ft.is_socket() {
        FileType::Socket
    } else if ft.is_block_device() {
        FileType::BlockDev
    } else if ft.is_char_device() {
        FileType::CharDev
    } else {
        FileType::File
    };
    Meta {
        file_type,
        size: meta.len(),
        mode: meta.mode(),
        nlink: meta.nlink(),
        uid: meta.uid(),
        gid: meta.gid(),
        user: None,
        group: None,
        mtime: meta.mtime(),
        atime: meta.atime(),
        ctime: meta.ctime(),
        inode: meta.ino(),
        dev: meta.dev(),
        rdev: meta.rdev(),
        atime_nsec: meta.atime_nsec() as u32,
        mtime_nsec: meta.mtime_nsec() as u32,
    }
}

/// `handle_dirent`: `lstat`; симлінк — ще й `stat` цілі.
pub(crate) fn entry(name: OsString, path: &Path) -> Option<DirEntry> {
    let lstat = path.symlink_metadata().ok()?;
    let meta = meta_of(&lstat);
    let (link_target, stale_link, link_is_dir, link_is_exe) = if meta.is_symlink() {
        let target = std::fs::read_link(path).ok();
        let resolved = path.metadata();
        let is_dir = resolved.as_ref().is_ok_and(|m| m.is_dir());
        let is_exe = resolved.as_ref().map_or(true, |m| m.mode() & 0o111 != 0);
        (target, resolved.is_err(), is_dir, is_exe)
    } else {
        (None, false, false, false)
    };
    Some(DirEntry {
        name,
        meta,
        link_target,
        link_is_dir,
        stale_link,
        link_is_exe,
    })
}

pub(crate) fn read_dir(path: &Path) -> VfsResult<Vec<DirEntry>> {
    // Каталог читається, щоб у нього зайти, — як `chdir` MC: без права
    // пошуку (`r--`) `readdir` дав би імена, а `lstat` кожного падав би, і
    // панель показала б «порожній» каталог без жодного слова (R-77).
    // Спершу відкриття: каталогу нема — NotFound, а не «нема права».
    let entries = std::fs::read_dir(path)?;
    if !accessible(path, libc::X_OK) {
        return Err(VfsError::PermissionDenied);
    }
    Ok(entries
        .flatten()
        .filter_map(|e| entry(e.file_name(), &e.path()))
        .collect())
}

pub(crate) fn set_mode(path: &Path, mode: u32) -> VfsResult<()> {
    Ok(std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777))?)
}

pub(crate) fn set_owner(path: &Path, uid: Option<u32>, gid: Option<u32>) -> VfsResult<()> {
    Ok(std::os::unix::fs::chown(path, uid, gid)?)
}

/// Часи доступу й зміни за шляхом (`mc_utime`): `utimensat` не потребує
/// права запису, тож і файл лише для читання дістає свій час, а симлінк —
/// свій, а не ціль.
pub(crate) fn set_times(path: &Path, times: crate::Times) -> VfsResult<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::from)?;
    let spec = [
        libc::timespec { tv_sec: times.atime as libc::time_t, tv_nsec: times.atime_nsec as _ },
        libc::timespec { tv_sec: times.mtime as libc::time_t, tv_nsec: times.mtime_nsec as _ },
    ];
    // SAFETY: `path` — рядок із нулем у кінці, `spec` — два елементи, як
    // вимагає `utimensat`; обидва живуть до кінця виклику.
    let result = unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), spec.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
    if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().into()) }
}

/// FIFO, пристрій чи сокет — `mknod` з тим самим типом і номером
/// (`copy_file_file`, `file.c`: `S_ISCHR || S_ISBLK || S_ISFIFO || S_ISSOCK`).
pub(crate) fn mknod(path: &Path, mode: u32, rdev: u64) -> VfsResult<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::from)?;
    // SAFETY: `path` — рядок із нулем у кінці і живе до кінця виклику.
    let result = unsafe { libc::mknod(path.as_ptr(), mode as libc::mode_t, rdev as libc::dev_t) };
    if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().into()) }
}

/// `statvfs`: вільне й загальне місце.
pub(crate) fn statfs(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: шлях — валідний C-рядок, буфер під `statvfs` вирівняний і наш.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `statvfs` повернув 0 — структуру заповнено.
    let stat = unsafe { stat.assume_init() };
    // Типи полів `statvfs` у libc залежать від платформи (`c_ulong`,
    // `fsblkcnt_t`): на цій вони вже u64, на інших — ні.
    #[allow(clippy::unnecessary_cast)]
    let block = stat.f_frsize as u64;
    #[allow(clippy::unnecessary_cast)]
    let (avail, total) = (stat.f_bavail as u64 * block, stat.f_blocks as u64 * block);
    (avail != 0 || total != 0).then_some((avail, total))
}

/// Вміст локального файла — у локальний (VO-2.5): ціль — `TargetFile`,
/// звіт веде вона ж (SPEC §41.1).
pub(crate) fn transfer(source: &Path, target: &Path, how: crate::WriteMode, opts: crate::TransferOptions, t: &crate::Transfer) -> Result<u64, crate::TransferError> {
    let mut out = crate::TargetFile::new(target, how, opts, t.report.clone());
    let done = out.copy_from(source, t)?;
    out.finish(t.sync)?;
    Ok(done)
}

/// Чи має процес право `mode` на шлях (`faccessat` з `AT_EACCESS`).
fn accessible(path: &Path, mode: libc::c_int) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: рядок C живий на час виклику.
    unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), mode, libc::AT_EACCESS) == 0 }
}

/// Право писати локальне місце: наявний файл (за симлінком) — `W_OK`,
/// новий — право писати й заходити в каталог (`faccessat` з
/// `AT_EACCESS`, як `writable_destination` coreutils).
pub(crate) fn writable(path: &Path) -> crate::Writable {
    let access = accessible;
    let ok = if path.exists() {
        access(path, libc::W_OK)
    } else {
        let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        access(dir, libc::W_OK | libc::X_OK)
    };
    if ok { crate::Writable::Yes } else { crate::Writable::No }
}
