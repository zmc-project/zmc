//! Що процес робить зі своїм вводом, з `/proc` (TM-4.6): нитка стоїть у
//! `read` (чи `poll`, `select`) на заданому каналі — для ознаки «чекає вводу»
//! Terminal.

/// Номери системних викликів читання.
#[cfg(target_arch = "x86_64")]
mod nr {
    pub const READ: &[u64] = &[0, 17, 19];
    pub const POLL: &[u64] = &[7, 271];
    pub const SELECT: &[u64] = &[23, 270];
}
#[cfg(target_arch = "aarch64")]
mod nr {
    pub const READ: &[u64] = &[63, 67, 65];
    pub const POLL: &[u64] = &[73];
    pub const SELECT: &[u64] = &[72];
}
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
mod nr {
    pub const READ: &[u64] = &[];
    pub const POLL: &[u64] = &[];
    pub const SELECT: &[u64] = &[];
}

/// Процес `pid` і його нащадки.
pub fn descendants(pid: u32) -> Vec<u32> {
    let mut found = vec![pid];
    let mut index = 0;
    while index < found.len() && found.len() < 512 {
        let pid = found[index];
        if let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) {
            for task in tasks.flatten() {
                if let Ok(children) = std::fs::read_to_string(task.path().join("children")) {
                    found.extend(children.split_whitespace().filter_map(|c| c.parse::<u32>().ok()));
                }
            }
        }
        index += 1;
    }
    found
}

/// Нитка процесу `pid` читає `target` (посилання fd: `pipe:[…]` чи `/dev/pts/N`):
/// `Some(true)` — так, `Some(false)` — ні, `None` — `/proc` закритий.
pub fn reads(pid: u32, target: &str) -> Option<bool> {
    let tasks = std::fs::read_dir(format!("/proc/{pid}/task")).ok()?;
    let mut any_open = false;
    for task in tasks.flatten() {
        let Ok(syscall) = std::fs::read_to_string(task.path().join("syscall")) else { continue };
        any_open = true;
        let fields: Vec<u64> = syscall
            .split_whitespace()
            .take(4)
            .map(|f| f.strip_prefix("0x").map_or_else(|| f.parse().unwrap_or(u64::MAX), |hex| u64::from_str_radix(hex, 16).unwrap_or(u64::MAX)))
            .collect();
        let (Some(&number), Some(&arg0), Some(&arg1)) = (fields.first(), fields.get(1), fields.get(2)) else { continue };
        if nr::READ.contains(&number) {
            if fd_is(pid, arg0, target) {
                return Some(true);
            }
        } else if nr::POLL.contains(&number) {
            if poll_has(pid, arg0, arg1, target) {
                return Some(true);
            }
        } else if nr::SELECT.contains(&number) && select_has(pid, arg0, arg1, target) {
            return Some(true);
        }
    }
    any_open.then_some(false)
}

fn fd_is(pid: u32, fd: u64, target: &str) -> bool {
    let Ok(link) = std::fs::read_link(format!("/proc/{pid}/fd/{fd}")) else { return false };
    let link = link.to_string_lossy();
    // `/dev/tty` — керуючий термінал процесу: ssh, git, psql і `getpass`
    // питають пароль через нього, а не через stdin. Він наш, коли керуючий
    // термінал процесу — наш pts (R-52).
    link == target || (link == "/dev/tty" && target.starts_with("/dev/pts/") && controlling_is(pid, target))
}

/// Керуючий термінал процесу `pid` (`tty_nr` у `/proc/<pid>/stat`) — пристрій
/// `target`.
fn controlling_is(pid: u32, target: &str) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(rdev) = std::fs::metadata(target).map(|meta| meta.rdev()) else { return false };
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
    // Після `(comm)`, де можуть бути пробіли й дужки: стан, ppid, pgrp,
    // session, tty_nr.
    let Some((_, rest)) = stat.rsplit_once(')') else { return false };
    let tty_nr: Option<u64> = rest.split_whitespace().nth(4).and_then(|field| field.parse::<i64>().ok()).map(|n| n as u32 as u64);
    let (major, minor) = (libc::major(rdev), libc::minor(rdev));
    // `tty_nr`: minor — біти 31…20 і 7…0, major — 15…8 (`proc(5)`).
    tty_nr.is_some_and(|nr| ((nr >> 8) & 0xfff) as u32 == major && ((nr & 0xff) | ((nr >> 12) & 0xfff00)) as u32 == minor)
}

fn read_mem(pid: u32, address: u64, length: usize) -> Option<Vec<u8>> {
    use std::io::{Read as _, Seek as _};
    let mut file = std::fs::File::open(format!("/proc/{pid}/mem")).ok()?;
    file.seek(std::io::SeekFrom::Start(address)).ok()?;
    let mut buf = vec![0u8; length];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// `poll(fds, nfds)`: чи є серед fds наш.
fn poll_has(pid: u32, fds: u64, count: u64, target: &str) -> bool {
    if count == 0 || count > 1024 {
        return false;
    }
    let Some(mem) = read_mem(pid, fds, count as usize * 8) else { return false };
    let (entries, _) = mem.as_chunks::<8>();
    entries.iter().any(|entry| {
        let fd = i32::from_ne_bytes([entry[0], entry[1], entry[2], entry[3]]);
        let events = i16::from_ne_bytes([entry[4], entry[5]]);
        fd >= 0 && events & libc::POLLIN != 0 && fd_is(pid, fd as u64, target)
    })
}

/// `select(nfds, readfds, …)`: чи стоїть у readfds наш fd.
fn select_has(pid: u32, nfds: u64, readfds: u64, target: &str) -> bool {
    if readfds == 0 || nfds == 0 || nfds > 1024 {
        return false;
    }
    let Some(mem) = read_mem(pid, readfds, nfds.div_ceil(8) as usize) else { return false };
    (0..nfds).any(|fd| mem[(fd / 8) as usize] & (1 << (fd % 8)) != 0 && fd_is(pid, fd, target))
}
