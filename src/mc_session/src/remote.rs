//! Opsbox на іншому хості (doc/SPEC-zmc.md §30 розділ 9): Pult ходить
//! туди через мультиплексор SSH (P-4.2), перевіряє й за потреби ставить
//! Opsbox своєї версії (P-9.3) і запускає `zmc-opsbox attach` у каналі exec
//! (P-9.2). Через машину валізи той самий шлях іде вкладеним `ssh` на ній.

use crate::asked::{Ask as _, AskStream as _};
use crate::Deliver as _;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};

use capnp_rpc::{RpcSystem, rpc_twoparty_capnp, twoparty};
use futures::{AsyncRead, AsyncWrite, FutureExt as _, StreamExt as _};
use mc_proto::opsbox_capnp::{byte_sink, ssh_mux};

use crate::Asker;

use crate::{Connection, Driver};

/// Команда на хості Opsbox `host`, до якого Pult іде через іншу машину
/// (P-9.2): вкладеним `ssh` на тій машині без питань (`BatchMode`). Порт
/// хоста — ключем `-p`: `ssh` імені з портом не розуміє. На хості команду
/// теж виконує login shell людини — тому `sh -c`.
pub fn command_via(host: &mc_vfs::Server, command: &str) -> String {
    let port = host.port.map(|port| format!("-p {port} ")).unwrap_or_default();
    let target = match &host.user {
        Some(user) => format!("{user}@{}", host.host),
        None => host.host.clone(),
    };
    let posix = format!("sh -c {}", quote(command));
    format!("ssh -T -o BatchMode=yes {port}{} {}", quote(&target), quote(&posix))
}

/// Одинарні лапки shell.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Бінарник мультиплексора: поруч із Pult, інакше з `PATH`.
pub fn mux_exe() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("zmc-ssh-mux")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("zmc-ssh-mux"))
}

/// Мультиплексор машини: наявний чи щойно запущений (P-4.2).
async fn mux(host: &str) -> std::io::Result<(ssh_mux::Client, Driver)> {
    let (socket, _) = mc_paths::ssh_mux(host)?;
    let mut stream = std::os::unix::net::UnixStream::connect(&socket);
    if stream.is_err() {
        // Від'єднаним (P-4.2): мультиплексор не висить під вікном, що його
        // запустило, і не лишає зомбі.
        let mut command = std::process::Command::new(mux_exe());
        command
            .arg(host)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        mc_paths::process::spawn_detached(&mut command)?;
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(10) {
            smol::Timer::after(std::time::Duration::from_millis(50)).await;
            stream = std::os::unix::net::UnixStream::connect(&socket);
            if stream.is_ok() {
                break;
            }
        }
    }
    let stream = smol::Async::new(stream?)?;
    let (reader, writer) = futures::AsyncReadExt::split(stream);
    let network = twoparty::VatNetwork::new(
        futures::io::BufReader::new(reader),
        futures::io::BufWriter::new(writer),
        rpc_twoparty_capnp::Side::Client,
        Default::default(),
    );
    let mut rpc = RpcSystem::new(Box::new(network), None);
    let client: ssh_mux::Client = rpc.bootstrap(rpc_twoparty_capnp::Side::Server);
    Ok((client, Box::pin(rpc.map(|_| ()))))
}

/// Приймач виводу команди: шматки — у канал, `end` — кінець.
struct Chunks(RefCell<Option<futures::channel::mpsc::UnboundedSender<Vec<u8>>>>);

impl byte_sink::Server for Chunks {
    async fn write(self: capnp::capability::Rc<Self>, params: byte_sink::WriteParams) -> Result<(), capnp::Error> {
        if let Some(sender) = self.0.borrow().as_ref() {
            sender.deliver(params.get()?.get_chunk()?.to_vec());
        }
        Ok(())
    }

