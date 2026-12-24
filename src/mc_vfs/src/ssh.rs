//! Лінк з іншою машиною — системним `ssh` (SPEC §30 P-4.2, P-9.1, DR-537).
//!
//! З'єднання на машину одне, і тримає його сам OpenSSH: перше відкриття
//! (`open`) запускає майстер (`ControlMaster`), решта команд, підсистема SFTP
//! і прокинуті сокети йдуть його каналами. Майстер виходить сам, коли ним
//! ніхто не користується (`ControlPersist`); свого стану про нього ZMC не
//! веде — перед під'єднанням питає `ssh -O check`.
//!
//! Конфіг, ключі, агента й `known_hosts` читає `ssh`. Питання — пароль,
//! passphrase, незнайомий ключ машини — він ставить помічнику `SSH_ASKPASS`
//! (`askpass`), а той несе їх сюди сокетом і далі людині (`Questions`).
//! Помилок `ssh` ZMC не розбирає: людина бачить його stderr як є.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::channel::{mpsc, oneshot};
use futures::{AsyncReadExt as _, AsyncWriteExt as _, FutureExt as _};
use smol::process::{Command, Stdio};

use crate::{Server, VfsError, VfsResult};

/// Питання `ssh` до людини.
pub struct Question {
    /// Текст, як його склав `ssh`.
    pub prompt: String,
    /// Відповідь — «так» чи «ні» (незнайомий ключ машини), а не таємниця.
    pub confirm: bool,
    /// `None` — людина відмовилась: підключення кинуто.
    pub reply: oneshot::Sender<Option<String>>,
}

/// Кому `ssh` ставить питання.
pub type Questions = mpsc::UnboundedSender<Question>;

/// Питати нікого: підключення, якому потрібна людина, кінчається
/// `VfsError::ConnectAsks`.
pub fn nobody() -> Questions {
    mpsc::unbounded().0
}

/// Скільки майстер живе без роботи, секунди: стільки ж пароля не питають
/// знову.
const PERSIST: &str = "ControlPersist=600";
/// Ключі всіх команд `ssh`. Чого вимагає людина для себе в терміналі
/// (прокинуті порти, `RemoteCommand`), службовим каналам заважає. Мертва
/// мережа — кінець з'єднання за 20 с.
const OPTIONS: [&str; 10] = [
    PERSIST,
    "StreamLocalBindUnlink=yes",
    "ServerAliveInterval=10",
    "ServerAliveCountMax=2",
    "ConnectTimeout=15",
    "RemoteCommand=none",
    "PermitLocalCommand=no",
    "ClearAllForwardings=yes",
    "ForwardAgent=no",
    "ForwardX11=no",
];
/// Каталог сокетів `ssh` на машині, через яку йде дорога далі, — той самий,
/// що тут (`mc_paths::ssh_dir`), і так само лише свій.
const HOP_DIR: &str = "umask 077; b=\"${ZMC_TMPDIR:-/tmp/zmc-$(id -u)}\"; d=\"$b/ssh\"; mkdir -p \"$d\" && test -O \"$b\" && test -O \"$d\" || exit 1";
/// Сокет помічника в оточенні `ssh`.
const ASK_SOCKET: &str = "ZMC_ASKPASS";

/// Одинарні лапки shell.
fn quote(text: &str) -> String {
    mc_paths::shell::quote(text)
}

/// Команду в каналі exec sshd виконує login shell людини, а він буває не
/// POSIX (fish, tcsh): одне правило для всіх команд на машині — `sh -c`
/// (R-100). Зворотна риска — поза лапками: у fish вона й усередині одинарних
/// лапок екранує лапку і саму себе.
fn posix(command: &str) -> String {
    format!("sh -c '{}'", command.replace('\\', "\0").replace('\'', "'\\''").replace('\0', "'\\\\'"))
}

/// Чи відмовив сам хост: повтор без людини дасть те саме, а невдалі входи
/// рахує fail2ban. Єдині слова `ssh`, які ZMC впізнає; не впізнав — помилка
/// зв'язку, як решта (DR-537).
fn refused(said: &[u8]) -> bool {
    let said = String::from_utf8_lossy(said);
    ["Permission denied (", "Host key verification failed", "Too many authentication failures"].iter().any(|words| said.contains(words))
}

