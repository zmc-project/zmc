//! Прості виклики файлової системи сесії (фасад `mc_vfs` на хості): кожен
//! іде в пул потоків, щоб потік RPC не блокувався на диску чи мережі.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use mc_proto::convert::{self, Written};
use mc_proto::opsbox_capnp::{byte_sink, result};
use mc_vfs::{VfsError, VfsPath};

/// Робота з диском чи мережею — поза потоком RPC.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, VfsError> + Send + 'static) -> Result<T, VfsError> {
    smol::unblock(work).await
}

/// Те саме для довгої роботи, якої без викликача ніхто не чекає: кинуте
/// майбутнє (виклик скасовано) скасовує `Transfer`, і робота спиняється на
/// найближчій перевірці. Сам `smol::unblock` початої роботи не спиняє: з
/// `blocking` файл дочитується й після закритого екрана (FO-7.8).
pub async fn cancellable<T: Send + 'static>(work: impl FnOnce(&mc_vfs::Transfer) -> Result<T, VfsError> + Send + 'static) -> Result<T, VfsError> {
    struct Stop(mc_vfs::Control);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let transfer = mc_vfs::Transfer::quiet();
    let _stop = Stop(transfer.control.clone());
    blocking(move || work(&transfer)).await
}

/// Результат `Result(T)` у відповідь: значення пише `write`.
pub fn put<'a, O, T>(out: result::Builder<'a, O>, value: Result<T, VfsError>, write: impl FnOnce(O::Builder<'a>, T))
where
    O: capnp::traits::Owned,
{
    match value {
        Ok(value) => write(out.init_ok(), value),
        Err(err) => convert::write_error(out.init_err(), &err),
    }
}

pub fn put_void(out: result::Builder<'_, mc_proto::opsbox_capnp::void::Owned>, value: Result<(), VfsError>) {
    put(out, value, |_, ()| {});
}

pub fn put_data(mut out: result::Builder<'_, capnp::data::Owned>, value: Result<Vec<u8>, VfsError>) {
    match value {
        Ok(bytes) => {
            let _ = out.set_ok(&bytes[..]);
        }
        Err(err) => convert::write_error(out.init_err(), &err),
    }
}

pub fn os_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}

pub fn path_bytes(path: &std::path::Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}

/// Файл, що приходить потоком (P-8.2, P-14.4; bigjob place-io OP-1.5):
/// джерело-канал і ціль місця під тим самим насосом, що й решта маршрутів
/// (bigjob entities EN-2.4), без проміжної копії. Ціль відкриває перший
/// шматок (FL-2.2, крок 3); право писати перевіряє `open`, до передачі
/// (крок 1). Звіт — відповідь на `end` чи `abort`: чи ціль відкривалась і що
/// з нею. Передачу кинуто без `end` — ціль не дописується як повна.
pub struct FileWriter {
    /// Що пишеться: атрибути з `end` ставляться сюди (PT-6.16).
    path: VfsPath,
    /// Вузол записаного файла: після кінця — його новий відбиток (PT-6.17).
    node: std::rc::Rc<crate::node::NodeImpl>,
    /// Звіт цілі: квиток наступного запису, якщо його дає сама ціль (SPEC
    /// section-write SW-1.4).
    report: Arc<mc_vfs::Report>,
    /// Сигнал «ціль відкрито» вузлу, що чекає тотожності: перший хід
    /// насоса, а не прийшов — кінець запису.
    opened: Arc<std::sync::Mutex<Option<futures::channel::oneshot::Sender<()>>>>,
    /// Передавальний кінець потоку; `None` — `end` чи `abort` уже був.
    feed: RefCell<Option<mc_vfs::ChunkSender>>,
    /// Запис у пулі потоків; результат — після кінця потоку.
    task: RefCell<Option<smol::Task<Written>>>,
    /// Скільки байтів прийнято.
    received: Cell<u64>,
    /// `end`, що чекає шматків, які ще не дійшли (`ByteSink.end` з `count`).
    waiting: RefCell<Vec<futures::channel::oneshot::Sender<()>>>,
}

