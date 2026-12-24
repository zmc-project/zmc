//! Псевдотермінал і процес у ньому (TM-2): наш код над `libc`, без
//! бібліотеки емулятора. Процес — лідер своєї сесії, ведений кінець — його
//! керуючий термінал; вихід чекає окремий потік і шле код у канал.

use std::fs::File;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use std::io::{ErrorKind, Read as _, Write as _};

use smol::Async;

/// Що запустити в терміналі.
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
    pub dir: PathBuf,
    /// Змінні поверх середовища процесу, що запускає.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
}

/// Псевдотермінал з процесом. Знищення закриває наш кінець (коли відпустить і
/// `Handle`); процес, що ще працює, отримує `SIGHUP`.
pub(crate) struct Pty {
    master: Rc<Async<File>>,
    pid: u32,
    exited: Arc<AtomicBool>,
    pts: String,
}

impl Pty {
    /// Запускає процес; другий результат — канал, куди прийде код виходу
    /// (сигнал — 128 + номер, як у bash).
    pub(crate) fn spawn(command: Command) -> std::io::Result<(Self, smol::channel::Receiver<i32>)> {
        use std::os::unix::process::CommandExt as _;
        let (master, slave) = open(command.cols, command.rows)?;
        let pts = pts_name(master.as_raw_fd());
        let mut child = std::process::Command::new(&command.program);
        child
            .args(&command.args)
            .current_dir(&command.dir)
            .envs(command.env)
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave);
        // SAFETY: між fork і exec — лише async-signal-safe виклики: setsid,
        // ioctl і signal. Stdio на цей час уже ведений кінець.
        unsafe {
            child.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                for signal in [libc::SIGCHLD, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGALRM] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        let mut child = child.spawn()?;
        let pid = child.id();
        let exited = Arc::new(AtomicBool::new(false));
        let (send, receive) = smol::channel::bounded(1);
        let flag = exited.clone();
        std::thread::Builder::new().name("mc-term-wait".into()).spawn(move || {
            let code = child.wait().map_or(-1, |status| {
                use std::os::unix::process::ExitStatusExt as _;
                status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
            });
            flag.store(true, Ordering::SeqCst);
            let _ = send.send_blocking(code);
        })?;
        let master = Async::new(File::from(master))?;
        Ok((Self { master: Rc::new(master), pid, exited, pts }, receive))
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    /// Ім'я веденого кінця (`/dev/pts/N`): так його бачать процеси в `/proc`.
    pub(crate) fn pts(&self) -> &str {
        &self.pts
    }

    /// Наш кінець для циклу читання й запису: живе окремо від Pty, щоб цикл
    /// не тримав Pty.
    pub(crate) fn handle(&self) -> Handle {
        Handle(self.master.clone())
    }

    /// Новий розмір (`TIOCSWINSZ`): програма отримає `SIGWINCH`.
    pub(crate) fn resize(&self, cols: u16, rows: u16) {
        let size = winsize(cols, rows);
        // SAFETY: ioctl на живому ведучому кінці з коректною структурою.
        unsafe { libc::ioctl(self.fd(), libc::TIOCSWINSZ, &size) };
    }

    /// Налаштування термінала (канонічний режим, відлуння).
    pub(crate) fn termios(&self) -> Option<libc::termios> {
        // SAFETY: fd живий, поки живий Pty; `termios` — звичайна структура C.
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        (unsafe { libc::tcgetattr(self.fd(), &mut termios) } == 0).then_some(termios)
    }

    /// Група переднього плану термінала (`tcgetpgrp` на ведучому кінці).
    pub(crate) fn foreground(&self) -> Option<i32> {
        // SAFETY: fd живий, поки живий Pty.
        let group = unsafe { libc::tcgetpgrp(self.fd()) };
        (group > 0).then_some(group)
    }

    /// Відкинути непрочитаний ввід у черзі веденого кінця (`tcflush`,
    /// `TCIFLUSH`), як драйвер на сигнальній клавіші.
    pub(crate) fn flush_input(&self) {
        let Ok(path) = std::ffi::CString::new(self.pts.as_bytes()) else { return };
        // SAFETY: коректний C-рядок; `O_NOCTTY` — термінал не стає нашим
        // керуючим; fd закривається тут же.
        unsafe {
            let fd = libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            if fd >= 0 {
                libc::tcflush(fd, libc::TCIFLUSH);
                libc::close(fd);
            }
        }
    }

    fn fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if !self.exited.load(Ordering::SeqCst) {
            // SAFETY: сигнал нашій дитині; потік чекання ще не забрав її, тож
            // номер не перейшов чужому процесу.
            unsafe { libc::kill(self.pid as i32, libc::SIGHUP) };
        }
    }
}

/// Ведучий кінець для циклу Terminal.
///
/// Читання й запис — сам виклик без блокування, а на `WouldBlock` — чекання
/// готовності (`readable`, `writable`), не `AsyncRead`/`AsyncWrite` над
/// `Async`. Ті ставлять будильник через `Source::poll_ready`: побачивши там
/// будильник, який не впізнає поточного (`Waker::will_wake` хибне), він будить
/// збережений. Для однієї задачі це той самий будильник (DR-541), а коли pty
/// чекають двоє, вони будили б одне одного без кінця — 100% ядра. Майбутнє
/// готовності будильників не порівнює: лише замінює свій і прибирає його,
/// коли його кинуто, тож опитування, яке розбудив не pty, нічого не читає й
/// нікого не будить.
pub(crate) struct Handle(Rc<Async<File>>);

