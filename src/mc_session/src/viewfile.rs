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
use std::rc::Rc;

use mc_proto::convert;
use mc_markdown::{Answer, At, Parts};
use mc_proto::opsbox_capnp::{byte_sink, markdown_at, markdown_parts, probe, view_file};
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

/// Місце документа Markdown із протоколу.
pub fn read_markdown_at(at: markdown_at::Reader) -> capnp::Result<At> {
    Ok(match at.which()? {
        markdown_at::Line(line) => At::Line(line),
        markdown_at::Offset(offset) => At::Offset(offset),
        markdown_at::Heading(slug) => At::Heading(convert::text(slug?)?),
        markdown_at::Footnote(label) => At::Footnote(convert::text(label?)?),
    })
}

pub fn write_markdown(mut out: markdown_parts::Builder, answer: &Answer) {
    let parts = match answer {
        Answer::Plain => return out.set_plain(true),
        Answer::NoSuchPlace => return out.set_absent(true),
        Answer::Parts(parts) => parts,
    };
    out.set_version(parts.version);
    out.set_size(parts.size);
    out.set_lines(parts.lines);
    out.set_line(parts.line);
    out.set_first_line(parts.first_line);
    out.set_offset(parts.offset);
    out.set_definitions(&parts.definitions);
    let mut text = out.init_text(parts.text.len() as u32);
    for (index, part) in parts.text.iter().enumerate() {
        text.set(index as u32, part);
    }
}

fn read_markdown(parts: markdown_parts::Reader) -> capnp::Result<Answer> {
    if parts.get_plain() {
        return Ok(Answer::Plain);
    }
    if parts.get_absent() {
        return Ok(Answer::NoSuchPlace);
    }
    let text = parts.get_text()?.iter().map(|part| convert::text(part?)).collect::<capnp::Result<_>>()?;
    Ok(Answer::Parts(Parts {
        version: parts.get_version(),
        size: parts.get_size(),
        lines: parts.get_lines(),
        line: parts.get_line(),
        first_line: parts.get_first_line(),
        offset: parts.get_offset(),
        text,
        definitions: convert::text(parts.get_definitions()?)?,
    }))
}

impl Viewer {
    /// Знайти файл для перегляду (PT-6.23): файл — одразу, відповідь —
    /// розмір і перша сторінка. Не звичайний файл — `Unsupported`
    /// (`mcview_load`).
    pub fn open(&self, path: &VfsPath) -> Found<ViewFile, Probe> {
        let mut request = self.client.open_request();
        convert::write_path(request.get().init_path(), path);
        let (pipeline, reply) = request.ask_with(|reply| {
            let reply = reply.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), read_probe)
        });
        Found { object: ViewFile { client: pipeline.get_file() }, reply }
    }
}

/// Вивід команди фільтрованого перегляду (`Filter.output`, PT-6.25): файл —
/// одразу, конвеєром на об'єкті команди; відповідь — розмір і перша
/// сторінка.
pub(crate) fn output(filter: &mc_proto::opsbox_capnp::filter::Client) -> Found<ViewFile, Probe> {
    let (pipeline, reply) = filter.output_request().ask_with(|reply| {
        let reply = reply.map_err(rpc)?;
        take(reply.get().and_then(|r| r.get_result()), read_probe)
    });
    Found { object: ViewFile { client: pipeline.get_file() }, reply }
}



impl ViewFile {
    /// `count` байтів від `offset` (`count` = 0 — до кінця) потоком у
    /// приймач (SC-9.2): людина чекає їх (копіювання виділення, перехід).
    pub fn read(&self, offset: u64, count: u64) -> crate::Reply<VfsResult<Vec<u8>>> {
        self.read_as(offset, count, false)
    }

    /// `read` у фоні — ріст вікна із запасом (FO-2.5): це робота (`long`,
    /// DR-349), а не очікування, і блоку очікування не дає (R-69).
    pub fn read_ahead(&self, offset: u64, count: u64) -> crate::Reply<VfsResult<Vec<u8>>> {
        self.read_as(offset, count, true)
    }

