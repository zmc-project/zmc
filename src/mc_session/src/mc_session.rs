//! Зв'язок Pult з Opsbox (doc/SPEC-zmc.md §30, розділи 4–5): дорога до
//! сокета Opsbox, RPC Cap'n Proto поверх нього, клієнт.
//!
//! Без GPUI: RPC — майбутнє, яке Pult крутить на головному потоці
//! (`cx.spawn`), бо об'єкти `capnp-rpc` не передаються між потоками (P-5.10).

pub mod asked;
pub use asked::Reply;
mod camp;
mod copy;
mod dir;
mod host;
mod node;
mod ops;
mod session;
mod viewfile;

pub use camp::{CampLink, HostInfo, SessionClose, SessionClosed, SessionEnd, SessionInfo, Take, TakeError, TakeKind, Taken, VERSION_MESSAGE, ask_local};

pub use host::{CopyInfo, CopyPolicy, DirChange, DirWatch, FileWindow, Files, Found, FsInfo, Host, Listing, OperationInfo, OperationKind, PathInfo, Probe, SessionState};
pub use dir::Dir;
pub use node::{Node, Writer};
pub use viewfile::{ViewFile, read_markdown_at, write_markdown};
pub use copy::{CopyGuard, PultCopy, SharedCopy};
pub use ops::{Driven, FailedSeen, LOCAL_ASK, OpAsk, OpHandle, OpMirror, OpStart, Started};
pub use session::{Binder, OPERATION_NOT_REACHED, OpenedDocument, RESTARTED, RUN_NOT_REACHED, Restarted, Session, SessionEvent, ShellStarted};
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
pub mod socket;
pub mod valise;

use std::future::Future;
use std::pin::Pin;

use capnp_rpc::{RpcSystem, rpc_twoparty_capnp, twoparty};
use futures::{AsyncRead, AsyncWrite, FutureExt as _};
use mc_proto::opsbox_capnp::opsbox;


/// Майбутнє, що крутить RPC, доки живе з'єднання.
pub type Driver = Pin<Box<dyn Future<Output = ()>>>;

/// З'єднання з Opsbox.
pub struct Connection {
    pub(crate) opsbox: opsbox::Client,
    /// Кінець `Connection` — EOF з'єднання (R-126): воно закривається, коли
    /// вікно його кидає, і сесія стає покинутою (SC-4.2, SC-6.4).
    _alive: futures::channel::oneshot::Sender<()>,
}

/// RPC поверх довільного двобічного потоку (у тестах — пари сокетів).
pub fn connect_stream<R, W>(reader: R, writer: W) -> (Connection, Driver)
where
    R: AsyncRead + Unpin + 'static,
    W: AsyncWrite + Unpin + 'static,
{
    // Кінець `Connection` — EOF читача: RPC бачить кінець з'єднання, як від
    // мертвого Opsbox, і розриває його з помилкою для кожної обіцянки,
    // що чекає (кинути сам драйвер лишило б їх без відповіді назавжди).
    let (alive, dropped) = futures::channel::oneshot::channel::<()>();
    let reader = UntilDropped { inner: reader, dropped, done: false };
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
    (Connection { opsbox, _alive: alive }, Box::pin(driver))
}

/// Читач з'єднання, що дає EOF, щойно кинуто `Connection` (R-126).
struct UntilDropped<R> {
    inner: R,
    dropped: futures::channel::oneshot::Receiver<()>,
    done: bool,
}

impl<R: AsyncRead + Unpin> AsyncRead for UntilDropped<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut [u8]) -> std::task::Poll<std::io::Result<usize>> {
        if !self.done && Pin::new(&mut self.dropped).poll(cx).is_ready() {
            self.done = true;
        }
        if self.done {
            return std::task::Poll::Ready(Ok(0));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

fn log_error(err: &capnp::Error) {
    log::warn!("opsbox link: {err}");
}

/// Чому виклик Cap'n Proto не вдався (bigjob call-error CE-1.1, DR-460). Вид
/// вирішує лише `From<capnp::Error>`: запуск, що чекає, повтор після обриву і
/// «Reconnecting» дозволені тільки на `Lost` (CE-1.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallError {
    /// Зв'язку нема: з'єднання скінчилось, поки виклик був у дорозі, чи потік
    /// урвався посеред повідомлення.
    Lost(String),
    /// Opsbox відповів винятком на живому з'єднанні (`Failed`,
    /// `Overloaded`) чи відповідь не прочиталась.
    Refused(String),
    /// Метод, якого Opsbox не знає: вада коду, бо іншої збірки рукостискання не
    /// пускає (SC-3.1). Текст Cap'n Proto лишається як є.
    Defect(String),
}

impl From<capnp::Error> for CallError {
    fn from(err: capnp::Error) -> Self {
        let text = err.to_string();
        match err.kind {
            // `PrematureEndOfFile` не шле жоден сервер: його дає лише читання
            // потоку, що урвався посеред повідомлення.
            capnp::ErrorKind::Disconnected | capnp::ErrorKind::PrematureEndOfFile => CallError::Lost(text),
            capnp::ErrorKind::Unimplemented => CallError::Defect(text),
            _ => CallError::Refused(text),
        }
    }
}

impl CallError {
    pub fn is_lost(&self) -> bool {
        matches!(self, CallError::Lost(_))
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Lost(text) | CallError::Refused(text) | CallError::Defect(text) => write!(f, "{text}"),
        }
    }
}

/// Як помилка провайдера (P-5.6): обрив — `Lost` (TS-9.4), решта — `Protocol`
/// з текстом Cap'n Proto: помилка з видом приходить полем `result`
/// (OP-8.10), а виняток на живому з'єднанні — відмова, не обрив.
impl From<CallError> for mc_vfs::VfsError {
    fn from(err: CallError) -> Self {
        match err {
            CallError::Lost(text) => mc_vfs::VfsError::Lost(text),
            CallError::Refused(text) | CallError::Defect(text) => mc_vfs::VfsError::Protocol(text),
        }
    }
}

/// Помилка виклику як помилка провайдера — для `map_err` (CE-1.1).
pub fn call_error(err: capnp::Error) -> mc_vfs::VfsError {
    CallError::from(err).into()
}

/// Чи це обрив (CE-1.2): для тих, кому потрібна лише ця ознака.
pub fn is_lost(err: &capnp::Error) -> bool {
    CallError::from(err.clone()).is_lost()
}

pub(crate) use call_error as rpc;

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

#[cfg(test)]
mod tests {
    use super::*;

    /// CE-1.1: вид відмови — за видом помилки Cap'n Proto, одним правилом.
    #[test]
    fn вид_відмови_виклику() {
        let kind = |err: capnp::Error| CallError::from(err);
        assert!(kind(capnp::Error::disconnected("gone".into())).is_lost());
        assert!(kind(capnp::Error::from_kind(capnp::ErrorKind::PrematureEndOfFile)).is_lost());
        assert!(matches!(kind(capnp::Error::from_kind(capnp::ErrorKind::Failed)), CallError::Refused(_)));
        assert!(matches!(kind(capnp::Error::overloaded("busy".into())), CallError::Refused(_)));
        assert!(matches!(kind(capnp::Error::unimplemented("what".into())), CallError::Defect(_)));
        assert!(matches!(call_error(capnp::Error::from_kind(capnp::ErrorKind::Failed)), mc_vfs::VfsError::Protocol(_)));
        assert!(matches!(call_error(capnp::Error::disconnected("gone".into())), mc_vfs::VfsError::Lost(_)));
    }
}