    async fn end(self: capnp::capability::Rc<Self>, _: byte_sink::EndParams, _: byte_sink::EndResults) -> Result<(), capnp::Error> {
        self.0.borrow_mut().take();
        Ok(())
    }

    /// Вивід обірвано (команду вбито, з'єднання впало, PT-7.9): що дійшло,
    /// те й є; чому — скаже `ExitStatus`.
    async fn abort(self: capnp::capability::Rc<Self>, _: byte_sink::AbortParams, _: byte_sink::AbortResults) -> Result<(), capnp::Error> {
        self.0.borrow_mut().take();
        Ok(())
    }
}

fn chunks() -> (byte_sink::Client, futures::channel::mpsc::UnboundedReceiver<Vec<u8>>) {
    let (sender, received) = futures::channel::mpsc::unbounded();
    (capnp_rpc::new_client(Chunks(RefCell::new(Some(sender)))), received)
}

/// Команда на машині цілком: stdout, stderr, кінець; `input` — у stdin.
async fn run(mux: &ssh_mux::Client, command: &str, input: Option<Vec<u8>>) -> Result<Ran, String> {
    let (stdout, mut out) = chunks();
    let (stderr, mut err) = chunks();
    let mut request = mux.exec_request();
    request.get().set_command(command);
    request.get().set_stdout(stdout);
    request.get().set_stderr(stderr);
    let reply = request.long().await.map_err(|e| e.to_string())?;
    let (stdin, exit) = crate::host::take(reply.get().and_then(|r| r.get_result()), |started| Ok((started.get_stdin()?, started.get_exit()?))).map_err(|e| e.to_string())?;
    if let Some(input) = input {
        for chunk in input.chunks(64 * 1024) {
            let mut write = stdin.write_request();
            write.get().set_chunk(chunk);
            write.long().await.map_err(|e| e.to_string())?;
        }
    }
    // Кінець stdin; з'єднання вже нема — про це скаже `wait` нижче.
    let _ = stdin.end_request().long().await;
    let (mut stdout_bytes, mut stderr_bytes) = (Vec::new(), Vec::new());
    let collect_out = async {
        while let Some(chunk) = out.next().await {
            stdout_bytes.extend_from_slice(&chunk);
        }
    };
    let collect_err = async {
        while let Some(chunk) = err.next().await {
            stderr_bytes.extend_from_slice(&chunk);
        }
    };
    futures::join!(collect_out, collect_err);
    let end = match exit.wait_request().long().await {
        Ok(reply) => read_end(reply.get().and_then(|reply| reply.get_end())).map_err(|err| err.to_string())?,
        // Мультиплексор зник разом із з'єднанням до нього.
        Err(err) => ExecEnd::Lost(err.to_string()),
    };
    Ok((stdout_bytes, stderr_bytes, end))
}

/// `ExitEnd` схеми (PT-7.9).
fn read_end(end: capnp::Result<mc_proto::opsbox_capnp::exit_end::Reader<'_>>) -> capnp::Result<ExecEnd> {
    use mc_proto::opsbox_capnp::exit_end::Which;
    Ok(match end?.which()? {
        Which::Exited(code) => ExecEnd::Exited(code),
        Which::Signalled(name) => ExecEnd::Signalled(name?.to_string()?),
        Which::Lost(reason) => ExecEnd::Lost(reason?.to_string()?),
    })
}

/// Причина невдалої команди для людини: її stderr, а коли він порожній — як
/// вона скінчилась (PT-7.10): після обриву stderr порожній.
pub fn failure(stderr: &[u8], end: &ExecEnd) -> String {
    let text = String::from_utf8_lossy(stderr).trim().to_string();
    if text.is_empty() { end.reason() } else { text }
}

