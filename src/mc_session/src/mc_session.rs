//! Зв'язок Pult з Opsbox (doc/SPEC-zmc.md §30, розділи 4–5): запуск
//! `zmc-opsbox attach`, RPC Cap'n Proto поверх його stdio, клієнт.
//!
//! Без GPUI: RPC — майбутнє, яке Pult крутить на головному потоці
//! (`cx.spawn`), бо об'єкти `capnp-rpc` не передаються між потоками (P-5.10).

pub mod asked;
mod camp;
mod copy;
mod dir;
mod host;
mod node;
mod ops;
mod session;
mod viewfile;

pub use camp::{Asker, CampLink, HostInfo, NoAsker, SessionClose, SessionClosed, SessionEnd, SessionInfo, Take, TakeError, TakeKind, Taken, VERSION_MESSAGE, ask_local};

pub use host::{CopyInfo, CopyPolicy, DirChange, DirWatch, FileWindow, Files, Found, FsInfo, Host, Listing, OperationInfo, OperationKind, PathInfo, Probe, SessionState};
pub use dir::Dir;
pub use node::{Node, Writer};
pub use viewfile::ViewFile;
pub use copy::{CopyGuard, PultCopy, SharedCopy};
pub use ops::{Driven, LOCAL_ASK, OpAsk, OpHandle, OpMirror, OpStart, Started};
pub use session::{Binder, OPERATION_NOT_REACHED, OpenedDocument, RESTARTED, RUN_NOT_REACHED, Session, SessionEvent, ShellStarted};
pub mod agent;

/// Подія вікну через канал. Канал закрито — вікна (чи його екрана) вже нема,
/// і подія нікому не потрібна: це не помилка, яку треба комусь показати
/// (B-122). Усі такі відправлення — тут, а не мовчазним `let _ =`.
pub(crate) trait Deliver<T> {
    fn deliver(&self, event: T);
}

impl<T> Deliver<T> for futures::channel::mpsc::UnboundedSender<T> {
    fn deliver(&self, event: T) {
        let _ = self.unbounded_send(event);
    }
}
pub mod commands;
pub mod document;
pub mod frame;
pub mod launch;
pub mod remote;
pub mod run;
pub mod shell;
pub mod valise;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use capnp_rpc::{RpcSystem, rpc_twoparty_capnp, twoparty};
use futures::{AsyncRead, AsyncWrite, FutureExt as _};
use mc_proto::opsbox_capnp::opsbox;


/// Майбутнє, що крутить RPC, доки живе з'єднання.
pub type Driver = Pin<Box<dyn Future<Output = ()>>>;

/// З'єднання з Opsbox.
pub struct Connection {
    pub(crate) opsbox: opsbox::Client,
    /// `attach`: живе, доки живе з'єднання.
    _child: Option<smol::process::Child>,
    /// Що ще має жити разом із з'єднанням (мультиплексор віддаленого хоста).
    _keep: Option<Box<dyn std::any::Any>>,
}

/// Бінарник Opsbox: поруч із бінарником Pult (збірка з дерева, пакет), інакше
/// з `PATH`.
pub fn opsbox_exe() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("zmc-opsbox")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("zmc-opsbox"))
}

/// Opsbox цієї машини: `zmc-opsbox attach` дочірнім
/// процесом (P-4.5).
pub fn connect_local(resume: Option<u64>) -> std::io::Result<(Connection, Driver)> {
    let mut command = smol::process::Command::new(opsbox_exe());
    command.arg("attach");
    if let Some(id) = resume {
        command.arg(id.to_string());
    }
    let mut child = command
        .stdin(smol::process::Stdio::piped())
        .stdout(smol::process::Stdio::piped())
        .stderr(smol::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("attach: no stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("attach: no stdout"))?;
    let (connection, driver) = connect_stream(stdout, stdin);
    Ok((Connection { _child: Some(child), ..connection }, driver))
}

/// RPC поверх довільного двобічного потоку (у тестах — пари сокетів).
pub fn connect_stream<R, W>(reader: R, writer: W) -> (Connection, Driver)
where
    R: AsyncRead + Unpin + 'static,
    W: AsyncWrite + Unpin + 'static,
{
    let network = twoparty::VatNetwork::new(
        futures::io::BufReader::new(reader),
        futures::io::BufWriter::new(writer),
        rpc_twoparty_capnp::Side::Client,
        Default::default(),
    );
    let mut rpc = RpcSystem::new(Box::new(network), None);
    let opsbox: opsbox::Client = rpc.bootstrap(rpc_twoparty_capnp::Side::Server);
    let driver = rpc.map(|result| {
        if let Err(err) = result {
            log_error(&err);
        }
    });
    (Connection { opsbox, _child: None, _keep: None }, Box::pin(driver))
}

fn log_error(err: &capnp::Error) {
    log::warn!("opsbox link: {err}");
}

/// Помилка RPC як помилка провайдера (P-5.6). Метод, якого Opsbox не знає, —
/// Opsbox старіший за Pult (P-5.5): людині — що з цим робити.
pub fn rpc_error(err: capnp::Error) -> mc_vfs::VfsError {
    if err.kind == capnp::ErrorKind::Unimplemented {
        return mc_vfs::VfsError::Protocol(VERSION_MESSAGE.into());
    }
    // Виняток — лише збій зв'язку: помилка з видом приходить полем
    // `result` (OP-8.10). Зв'язку нема — один вид (TS-9.2).
    mc_vfs::VfsError::Lost(err.to_string())
}

pub(crate) use rpc_error as rpc;

pub use mc_proto::convert::RequestKey;

/// Номер вікна (S-5.3, SC-4.3): випадковий, на весь час процесу. Той самий
/// іде в `takeSession` і в ключі запитів (PT-2.13), тож пара «вікно, номер»
/// унікальна в сесії й тоді, коли сесію беруть по черзі різні вікна.
pub fn window_number() -> u64 {
    static NUMBER: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *NUMBER.get_or_init(|| {
        use std::hash::{BuildHasher as _, Hasher as _};
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        hasher.finish().max(1)
    })
}

/// Новий ключ запиту (PT-2.13): номер вікна й лічильник процесу.
pub fn next_key() -> RequestKey {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    RequestKey { window: window_number(), number: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1 }
}
