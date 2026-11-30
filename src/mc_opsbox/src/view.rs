//! Файл переглядача — об'єкт `ViewFile` (bigjob opsbox-protocol PT-6.23,
//! PT-12.18, R-134): `Viewer.open` знаходить файл, а сторінки, далекі
//! переходи й пошук ідуть на знайденому. Об'єкт тримає файл відкритим (для
//! `sftp://` — на сервері, для архіву — вікно в архіві), а для `ops://` —
//! `ViewFile` хоста, відкритий один раз, і переказує йому виклики. Індекс
//! рядків живе разом із файлом: пораховане лишається, і наступний перехід
//! рахує від найближчого відомого місця, а не від нуля. Кожен виклик спершу
//! звіряє тотожність (PT-2.34): файл, підмінений іншим, — `changed`; файл,
//! що виріс на місці, — той самий.

use std::rc::{Rc, Weak};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use mc_proto::convert;
use mc_proto::opsbox_capnp::{byte_sink, view_file};
use mc_textfile::search::SearchOptions;
use mc_vfs::{VfsError, VfsPath, VfsResult};

use crate::filter::FilterCore;
use crate::vfs_calls::{blocking, put};

/// Позиційне читання файла переглядача; помилка читання — помилка, а не
/// кінець файла (OP-2.3).
type ReadAt<'a> = dyn Fn(u64, usize) -> VfsResult<Vec<u8>> + 'a;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    pub size: u64,
    pub head: Vec<u8>,
    pub whole: bool,
    pub mtime: i64,
    /// Файла нема чи пункт без імені (`Probe.missing` у схемі).
    pub missing: bool,
}

impl Probe {
    /// Показ пункту, за яким файла нема: новий файл чи пункт без імені.
    pub fn missing() -> Self {
        Self { size: 0, head: Vec::new(), whole: false, mtime: 0, missing: true }
    }
}

/// Початок файла розміром `size`: перша сторінка, а для файла без розміру
/// (`/proc`) — уміст цілком, до межі.
fn probe_with(read_at: &ReadAt, size: u64, mtime: i64) -> VfsResult<Probe> {
    if size == 0 {
        let mut head = Vec::new();
        loop {
            let chunk = read_at(head.len() as u64, mc_viewer::PAGE as usize)?;
            if chunk.is_empty() || head.len() as u64 >= mc_viewer::SIZELESS_LIMIT {
                break;
            }
            head.extend_from_slice(&chunk);
        }
        head.truncate(mc_viewer::SIZELESS_LIMIT as usize);
        return Ok(Probe { size: head.len() as u64, head, whole: true, mtime, missing: false });
    }
    let head = read_at(0, mc_viewer::PAGE.min(size) as usize)?;
    Ok(Probe { size, head, whole: false, mtime, missing: false })
}

/// Скільки читати за раз, рахуючи рядки.
const CHUNK: usize = 1 << 20;

/// Індекс рядків файла переглядача: відомі місця — зсув і скільки
/// переводів рядка до нього. Перехід рахує від найближчого відомого місця,
/// а пораховане по дорозі лишається для наступних. Файл, що виріс на
/// місці, індексу не псує; що вкоротився — місця за кінцем геть.
#[derive(Default)]
pub struct LineIndex {
    /// (зсув, переводів рядка до нього), за зсувом; (0, 0) — завжди.
    marks: Vec<(u64, u64)>,
}

impl LineIndex {
    fn note(&mut self, offset: u64, lines: u64) {
        if offset == 0 {
            return;
        }
        match self.marks.binary_search_by_key(&offset, |(at, _)| *at) {
            Ok(_) => {}
            Err(index) => self.marks.insert(index, (offset, lines)),
        }
    }

    /// Файл тепер `size` байтів: місця за кінцем — геть.
    pub fn fit(&mut self, size: u64) {
        self.marks.retain(|(at, _)| *at <= size);
    }

