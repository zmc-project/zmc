//! Дорога до сокета Opsbox (doc/SPEC-zmc.md §30, P-4.4, P-4.5, P-5.5): стук,
//! привітання, рядок вікна. Одне для Opsbox цієї машини, прокинутого сокета
//! іншого хоста (`remote`) і самого `zmc-opsbox ensure`.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::{AsyncReadExt as _, AsyncWriteExt as _, FutureExt as _};

use crate::{Connection, Driver};

pub type Stream = smol::Async<UnixStream>;

/// Скільки чекати привітання Opsbox на цій машині.
pub const LOCAL_KNOCK: Duration = Duration::from_secs(5);

/// Що відповів сокет Opsbox.
pub enum Knock {
    /// Opsbox цієї збірки.
    Same(Stream),
    /// Opsbox іншої збірки (P-5.5).
    Other(Stream),
    /// Сокета нема чи Opsbox не назвав збірки.
    Silent,
}

/// З'єднання з Opsbox і його перший рядок — збірка (P-5.5).
pub async fn knock(socket: &Path, patience: Duration) -> Knock {
    let greeting = async {
        let mut stream = Stream::connect(socket).await.ok()?;
        // По байту: далі в сокеті вже RPC.
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        while line.len() < 128 {
            match stream.read(&mut byte).await {
                Ok(1) if byte[0] == b'\n' => break,
                Ok(1) => line.push(byte[0]),
                _ => return None,
            }
        }
        Some((stream, line))
    };
    let heard = futures::select! {
        heard = std::pin::pin!(greeting.fuse()) => heard,
        _ = futures::FutureExt::fuse(smol::Timer::after(patience)) => None,
    };
    let Some((stream, line)) = heard else { return Knock::Silent };
    match line.strip_prefix(mc_paths::OPSBOX_GREETING.as_bytes()) {
        Some(build) if build == mc_proto::BUILD.as_bytes() => Knock::Same(stream),
        Some(_) => Knock::Other(stream),
        None => Knock::Silent,
    }
}

/// Рядок вікна (P-5.8): по нову сесію чи знову до своєї `resume` — Opsbox
/// віддає з'єднання потоку тієї сесії. Далі в сокеті — RPC.
pub async fn enter(mut stream: Stream, resume: Option<u64>) -> std::io::Result<Stream> {
    let line = match resume {
        Some(id) => format!("{}{id}\n", mc_paths::SESSION_RESUME),
        None => format!("{}\n", mc_paths::SESSION_NEW),
    };
    stream.write_all(line.as_bytes()).await?;
    Ok(stream)
}

/// RPC на сокеті, куди вікно вже ввійшло.
pub fn connection(stream: Stream) -> (Connection, Driver) {
    let (reader, writer) = stream.split();
    crate::connect_stream(reader, writer)
}

/// Бінарник Opsbox: поруч із бінарником Pult (збірка з дерева, пакет), інакше
/// з `PATH`.
pub fn opsbox_exe() -> PathBuf {
    mc_paths::install::sibling_or_path("zmc-opsbox")
}

/// Сокет Opsbox цієї машини, куди вікно ввійшло по сесію (P-4.5). Opsbox нема
/// чи він іншої збірки — `zmc-opsbox ensure`: запустити, а замістити — лише
/// по нову сесію (P-5.5).
pub async fn local(resume: Option<u64>) -> std::io::Result<Stream> {
    let socket = mc_paths::opsbox_socket();
    let stream = match (knock(&socket, LOCAL_KNOCK).await, resume) {
        (Knock::Same(stream), _) | (Knock::Other(stream), Some(_)) => stream,
        _ => {
            let mut command = smol::process::Command::new(opsbox_exe());
            command.args(ensure_args(resume));
            let out = command.stdin(smol::process::Stdio::null()).kill_on_drop(true).output().await?;
            if !out.status.success() {
                return Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_string()));
            }
            match knock(&socket, LOCAL_KNOCK).await {
                Knock::Same(stream) | Knock::Other(stream) => stream,
                Knock::Silent => return Err(std::io::Error::other(NO_GREETING)),
            }
        }
    };
    enter(stream, resume).await
}

/// Opsbox не привітався на своєму сокеті.
pub(crate) const NO_GREETING: &str = "the host process does not answer";

/// Аргументи `zmc-opsbox`, що піднімає Opsbox: нова сесія несе збірку Pult,
/// бо лише вона заміщає Opsbox іншої збірки (P-5.5, WB-4.1).
pub(crate) fn ensure_args(resume: Option<u64>) -> Vec<&'static str> {
    match resume {
        Some(_) => vec!["ensure"],
        None => vec!["ensure", "--build", mc_proto::BUILD],
    }
}