impl FileWriter {
    /// Приймач запису `path` способом `how` і місце, з якого джерело слати
    /// (для Resume — довжина цілі). Нема права писати — відмова тут, до
    /// передачі й без відкриття цілі (FL-2.2, крок 1; OP-1.8): так для
    /// всіх, хто пише через `Files.write`. `sparse` — джерело розріджене
    /// (DR-204).
    /// `opened` — сигнал вузлу `node`, що ціль відкрито (перший шматок
    /// записано). `seen` — квиток писця (SPEC section-write SW-1.1): розділ
    /// Markdown без нього не пишеться.
    #[allow(clippy::too_many_arguments)]
    pub async fn open(
        path: VfsPath,
        how: mc_vfs::WriteMode,
        sync: bool,
        sparse: bool,
        create_mode: Option<u32>,
        seen: Option<mc_vfs::Stamp>,
        opened: Option<futures::channel::oneshot::Sender<()>>,
        node: std::rc::Rc<crate::node::NodeImpl>,
    ) -> Result<(Self, u64), VfsError> {
        let done = Arc::new(AtomicU64::new(0));
        let opened = Arc::new(std::sync::Mutex::new(opened));
        let progress: mc_vfs::Progress = {
            let (done, opened) = (done.clone(), opened.clone());
            Arc::new(move |bytes| {
                done.store(bytes, Ordering::Relaxed);
                // Хід іде після запису шматка: ціль уже відкрита.
                if let Some(opened) = opened.lock().ok().and_then(|mut opened| opened.take()) {
                    let _ = opened.send(());
                }
            })
        };
        let place = path.clone();
        let mut transfer = mc_vfs::Transfer::new(progress, mc_vfs::Control::new());
        transfer.sync = sync;
        let report = transfer.report.clone();
        let stamped = report.clone();
        let (writable, target) = blocking(move || {
            Ok(mc_vfs::block_on(async {
                let writable = mc_vfs::writable(&path).await;
                let target = mc_vfs::Target::open(&path, how, mc_vfs::TransferOptions { create_mode, seen, ..Default::default() }, report).await;
                (writable, target)
            }))
        })
        .await?;
        if writable == mc_vfs::Writable::No {
            return Err(VfsError::PermissionDenied);
        }
        let target = target?;
        let offset = target.offset();
        let (sender, source) = mc_vfs::Source::channel(offset, sparse);
        let task = smol::unblock(move || {
            let report = transfer.report.clone();
            let result = mc_vfs::block_on(mc_vfs::pump(source, target, &transfer));
            Written {
                appended: report.anchor(),
                touched: report.touched() || result.is_ok(),
                written: done.load(Ordering::Relaxed).saturating_sub(offset),
                error: result.err().map(|err| err.error),
                attributes: Vec::new(),
            }
        });
        Ok((Self { path: place, node, report: stamped, opened, feed: RefCell::new(Some(sender)), task: RefCell::new(Some(task)), received: Cell::new(0), waiting: RefCell::default() }, offset))
    }

    /// Кінець потоку: дочекатися запису. `complete` — усе надіслано.
    async fn close(&self, complete: bool) -> Result<Written, capnp::Error> {
        let closed = || mc_proto::convert::rpc_failure(VfsError::Protocol("the file has been written".into()));
        let feed = self.feed.borrow_mut().take().ok_or_else(closed)?;
        if complete {
            feed.end();
        } else {
            drop(feed);
        }
        let task = self.task.borrow_mut().take().ok_or_else(closed)?;
        let mut written = task.await;
        // Порожній файл ціль відкриває закриттям, а кинутий — може й не
        // відкрити: вузол більше не чекає.
        drop(self.opened.lock().ok().and_then(|mut opened| opened.take()));
        if written.error.is_none() {
            written.written = self.received.get();
        }
        Ok(written)
    }