    /// Номер рядка (з нуля), у якому лежить `offset`: переводи рядка до
    /// нього, від найближчого відомого місця — вперед чи назад.
    pub fn line_of(&mut self, read_at: &ReadAt, size: u64, offset: u64) -> VfsResult<u64> {
        let end = offset.min(size);
        let after = self.marks.partition_point(|(at, _)| *at <= end);
        let below = after.checked_sub(1).map_or((0, 0), |index| self.marks[index]);
        if below.0 == end {
            return Ok(below.1);
        }
        let above = self.marks.get(after).copied();
        if let Some((top, top_lines)) = above
            && top - end < end - below.0
        {
            // Назад від відомого місця за `end`.
            let mut at = top;
            let mut lines = top_lines;
            while at > end {
                let from = at.saturating_sub(CHUNK as u64).max(end);
                let want = (at - from) as usize;
                // Байт за шматком — щоб знати, чи `\r` у кінці стоїть перед `\n`.
                let mut chunk = read_at(from, want + usize::from(at < size))?;
                if chunk.len() < want {
                    return Err(VfsError::Changed("the file has become shorter".into()));
                }
                let next = chunk.get(want).copied();
                chunk.truncate(want);
                lines = lines.saturating_sub(breaks(&chunk, next));
                at = from;
                self.note(at, lines);
            }
            return Ok(lines);
        }
        let (mut at, mut lines) = below;
        while at < end {
            let want = ((end - at) as usize).min(CHUNK);
            let mut chunk = read_at(at, want + 1)?;
            if chunk.is_empty() {
                break;
            }
            let next = chunk.get(want).copied();
            chunk.truncate(want);
            lines += breaks(&chunk, next);
            at += chunk.len() as u64;
            self.note(at, lines);
        }
        Ok(lines)
    }

    /// Рядків у файлі, як у Zed: переносів плюс один (FO-11.1).
    pub fn lines(&mut self, read_at: &ReadAt, size: u64) -> VfsResult<u64> {
        Ok(self.line_of(read_at, size, size)? + 1)
    }

    /// Зсув початку рядка `line` (з одиниці): від найдальшого відомого місця
    /// перед ним. Файл скінчився раніше — його кінець.
    pub fn line_offset(&mut self, read_at: &ReadAt, size: u64, line: u64) -> VfsResult<u64> {
        let wanted = line.saturating_sub(1);
        if wanted == 0 {
            return Ok(0);
        }
        // Останнє місце, до якого переводів менше, ніж треба: шуканий
        // перевід — за ним.
        let before = self.marks.partition_point(|(_, lines)| *lines < wanted);
        let (mut at, lines) = before.checked_sub(1).map_or((0, 0), |index| self.marks[index]);
        let mut remaining = wanted - lines;
        while at < size {
            let mut chunk = read_at(at, CHUNK + 1)?;
            if chunk.is_empty() {
                break;
            }
            let next = (chunk.len() > CHUNK).then(|| chunk[CHUNK]);
            chunk.truncate(CHUNK);
            if let Some(index) = line_start_in(&chunk, next, &mut remaining) {
                let start = at + index as u64;
                self.note(start, wanted);
                return Ok(start);
            }
            at += chunk.len() as u64;
            self.note(at, wanted - remaining);
        }
        Ok(at.min(size))
    }
}

/// Переносів у шматку (FO-3.3): `\n`, `\r\n` і самотній `\r`, як у `decode`.
/// `next` — байт за шматком: `\r` у кінці перед `\n` наступного шматка —
/// не перенос, його рахує той `\n`.
fn breaks(chunk: &[u8], next: Option<u8>) -> u64 {
    let after = |i: usize| chunk.get(i + 1).copied().or(next);
    chunk.iter().enumerate().filter(|(i, b)| **b == b'\n' || **b == b'\r' && after(*i) != Some(b'\n')).count() as u64
}

/// Початок рядка після `remaining`-го переносу в шматку (FO-3.3); не
/// знайдено — `remaining` зменшено на переноси шматка.
fn line_start_in(chunk: &[u8], next: Option<u8>, remaining: &mut u64) -> Option<usize> {
    let after = |i: usize| chunk.get(i + 1).copied().or(next);
    for (i, b) in chunk.iter().enumerate() {
        let is_break = *b == b'\n' || *b == b'\r' && after(i) != Some(b'\n');
        if is_break {
            *remaining -= 1;
            if *remaining == 0 {
                return Some(i + 1);
            }
        }
    }
    None
}

/// Вікно не тягнеться далі назад, ніж на стільки, якщо початок рядка
/// ближче (FO-2.4).
const WINDOW_BACK: u64 = 64 << 10;
/// Рядок, початок якого далі, ріжеться посередині (FO-2.2).
const CUT_LIMIT: u64 = 256 << 10;

/// Пройдені довгі рядки: межі шматків від початку рядка (FO-11.5).
#[derive(Default)]
struct Scans(Vec<(u64, mc_textfile::chunk::LineScan)>);

