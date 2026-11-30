//! Міст для lscode (SPEC §33, LC-2.3a, LC-2.3b): процес, чиї
//! stdin і stdout — stdin і stdout програми. Pult запускає сервер крейтом
//! `lsp` Zed як звичайний процес, а міст:
//! - `run -- <програма> [аргументи]` — локально: ставить собі `PR_SET_PDEATHSIG`
//!   і замінюється програмою (`exec`), тож сервер гине разом із Pult;
//! - `exec <машина> <команда>` — віддалено: команда в окремому каналі exec
//!   мультиплексора машини, який уже тримає вікно табору; сам міст гине з
//!   Pult, і канал закривається.

use std::io::{Read as _, Write as _};

use futures::StreamExt as _;
use mc_proto::opsbox_capnp::{byte_sink, ssh_mux};

/// Сигнал смерті батька — SIGTERM; батько вже помер — вихід.
fn die_with_parent() {
    // SAFETY: prctl з цілими аргументами, без указівників.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
    }
    if unsafe { libc::getppid() } == 1 {
        std::process::exit(1);
    }
}

/// `run -- <програма> [аргументи]`.
pub fn run(args: &[String]) -> ! {
    use std::os::unix::process::CommandExt as _;
    die_with_parent();
    let Some((program, rest)) = args.split_first() else {
        eprintln!("usage: zmc-ssh-mux run -- <program> [args]");
        std::process::exit(2);
    };
    let err = std::process::Command::new(program).args(rest).exec();
    eprintln!("zmc-ssh-mux run: {program}: {err}");
    std::process::exit(127);
}

/// Приймач виводу команди — у свій stdout чи stderr.
struct Out(bool);

impl byte_sink::Server for Out {
    async fn write(self: capnp::capability::Rc<Self>, params: byte_sink::WriteParams) -> Result<(), capnp::Error> {
        let chunk = params.get()?.get_chunk()?;
        let written = if self.0 {
            let mut out = std::io::stdout().lock();
            out.write_all(chunk).and_then(|()| out.flush())
        } else {
            std::io::stderr().lock().write_all(chunk)
        };
        written.map_err(mc_proto::convert::rpc_failure)
    }

    async fn end(self: capnp::capability::Rc<Self>, _: byte_sink::EndParams, _: byte_sink::EndResults) -> Result<(), capnp::Error> {
        Ok(())
    }
}

/// `exec <машина> <команда>`: код виходу — команди.
pub fn exec(host: &str, command: &str) -> ! {
    die_with_parent();
    let code = smol::block_on(async {
        let local = smol::LocalExecutor::new();
        local.run(exec_async(&local, host, command)).await
    });
    std::process::exit(match code {
        Ok(code) => code,
        Err(err) => {
            eprintln!("zmc-ssh-mux exec: {err}");
            255
        }
    });
}

async fn exec_async(local: &smol::LocalExecutor<'_>, host: &str, command: &str) -> Result<i32, String> {
    use capnp_rpc::{RpcSystem, rpc_twoparty_capnp, twoparty};
    // Лише наявний мультиплексор: пароля міст не питає (LC-2.3a).
    let (socket, _) = mc_paths::ssh_mux(host).map_err(|err| err.to_string())?;
    let stream = std::os::unix::net::UnixStream::connect(&socket).map_err(|err| format!("no SSH connection to {host}: {err}"))?;
    let stream = smol::Async::new(stream).map_err(|err| err.to_string())?;
    let (reader, writer) = futures::AsyncReadExt::split(stream);
    let network = twoparty::VatNetwork::new(
        futures::io::BufReader::new(reader),
        futures::io::BufWriter::new(writer),
        rpc_twoparty_capnp::Side::Client,
        Default::default(),
    );
    let mut rpc = RpcSystem::new(Box::new(network), None);
    let mux: ssh_mux::Client = rpc.bootstrap(rpc_twoparty_capnp::Side::Server);
    local.spawn(rpc).detach();
    let mut request = mux.exec_request();
    request.get().set_command(command);
    request.get().set_stdout(capnp_rpc::new_client(Out(true)));
    request.get().set_stderr(capnp_rpc::new_client(Out(false)));
    let reply = request.send().promise.await.map_err(|err| err.to_string())?;
    let started = reply.get().and_then(|r| r.get_result()).map_err(|err| err.to_string())?;
    let (stdin, exit) = match started.which().map_err(|err| err.to_string())? {
        mc_proto::opsbox_capnp::result::Ok(started) => {
            let started = started.map_err(|err| err.to_string())?;
            (started.get_stdin().map_err(|e| e.to_string())?, started.get_exit().map_err(|e| e.to_string())?)
        }
        mc_proto::opsbox_capnp::result::Err(err) => {
            let err = err.and_then(mc_proto::convert::read_error).map_err(|err| err.to_string())?;
            return Err(err.to_string());
        }
    };
    // Свій stdin — у канал: читання блокує, тож окремий потік.
    let (sender, mut chunks) = futures::channel::mpsc::unbounded::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n) = input.read(&mut buf) {
            if n == 0 || sender.unbounded_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    local
        .spawn(async move {
            while let Some(chunk) = chunks.next().await {
                let mut write = stdin.write_request();
                write.get().set_chunk(&chunk);
                if write.send().await.is_err() {
                    return;
                }
            }
            let _ = stdin.end_request().send().promise.await;
        })
        .detach();
    let reply = exit.wait_request().send().promise.await.map_err(|err| err.to_string())?;
    let reply = reply.get().map_err(|err| err.to_string())?;
    use mc_proto::opsbox_capnp::exit_end::Which;
    // Убита сигналом чи обірвана — 255, як у `ssh` (PT-7.9).
    Ok(match reply.get_end().and_then(|end| Ok(end.which()?)) {
        Ok(Which::Exited(code)) => code,
        _ => 255,
    })
}
