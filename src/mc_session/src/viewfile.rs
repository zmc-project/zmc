//! Файл переглядача очима Pult — `ViewFile` (bigjob opsbox-protocol
//! PT-6.23, PT-6.24, R-134): `Viewer.open` знаходить файл, а сторінки,
//! далекі переходи, пошук і новий розмір — методи знайденого. Opsbox тримає
//! файл відкритим і індекс рядків; підмінений файл — `Changed` на будь-якому
//! методі. Знаходження конвеєром (PT-2.29): файл — одразу, його методи можна
//! кликати до відповіді; не відкрився — кожен метод відповідає тією самою
//! помилкою (PT-2.30). Незалежні виклики на файлі не впорядковані (PT-2.3),
//! і жоден не міняє того, що бачать інші: індекс рядків — лише пам'ять
//! порахованого.

use crate::asked::Ask as _;
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

use mc_proto::convert;
use mc_proto::opsbox_capnp::{byte_sink, probe, view_file};
use mc_textfile::search::SearchOptions;
use mc_vfs::{VfsPath, VfsResult};

use crate::host::{Collect, FileWindow, Found, Probe, Viewer, take};
use crate::rpc;

/// Файл, відкритий для перегляду в Opsbox. Кинутий — Opsbox закриває файл.
#[derive(Clone)]
pub struct ViewFile {
    client: view_file::Client,
}

/// Файл переглядача над capability з відповіді іншого знаходження
/// (`Entry.view`, PT-5.10).
pub(crate) fn from_client(client: view_file::Client) -> ViewFile {
    ViewFile { client }
}

pub(crate) fn read_probe(probe: probe::Reader) -> capnp::Result<Probe> {
    Ok(Probe { size: probe.get_size(), head: probe.get_head()?.to_vec(), whole: probe.get_whole(), mtime: probe.get_mtime(), missing: probe.get_missing() })
}

impl Viewer {
    /// Знайти файл для перегляду (PT-6.23): файл — одразу, відповідь —
    /// розмір і перша сторінка. Не звичайний файл — `Unsupported`
    /// (`mcview_load`).
    pub fn open(&self, path: &VfsPath) -> Found<ViewFile, Probe> {
        let mut request = self.client.open_request();
        convert::write_path(request.get().init_path(), path);
        let (pipeline, promise) = request.ask_with();
        let object = ViewFile { client: pipeline.get_file() };
        Found {
            object,
            reply: Box::pin(async move {
                let reply = promise.await.map_err(rpc)?;
                take(reply.get().and_then(|r| r.get_result()), read_probe)
            }),
        }
    }
}

/// Вивід команди фільтрованого перегляду (`Filter.output`, PT-6.25): файл —
/// одразу, конвеєром на об'єкті команди; відповідь — розмір і перша
/// сторінка.
pub(crate) fn output(filter: &mc_proto::opsbox_capnp::filter::Client) -> Found<ViewFile, Probe> {
    let (pipeline, promise) = filter.output_request().ask_with();
    let object = ViewFile { client: pipeline.get_file() };
    Found {
        object,
        reply: Box::pin(async move {
            let reply = promise.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), read_probe)
        }),
    }
}

impl ViewFile {
    /// `count` байтів від `offset` (`count` = 0 — до кінця) потоком у
    /// приймач (SC-9.2).
    pub fn read(&self, offset: u64, count: u64) -> impl Future<Output = VfsResult<Vec<u8>>> + 'static + use<> {
        let collected = Rc::new(RefCell::new(Vec::new()));
        let sink: byte_sink::Client = capnp_rpc::new_client(Collect(collected.clone()));
        let mut request = self.client.read_request();
        request.get().set_offset(offset);
        request.get().set_count(count);
        request.get().set_sink(sink);
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))?;
            Ok(std::mem::take(&mut *collected.borrow_mut()))
        }
    }

    /// Зсув початку рядка `line` (з одиниці).
    pub fn line_offset(&self, line: u64) -> impl Future<Output = VfsResult<u64>> + 'static + use<> {
        let mut request = self.client.line_offset_request();
        request.get().set_line(line);
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |count| Ok(count.get_value()))
        }
    }

    /// Номер рядка (з нуля), у якому лежить `offset`.
    pub fn line_of(&self, offset: u64) -> impl Future<Output = VfsResult<u64>> + 'static + use<> {
        let mut request = self.client.line_of_request();
        request.get().set_offset(offset);
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |count| Ok(count.get_value()))
        }
    }

    /// Рядків у файлі, як у Zed (FO-11.1): Opsbox рахує на хості читанням
    /// файла, тож це робота (`long`, DR-349), а не очікування.
    pub fn lines(&self) -> impl Future<Output = VfsResult<u64>> + 'static + use<> {
        let sent = self.client.lines_request().long();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |count| Ok(count.get_value()))
        }
    }

    /// Перше читання вікна навколо `pos` (FO-11.5): на нього чекає перший
    /// кадр, тож це `ask`.
    pub fn window(&self, pos: u64, after: u32) -> impl Future<Output = VfsResult<FileWindow>> + 'static + use<> {
        let mut request = self.client.window_request();
        request.get().set_pos(pos);
        request.get().set_after(after);
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |w| {
                Ok(FileWindow {
                    start: w.get_start(),
                    end: w.get_end(),
                    data: w.get_data()?.to_vec(),
                    cut: w.get_cut(),
                    utf8: w.get_utf8(),
                    chars: w.get_chars(),
                    bytes: w.get_bytes(),
                })
            })
        }
    }

    /// Пошук у файлі по рядках без `\r`, сторінкою `codepage` (порожня —
    /// UTF-8; FO-3.4). Кинутий future зупиняє пошук в Opsbox.
    pub fn search(&self, pattern: &str, options: &SearchOptions, from: u64, to: u64, codepage: &str) -> impl Future<Output = VfsResult<Option<std::ops::Range<u64>>>> + 'static + use<> {
        let mut request = self.client.search_request();
        request.get().set_pattern(pattern);
        request.get().set_codepage(codepage);
        {
            let mut out = request.get().init_options();
            out.set_kind(options.kind as u8);
            let mut checks = out.init_checks(options.checks.len() as u32);
            for (index, check) in options.checks.iter().enumerate() {
                checks.set(index as u32, *check);
            }
        }
        request.get().set_from(from);
        request.get().set_to(to);
        let sent = request.long();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |found| Ok(found.get_found().then(|| found.get_start()..found.get_end())))
        }
    }

    /// Поточний розмір і перша сторінка: файл, що виріс на місці, — з новим
    /// розміром.
    pub fn probe(&self) -> impl Future<Output = VfsResult<Probe>> + 'static + use<> {
        let sent = self.client.probe_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), read_probe)
        }
    }
}