impl Scans {
    /// Прохід рядка від `line_start` щонайменше до `upto`: від уже
    /// пройденого, якщо він є.
    fn scan(&mut self, read_at: &ReadAt, line_start: u64, upto: u64) -> VfsResult<mc_textfile::chunk::LineScan> {
        let index = match self.0.iter().position(|(start, _)| *start == line_start) {
            Some(index) => index,
            None => {
                if self.0.len() >= 4 {
                    self.0.remove(0);
                }
                self.0.push((line_start, mc_textfile::chunk::LineScan::new()));
                self.0.len() - 1
            }
        };
        let scan = &mut self.0[index].1;
        while line_start + scan.len < upto {
            let want = ((upto - line_start - scan.len) as usize).min(CHUNK);
            let chunk = read_at(line_start + scan.len, want)?;
            if chunk.is_empty() {
                break;
            }
            scan.feed(&chunk);
        }
        Ok(scan.clone())
    }
}

/// Файл переглядача на цьому хості: відкрите читання (чи знімок буфера),
/// тотожність у мить знаходження й індекс рядків.
struct Here {
    data: Data,
    index: Mutex<LineIndex>,
    scans: Mutex<Scans>,
}

/// Звідки байти файла переглядача. Один на відкритий перегляд, у `Arc`:
/// різниця розмірів варіантів нічого не важить.
#[allow(clippy::large_enum_variant)]
enum Data {
    /// Файл на диску, архіві чи сервері.
    File {
        path: VfsPath,
        window: mc_vfs::Window,
        ident: Option<(u64, u64)>,
        /// Архів чи сервер під файлом — утримані, поки файл відкритий
        /// (PT-6.22, «Free VFSs now»).
        _hold: mc_vfs::Hold,
    },
    /// Знімок тексту буфера в таборі (SPEC instant-open FO-2.7, FO-11.2):
    /// у кодуванні й з переносами документа, тож зміщення в ньому — зміщення
    /// у файлі, яким він був би після запису.
    Bytes(Vec<u8>),
}

/// Розмір і час зміни, які бачить переглядач.
struct Seen {
    size: u64,
    mtime: i64,
}

impl Here {
    fn read_at(&self, offset: u64, count: usize) -> VfsResult<Vec<u8>> {
        match &self.data {
            Data::File { window, .. } => mc_vfs::block_on(window.read_at(offset, count)),
            Data::Bytes(bytes) => {
                let start = (offset as usize).min(bytes.len());
                Ok(bytes[start..(start + count).min(bytes.len())].to_vec())
            }
        }
    }

    /// Поточні дані файла або `changed`, якщо шлях називає вже інший файл
    /// (PT-2.34). Знімок не міняється.
    async fn check(&self) -> VfsResult<Seen> {
        match &self.data {
            Data::Bytes(bytes) => Ok(Seen { size: bytes.len() as u64, mtime: 0 }),
            Data::File { path, ident, .. } => {
                let meta = mc_vfs::metadata(path, true).await?;
                if ident.is_some() && crate::node::identity(path, &meta).await != *ident {
                    return Err(VfsError::Changed(format!("{} is another file now", path.display())));
                }
                Ok(Seen { size: meta.size, mtime: meta.mtime })
            }
        }
    }

    /// Звірка тотожності, а тоді `work` над розміром файла.
    fn checked<T>(&self, work: impl FnOnce(&Self, u64) -> VfsResult<T>) -> VfsResult<T> {
        let meta = mc_vfs::block_on(self.check())?;
        if let Ok(mut index) = self.index.lock() {
            index.fit(meta.size);
        }
        work(self, meta.size)
    }

    /// `count` байтів від `offset` (0 — до кінця). Звірка йде разом із
    /// читанням (для сервера — два обіги разом, а не поспіль); прочитане з
    /// іншого файла не віддається.
    fn read(&self, offset: u64, count: u64) -> VfsResult<Vec<u8>> {
        if let Data::Bytes(bytes) = &self.data {
            let start = (offset as usize).min(bytes.len());
            let end = if count == 0 { bytes.len() } else { (start + count as usize).min(bytes.len()) };
            return Ok(bytes[start..end].to_vec());
        }
        let Data::File { window, .. } = &self.data else { return Ok(Vec::new()) };
        let read = async {
            let mut out = Vec::new();
            let want = if count == 0 { u64::MAX } else { count };
            while (out.len() as u64) < want {
                let piece = (want - out.len() as u64).min(CHUNK as u64) as usize;
                let chunk = window.read_at(offset + out.len() as u64, piece).await?;
                let short = chunk.len() < piece;
                out.extend_from_slice(&chunk);
                if short {
                    break;
                }
            }
            Ok::<_, VfsError>(out)
        };
        let (checked, read) = mc_vfs::block_on(async { futures::join!(self.check(), read) });
        checked?;
        read
    }

    /// Перше читання вікна навколо `pos` (FO-2.4, FO-11.5).
    fn window(&self, size: u64, pos: u64, after: u64) -> VfsResult<mc_session::FileWindow> {
        window_with(&|offset, count| self.read_at(offset, count), size, pos, after, &self.index, &self.scans)
    }

