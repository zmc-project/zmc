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

use mc_markdown::{Answer, At, Outline, Scan};
use mc_vfs::viewtext::{LineIndex, ReadAt, Scans, window_of};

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

/// Скільки читати за раз.
const CHUNK: usize = 1 << 20;

/// Файл переглядача на цьому хості: відкрите читання (чи знімок буфера),
/// тотожність у мить знаходження й індекс рядків.
struct Here {
    data: Data,
    index: Mutex<LineIndex>,
    scans: Mutex<Scans>,
    /// Частини документа Markdown і стан файла, з якого їх пораховано.
    outline: Mutex<Option<(Seen, Arc<Outline>)>>,
}

/// Скільки разів прочитати наново файл, який переписують саме зараз.
const REREADS: usize = 5;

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
    /// у файлі, яким він був би після запису. Сторінку знімок знає сам —
    /// сторінку документа (`utf8`, FO-2.3).
    Bytes { bytes: Vec<u8>, utf8: bool },
}

/// Розмір і час зміни, які бачить переглядач.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Seen {
    size: u64,
    mtime: i64,
    mtime_nsec: u32,
}

impl Here {
    fn read_at(&self, offset: u64, count: usize) -> VfsResult<Vec<u8>> {
        match &self.data {
            Data::File { window, .. } => mc_vfs::block_on(window.read_at(offset, count)),
            Data::Bytes { bytes, .. } => {
                let start = (offset as usize).min(bytes.len());
                Ok(bytes[start..(start + count).min(bytes.len())].to_vec())
            }
        }
    }

    /// Поточні дані файла або `changed`, якщо шлях називає вже інший файл
    /// (PT-2.34). Знімок не міняється.
    async fn check(&self) -> VfsResult<Seen> {
        match &self.data {
            Data::Bytes { bytes, .. } => Ok(Seen { size: bytes.len() as u64, mtime: 0, mtime_nsec: 0 }),
            Data::File { path, ident, .. } => {
                let meta = mc_vfs::metadata(path, true).await?;
                if ident.is_some() && crate::node::identity(path, &meta).await != *ident {
                    return Err(VfsError::Changed(format!("{} is another file now", path.display())));
                }
                Ok(Seen { size: meta.size, mtime: meta.mtime, mtime_nsec: meta.mtime_nsec })
            }
        }
    }

    /// Звірка тотожності, а тоді `work` над розміром файла.
    /// Рахунок рядків над індексом файла (FO-2.6): на копії індексу, без
    /// lock на час читання, — пораховані місця дописуються після; Pult кинув
    /// запит (закрито екран) — читання стає між шматками (R-85).
    fn counted<T>(&self, cancel: &AtomicBool, work: impl FnOnce(&mut LineIndex, &ReadAt, u64) -> VfsResult<T>) -> VfsResult<T> {
        self.checked(|file, size| {
            let broken = || VfsError::Io("the line index is broken".into());
            let mut local = file.index.lock().map_err(|_| broken())?.clone();
            let read_at = |offset, count| if cancel.load(Ordering::Relaxed) { Err(VfsError::Cancelled) } else { file.read_at(offset, count) };
            let result = work(&mut local, &read_at, size);
            file.index.lock().map_err(|_| broken())?.merge(local, size);
            result
        })
    }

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
        if let Data::Bytes { bytes, .. } = &self.data {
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
        let utf8 = match &self.data {
            Data::Bytes { utf8, .. } => Some(*utf8),
            Data::File { .. } => None,
        };
        window_of(&|offset, count| self.read_at(offset, count), size, pos, after, utf8, &self.index, &self.scans)
    }

    /// Частини документа Markdown навколо місця (MR-4.3, MR-4.4). Частини й
    /// версія — з одного тексту: файл змінився, поки читався, — ще раз.
    fn markdown(&self, cancel: &AtomicBool, at: &At, before: u64, after: u64, known: u64) -> VfsResult<Answer> {
        let read = |from: u64, to: u64| {
            let mut out = Vec::with_capacity((to - from) as usize);
            while from + (out.len() as u64) < to {
                if cancel.load(Ordering::Relaxed) {
                    return Err(VfsError::Cancelled);
                }
                let offset = from + out.len() as u64;
                let chunk = self.read_at(offset, (to - offset).min(CHUNK as u64) as usize)?;
                if chunk.is_empty() {
                    break;
                }
                out.extend_from_slice(&chunk);
            }
            Ok(out)
        };
        let mut seen = mc_vfs::block_on(self.check())?;
        for _ in 0..REREADS {
            let broken = || VfsError::Io("the outline is broken".into());
            let known_outline = self.outline.lock().map_err(|_| broken())?.as_ref().filter(|(of, _)| *of == seen).map(|(_, outline)| outline.clone());
            let outline = match known_outline {
                Some(outline) => outline,
                None => {
                    let mut scan = Scan::default();
                    let mut from = 0;
                    while from < seen.size {
                        let chunk = read(from, seen.size.min(from + CHUNK as u64))?;
                        if chunk.is_empty() {
                            break;
                        }
                        scan.feed(&chunk);
                        from += chunk.len() as u64;
                    }
                    let Some(outline) = scan.finish().map(Arc::new) else { return Ok(Answer::Plain) };
                    *self.outline.lock().map_err(|_| broken())? = Some((seen, outline.clone()));
                    outline
                }
            };
            let answer = outline.parts(read, at, before, after, known)?;
            let now = mc_vfs::block_on(self.check())?;
            if now == seen {
                return Ok(answer);
            }
            seen = now;
        }
        Err(VfsError::Io("the file is being written".into()))
    }