/// Ключі `-o`, порт і адреса для `ssh`.
fn options() -> impl Iterator<Item = String> {
    OPTIONS.iter().flat_map(|option| ["-o".to_string(), option.to_string()])
}

fn destination(server: &Server) -> Vec<String> {
    let mut words = Vec::new();
    if let Some(port) = server.port {
        words.extend(["-p".to_string(), port.to_string()]);
    }
    // `--`: адреса, що починається з дефіса, — не ключ.
    words.push("--".into());
    words.push(match &server.user {
        Some(user) => format!("{user}@{}", server.host),
        None => server.host.clone(),
    });
    words
}

fn words(words: impl IntoIterator<Item = String>) -> String {
    words.into_iter().map(|word| quote(&word)).collect::<Vec<_>>().join(" ")
}

/// Дорога до машини системним `ssh`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ssh {
    /// Куди звідси йде `ssh`.
    machine: Server,
    /// Хост за нею: туди `ssh` запускає вже вона, своїми ключами й
    /// конфігом, і питати там нікого (PRD §17.8 O-8.5).
    host: Option<Server>,
}

impl Ssh {
    pub fn to(machine: &Server) -> Self {
        Self { machine: machine.clone(), host: None }
    }

    /// Хост `host` через машину `machine` (P-9.2).
    pub fn through(machine: &Server, host: &Server) -> Self {
        Self { machine: machine.clone(), host: Some(host.clone()) }
    }

    /// Сокет майстра машини.
    fn control(&self) -> std::io::Result<PathBuf> {
        Ok(mc_paths::ssh_dir()?.join(format!("{}.ctl", mc_paths::short_hash(&self.machine.label()))))
    }

    /// `ssh` каналом майстра: `keys` ідуть перед адресою, `command` — після.
    fn channel(&self, keys: &[&str], command: &str) -> std::io::Result<Vec<String>> {
        let mut args = vec!["-T".to_string(), "-S".into(), self.control()?.to_string_lossy().into_owned()];
        args.extend(options());
        // Майстра нема (щойно обірвався) — `ssh` іде сам, без питань.
        args.extend(["-o", "ControlMaster=no", "-o", "BatchMode=yes"].map(String::from));
        args.extend(keys.iter().map(|key| key.to_string()));
        args.extend(destination(&self.machine));
        args.push(command.to_string());
        Ok(args)
    }

    /// Аргументи `ssh`, що виконує команду shell на хості.
    pub fn args(&self, command: &str) -> std::io::Result<Vec<String>> {
        let line = match &self.host {
            None => posix(command),
            Some(host) => posix(&hop(host, command)),
        };
        self.channel(&[], &line)
    }

    fn command(&self, args: Vec<String>) -> Command {
        let mut child = Command::new("ssh");
        child.args(args).kill_on_drop(true);
        child
    }