impl Handle {
    /// `Ok(0)` чи помилка — усі ведені кінці закрито.
    pub(crate) async fn read(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut file: &File = self.0.get_ref();
        loop {
            match file.read(buf) {
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                result => return result,
            }
            self.0.readable().await?;
        }
    }

    /// Пише все, поки `dropped` не скаже «відкинуто»: перевірка — перед
    /// кожним `write`, тож місце, що звільнив `tcflush`, залишок відкинутого
    /// шматка не займе; помилка — термінал закрито.
    pub(crate) async fn write_all(&self, mut bytes: &[u8], dropped: impl Fn() -> bool) -> std::io::Result<()> {
        let mut file: &File = self.0.get_ref();
        while !bytes.is_empty() {
            if dropped() {
                return Ok(());
            }
            match file.write(bytes) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => bytes = &bytes[n..],
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => self.0.writable().await?,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

fn winsize(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 }
}

/// Пара кінців з розміром; обидва закриваються при `exec`, у термінала
/// ввімкнено `IUTF8`.
fn open(cols: u16, rows: u16) -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (-1, -1);
    let size = winsize(cols, rows);
    // SAFETY: openpty пише два дескриптори; ім'я й termios не потрібні.
    if unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &size) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: openpty щойно відкрив обидва, вони наші.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
        // SAFETY: fcntl на наших живих дескрипторах.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: tcgetattr/tcsetattr на живому ведучому кінці.
    unsafe {
        let mut termios: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(master.as_raw_fd(), &mut termios) == 0 {
            termios.c_iflag |= libc::IUTF8;
            libc::tcsetattr(master.as_raw_fd(), libc::TCSANOW, &termios);
        }
    }
    Ok((master, slave))
}

/// Ім'я веденого кінця.
fn pts_name(fd: RawFd) -> String {
    let mut buf = [0 as libc::c_char; 128];
    // SAFETY: буфер достатній, fd — ведучий кінець.
    if unsafe { libc::ptsname_r(fd, buf.as_mut_ptr(), buf.len()) } != 0 {
        return String::new();
    }
    // SAFETY: ptsname_r пише рядок із нулем у кінці.
    unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

/// Pty (TM-7.2): розмір, керуючий термінал, код виходу, зміна розміру, сесія.
#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn command(script: &str, cols: u16, rows: u16) -> Command {
        Command {
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            dir: std::env::temp_dir(),
            env: Vec::new(),
            cols,
            rows,
        }
    }

    /// Весь вивід до закриття термінала, з межею часу.
    async fn read_all(pty: &Pty) -> String {
        let reader = pty.handle();
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let read = smol::future::or(async { Some(reader.read(&mut buf).await) }, async {
                smol::Timer::after(Duration::from_millis(200)).await;
                None
            })
            .await;
            match read {
                Some(Ok(0)) | Some(Err(_)) => break,
                Some(Ok(n)) => out.extend_from_slice(&buf[..n]),
                None => {}
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn розмір_термінал_код() {
        smol::block_on(async {
            let (pty, exit) = Pty::spawn(command("stty size; tty; exit 3", 91, 37)).unwrap();
            let out = read_all(&pty).await;
            assert!(out.contains("37 91"), "{out:?}");
            assert!(out.contains(pty.pts()), "{out:?} / {}", pty.pts());
            assert_eq!(exit.recv().await.unwrap(), 3);
        });
    }

    #[test]
    fn лідер_сесії() {
        smol::block_on(async {
            let (pty, exit) = Pty::spawn(command("ps -o sid= -p $$; echo pid $$", 80, 24)).unwrap();
            let out = read_all(&pty).await;
            let pid = pty.pid().to_string();
            assert!(out.contains(&format!("pid {pid}")), "{out:?}");
            let sid = out.split_whitespace().next().unwrap_or_default();
            assert_eq!(sid, pid, "{out:?}");
            assert_eq!(exit.recv().await.unwrap(), 0);
        });
    }

    #[test]
    fn зміна_розміру_доходить() {
        smol::block_on(async {
            let script = "trap 'stty size; exit 0' WINCH; echo ready; while :; do sleep 0.05; done";
            let (pty, exit) = Pty::spawn(command(script, 80, 24)).unwrap();
            let reader = pty.handle();
            let mut buf = [0u8; 4096];
            let mut out = String::new();
            while !out.contains("ready") {
                let n = reader.read(&mut buf).await.unwrap();
                out.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            pty.resize(120, 40);
            let rest = read_all(&pty).await;
            assert!(rest.contains("40 120"), "{rest:?}");
            assert_eq!(exit.recv().await.unwrap(), 0);
        });
    }

    #[test]
    fn сигнал_дає_128_плюс() {
        smol::block_on(async {
            let (pty, exit) = Pty::spawn(command("kill -TERM $$", 80, 24)).unwrap();
            let _ = read_all(&pty).await;
            assert_eq!(exit.recv().await.unwrap(), 128 + libc::SIGTERM);
        });
    }
}