    /// Атрибути після закриття в порядку I-12.23 (PT-6.16): збої — у звіт.
    /// Помилка всього виклику (вузол хоста `ops://` не той) — збій кожного
    /// заданого кроку. Правило те саме, що для локальної цілі: записано через
    /// симлінк — атрибути файлу за ним (item-target IT-2.1, R-01).
    async fn set_attributes(&self, attributes: mc_vfs::Attributes) -> Vec<mc_vfs::AttributeFailure> {
        if attributes.is_empty() {
            return Vec::new();
        }
        let path = self.path.clone();
        match blocking(move || mc_vfs::block_on(mc_vfs::set_written_attributes(&path, attributes))).await {
            Ok(failures) => failures,
            Err(error) => {
                let steps = [
                    (attributes.has_owner(), mc_vfs::AttributeStep::Owner),
                    (attributes.mode.is_some(), mc_vfs::AttributeStep::Mode),
                    (attributes.times.is_some(), mc_vfs::AttributeStep::Times),
                ];
                steps.into_iter().filter(|(set, _)| *set).map(|(_, step)| mc_vfs::AttributeFailure { step, error: error.clone() }).collect()
            }
        }
    }
}

impl byte_sink::Server for FileWriter {
    async fn write(self: capnp::capability::Rc<Self>, params: byte_sink::WriteParams) -> Result<(), capnp::Error> {
        let chunk = params.get()?.get_chunk()?;
        if chunk.is_empty() {
            return Ok(());
        }
        // У чергу — одразу, у порядку викликів; виклик завершується, коли
        // запис забрав шматок: так потік RPC тримає темп диска чи сервера.
        let sent = {
            let feed = self.feed.borrow();
            let feed = feed.as_ref().ok_or_else(|| mc_proto::convert::rpc_failure(VfsError::Protocol("the file has been written".into())))?;
            feed.send(chunk.to_vec())
        };
        self.received.set(self.received.get() + chunk.len() as u64);
        for waiter in self.waiting.borrow_mut().drain(..) {
            let _ = waiter.send(());
        }
        sent.await.map_err(|err| mc_proto::convert::rpc_failure(&err))
    }

    async fn end(self: capnp::capability::Rc<Self>, params: byte_sink::EndParams, mut results: byte_sink::EndResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let attributes = mc_proto::convert::read_attributes(params.get_attributes()?);
        // Шматки, послані до кінця, мають дійти раніше за нього: виклики до
        // приймача-обіцянки Cap'n Proto доставляє не завжди по порядку.
        while self.received.get() < params.get_count() {
            let (wake, woken) = futures::channel::oneshot::channel();
            self.waiting.borrow_mut().push(wake);
            let _ = woken.await;
        }
        let mut written = self.close(true).await?;
        if written.error.is_none() {
            written.attributes = self.set_attributes(attributes).await;
        }
        self.node.wrote(self.report.stamp()).await;
        mc_proto::convert::write_written(results.get().init_result(), &written);
        Ok(())
    }

    async fn abort(self: capnp::capability::Rc<Self>, _: byte_sink::AbortParams, mut results: byte_sink::AbortResults) -> Result<(), capnp::Error> {
        let written = self.close(false).await?;
        mc_proto::convert::write_written(results.get().init_result(), &written);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FO-7.8: кинутий виклик спиняє роботу, що вже йде, а доведений до кінця
    /// віддає значення.
    #[test]
    fn dropped_call_stops_work() {
        let (started, starts) = std::sync::mpsc::channel();
        let (stopped, stops) = std::sync::mpsc::channel();
        let mut call = Box::pin(cancellable(move |transfer| {
            started.send(()).unwrap();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while transfer.control.check_blocking().is_ok() && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            stopped.send(transfer.control.is_cancelled()).unwrap();
            Ok(())
        }));
        assert!(futures::FutureExt::now_or_never(&mut call).is_none());
        starts.recv().unwrap();
        drop(call);
        assert!(stops.recv().unwrap(), "робота побачила скасування, а не свій час");
        assert_eq!(smol::block_on(cancellable(|_| Ok(7))).unwrap(), 7);
    }
}