    /// Чи живий майстер машини.
    async fn check(&self) -> std::io::Result<bool> {
        let mut args = vec!["-F".to_string(), "none".into(), "-S".into(), self.control()?.to_string_lossy().into_owned(), "-O".into(), "check".into()];
        args.extend(destination(&self.machine));
        let status = self.command(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().await?;
        Ok(status.success())
    }

    /// З'єднання з машиною: наявне чи нове, питання — через `questions`.
    /// Людина відмовилась — `Cancelled`; питати нікого — `ConnectAsks`; решта
    /// — словами `ssh`. Майстра хоста за машиною запускає вона сама.
    pub async fn open(&self, questions: &Questions) -> VfsResult<()> {
        self.open_machine(questions).await?;
        let Some(host) = &self.host else { return Ok(()) };
        let lost = |err: &dyn std::fmt::Display| VfsError::Connect(err.to_string());
        Ssh::to(&self.machine).run(&hop_master(host), None, |_| {}).await.map_err(|err| lost(&err))?.output().map(drop).map_err(|failure| lost(&failure))
    }

    async fn open_machine(&self, questions: &Questions) -> VfsResult<()> {
        let failed = |err: std::io::Error| VfsError::Connect(format!("ssh: {err}"));
        if self.check().await.map_err(failed)? {
            return Ok(());
        }
        // Два вікна водночас: питає перше, друге бере його з'єднання.
        let lock = mc_paths::lock::open(&self.control().map_err(failed)?.with_extension("lock")).map_err(failed)?;
        let _lock = smol::unblock(move || lock.lock().map(|()| lock)).await.map_err(failed)?;
        if self.check().await.map_err(failed)? {
            return Ok(());
        }
        // Сокет, що лишився від убитого майстра: новий на зайнятому шляху
        // не став би майстром, а мовчки висів би сам по собі.
        let _ = std::fs::remove_file(self.control().map_err(failed)?);
        let asking = Asking::bind().map_err(failed)?;
        let mut args = vec!["-T".to_string(), "-S".into(), self.control().map_err(failed)?.to_string_lossy().into_owned()];
        args.extend(options());
        args.extend(["-o", "ControlMaster=yes", "-N", "-f"].map(String::from));
        args.extend(destination(&self.machine));
        let mut child = self
            .command(args)
            .current_dir("/")
            .env("SSH_ASKPASS", mc_paths::install::sibling_or_path("zmc-opsbox"))
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ASK_SOCKET, &asking.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        let mut stderr = child.stderr.take();
        // Чекається кінець самого процесу, а stderr — лише після невдачі:
        // старий OpenSSH, ідучи у фон, тримає його відкритим.
        let ended = async {
            let status = child.status().await;
            let mut said = Vec::new();
            if let Some(stderr) = stderr.as_mut().filter(|_| !status.as_ref().is_ok_and(|status| status.success())) {
                let _ = stderr.read_to_end(&mut said).await;
            }
            (status, said)
        }
        .fuse();
        futures::pin_mut!(ended);
        loop {
            let (status, said) = futures::select! {
                ended = ended => ended,
                asked = asking.answer(questions).fuse() => match asked {
                    // Відмова: `ssh` питав би ще, а `child` гине з виходом.
                    Err(refused) => return Err(refused),
                    Ok(()) => continue,
                },
            };
            return match status {
                Ok(status) if status.success() => Ok(()),
                Ok(_) if questions.is_closed() && refused(&said) => Err(VfsError::ConnectAsks),
                Ok(status) => Err(VfsError::Connect(Ran { stdout: Vec::new(), stderr: said, code: status.code().unwrap_or(LOST) }.reason())),
                Err(err) => Err(failed(err)),
            };
        }
    }

    /// Команда shell на хості цілком: `input` — у stdin, `sent` — скільки
    /// байтів `ssh` ще взяв.
    pub async fn run(&self, command: &str, input: Option<Vec<u8>>, sent: impl Fn(usize)) -> std::io::Result<Ran> {
        let mut child = self
            .command(self.args(command)?)
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        let feed = async {
            let (Some(input), Some(mut stdin)) = (input, stdin) else { return };
            for chunk in input.chunks(64 * 1024) {
                // Команда вже скінчилась: чим — скаже її код.
                if stdin.write_all(chunk).await.is_err() {
                    return;
                }
                sent(chunk.len());
            }
            let _ = stdin.close().await;
        };
        let ((), out) = futures::join!(feed, child.output());
        Ok(Ran::of(out?))
    }

    /// Команда shell, яку можна перервати: `cancelled` питається раз на
    /// 200 мс. Кінець `ssh` — кінець вводу команди, і вартовий на хості гасить
    /// усю її групу: сам sshd програми без термінала не чіпає.
    pub async fn run_until(&self, command: &str, cancelled: &(dyn Fn() -> bool + Send + Sync)) -> VfsResult<Ran> {
        let guarded = format!("exec 3<&0; {{ cat; kill 0; }} <&3 >/dev/null 2>&1 & w=$!; ( {command} ) </dev/null 3<&-; c=$?; kill $w 2>/dev/null; exit $c");
        let mut child = self.command(self.args(&guarded)?).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let _stdin = child.stdin.take();
        let output = child.output().fuse();
        futures::pin_mut!(output);
        loop {
            futures::select! {
                out = output => return Ok(Ran::of(out?)),
                _ = futures::FutureExt::fuse(smol::Timer::after(Duration::from_millis(200))) => if cancelled() {
                    return Err(VfsError::Cancelled);
                },
            }
        }
    }

    /// Підсистема `name` сервера (SFTP): процес `ssh`, stdin і stdout
    /// якого — `stream`.
    pub(crate) fn subsystem(&self, name: &str, stream: std::os::unix::net::UnixStream) -> std::io::Result<smol::process::Child> {
        let input = std::os::fd::OwnedFd::from(stream.try_clone()?);
        self.command(self.channel(&["-s"], name)?)
            .stdin(std::process::Stdio::from(input))
            .stdout(std::process::Stdio::from(std::os::fd::OwnedFd::from(stream)))
            .stderr(Stdio::piped())
            .spawn()
    }

    /// Сокет `remote` на хості — локальним сокетом: кожне під'єднання до
    /// нього — новий канал до того самого шляху (P-9.2). Прокидання вже
    /// є — те саме.
    pub async fn forward(&self, remote: &str) -> Result<PathBuf, String> {
        let remote = match &self.host {
            None => remote.to_string(),
            // Спершу — на машині, через яку йдемо, її майстром.
            Some(host) => {
                let name = mc_paths::short_hash(&host.label());
                let line = format!(
                    "{HOP_DIR}; ssh -F none -S \"$d/{name}.ctl\" -O forward -L \"$d/{name}.box:\"{} {} && printf %s \"$d/{name}.box\"",
                    quote(remote),
                    words(destination(host))
                );
                let out = Ssh::to(&self.machine).run(&line, None, |_| {}).await.map_err(|err| err.to_string())?.output().map_err(|failure| failure.to_string())?;
                String::from_utf8_lossy(&out).into_owned()
            }
        };
        let forward = async {
            let local = mc_paths::ssh_dir()?.join(format!("{}.box", mc_paths::short_hash(&self.label())));
            let mut args = vec!["-F".to_string(), "none".into(), "-S".into(), self.control()?.to_string_lossy().into_owned()];
            args.extend(["-O".into(), "forward".into(), "-L".into(), format!("{}:{remote}", local.display())]);
            args.extend(destination(&self.machine));
            let out = self.command(args).stdin(Stdio::null()).output().await?;
            std::io::Result::Ok((local, Ran::of(out)))
        };
        let (local, ran) = forward.await.map_err(|err| err.to_string())?;
        ran.output().map_err(|failure| failure.to_string())?;
        Ok(local)
    }

    /// Дорога текстом: машина й хост за нею.
    fn label(&self) -> String {
        match &self.host {
            None => self.machine.label(),
            Some(host) => format!("{} {}", self.machine.label(), host.label()),
        }
    }
}

/// Майстер хоста `host` на машині, через яку йдемо: наявний чи новий, без
/// питань; причина невдачі — у stderr. Два вікна водночас — по черзі: другий
/// майстер на тому самому сокеті лишився б висіти сам по собі.
fn hop_master(host: &Server) -> String {
    let (name, to) = (mc_paths::short_hash(&host.label()), words(destination(host)));
    format!(
        "{HOP_DIR}; (flock 9 2>/dev/null; ssh -F none -S \"$d/{name}.ctl\" -O check {to} >/dev/null 2>&1 || {{ rm -f \"$d/{name}.ctl\"; \
         ssh -T -S \"$d/{name}.ctl\" -o ControlMaster=yes -o BatchMode=yes {} -N -f {to} </dev/null >/dev/null 2>\"$d/{name}.err\" 9>&-; }} || \
         {{ cat \"$d/{name}.err\" >&2; exit 255; }}) 9>\"$d/{name}.lock\"",
        words(options()),
    )
}

/// Команда на хості `host` з машини, через яку йдемо, каналом її майстра.
fn hop(host: &Server, command: &str) -> String {
    let name = mc_paths::short_hash(&host.label());
    format!(
        "{HOP_DIR}; exec ssh -T -S \"$d/{name}.ctl\" -o ControlMaster=no -o BatchMode=yes {} {} {}",
        words(options()),
        words(destination(host)),
        quote(&posix(command))
    )
}

/// Код `ssh`, коли з'єднання нема чи команду вбито.
const LOST: i32 = 255;

/// Результат команди на хості (PT-7.9): вивід, stderr і код — полями, щоб
/// відмову не впізнавали за текстом.
#[derive(Clone, Debug)]
pub struct Ran {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Код команди; 255 — з'єднання обірвалось чи не встановилось.
    pub code: i32,
}

impl Ran {
    fn of(out: std::process::Output) -> Self {
        Self { stdout: out.stdout, stderr: out.stderr, code: out.status.code().unwrap_or(LOST) }
    }