    fn probe(&self) -> VfsResult<Probe> {
        let meta = mc_vfs::block_on(self.check())?;
        if let Ok(mut index) = self.index.lock() {
            index.fit(meta.size);
        }
        probe_with(&|offset, count| self.read_at(offset, count), meta.size, meta.mtime)
    }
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
pub fn open_snapshot(bytes: Vec<u8>, utf8: bool) -> VfsResult<(Rc<ViewFileImpl>, Probe)> {
    let here = Here { data: Data::Bytes { bytes, utf8 }, index: Mutex::default(), scans: Mutex::default(), outline: Mutex::default() };
    let size = match &here.data {
        Data::Bytes { bytes, .. } => bytes.len() as u64,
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
            Ok::<_, VfsError>((meta, Here { data: Data::File { _hold: mc_vfs::hold(&path), path, window, ident }, index: Mutex::default(), scans: Mutex::default(), outline: Mutex::default() }))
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

impl ViewFileImpl {
    /// Вивід команди Filtered view — до кінця команди (R-66); інший файл
    /// уже весь.
    async fn whole(&self) {
        let drained = self.filter.as_ref().and_then(Weak::upgrade).map(|core| core.drained());
        if let Some(drained) = drained {
            drained.await;
        }
    }

    /// Межа пошуку вперед: Pult передає розмір, який бачить, а у виводі
    /// фільтра це лише записане — «до кінця виводу» (R-66).
    async fn search_to(&self, to: u64) -> u64 {
        let Some(core) = self.filter.as_ref().and_then(Weak::upgrade) else { return to };
        if to < core.size() {
            return to;
        }
        core.drained().await;
        u64::MAX
    }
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
        self.whole().await;
        let offset = match &self.source {
            Source::Here(file) => {
                let cancel = Arc::new(AtomicBool::new(false));
                let _guard = CancelOnDrop(cancel.clone());
                here(file, move |file| file.counted(&cancel, |index, read_at, size| index.line_offset(read_at, size, line)))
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
                let cancel = Arc::new(AtomicBool::new(false));
                let _guard = CancelOnDrop(cancel.clone());
                here(file, move |file| file.counted(&cancel, |index, read_at, size| index.line_of(read_at, size, offset)))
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
        let from = params.get_from();
        let to = if search_options.backwards() { params.get_to() } else { self.search_to(params.get_to()).await };
        let codepage = convert::text(params.get_codepage()?)?;
        let found = match &self.source {
            Source::Here(file) => {
                let cancel = Arc::new(AtomicBool::new(false));
                // Pult кинув запит (Abort) — capnp-rpc кидає цей future, а з
                // ним і прапорець піднімається.
                let _guard = CancelOnDrop(cancel.clone());
                here(file, move |file| {
                    let re = mc_textfile::search::build(&pattern, &search_options).map_err(VfsError::Io)?;
                    let charset = mc_textfile::Charset::named(&codepage).map_err(VfsError::Io)?;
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
        self.whole().await;
        let lines = match &self.source {
            Source::Here(file) => {
                let cancel = Arc::new(AtomicBool::new(false));
                let _guard = CancelOnDrop(cancel.clone());
                here(file, move |file| file.counted(&cancel, |index, read_at, size| index.lines(read_at, size)))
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

    async fn markdown(self: capnp::capability::Rc<Self>, params: view_file::MarkdownParams, mut results: view_file::MarkdownResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let at = mc_session::read_markdown_at(params.get_at()?)?;
        let (before, after, known) = (params.get_before(), params.get_after(), params.get_known());
        let answer = match &self.source {
            Source::Here(file) => {
                let cancel = Arc::new(AtomicBool::new(false));
                let _guard = CancelOnDrop(cancel.clone());
                here(file, move |file| file.markdown(&cancel, &at, before.into(), after.into(), known)).await
            }
            Source::Host(view) => view.markdown(at, before, after, known).await,
        };
        put(results.get().init_result(), answer, |out, answer| mc_session::write_markdown(out, &answer));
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
