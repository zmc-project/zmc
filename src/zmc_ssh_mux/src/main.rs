//! `zmc-ssh-mux <машина>` (doc/SPEC-zmc.md §30 P-4.2): одне
//! SSH-з'єднання з машиною для всіх Pult машини Pult — пароль чи passphrase
//! не питаються на кожне вікно. Слухає `/tmp/zmc-<uid>/ssh/<хеш>.sock`,
//! говорить тією ж схемою Cap'n Proto, що й Opsbox, і завершується, коли
//! відключився останній Pult.

use std::cell::RefCell;
use std::os::fd::AsRawFd as _;
use std::rc::Rc;
use std::time::{Duration, Instant};

use capnp_rpc::{RpcSystem, rpc_twoparty_capnp, twoparty};
use futures::{AsyncReadExt as _, FutureExt as _, StreamExt as _};
use mc_proto::convert;
use mc_proto::opsbox_capnp::{byte_sink, exit_status, ssh_mux};
use mc_vfs::sftp::{ExecEnd, ExecEvent, Ssh};
use mc_vfs::{ConnectError, Server, VfsError};

/// Скільки чекати першого Pult: мультиплексор, до якого ніхто не прийшов,
/// не має жити вічно.
const FIRST_CLIENT: Duration = Duration::from_secs(30);

mod bridge;

fn main() {
    // Міст lscode (SPEC §33, LC-2.3a).
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["run", "--", ..] => bridge::run(&args[2..]),
        ["exec", host, command] => bridge::exec(host, command),
        _ => {}
    }
    let Some(host) = std::env::args().nth(1) else {
        eprintln!("usage: zmc-ssh-mux [user@]host[:port] | run -- <program> [args] | exec <host> <command>");
        std::process::exit(2);
    };
    if let Err(err) = run(&host) {
        eprintln!("zmc-ssh-mux: {err}");
        std::process::exit(1);
    }
}

struct State {
    server: Server,
    ssh: Option<Rc<Ssh>>,
    connections: usize,
    had_client: bool,
    started: Instant,
    /// З'єднання з машиною — по одному за раз на весь мультиплексор: два
    /// Pult, що під'єднуються разом, інакше відкрили б два SSH і двічі
    /// спитали пароль (codeReview261006-1100 WGF #45, codeReview261009 #17).
    connecting: Rc<smol::lock::Mutex<()>>,
}

fn run(host: &str) -> anyhow::Result<()> {
    // Розбір адреси — той самий, що й у шляху `sftp://` (OP-7.4).
    let server = Server::parse(host).ok_or_else(|| anyhow::anyhow!("bad address: {host}"))?;
    let (socket, lock) = mc_paths::ssh_mux(host)?;
    let lock = mc_paths::lock::open(&lock)?;
    // Мультиплексор цієї машини вже працює чи стартує. Замок зайнятий, а
    // сокет не відповідає — попередній саме виходить: трохи почекати.
    let mut locked = false;
    for _ in 0..40 {
        // SAFETY: fd живий; неблокуючий замок.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            locked = true;
            break;
        }
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !locked {
        return Ok(());
    }
    // Замок наш — старий сокет лишився від мертвого мультиплексора.
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket)?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    let state = Rc::new(RefCell::new(State {
        server,
        ssh: None,
        connections: 0,
        had_client: false,
        started: Instant::now(),
        connecting: Rc::default(),
    }));
    let executor = Rc::new(smol::LocalExecutor::new());
    let result = smol::block_on(executor.run({
        let executor = executor.clone();
        let socket = socket.clone();
        async move {
            let mut listener = Rc::new(smol::Async::new(listener)?);
            loop {
                let tick = futures::FutureExt::fuse(smol::Timer::after(Duration::from_millis(500)));
                // Прийом володіє своїм слухачем: після виходу з черги слухач може
                // замінитись новим.
                let accepting = listener.clone();
                let accept = async move { accepting.accept().await }.fuse();
                futures::pin_mut!(tick, accept);
                futures::select! {
                    accepted = accept => {
                        let Ok((stream, _)) = accepted else { continue };
                        if mc_paths::peer_uid(stream.get_ref()) != Some(mc_paths::uid()) {
                            continue;
                        }
                        executor.spawn(serve(stream, state.clone(), executor.clone())).detach();
                    }
                    _ = tick => {
                        let done = {
                            let state = state.borrow();
                            state.connections == 0 && (state.had_client || state.started.elapsed() > FIRST_CLIENT)
                        };
                        if !done {
                            continue;
                        }
                        // Сокет геть — нових з'єднань не буде; ті, що вже
                        // в черзі ядра, обслуговуються, і сокет повертається.
                        let _ = std::fs::remove_file(&socket);
                        let mut queued = false;
                        while let Ok((stream, _)) = listener.get_ref().accept() {
                            let Ok(stream) = smol::Async::new(stream) else { continue };
                            if mc_paths::peer_uid(stream.get_ref()) == Some(mc_paths::uid()) {
                                executor.spawn(serve(stream, state.clone(), executor.clone())).detach();
                                queued = true;
                            }
                        }
                        if !queued {
                            break;
                        }
                        let rebound = std::os::unix::net::UnixListener::bind(&socket)?;
                        {
                            use std::os::unix::fs::PermissionsExt as _;
                            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
                        }
                        listener = Rc::new(smol::Async::new(rebound)?);
                    }
                }
            }
            anyhow::Ok(())
        }
    }));
    let _ = std::fs::remove_file(&socket);
    drop(lock);
    result
}