/// Бінарник Opsbox для архітектури хоста: у пакеті —
/// `/usr/lib/zmc/opsbox/<арх>/` (Pult у `/usr/bin`), у дереві збірки —
/// статична збірка під musl (P-7.1).
fn opsbox_binary(arch: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    // Табір, поставлений на хост (`ops://`, P-14.2): бінарники — свої, того
    // самого каталогу версії, якщо архітектура та сама.
    if exe.file_name().is_some_and(|name| name == "zmc-opsbox")
        && arch == std::env::consts::ARCH
        && dir.parent().is_some_and(|root| root.ends_with(".local/share/zmc/opsbox"))
    {
        return Some(exe);
    }
    let packaged = dir.parent()?.join("lib/zmc/opsbox").join(arch).join("zmc-opsbox");
    if packaged.is_file() {
        return Some(packaged);
    }
    let profile = dir.file_name()?;
    let target = dir.parent()?;
    let built = target.join(format!("{arch}-unknown-linux-musl")).join(profile).join("zmc-opsbox");
    built.is_file().then_some(built)
}

/// `zmc-cmd` тієї самої архітектури поруч з Opsbox: скрипти й команди
/// користувача на хості звертаються ним до сесії (P-6.7, DR-116).
fn cmd_binary(opsbox: &Path) -> Option<PathBuf> {
    let path = opsbox.with_file_name("zmc-cmd");
    path.is_file().then_some(path)
}

/// Скрипт переносу chats Claude Code (SPEC §31 CS-7.2): на
/// хості він лежить поруч з Opsbox. Тут — з пакета (`../share/zmc/`
/// від бінарника), без пакета — із сирців.
fn claude_move_script() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let packaged = exe.parent()?.parent()?.join("share/zmc/claude-move");
    if packaged.is_file() {
        return Some(packaged);
    }
    let source = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../mc_agent/assets/claude-move"));
    source.is_file().then_some(source)
}

/// Помічники правил `mc.ext.ini` (`ext.d`): ставляться на хост поруч з
/// Opsbox, бо дії правил виконуються там (codeReview261006 #17). Тут — з
/// пакета, без пакета — із сирців.
fn ext_helpers() -> Vec<(PathBuf, String)> {
    let exe = std::env::current_exe().ok();
    let packaged = exe.as_deref().and_then(|exe| Some(exe.parent()?.parent()?.join("share/zmc/ext.d")));
    let dir = match packaged {
        Some(dir) if dir.is_dir() => dir,
        _ => PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../mc_ext/assets/ext.d")),
    };
    let mut files: Vec<(PathBuf, String)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| (entry.path(), entry.file_name().to_string_lossy().into_owned()))
        .collect();
    files.sort();
    files
}