    fn probe(&self) -> VfsResult<Probe> {
        let meta = mc_vfs::block_on(self.check())?;
        if let Ok(mut index) = self.index.lock() {
            index.fit(meta.size);
        }
        probe_with(&|offset, count| self.read_at(offset, count), meta.size, meta.mtime)
    }
}

/// Перше читання вікна файла розміром `size` навколо `pos` (FO-2.4, FO-11.5):
/// `start` — початок рядка не далі за 64 КіБ перед `pos` (чи найближчий, до
/// 256 КіБ); а нема — межа шматка довгого рядка. Сторінку такого вікна
/// вирішує префікс рядка й прочитане (FO-2.3): межі-кандидати обох ліків,
/// читання від ранішої. Кінець — на межі знака (FO-2.2).
fn window_with(read_at: &ReadAt, size: u64, pos: u64, after: u64, index: &Mutex<LineIndex>, scans: &Mutex<Scans>) -> VfsResult<mc_session::FileWindow> {
    use mc_textfile::chunk::{ByteCount, chars as chunk_chars, complete_utf8_len};
    let pos = pos.min(size);
    let end = pos.saturating_add(after).min(size);
    let back_from = pos.saturating_sub(CUT_LIMIT);
    // З байтом за `pos`: `\r` перед ним — перенос, лише якщо далі не `\n`.
    let before = read_at(back_from, (pos - back_from) as usize + 1)?;
    let upto = ((pos - back_from) as usize).min(before.len());
    // Початки рядків перед `pos`, у межах прочитаного.
    let mut starts: Vec<u64> = (back_from == 0).then_some(0).into_iter().collect();
    for (i, b) in before[..upto].iter().enumerate() {
        let is_break = *b == b'\n' || *b == b'\r' && before.get(i + 1).is_none_or(|n| *n != b'\n');
        if is_break {
            starts.push(back_from + i as u64 + 1);
        }
    }
    let trimmed = |from: u64, mut data: Vec<u8>| {
        if from + (data.len() as u64) < size {
            data.truncate(complete_utf8_len(&data));
        }
        data
    };
    if !starts.is_empty() {
        let start = starts.iter().copied().find(|s| *s + WINDOW_BACK >= pos).unwrap_or(*starts.last().unwrap_or(&0));
        let data = trimmed(start, read_at(start, (end - start) as usize)?);
        let utf8 = std::str::from_utf8(&data).is_ok();
        return Ok(mc_session::FileWindow { start, end: start + data.len() as u64, data, cut: false, utf8, chars: 0, bytes: 0 });
    }
    // Довгий рядок: його початок — з індексу рядків.
    let line_start = {
        let mut index = index.lock().map_err(|_| VfsError::Io("the line index is broken".into()))?;
        let line = index.line_of(read_at, size, pos)?;
        index.line_offset(read_at, size, line + 1)?
    };
    let scan = scans.lock().map_err(|_| VfsError::Io("the line scans are broken".into()))?.scan(read_at, line_start, pos)?;
    let cut = |count: ByteCount| scan.cut_before(count, pos - line_start).unwrap_or_default();
    let (utf8_cut, single_cut) = (cut(ByteCount::Utf8), cut(ByteCount::SingleByte));
    let from = line_start + utf8_cut.offset.min(single_cut.offset);
    let read = read_at(from, (end - from) as usize)?;
    let read = trimmed(from, read);
    let utf8_at = (line_start + utf8_cut.offset - from) as usize;
    let utf8 = scan.utf8_valid && read.get(utf8_at..).is_some_and(|tail| std::str::from_utf8(tail).is_ok());
    let (count, chosen) = if utf8 { (ByteCount::Utf8, utf8_cut) } else { (ByteCount::SingleByte, single_cut) };
    let mut start = line_start + chosen.offset;
    let mut chars = chosen.chars;
    // Суцільний пропуск: межа шматка далі за 256 КіБ — межа знака (FO-2.2,
    // допустима відмінність FO-7.7).
    if pos - start > CUT_LIMIT {
        let mut at = pos - WINDOW_BACK;
        while count == ByteCount::Utf8 && at < pos && read.get((at - from) as usize).is_some_and(|b| b & 0xC0 == 0x80) {
            at += 1;
        }
        chars += chunk_chars(count, &read[(start - from) as usize..(at - from) as usize]);
        start = at;
    }
    let data = read[(start - from) as usize..].to_vec();
    Ok(mc_session::FileWindow { start, end: start + data.len() as u64, data, cut: start > line_start, utf8, chars, bytes: start - line_start })
}