async fn serve(stream: smol::Async<std::os::unix::net::UnixStream>, state: Rc<RefCell<State>>, executor: Rc<smol::LocalExecutor<'static>>) {
    {
        let mut state = state.borrow_mut();
        state.connections += 1;
        state.had_client = true;
    }
    let (reader, writer) = stream.split();
    let network = twoparty::VatNetwork::new(
        futures::io::BufReader::new(reader),
        futures::io::BufWriter::new(writer),
        rpc_twoparty_capnp::Side::Server,
        Default::default(),
    );
    let mux: ssh_mux::Client = capnp_rpc::new_client(MuxImpl { state: state.clone(), executor });
    let rpc = RpcSystem::new(Box::new(network), Some(mux.client));
    let _ = rpc.await;
    state.borrow_mut().connections -= 1;
}

struct MuxImpl {
    state: Rc<RefCell<State>>,
    executor: Rc<smol::LocalExecutor<'static>>,
}

impl MuxImpl {
    /// З'єднання з машиною: наявне чи нове; питання — людині через `asker`.
    async fn ssh(&self, asker: Option<mc_proto::opsbox_capnp::asker::Client>) -> Result<Rc<Ssh>, VfsError> {
        if let Some(ssh) = self.state.borrow().ssh.clone().filter(|ssh| !ssh.is_closed()) {
            return Ok(ssh);
        }
        let connecting = self.state.borrow().connecting.clone();
        let _turn = connecting.lock().await;
        // Поки чекали черги, з'єднання міг відкрити інший виклик.
        if let Some(ssh) = self.state.borrow().ssh.clone().filter(|ssh| !ssh.is_closed()) {
            return Ok(ssh);
        }
        let server = self.state.borrow().server.clone();
        let (mut password, mut trust) = (None, false);
        loop {
            match Ssh::connect(&server, password.clone(), trust).await {
                Ok(ssh) => {
                    let ssh = Rc::new(ssh);
                    self.state.borrow_mut().ssh = Some(ssh.clone());
                    return Ok(ssh);
                }
                Err(ConnectError::UnknownHost { fingerprints }) if !trust => {
                    let Some(asker) = &asker else {
                        return Err(VfsError::Connect(ConnectError::UnknownHost { fingerprints }));
                    };
                    let mut request = asker.trust_host_key_request();
                    request.get().set_host(server.host.as_str());
                    request.get().set_fingerprint(fingerprints.join("\n").as_str());
                    let yes = request
                        .send()
                        .promise
                        .await
                        .and_then(|reply| Ok(reply.get()?.get_trust()))
                        .unwrap_or(false);
                    if !yes {
                        return Err(VfsError::Connect(ConnectError::UnknownHost { fingerprints }));
                    }
                    trust = true;
                }
                Err(ConnectError::AuthFailed) => {
                    let Some(asker) = &asker else {
                        return Err(VfsError::Connect(ConnectError::AuthFailed));
                    };
                    let mut request = asker.password_request();
                    request.get().set_prompt(format!("Password for {}:", server.label()).as_str());
                    let answer = request
                        .send()
                        .promise
                        .await
                        .and_then(|reply| Ok(reply.get()?.get_password()?.to_string()?))
                        .unwrap_or_default();
                    if answer.is_empty() {
                        return Err(VfsError::Connect(ConnectError::AuthFailed));
                    }
                    password = Some(answer);
                }
                Err(err) => return Err(VfsError::Connect(err)),
            }
        }
    }
}

impl ssh_mux::Server for MuxImpl {
    async fn connect(self: capnp::capability::Rc<Self>, params: ssh_mux::ConnectParams, mut results: ssh_mux::ConnectResults) -> Result<(), capnp::Error> {
        let asker = params.get()?.get_asker()?;
        match self.ssh(Some(asker)).await {
            Ok(_) => {
                results.get().init_result().init_ok();
            }
            Err(err) => convert::write_error(results.get().init_result().init_err(), &err),
        }
        Ok(())
    }