/// Версія на хості: версія пакета й відбиток бінарників — інша збірка ляже
/// поряд, а не поверх тієї, що працює (P-5.5). Бінарники за життя процесу не
/// міняються: відбиток рахується раз, у пулі потоків, а не на потоці вікна.
async fn version(binaries: Vec<PathBuf>) -> std::io::Result<String> {
    static KNOWN: std::sync::Mutex<Vec<(Vec<PathBuf>, String)>> = std::sync::Mutex::new(Vec::new());
    if let Some(known) = KNOWN.lock().ok().and_then(|known| known.iter().find(|(key, _)| *key == binaries).map(|(_, v)| v.clone())) {
        return Ok(known);
    }
    let key = binaries.clone();
    let version = smol::unblock(move || {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for binary in &binaries {
            for byte in &std::fs::read(binary)? {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
        std::io::Result::Ok(format!("{}-{:08x}", mc_proto::BUILD, hash as u32))
    })
    .await?;
    if let Ok(mut known) = KNOWN.lock() {
        known.push((key, version.clone()));
    }
    Ok(version)
}

pub use mc_vfs::sftp::ExecEnd;

/// Результат команди: stdout, stderr, кінець (PT-7.9).
pub type Ran = (Vec<u8>, Vec<u8>, ExecEnd);

/// Команда з потоками: ввід — записами (`None` — кінець), вивід і stderr —
/// шматками. `driver` тримає пересилання, його треба крутити.
pub struct Streams {
    pub stdin: futures::channel::mpsc::UnboundedSender<Option<Vec<u8>>>,
    pub stdout: futures::channel::mpsc::UnboundedReceiver<Vec<u8>>,
    pub stderr: futures::channel::mpsc::UnboundedReceiver<Vec<u8>>,
    pub driver: Driver,
}

/// Команди на хості в каналах exec: мультиплексор Pult (P-4.2) чи власний
/// SSH табору для `ops://` (P-14.2).
pub trait Exec {
    fn run<'a>(&'a self, command: &'a str, input: Option<Vec<u8>>) -> futures::future::LocalBoxFuture<'a, Result<Ran, String>>;
    fn stream<'a>(&'a self, command: &'a str) -> futures::future::LocalBoxFuture<'a, Result<Streams, String>>;
}

/// Opsbox віддаленого хоста: мультиплексор, перевірка й установка,
/// `attach` у каналі exec. Питання про ключ і пароль — через `asker`.
/// Помилка — текст для людини (з stderr команди, P-9.2).
/// `via_host` — хост Opsbox, коли Pult іде до нього через машину `machine`
/// (P-9.2); `None` — Opsbox на самій `machine`.
pub async fn connect_remote(machine: &mc_vfs::Server, via_host: Option<&mc_vfs::Server>, resume: Option<u64>, asker: std::rc::Rc<dyn Asker>) -> Result<(Connection, Driver), String> {
    let wrap = |command: &str| match via_host {
        Some(host) => command_via(host, command),
        None => command.to_string(),
    };
    let machine = Machine::connect(&machine.label(), asker).await?;
    let (connection, driver) = install_and_attach(&machine, &wrap, resume).await?;
    Ok((Connection { _keep: Some(Box::new(machine)), ..connection }, driver))
}

/// Перевірка й установка Opsbox на хості (P-9.3) і `attach` у каналі exec:
/// stdio каналу — транспорт RPC. `wrap` — як команда доходить до хоста
/// (вкладений `ssh` через машину валізи, P-9.2).
pub async fn install_and_attach(exec: &dyn Exec, wrap: &dyn Fn(&str) -> String, resume: Option<u64>) -> Result<(Connection, Driver), String> {
    // Архітектура й чи стоїть Opsbox цієї версії (P-9.3). Версію знаємо,
    // лише знаючи архітектуру: спершу `uname -m`.
    let (out, err, end) = exec.run(&wrap("uname -m"), None).await?;
    let arch = String::from_utf8_lossy(&out).trim().to_string();
    // Не відповів хост (вкладений `ssh` не підключився) — його ж словами;
    // stderr порожній (обрив) — причиною кінця (PT-7.10).
    if end.code() != Some(0) || arch.is_empty() {
        return Err(failure(&err, &end));
    }
    let binary = opsbox_binary(&arch).ok_or_else(|| format!("There is no host process for {arch} machines"))?;
    let cmd = cmd_binary(&binary);
    let script = claude_move_script();
    let helpers = ext_helpers();
    let mut binaries = vec![binary.clone()];
    binaries.extend(cmd.clone());
    binaries.extend(script.clone());
    binaries.extend(helpers.iter().map(|(path, _)| path.clone()));
    let version = version(binaries).await.map_err(|err| err.to_string())?;
    let dir = format!("$HOME/.local/share/zmc/opsbox/{version}");
    let check = format!("test -x \"{dir}/zmc-opsbox\" && echo present");
    let (out, _, _) = exec.run(&wrap(&check), None).await?;
    if !String::from_utf8_lossy(&out).contains("present") {
        // Opsbox — останнім: перевірка дивиться саме на нього.
        let helpers: Vec<(&PathBuf, String)> = helpers.iter().map(|(path, name)| (path, format!("ext.d/{name}"))).collect();
        let files = cmd
            .iter()
            .map(|cmd| (cmd, "zmc-cmd".to_string()))
            .chain(script.iter().map(|script| (script, "claude-move".to_string())))
            .chain(helpers)
            .chain([(&binary, "zmc-opsbox".to_string())]);
        for (source, name) in files {
            let bytes = std::fs::read(source).map_err(|err| err.to_string())?;
            let install = format!(
                "set -e; d=\"{dir}\"; mkdir -p \"$d/ext.d\"; t=\"$d/{name}.$$.tmp\"; cat > \"$t\"; chmod 755 \"$t\"; mv -f \"$t\" \"$d/{name}\""
            );
            let (_, err, end) = exec.run(&wrap(&install), Some(bytes)).await?;
            if end.code() != Some(0) {
                let stderr = String::from_utf8_lossy(&err).trim().to_string();
                return Err(if stderr.is_empty() { format!("Cannot install the host process: {}", end.reason()) } else { format!("Cannot install the host process\n{stderr}") });
            }
        }
    }
    let session = resume.map(|id| format!(" {id}")).unwrap_or_default();
    let streams = exec.stream(&wrap(&format!("exec \"{dir}/zmc-opsbox\" attach{session}"))).await?;
    let Streams { stdin, stdout, mut stderr, driver: streams_driver } = streams;
    // Stderr `attach` — у журнал: повідомлення людині дає розрив з'єднання.
    let errors = async move {
        while let Some(chunk) = stderr.next().await {
            log::warn!("remote attach: {}", String::from_utf8_lossy(&chunk).trim_end());
        }
    };
    let (connection, rpc_driver) = crate::connect_stream(ChunkReader { chunks: stdout, buffer: Vec::new(), at: 0 }, ChunkWriter(stdin));
    let driver: Driver = Box::pin(async move {
        let errors = errors.fuse();
        futures::pin_mut!(errors);
        let streams_driver = streams_driver.fuse();
        futures::pin_mut!(streams_driver);
        let mut rpc_driver = rpc_driver.fuse();
        loop {
            futures::select! {
                _ = rpc_driver => break,
                _ = streams_driver => break,
                _ = errors => {}
            }
        }
    });
    Ok((connection, driver))
}

/// З'єднання з машиною через її мультиплексор: команди в каналах exec.
/// Трейл за віддаленим поінтером читається й пишеться саме так (P-12.1).
pub struct Machine {
    client: ssh_mux::Client,
    driver: futures::future::Shared<Driver>,
}

impl Machine {
    /// Мультиплексор машини й з'єднання з нею; питання — через `asker`.
    pub async fn connect(machine: &str, asker: std::rc::Rc<dyn Asker>) -> Result<Self, String> {
        let (client, driver) = mux(machine).await.map_err(|err| format!("Cannot start zmc-ssh-mux\n{err}"))?;
        let driver = driver.shared();
        let mut connect = client.connect_request();
        connect.get().set_asker(crate::camp::asker_client(asker));
        let reply = driven(&driver, async { connect.long().await.map_err(|err| err.to_string()) }).await?;
        crate::host::take(reply.get().and_then(|r| r.get_result()), |_| Ok(())).map_err(|err| err.to_string())?;
        Ok(Self { client, driver })
    }

    /// Команда shell на машині: stdout, stderr, кінець.
    pub async fn run(&self, command: &str, input: Option<Vec<u8>>) -> Result<Ran, String> {
        driven(&self.driver, run(&self.client, command, input)).await
    }
}

impl Exec for Machine {
    fn run<'a>(&'a self, command: &'a str, input: Option<Vec<u8>>) -> futures::future::LocalBoxFuture<'a, Result<Ran, String>> {
        Box::pin(Machine::run(self, command, input))
    }

    fn stream<'a>(&'a self, command: &'a str) -> futures::future::LocalBoxFuture<'a, Result<Streams, String>> {
        Box::pin(async move {
            let (stdout_sink, stdout) = chunks();
            let (stderr_sink, stderr) = chunks();
            let mut request = self.client.exec_request();
            request.get().set_command(command);
            request.get().set_stdout(stdout_sink);
            request.get().set_stderr(stderr_sink);
            let reply = driven(&self.driver, async { request.long().await.map_err(|err| err.to_string()) }).await?;
            let sink = crate::host::take(reply.get().and_then(|r| r.get_result()), |started| started.get_stdin()).map_err(|err| err.to_string())?;
            let (stdin, mut written) = futures::channel::mpsc::unbounded::<Option<Vec<u8>>>();
            // Ввід каналу — по черзі, у порядку записів.
            let pump = async move {
                while let Some(chunk) = written.next().await {
                    match chunk {
                        Some(bytes) => {
                            let mut write = sink.write_request();
                            write.get().set_chunk(&bytes);
                            if write.long().await.is_err() {
                                break;
                            }
                        }
                        None => {
                            // З'єднання вже нема — кінцю нікуди йти.
                            let _ = sink.end_request().long().await;
                            break;
                        }
                    }
                }
                // Ввід мультиплексора відпускається: без явного кінця (ввід
                // кинуто) мультиплексор закриває канал.
                drop(sink);
                // Ввід скінчився, а мультиплексор ще потрібен виводу.
                futures::future::pending::<()>().await;
            };
            let mux = self.driver.clone();
            let driver: Driver = Box::pin(async move {
                futures::select! {
                    _ = pump.fuse() => {}
                    _ = mux.fuse() => {}
                }
            });
            Ok(Streams { stdin, stdout, stderr, driver })
        })
    }
}

/// Чекання відповіді мультиплексора: його RPC крутить лише драйвер, тож
/// чекати — разом із ним.
async fn driven<T>(driver: &futures::future::Shared<Driver>, future: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
    futures::select! {
        result = std::pin::pin!(future.fuse()) => result,
        _ = driver.clone().fuse() => Err("zmc-ssh-mux has ended".to_string()),
    }
}

/// Вивід каналу як потік байтів для RPC.
struct ChunkReader {
    chunks: futures::channel::mpsc::UnboundedReceiver<Vec<u8>>,
    buffer: Vec<u8>,
    at: usize,
}

impl AsyncRead for ChunkReader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<std::io::Result<usize>> {
        loop {
            if self.at < self.buffer.len() {
                let n = buf.len().min(self.buffer.len() - self.at);
                buf[..n].copy_from_slice(&self.buffer[self.at..self.at + n]);
                self.at += n;
                return Poll::Ready(Ok(n));
            }
            match self.chunks.poll_next_unpin(cx) {
                Poll::Ready(Some(chunk)) => {
                    self.buffer = chunk;
                    self.at = 0;
                }
                Poll::Ready(None) => return Poll::Ready(Ok(0)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Ввід каналу для RPC: записи — у чергу, яку розбирає помпа.
struct ChunkWriter(futures::channel::mpsc::UnboundedSender<Option<Vec<u8>>>);

impl AsyncWrite for ChunkWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        match self.0.unbounded_send(Some(buf.to_vec())) {
            Ok(()) => Poll::Ready(Ok(buf.len())),
            Err(_) => Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.0.deliver(None);
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;

    /// R-112, PT-7.10: stderr порожній (обрив) — причина з кінця команди.
    #[test]
    fn причина_з_кінця_коли_stderr_порожній() {
        assert_eq!(failure(b"", &ExecEnd::Lost(mc_vfs::sftp::EXEC_LOST.into())), "the connection was lost");
        assert_eq!(failure(b"  ssh: no route\n", &ExecEnd::Exited(255)), "ssh: no route");
        assert_eq!(failure(b"", &ExecEnd::Signalled("KILL".into())), "the command was killed by signal KILL");
    }
}