    fn read_as(&self, offset: u64, count: u64, long: bool) -> crate::Reply<VfsResult<Vec<u8>>> {
        let collected = Rc::new(RefCell::new(Vec::new()));
        let sink: byte_sink::Client = capnp_rpc::new_client(Collect(collected.clone()));
        let mut request = self.client.read_request();
        request.get().set_offset(offset);
        request.get().set_count(count);
        request.get().set_sink(sink);
        let read = move |reply: crate::asked::Answer<mc_proto::opsbox_capnp::view_file::read_results::Owned>| {
            let reply = reply.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))?;
            Ok(std::mem::take(&mut *collected.borrow_mut()))
        };
        if long { request.long(read) } else { request.ask(read) }
    }

    /// Зсув початку рядка `line` (з одиниці).
    pub fn line_offset(&self, line: u64) -> crate::Reply<VfsResult<u64>> {
        let mut request = self.client.line_offset_request();
        request.get().set_line(line);
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |count| Ok(count.get_value()))
        })
    }

    /// Номер рядка (з нуля), у якому лежить `offset`.
    pub fn line_of(&self, offset: u64) -> crate::Reply<VfsResult<u64>> {
        let mut request = self.client.line_of_request();
        request.get().set_offset(offset);
        // Довгий за задумом (FO-2.6, R-123): Opsbox читає файл до зміщення,
        // і блок очікування над переглядом від нього не з'являється.
        request.long(move |reply| {
            let reply = reply.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |count| Ok(count.get_value()))
        })
    }

    /// Рядків у файлі, як у Zed (FO-11.1): Opsbox рахує на хості читанням
    /// файла, тож це робота (`long`, DR-349), а не очікування.
    pub fn lines(&self) -> crate::Reply<VfsResult<u64>> {
        self.client.lines_request().long(move |reply| {
            let reply = reply.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |count| Ok(count.get_value()))
        })
    }

    /// Перше читання вікна навколо `pos` (FO-11.5): на нього чекає перший
    /// кадр, тож це `ask`.
    pub fn window(&self, pos: u64, after: u32) -> crate::Reply<VfsResult<FileWindow>> {
        let mut request = self.client.window_request();
        request.get().set_pos(pos);
        request.get().set_after(after);
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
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
        })
    }

    /// Частини документа Markdown навколо місця (MR-4.4): `before` і `after`
    /// — байти в кожен бік, `known` — версія тексту, що вже є. `ahead` —
    /// запас для гортання: його ніхто не чекає (`long`, DR-349).
    pub fn markdown(&self, at: &At, before: u32, after: u32, known: u64, ahead: bool) -> crate::Reply<VfsResult<Answer>> {
        let mut request = self.client.markdown_request();
        let mut params = request.get();
        params.set_before(before);
        params.set_after(after);
        params.set_known(known);
        let mut out = params.init_at();
        match at {
            At::Line(line) => out.set_line(*line),
            At::Offset(offset) => out.set_offset(*offset),
            At::Heading(slug) => out.set_heading(slug),
            At::Footnote(label) => out.set_footnote(label),
        }
        let read = move |reply: crate::asked::Answer<mc_proto::opsbox_capnp::view_file::markdown_results::Owned>| {
            let reply = reply.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), read_markdown)
        };
        if ahead { request.long(read) } else { request.ask(read) }
    }

    /// Пошук у файлі по рядках без `\r`, сторінкою `codepage` (порожня —
    /// UTF-8; FO-3.4). Кинутий future зупиняє пошук в Opsbox.
    pub fn search(&self, pattern: &str, options: &SearchOptions, from: u64, to: u64, codepage: &str) -> crate::Reply<VfsResult<Option<std::ops::Range<u64>>>> {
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
        request.long(move |reply| {
            let reply = reply.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |found| Ok(found.get_found().then(|| found.get_start()..found.get_end())))
        })
    }

    /// Поточний розмір і перша сторінка: файл, що виріс на місці, — з новим
    /// розміром.
    pub fn probe(&self) -> crate::Reply<VfsResult<Probe>> {
        self.client.probe_request().ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), read_probe)
        })
    }
}