/// Файл переглядача: тут чи на хості `ops://`.
enum Source {
    Here(Arc<Here>),
    Host(crate::ops_client::HostView),
}

/// Сервер `ViewFile`.
pub struct ViewFileImpl {
    source: Source,
    /// Команда фільтрованого перегляду, чий це вивід (`Filter.output`,
    /// PT-6.25): читання каже їй, докуди писати (R-31).
    filter: Option<Weak<FilterCore>>,
}

/// Знайти файл для перегляду (`Viewer.open`): відкрите читання, тотожність
/// і перша сторінка. Відмовляє не звичайному файлу (`mcview_load`).
pub async fn open(path: VfsPath) -> VfsResult<(Rc<ViewFileImpl>, Probe)> {
    let (source, probe) = open_source(path).await?;
    Ok((Rc::new(ViewFileImpl { source, filter: None }), probe))
}

/// Переглядач над знімком тексту буфера `bytes` (FO-2.7, FO-11.2): `read`,
/// `lineOf`, `lineOffset`, `search`, `lines`, `window` — по знімку.
pub fn open_snapshot(bytes: Vec<u8>) -> VfsResult<(Rc<ViewFileImpl>, Probe)> {
    let here = Here { data: Data::Bytes(bytes), index: Mutex::default(), scans: Mutex::default() };
    let size = match &here.data {
        Data::Bytes(bytes) => bytes.len() as u64,
        Data::File { .. } => 0,
    };
    let probe = probe_with(&|offset, count| here.read_at(offset, count), size, 0)?;
    Ok((Rc::new(ViewFileImpl { source: Source::Here(Arc::new(here)), filter: None }), probe))
}

/// Вивід команди фільтрованого перегляду (`Filter.output`, PT-6.25): файл,
/// що росте на місці; читання з нього пускає команду писати далі.
pub async fn output(core: &Rc<FilterCore>) -> VfsResult<(Rc<ViewFileImpl>, Probe)> {
    let (source, probe) = open_source(VfsPath::Local(core.output().to_path_buf())).await?;
    Ok((Rc::new(ViewFileImpl { source, filter: Some(Rc::downgrade(core)) }), probe))
}

async fn open_source(path: VfsPath) -> VfsResult<(Source, Probe)> {
    if let Some((server, path)) = mc_vfs::on_host(&path) {
        let (view, probe) = crate::ops_client::backend().view(&server, path).await?;
        return Ok((Source::Host(view), probe));
    }
    let (here, probe) = blocking(move || {
        mc_vfs::block_on(async {
            let meta = mc_vfs::metadata(&path, true).await?;
            let window = mc_vfs::Window::open(&path).await?;
            let ident = crate::node::identity(&path, &meta).await;
            Ok::<_, VfsError>((meta, Here { data: Data::File { _hold: mc_vfs::hold(&path), path, window, ident }, index: Mutex::default(), scans: Mutex::default() }))
        })
        .and_then(|(meta, here)| {
            let probe = probe_with(&|offset, count| here.read_at(offset, count), meta.size, meta.mtime)?;
            Ok((here, probe))
        })
    })
    .await?;
    Ok((Source::Here(Arc::new(here)), probe))
}

/// Робота над файлом цього хоста — у пулі потоків.
async fn here<T: Send + 'static>(file: &Arc<Here>, work: impl FnOnce(&Here) -> VfsResult<T> + Send + 'static) -> VfsResult<T> {
    let file = file.clone();
    blocking(move || work(&file)).await
}

fn write_window(mut out: mc_proto::opsbox_capnp::file_window::Builder, window: &mc_session::FileWindow) {
    out.set_start(window.start);
    out.set_end(window.end);
    out.set_data(&window.data);
    out.set_cut(window.cut);
    out.set_utf8(window.utf8);
    out.set_chars(window.chars);
    out.set_bytes(window.bytes);
}

pub fn write_probe(mut out: mc_proto::opsbox_capnp::probe::Builder, probe: &Probe) {
    out.set_size(probe.size);
    out.set_head(&probe.head);
    out.set_whole(probe.whole);
    out.set_mtime(probe.mtime);
    out.set_missing(probe.missing);
}

/// Прочитане — шматками в `sink`, тоді кінець (SC-9.2).
async fn deliver(bytes: Vec<u8>, sink: byte_sink::Client) -> VfsResult<u64> {
    for piece in bytes.chunks(mc_viewer::PAGE as usize) {
        let mut write = sink.write_request();
        write.get().set_chunk(piece);
        // Приймач пішов — читати більше нема кому.
        write.send().await.map_err(|err| VfsError::Protocol(err.to_string()))?;
    }
    sink.end_request().send().promise.await.map_err(|err| VfsError::Protocol(err.to_string()))?;
    Ok(bytes.len() as u64)
}