    /// Вивід команди, що вийшла з кодом 0; інакше — чому ні.
    pub fn output(self) -> Result<Vec<u8>, HostFailure> {
        if self.code == 0 { Ok(self.stdout) } else { Err(HostFailure { said: !self.stderr.trim_ascii().is_empty(), reason: self.reason() }) }
    }

    /// Причина для людини (PT-7.10): stderr, а коли він порожній, — код.
    pub fn reason(&self) -> String {
        let said = String::from_utf8_lossy(&self.stderr).trim().to_string();
        match self.code {
            _ if !said.is_empty() => said,
            LOST => "the connection was lost".into(),
            code => format!("the command exited with code {code}"),
        }
    }
}

/// Команда на хості не вийшла з кодом 0.
#[derive(Clone, Debug)]
pub struct HostFailure {
    /// Причина — слова самої команди (stderr), а не код.
    pub said: bool,
    reason: String,
}

impl std::fmt::Display for HostFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}

/// Сокет, яким помічник `ssh` приносить питання одного підключення.
struct Asking {
    listener: smol::Async<std::os::unix::net::UnixListener>,
    path: PathBuf,
}

impl Asking {
    fn bind() -> std::io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = mc_paths::ssh_dir()?.join(format!("ask-{}-{number}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Ok(Self { listener: smol::Async::new(std::os::unix::net::UnixListener::bind(&path)?)?, path })
    }

    /// Одне питання: від помічника — людині, відповідь — назад.
    async fn answer(&self, questions: &Questions) -> VfsResult<()> {
        let (mut stream, _) = self.listener.accept().await?;
        if mc_paths::peer_uid(stream.get_ref()) != Some(mc_paths::uid()) {
            return Ok(());
        }
        let mut prompt = String::new();
        stream.read_to_string(&mut prompt).await?;
        let confirm = prompt.contains("(yes/no");
        let (reply, answer) = oneshot::channel();
        questions.unbounded_send(Question { prompt, confirm, reply }).map_err(|_| VfsError::ConnectAsks)?;
        let answer = answer.await.ok().flatten().ok_or(VfsError::Cancelled)?;
        // Помічника вже нема — `ssh` скінчився, причину скаже він.
        let _ = stream.write_all(format!("+{answer}").as_bytes()).await;
        let _ = stream.close().await;
        Ok(())
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Помічник `SSH_ASKPASS`: `zmc-opsbox`, запущений самим `ssh`. `None` — цей
/// запуск не його; інакше — код виходу.
pub fn askpass() -> Option<i32> {
    let socket = std::env::var_os(ASK_SOCKET)?;
    let mut args = std::env::args_os().skip(1);
    let (Some(prompt), None) = (args.next(), args.next()) else { return Some(1) };
    // Сповіщення без відповіді («торкніться ключа»): питати нічого.
    if std::env::var_os("SSH_ASKPASS_PROMPT").is_some_and(|kind| kind == "none") {
        return Some(0);
    }
    Some(match ask(Path::new(&socket), &prompt.to_string_lossy()) {
        Ok(Some(answer)) => {
            println!("{answer}");
            0
        }
        Ok(None) | Err(_) => 1,
    })
}

fn ask(socket: &Path, prompt: &str) -> std::io::Result<Option<String>> {
    use std::io::{Read as _, Write as _};
    let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
    stream.write_all(prompt.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer.strip_prefix('+').map(String::from))
}

/// Ознака скасування операції для `run_until`.
pub type Cancelled = Arc<dyn Fn() -> bool + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    fn server(text: &str) -> Server {
        Server::parse(text).unwrap()
    }

    /// PT-7.10: stderr порожній — причина з коду; вивід — лише з кодом 0.
    #[test]
    fn причина_з_коду_коли_stderr_порожній() {
        let ran = |stdout: &[u8], stderr: &[u8], code| Ran { stdout: stdout.to_vec(), stderr: stderr.to_vec(), code };
        let failure = |ran: Ran| ran.output().unwrap_err().to_string();
        assert_eq!(failure(ran(b"", b"", 255)), "the connection was lost");
        assert_eq!(failure(ran(b"x", b"  ssh: no route\n", 255)), "ssh: no route");
        assert_eq!(failure(ran(b"", b"", 3)), "the command exited with code 3");
        assert_eq!(ran(b"out", b"warn", 0).output().unwrap(), b"out");
    }

    /// Команда хоста за машиною проходить дві оболонки цілою.
    #[test]
    fn команда_через_машину_в_лапках() {
        let line = hop(&server("me@web:2200"), "echo 'a b' \"$HOME\"");
        // Замість `ssh` — програма, що друкує свої аргументи.
        let shown = std::process::Command::new("sh")
            .args(["-c", &line.replace("exec ssh", "exec printf '%s\\n'")])
            .env("ZMC_TMPDIR", tempfile::tempdir().unwrap().path())
            .output()
            .unwrap();
        let shown = String::from_utf8(shown.stdout).unwrap();
        let tail: Vec<&str> = shown.lines().rev().take(5).collect();
        assert_eq!(tail, [posix("echo 'a b' \"$HOME\"").as_str(), "me@web", "--", "2200", "-p"]);
    }

    /// Команда лишається цілою і в login shell POSIX, і у fish: зворотної
    /// риски в одинарних лапках нема.
    #[test]
    fn команда_для_будь_якої_оболонки() {
        let text = r"printf '%s|' 'it'\''s' 'a\b' '\\'";
        let line = posix(text);
        let mut inside = false;
        let mut chars = line.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\'' => inside = !inside,
                '\\' => {
                    assert!(!inside, "{line}");
                    chars.next();
                }
                _ => {}
            }
        }
        let run = |line: &str| std::process::Command::new("sh").args(["-c", line]).output().unwrap().stdout;
        assert_eq!(run(&line), run(text));
    }