    async fn exec(self: capnp::capability::Rc<Self>, params: ssh_mux::ExecParams, mut results: ssh_mux::ExecResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let command = convert::text(params.get_command()?)?;
        let (stdout, stderr) = (params.get_stdout()?, params.get_stderr()?);
        // Підключення не вдалось — помилка з тим видом, який дало підключення
        // (автентифікація, ключ хоста, мережа; PT-7.10); канал не відкрився
        // — мережева (OP-8.10).
        let exec = match self.ssh(None).await {
            Ok(ssh) => ssh.exec(&command).await.map_err(|err| VfsError::Connect(ConnectError::Network(err.to_string()))),
            Err(err) => Err(err),
        };
        let exec = match exec {
            Ok(exec) => exec,
            Err(err) => {
                convert::write_error(results.get().init_result().init_err(), &err);
                return Ok(());
            }
        };
        let (done, exit) = futures::channel::oneshot::channel::<ExecEnd>();
        let mut events = exec.events;
        // Вивід команди — у приймачі Pult, по порядку.
        self.executor
            .spawn(async move {
                let mut end = ExecEnd::Lost(mc_vfs::sftp::EXEC_LOST.to_string());
                while let Some(event) = events.next().await {
                    match event {
                        ExecEvent::Stdout(bytes) => {
                            let mut write = stdout.write_request();
                            write.get().set_chunk(&bytes);
                            let _ = write.send().await;
                        }
                        ExecEvent::Stderr(bytes) => {
                            let mut write = stderr.write_request();
                            write.get().set_chunk(&bytes);
                            let _ = write.send().await;
                        }
                        ExecEvent::Exit(exit) => {
                            end = exit;
                            break;
                        }
                    }
                }
                // Вивід повний, лише коли команда вийшла сама; убита чи
                // обірвана — `abort` (PT-7.9).
                if complete(&end) {
                    let _ = stdout.end_request().send().promise.await;
                    let _ = stderr.end_request().send().promise.await;
                } else {
                    let _ = stdout.abort_request().send().promise.await;
                    let _ = stderr.abort_request().send().promise.await;
                }
                let _ = done.send(end);
            })
            .detach();
        let mut started = results.get().init_result().init_ok();
        started.set_stdin(capnp_rpc::new_client(Stdin(exec.stdin)));
        started.set_exit(capnp_rpc::new_client(Exit(exit.shared())));
        Ok(())
    }
}

/// Ввід команди: шматки — у канал, `end` — кінець вводу.
struct Stdin(futures::channel::mpsc::UnboundedSender<Option<Vec<u8>>>);

impl byte_sink::Server for Stdin {
    async fn write(self: capnp::capability::Rc<Self>, params: byte_sink::WriteParams) -> Result<(), capnp::Error> {
        let _ = self.0.unbounded_send(Some(params.get()?.get_chunk()?.to_vec()));
        Ok(())
    }

    async fn end(self: capnp::capability::Rc<Self>, _: byte_sink::EndParams, _: byte_sink::EndResults) -> Result<(), capnp::Error> {
        let _ = self.0.unbounded_send(None);
        Ok(())
    }
}

struct Exit(futures::future::Shared<futures::channel::oneshot::Receiver<ExecEnd>>);

impl exit_status::Server for Exit {
    async fn wait(self: capnp::capability::Rc<Self>, _: exit_status::WaitParams, mut results: exit_status::WaitResults) -> Result<(), capnp::Error> {
        let end = self.0.clone().await.unwrap_or_else(|_| ExecEnd::Lost(mc_vfs::sftp::EXEC_LOST.to_string()));
        write_end(results.get().init_end(), &end);
        Ok(())
    }
}

/// Вивід повний (`end`), лише коли команда вийшла сама; убита сигналом чи
/// обірвана — `abort` (PT-7.9).
fn complete(end: &ExecEnd) -> bool {
    matches!(end, ExecEnd::Exited(_))
}

/// Кінець команди — у `ExitEnd` схеми (PT-7.9).
fn write_end(mut out: mc_proto::opsbox_capnp::exit_end::Builder<'_>, end: &ExecEnd) {
    match end {
        ExecEnd::Exited(code) => out.set_exited(*code),
        ExecEnd::Signalled(name) => out.set_signalled(name.as_str()),
        ExecEnd::Lost(reason) => out.set_lost(reason.as_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R-112, PT-7.9: кінець без статусу — `lost` і `abort` виводу,
    /// сигнал — `signalled`, вихід — `exited` і `end`.
    #[test]
    fn кінець_команди_в_схемі() {
        use mc_proto::opsbox_capnp::exit_end::{self, Which};
        for (end, full) in [
            (ExecEnd::Exited(3), true),
            (ExecEnd::Signalled("TERM".into()), false),
            (ExecEnd::Lost(mc_vfs::sftp::EXEC_LOST.into()), false),
        ] {
            assert_eq!(complete(&end), full, "{end:?}");
            let mut message = capnp::message::Builder::new_default();
            write_end(message.init_root::<exit_end::Builder<'_>>(), &end);
            let read = message.get_root_as_reader::<exit_end::Reader<'_>>().unwrap();
            let back = match read.which().unwrap() {
                Which::Exited(code) => ExecEnd::Exited(code),
                Which::Signalled(name) => ExecEnd::Signalled(name.unwrap().to_string().unwrap()),
                Which::Lost(reason) => ExecEnd::Lost(reason.unwrap().to_string().unwrap()),
            };
            assert_eq!(back, end);
        }
    }
}