impl view_file::Server for ViewFileImpl {
    async fn read(self: capnp::capability::Rc<Self>, params: view_file::ReadParams, mut results: view_file::ReadResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (offset, count, sink) = (params.get_offset(), params.get_count(), params.get_sink()?);
        let read = match &self.source {
            Source::Here(file) => {
                // Вивід команди Filtered view пишеться на запит (R-31): `count`
                // 0 — до кінця.
                if let Some(core) = self.filter.as_ref().and_then(Weak::upgrade) {
                    core.want(if count == 0 { u64::MAX } else { offset.saturating_add(count) });
                }
                here(file, move |file| file.read(offset, count)).await
            }
            Source::Host(view) => view.read(offset, count).await,
        };
        let sent = match read {
            Ok(bytes) => deliver(bytes, sink).await,
            Err(err) => Err(err),
        };
        put(results.get().init_result(), sent, |mut out, sent| out.set_value(sent));
        Ok(())
    }

    async fn line_offset(self: capnp::capability::Rc<Self>, params: view_file::LineOffsetParams, mut results: view_file::LineOffsetResults) -> Result<(), capnp::Error> {
        let line = params.get()?.get_line();
        let offset = match &self.source {
            Source::Here(file) => {
                here(file, move |file| {
                    file.checked(|file, size| {
                        let mut index = file.index.lock().map_err(|_| VfsError::Io("the line index is broken".into()))?;
                        index.line_offset(&|offset, count| file.read_at(offset, count), size, line)
                    })
                })
                .await
            }
            Source::Host(view) => view.line_offset(line).await,
        };
        put(results.get().init_result(), offset, |mut out, offset| out.set_value(offset));
        Ok(())
    }

    async fn line_of(self: capnp::capability::Rc<Self>, params: view_file::LineOfParams, mut results: view_file::LineOfResults) -> Result<(), capnp::Error> {
        let offset = params.get()?.get_offset();
        let line = match &self.source {
            Source::Here(file) => {
                here(file, move |file| {
                    file.checked(|file, size| {
                        let mut index = file.index.lock().map_err(|_| VfsError::Io("the line index is broken".into()))?;
                        index.line_of(&|offset, count| file.read_at(offset, count), size, offset)
                    })
                })
                .await
            }
            Source::Host(view) => view.line_of(offset).await,
        };
        put(results.get().init_result(), line, |mut out, line| out.set_value(line));
        Ok(())
    }

    async fn search(self: capnp::capability::Rc<Self>, params: view_file::SearchParams, mut results: view_file::SearchResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let pattern = convert::text(params.get_pattern()?)?;
        let options = params.get_options()?;
        let mut search_options = SearchOptions { kind: options.get_kind() as usize, ..Default::default() };
        for (slot, check) in search_options.checks.iter_mut().zip(options.get_checks()?.iter()) {
            *slot = check;
        }
        let (from, to) = (params.get_from(), params.get_to());
        let codepage = convert::text(params.get_codepage()?)?;
        let found = match &self.source {
            Source::Here(file) => {
                let cancel = Arc::new(AtomicBool::new(false));
                // Pult кинув запит (Abort) — capnp-rpc кидає цей future, а з
                // ним і прапорець піднімається.
                let _guard = CancelOnDrop(cancel.clone());
                here(file, move |file| {
                    let re = mc_textfile::search::build(&pattern, &search_options).map_err(VfsError::Io)?;
                    let charset = mc_textfile::Charset::named(&codepage);
                    file.checked(|file, size| mc_textfile::search::search_file(|offset, count| file.read_at(offset, count), size, &re, &search_options, from, to, &cancel, charset.as_ref()))
                })
                .await
            }
            // Кинутий future кидає й запит на хості.
            Source::Host(view) => view.search(pattern, search_options, from, to, codepage).await,
        };
        put(results.get().init_result(), found, |mut out, found| {
            if let Some(found) = found {
                out.set_start(found.start);
                out.set_end(found.end);
                out.set_found(true);
            }
        });
        Ok(())
    }

    async fn lines(self: capnp::capability::Rc<Self>, _: view_file::LinesParams, mut results: view_file::LinesResults) -> Result<(), capnp::Error> {
        let lines = match &self.source {
            Source::Here(file) => {
                here(file, |file| {
                    file.checked(|file, size| {
                        let mut index = file.index.lock().map_err(|_| VfsError::Io("the line index is broken".into()))?;
                        index.lines(&|offset, count| file.read_at(offset, count), size)
                    })
                })
                .await
            }
            Source::Host(view) => view.lines().await,
        };
        put(results.get().init_result(), lines, |mut out, lines| out.set_value(lines));
        Ok(())
    }

