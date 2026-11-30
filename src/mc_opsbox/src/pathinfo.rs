//! Режим Info панелі (F-1.18, `info_show_info` MC): дані файла, яких нема в
//! записі каталогу, і файлова система під ним (`my_statfs`, `mountlist.c`).

use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq)]
pub struct PathInfo {
    pub dev: u64,
    pub ino: u64,
    pub blocks: u64,
    pub attrs: Option<String>,
    pub fs: Option<FsInfo>,
}

#[derive(Debug, Default, PartialEq)]
pub struct FsInfo {
    pub mount_point: String,
    pub device: String,
    pub fs_type: String,
    /// Номер пристрою монтування (`me_dev`): MC показує його як «тип».
    pub fs_dev: u64,
    pub avail_kib: u64,
    pub total_kib: u64,
    pub free_nodes: u64,
    pub nodes: u64,
}

/// Атрибути ext2 у порядку `check_attr` MC (`chattr.c:141`) з усіма
/// прапорцями заголовків Linux: так рядок має ту саму довжину й місця, що в MC.
const ATTRS: &[(u32, char)] = &[
    (0x0000_0001, 's'),
    (0x0000_0002, 'u'),
    (0x0000_0008, 'S'),
    (0x0001_0000, 'D'),
    (0x0000_0010, 'i'),
    (0x0000_0020, 'a'),
    (0x0000_0040, 'd'),
    (0x0000_0080, 'A'),
    (0x0000_0004, 'c'),
    (0x0000_0200, 'B'),
    (0x0000_0100, 'Z'),
    (0x0000_0400, 'X'),
    (0x0000_0800, 'E'),
    (0x0000_4000, 'j'),
    (0x0000_1000, 'I'),
    (0x0000_8000, 't'),
    (0x0002_0000, 'T'),
    (0x0008_0000, 'e'),
    (0x0004_0000, 'h'),
    (0x0080_0000, 'C'),
    (0x0200_0000, 'x'),
    (0x4000_0000, 'F'),
    (0x1000_0000, 'N'),
    (0x2000_0000, 'P'),
    (0x0010_0000, 'V'),
];

/// `chattr_fill_str`: літера встановленого прапорця, `-` — невстановленого.
pub fn attrs_string(flags: u32) -> String {
    ATTRS.iter().map(|&(flag, c)| if flags & flag != 0 { c } else { '-' }).collect()
}

/// Дані для Info про `path` (символьне посилання — саме воно, як `lstat`
/// у записі панелі).
pub fn read(path: &Path) -> std::io::Result<PathInfo> {
    let meta = std::fs::symlink_metadata(path)?;
    let real = std::fs::canonicalize(path.parent().unwrap_or(path)).unwrap_or_else(|_| path.to_path_buf());
    // Як `fgetflags` e2fsprogs: атрибути — лише звичайного файла й
    // каталогу; пристрій не відкривається, символьне посилання —
    // «unavailable» (codeReview261017 R-03).
    let kind = meta.file_type();
    let attrs = (kind.is_file() || kind.is_dir()).then(|| attrs(path)).flatten();
    Ok(PathInfo { dev: meta.dev(), ino: meta.ino(), blocks: meta.blocks(), attrs, fs: fs_info(&real) })
}

/// `FS_IOC_GETFLAGS` (`mc_fgetflags`): ФС без атрибутів чи файл, який не
/// відкрити, — `None` («unavailable»).
fn attrs(path: &Path) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    const FS_IOC_GETFLAGS: libc::c_ulong = 0x8008_6601;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW).open(path).ok()?;
    let mut flags: libc::c_long = 0;
    // SAFETY: дескриптор відкритий, `flags` живе довше за виклик.
    let rc = unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(&file), FS_IOC_GETFLAGS as _, &mut flags) };
    (rc == 0).then(|| attrs_string(flags as u32))
}