    #[test]
    fn відмова_хоста_не_обрив() {
        assert!(refused(b"me@h: Permission denied (publickey,password).\n"));
        assert!(refused(b"Host key verification failed.\n"));
        assert!(!refused(b"ssh: connect to host h port 22: No route to host\n"));
    }

    /// Питання помічника доходить людині, а відповідь — помічнику; нема кого
    /// питати — `ConnectAsks`, відмова — `Cancelled`.
    #[test]
    fn питання_помічника() {
        let asking = Asking::bind().unwrap();
        let path = asking.path.clone();
        let helper = |prompt: &'static str| {
            let path = path.clone();
            std::thread::spawn(move || ask(&path, prompt).unwrap())
        };
        smol::block_on(async {
            use futures::StreamExt as _;
            let (questions, mut asked) = mpsc::unbounded::<Question>();
            let human = async {
                let first = asked.next().await.unwrap();
                assert!(first.confirm);
                first.reply.send(Some("yes".into())).unwrap();
                let second = asked.next().await.unwrap();
                assert_eq!((second.prompt.as_str(), second.confirm), ("me@h's password: ", false));
                second.reply.send(None).unwrap();
            };
            let ssh = async {
                let first = helper("Continue (yes/no/[fingerprint])? ");
                assert_eq!(asking.answer(&questions).await, Ok(()));
                assert_eq!(first.join().unwrap().as_deref(), Some("yes"));
                let second = helper("me@h's password: ");
                assert_eq!(asking.answer(&questions).await, Err(VfsError::Cancelled));
                assert_eq!(second.join().unwrap(), None);
                let third = helper("password: ");
                assert_eq!(asking.answer(&nobody()).await, Err(VfsError::ConnectAsks));
                assert_eq!(third.join().unwrap(), None);
            };
            futures::join!(human, ssh);
        });
    }
}