    async fn window(self: capnp::capability::Rc<Self>, params: view_file::WindowParams, mut results: view_file::WindowResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (pos, after) = (params.get_pos(), u64::from(params.get_after()));
        let window = match &self.source {
            Source::Here(file) => here(file, move |file| file.checked(|file, size| file.window(size, pos, after))).await,
            Source::Host(view) => view.window(pos, after as u32).await,
        };
        put(results.get().init_result(), window, |out, window| write_window(out, &window));
        Ok(())
    }

    async fn probe(self: capnp::capability::Rc<Self>, _: view_file::ProbeParams, mut results: view_file::ProbeResults) -> Result<(), capnp::Error> {
        let probe = match &self.source {
            Source::Here(file) => here(file, Here::probe).await,
            Source::Host(view) => view.probe().await,
        };
        put(results.get().init_result(), probe, |out, probe| write_probe(out, &probe));
        Ok(())
    }
}

/// Піднімає прапорець, коли його кинули: запит, який Pult кинув (Abort),
/// зупиняє пошук у пулі потоків.
pub struct CancelOnDrop(pub Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Файл у пам'яті з лічильником прочитаного.
    fn reader<'a>(data: &'a [u8], read: &'a Cell<u64>) -> impl Fn(u64, usize) -> VfsResult<Vec<u8>> + 'a {
        move |offset, count| {
            let start = (offset as usize).min(data.len());
            let end = start.saturating_add(count).min(data.len());
            read.set(read.get() + (end - start) as u64);
            Ok(data[start..end].to_vec())
        }
    }

    fn text(lines: u64) -> Vec<u8> {
        (0..lines).flat_map(|i| format!("line {i}\n").into_bytes()).collect()
    }

    fn line_of_slow(data: &[u8], offset: u64) -> u64 {
        breaks(&data[..offset as usize], data.get(offset as usize).copied())
    }

    /// PT-10.6: `lineOf` далекого зсуву, потім ближчого й дальшого — файл
    /// читається від найближчого відомого місця, а не від нуля.
    #[test]
    fn індекс_рядків_рахує_від_найближчого_відомого() {
        let data = text(1_000_000);
        let size = data.len() as u64;
        let read = Cell::new(0);
        let read_at = reader(&data, &read);
        let mut index = LineIndex::default();
        let far = size / 2;
        assert_eq!(index.line_of(&read_at, size, far).unwrap(), line_of_slow(&data, far));
        // Байт за кожним шматком — щоб знати, чи `\r` у кінці перед `\n`.
        let lookahead = |len: u64| len / CHUNK as u64 + 1;
        assert!(read.get() >= far && read.get() <= far + lookahead(far), "перший раз — від початку");
        // Ближчий, але ближче до далекого, ніж до початку: назад від нього.
        read.set(0);
        let near = far - far / 4;
        assert_eq!(index.line_of(&read_at, size, near).unwrap(), line_of_slow(&data, near));
        assert!(read.get() <= far - near + CHUNK as u64 + lookahead(far - near), "читано {} замість {}", read.get(), far - near);
        // Дальший — від далекого.
        read.set(0);
        let farther = far + far / 2;
        assert_eq!(index.line_of(&read_at, size, farther).unwrap(), line_of_slow(&data, farther));
        assert!(read.get() >= farther - far && read.get() <= farther - far + lookahead(farther - far));
        // Той самий удруге — без читання.
        read.set(0);
        assert_eq!(index.line_of(&read_at, size, farther).unwrap(), line_of_slow(&data, farther));
        assert_eq!(read.get(), 0);
    }

    /// `lineOffset` після `lineOf` — від відомого місця перед рядком.
    #[test]
    fn перехід_до_рядка_від_відомого_місця() {
        let data = text(500_000);
        let size = data.len() as u64;
        let read = Cell::new(0);
        let read_at = reader(&data, &read);
        let mut index = LineIndex::default();
        let start_of = |line: u64| data.split_inclusive(|b| *b == b'\n').take(line as usize - 1).map(|l| l.len() as u64).sum::<u64>();
        assert_eq!(index.line_offset(&read_at, size, 400_000).unwrap(), start_of(400_000));
        let first = read.get();
        read.set(0);
        assert_eq!(index.line_offset(&read_at, size, 400_010).unwrap(), start_of(400_010));
        assert!(read.get() <= CHUNK as u64 + 1 && read.get() < first, "читано {} (уперше {first})", read.get());
        // Рядок 1 — нуль; за кінцем — кінець файла.
        assert_eq!(index.line_offset(&read_at, size, 1).unwrap(), 0);
        assert_eq!(index.line_offset(&read_at, size, 600_000).unwrap(), size);
        // `lineOf` початку рядка — номер рядка з нуля.
        assert_eq!(index.line_of(&read_at, size, start_of(400_010)).unwrap(), 400_009);
    }

    /// Файл вкоротився: місця за кінцем геть, рахунок — правильний.
    #[test]
    fn вкорочений_файл() {
        let data = text(100_000);
        let read = Cell::new(0);
        let mut index = LineIndex::default();
        let size = data.len() as u64;
        index.line_of(&reader(&data, &read), size, size).unwrap();
        let short = &data[..data.len() / 3];
        index.fit(short.len() as u64);
        let at = short.len() as u64 - 10;
        assert_eq!(index.line_of(&reader(short, &read), short.len() as u64, at).unwrap(), line_of_slow(short, at));
    }

    fn window(data: &[u8], pos: u64, after: u64) -> mc_session::FileWindow {
        let read = Cell::new(0);
        let read_at = reader(data, &read);
        window_with(&read_at, data.len() as u64, pos, after, &Mutex::default(), &Mutex::default()).unwrap()
    }

    /// FO-2.4: звичайний текст — від початку рядка не далі за 64 КіБ.
    #[test]
    fn вікно_з_початку_рядка() {
        let data = text(100_000);
        let pos = 500_000;
        let w = window(&data, pos, 1000);
        assert!(!w.cut);
        assert!(w.start + WINDOW_BACK >= pos && w.start <= pos);
        assert!(w.start == 0 || data[w.start as usize - 1] == b'\n');
        assert_eq!(w.end, pos + 1000);
        assert_eq!(&w.data[..], &data[w.start as usize..w.end as usize]);
    }

    /// FO-2.2, FO-2.4: довгий рядок — від межі шматка, з довжиною префікса.
    #[test]
    fn вікно_довгого_рядка_від_межі_шматка() {
        use mc_textfile::chunk::CHUNK;
        let data = format!("head\n{}", "a".repeat(2_000_000)).into_bytes();
        let pos = 1_000_000;
        let w = window(&data, pos, 4096);
        assert!(w.cut && w.utf8);
        let in_line = w.start - 5;
        assert_eq!(in_line % CHUNK as u64, 0);
        assert!(pos - w.start < CHUNK as u64);
        assert_eq!((w.chars, w.bytes), (in_line, in_line));
    }

    /// FO-2.2, FO-2.3: кінець на межі знака — кирилиця лишається UTF-8.
    #[test]
    fn кінець_читання_на_межі_знака() {
        let data = "ж".repeat(1_000_000).into_bytes();
        for after in [4097, 4098] {
            let w = window(&data, 600_000, after);
            assert!(w.utf8, "after {after}");
            assert!(std::str::from_utf8(&w.data).is_ok());
            assert_eq!(w.start % 2, 0);
        }
    }

    /// FO-2.3: префікс чистий, поламаний байт у прочитаному — запасна
    /// сторінка і межа за однобайтовим ліком.
    #[test]
    fn поламаний_байт_у_першому_читанні() {
        use mc_textfile::chunk::{ByteCount, LineScan};
        let mut data = "ж".repeat(500_000).into_bytes();
        data[700_000] = 0xFF;
        let w = window(&data, 699_000, 4096);
        assert!(w.cut && !w.utf8);
        let mut scan = LineScan::new();
        scan.feed(&data[..699_000]);
        assert_eq!(Some(w.start), scan.cut_before(ByteCount::SingleByte, 699_000).map(|c| c.offset));
    }

    #[test]
    fn crlf_і_самотній_cr_у_індексі() {
        let data = b"a\r\nb\rc\nd".to_vec();
        let read = Cell::new(0);
        let read_at = reader(&data, &read);
        let mut index = LineIndex::default();
        let size = data.len() as u64;
        assert_eq!(index.line_of(&read_at, size, 2).unwrap(), 0, "між \\r і \\n");
        assert_eq!(index.line_of(&read_at, size, 3).unwrap(), 1);
        assert_eq!(index.line_of(&read_at, size, 5).unwrap(), 2);
        assert_eq!(index.lines(&read_at, size).unwrap(), 4);
        let mut index = LineIndex::default();
        assert_eq!(index.line_offset(&read_at, size, 3).unwrap(), 5);
        assert_eq!(index.line_offset(&read_at, size, 4).unwrap(), 7);
    }
}