/// Монтування з найдовшою точкою, що є початком `dir` (`my_statfs`), і його
/// заповненість.
fn fs_info(dir: &Path) -> Option<FsInfo> {
    let mounts = std::fs::read("/proc/self/mountinfo").ok()?;
    let mount = longest_mount(&String::from_utf8_lossy(&mounts), dir)?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let c = std::ffi::CString::new(mount.mount_point.as_os_str().as_bytes()).ok()?;
    // SAFETY: рядок закінчується нулем, `st` — повна структура.
    let ok = unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0;
    // Як MC: не root бачить вільне для себе, root — усе вільне.
    let (avail, total, free_nodes, nodes) = if ok {
        let unit = st.f_frsize as u64;
        let free = if unsafe { libc::getuid() } == 0 { st.f_bfree } else { st.f_bavail } as u64;
        ((free * unit) >> 10, (st.f_blocks as u64 * unit) >> 10, st.f_ffree as u64, st.f_files as u64)
    } else {
        (0, 0, 0, 0)
    };
    Some(FsInfo {
        mount_point: mount.mount_point.to_string_lossy().into_owned(),
        device: mount.device,
        fs_type: mount.fs_type,
        fs_dev: libc::makedev(mount.major, mount.minor),
        avail_kib: avail,
        total_kib: total,
        free_nodes,
        nodes,
    })
}

#[derive(Debug, PartialEq)]
struct Mount {
    mount_point: PathBuf,
    device: String,
    fs_type: String,
    major: u32,
    minor: u32,
}

/// Рядок `/proc/self/mountinfo`: `id parent major:minor root point opts … - type source super`.
fn longest_mount(mountinfo: &str, dir: &Path) -> Option<Mount> {
    let mut best: Option<Mount> = None;
    for line in mountinfo.lines() {
        let Some((head, tail)) = line.split_once(" - ") else { continue };
        let fields: Vec<&str> = head.split(' ').collect();
        let tail: Vec<&str> = tail.split(' ').collect();
        if fields.len() < 5 || tail.len() < 2 {
            continue;
        }
        let point = PathBuf::from(unescape(fields[4]));
        if !dir.starts_with(&point) {
            continue;
        }
        if best.as_ref().is_some_and(|b| b.mount_point.as_os_str().len() > point.as_os_str().len()) {
            continue;
        }
        let (major, minor) = fields[2].split_once(':').map_or((0, 0), |(a, b)| (a.parse().unwrap_or(0), b.parse().unwrap_or(0)));
        best = Some(Mount { mount_point: point, device: unescape(tail[1]), fs_type: tail[0].to_string(), major, minor });
    }
    best
}

/// `\040` і подібні вісімкові втечі mountinfo.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b)) {
            out.push(((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Відповідь Info (`Node.info`, PT-6.19).
pub fn write(mut out: mc_proto::opsbox_capnp::path_info::Builder<'_>, info: &PathInfo) {
    out.set_dev(info.dev);
    out.set_ino(info.ino);
    out.set_blocks(info.blocks);
    if let Some(attrs) = &info.attrs {
        out.set_attrs(attrs);
        out.set_has_attrs(true);
    }
    if let Some(fs) = &info.fs {
        out.set_has_fs(true);
        out.set_mount_point(&fs.mount_point);
        out.set_device(&fs.device);
        out.set_fs_type(&fs.fs_type);
        out.set_fs_dev(fs.fs_dev);
        out.set_avail_kib(fs.avail_kib);
        out.set_total_kib(fs.total_kib);
        out.set_free_nodes(fs.free_nodes);
        out.set_nodes(fs.nodes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn атрибути_як_у_mc() {
        // Індексований каталог на ext4 з екстентами: рядок MC 4.8.29.
        assert_eq!(attrs_string(0x1000 | 0x80000), "--------------I--e-------");
        assert_eq!(attrs_string(0), "-".repeat(25));
    }

    #[test]
    fn найдовша_точка_монтування() {
        let info = "22 1 254:2 / / rw,relatime shared:1 - ext4 /dev/mapper/vg-root rw\n\
                    30 22 0:27 / /tmp rw shared:2 - tmpfs tmpfs rw\n\
                    31 22 0:28 / /mnt/my\\040disk rw - xfs /dev/sdb1 rw\n";
        let m = longest_mount(info, Path::new("/tmp/zux")).unwrap();
        assert_eq!((m.fs_type.as_str(), m.device.as_str(), m.major, m.minor), ("tmpfs", "tmpfs", 0, 27));
        let m = longest_mount(info, Path::new("/home/x")).unwrap();
        assert_eq!(m.mount_point, PathBuf::from("/"));
        let m = longest_mount(info, Path::new("/mnt/my disk/a")).unwrap();
        assert_eq!(m.device, "/dev/sdb1");
        // `/tmpx` — не під `/tmp`.
        assert_eq!(longest_mount(info, Path::new("/tmpx")).unwrap().mount_point, PathBuf::from("/"));
    }
}

