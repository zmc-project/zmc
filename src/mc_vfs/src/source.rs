//! Джерело (bigjob entities EN-2.1): відкрите читання місця від позиції.
//! Одне на всі маршрути — копіювання, `Files.read`, переглядач, пошук,
//! порівняння, копія для програми. Джерело знає свою розрідженість і
//! володіє тим, від чого залежить: версією архіву (`ArchiveRef`), з'єднанням
//! SFTP, знімком документа.
//!
//! Лише звичайний файл — FIFO чи пристрій дали б потік без кінця
//! (`mcview_load`, `mcviewer.c:365`); перевірка тут і більше ніде. Розділ
//! документа — байти самого документа, скінченні за будовою. Помилка
//! читання — помилка, а не кінець файла (OP-2.3).

use std::sync::Arc;

use crate::open::ArchiveRef;
use crate::{VfsError, VfsPath, VfsResult};

/// Шматок читання з провайдера.
pub(crate) const CHUNK: usize = 1024 * 1024;

/// Як джерело читатиметься (SPEC transitions TS-5.1): маршрут обирається
/// за цим, а не за тим, чи є глядач.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Послідовно від `from` до кінця: копіювання, копія для програми. Член
    /// архіву від нуля — потоком запису tar.
    Stream { from: u64 },
    /// Вікно `len` байтів від `offset` (`len` 0 — до кінця): сторінка
    /// переглядача, `Files.read`, пошук, порівняння. Провайдер знає розмір
    /// вікна з відкриття; член архіву — з розпакованої копії.
    Window { offset: u64, len: u64 },
}

/// Відкрите читання місця.
pub struct Source {
    kind: Kind,
    /// Наступне місце послідовного читання.
    offset: u64,
    /// Кінець вікна; `None` — до кінця файла.
    end: Option<u64>,
    /// Відкрите вікном: хост `ops://` читає рівно запитане.
    windowed: bool,
    /// Джерело розріджене: ціль робить нульові блоки дірками (DR-204).
    sparse: bool,
    /// Прочитане наперед: шматок джерела буває більшим за запитаний.
    ahead: Vec<u8>,
}

enum Kind {
    /// Читання з довільного місця.
    Seekable(Seekable),
    /// Член архіву потоком запису tar, без розпакування в кеш.
    Member { stream: Box<crate::tar::MemberStream>, _work: ArchiveRef },
    /// Шматки, що приходять звідкись (`Files.write`); `None` — кінець уже
    /// прийшов.
    Channel(Option<futures::channel::mpsc::UnboundedReceiver<Piece>>),
}

/// Джерело, що вміє читати з довільного місця.
enum Seekable {
    /// Файл на диску чи розпакований член архіву; член тримає свою версію
    /// архіву «у роботі», поки читання живе.
    File { file: std::fs::File, _work: Option<ArchiveRef> },
    /// Сервер SFTP: один дескриптор на весь час читання.
    Sftp(crate::sftp::Reader),
    /// Хост `ops://`: шматками з його Opsbox; місце — як його бачить хост
    /// (файл чи член архіву, що там лежить, TS-8.1).
    Ops { server: crate::Server, path: VfsPath },
    /// Розділ документа — зі знімка, який бачила людина.
    Markdown { doc: Arc<Vec<u8>>, range: std::ops::Range<usize> },
}

impl Seekable {
    /// `count` байтів від `offset`; коротше — лише на кінці файла.
    async fn read_at(&self, offset: u64, count: usize) -> VfsResult<Vec<u8>> {
        match self {
            Seekable::File { file, .. } => {
                use std::os::unix::fs::FileExt as _;
                let mut buf = vec![0u8; count];
                let mut read = 0;
                while read < count {
                    match file.read_at(&mut buf[read..], offset + read as u64) {
                        Ok(0) => break,
                        Ok(n) => read += n,
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(err) => return Err(err.into()),
                    }
                }
                buf.truncate(read);
                Ok(buf)
            }
            Seekable::Sftp(reader) => reader.read_at(offset, count).await,
            Seekable::Ops { server, path } => crate::ops::backend()?.read_range(server, path, offset, count).await,
            Seekable::Markdown { doc, range } => {
                let start = (range.start + (offset as usize).min(range.len())).min(range.end);
                let end = start.saturating_add(count).min(range.end);
                Ok(doc[start..end].to_vec())
            }
        }
    }
}

/// Шматок каналу і квитанція: її віддають, коли шматок забрано, — так той,
/// хто шле, тримає не більше, ніж ще не забрано.
pub(crate) enum Piece {
    Chunk(Vec<u8>, futures::channel::oneshot::Sender<()>),
    End,
}

/// Передавальний кінець джерела-каналу. Кинутий без `end` — потік обірвано:
/// читання каже `Cancelled`, і ціль не дописується як повна.
pub struct ChunkSender {
    tx: futures::channel::mpsc::UnboundedSender<Piece>,
}

impl ChunkSender {
    /// Шматок у потік. Черга стає одразу, у порядку викликів (виклики RPC
    /// ідуть паралельно); майбутнє завершується, коли шматок забрано.
    /// Помилка — читача вже нема: запис скінчився збоєм.
    pub fn send(&self, chunk: Vec<u8>) -> impl Future<Output = VfsResult<()>> + use<> {
        let (ack, taken) = futures::channel::oneshot::channel();
        let queued = self.tx.unbounded_send(Piece::Chunk(chunk, ack)).is_ok();
        async move {
            if queued && taken.await.is_ok() {
                Ok(())
            } else {
                Err(VfsError::Protocol("the write has stopped".into()))
            }
        }
    }

    /// Кінець потоку: усе надіслано.
    pub fn end(self) {
        let _ = self.tx.unbounded_send(Piece::End);
    }
}

/// Локальний файл на читання, лише звичайний. `O_NONBLOCK` — FIFO не
/// підвісить відкриття (`mcview_load`); вид — з того самого дескриптора.
fn open_regular(path: &std::path::Path) -> VfsResult<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(VfsError::Unsupported);
    }
    Ok(file)
}

impl Source {
    fn new(kind: Kind, offset: u64, sparse: bool) -> Self {
        Self { kind, offset, end: None, windowed: false, sparse, ahead: Vec::new() }
    }

    /// Читання `place` за видом доступу `access` (TS-5.1). Член архіву
    /// потоком від нуля читається потоком запису tar, решта — з розпакованої
    /// копії, що вміє читати з довільного місця; архів, якого нема локально,
    /// і член розпаковуються під передачею `transfer` (OP-2.4). Хто не має
    /// глядача, передає `Transfer::quiet()`.
    pub async fn open(place: &VfsPath, access: Access, transfer: &crate::Transfer) -> VfsResult<Self> {
        let (offset, len) = match access {
            Access::Stream { from } => (from, None),
            Access::Window { offset, len } => (offset, Some(len)),
        };
        // Архів на хості `ops://` читає Opsbox хоста: у табір не тягнеться.
        let on_host = matches!(place, VfsPath::Archive { .. }).then(|| crate::ops::on_host(place)).flatten();
        if let (VfsPath::Archive { file, inner }, Access::Stream { from: 0 }, None) = (place, access, &on_host) {
            let archive = archive_file(file, inner, transfer).await?;
            return Self::member(archive, inner).await;
        }
        let (seekable, sparse) = match on_host {
            Some((server, path)) => (Seekable::Ops { server, path }, false),
            None => Seekable::open(place, offset, transfer).await?,
        };
        let mut source = Self::new(Kind::Seekable(seekable), offset, sparse);
        if let Some(len) = len {
            source.windowed = true;
            source.end = (len > 0).then(|| offset.saturating_add(len));
        }
        Ok(source)
    }

    /// Член архіву від нуля — потоком запису tar, без розпакування в кеш.
    pub(crate) async fn member(archive: ArchiveRef, inner: &str) -> VfsResult<Self> {
        let ordinal = crate::tar::data_ordinal(&archive.index, inner);
        let stream = crate::tar::MemberStream::open(archive.local(), inner, ordinal).await?;
        Ok(Self::new(Kind::Member { stream: Box::new(stream), _work: archive }, 0, false))
    }

    /// Шматки, що приходять звідкись, з місця `offset` (Opsbox хоста приймає
    /// файл з `Files.write`): шматки шле `ChunkSender`. `sparse` — джерело
    /// на тому боці розріджене.
    pub fn channel(offset: u64, sparse: bool) -> (ChunkSender, Self) {
        let (tx, rx) = futures::channel::mpsc::unbounded();
        (ChunkSender { tx }, Self::new(Kind::Channel(Some(rx)), offset, sparse))
    }

    /// Дані в пам'яті як джерело (`write_all`, TS-6).
    pub fn bytes(data: Vec<u8>) -> Self {
        let (sender, source) = Self::channel(0, false);
        if !data.is_empty() {
            let (ack, _) = futures::channel::oneshot::channel();
            let _ = sender.tx.unbounded_send(Piece::Chunk(data, ack));
        }
        sender.end();
        source
    }

    /// Чи джерело розріджене: його нульові блоки ціль пише дірками.
    pub fn sparse(&self) -> bool {
        self.sparse
    }

    /// Звідки читатиметься наступний шматок.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Наступний шматок, не більший за `max`; порожній — кінець.
    pub async fn next(&mut self, max: usize) -> VfsResult<Vec<u8>> {
        let want = match self.end {
            Some(end) => (end.saturating_sub(self.offset)).min(max as u64) as usize,
            None => max,
        };
        if want == 0 {
            return Ok(Vec::new());
        }
        if self.ahead.is_empty() {
            self.ahead = self.read_more(want).await?;
            if self.ahead.is_empty() {
                // Файл скінчився раніше за вікно: далі читати нічого.
                self.end = Some(self.offset);
                return Ok(Vec::new());
            }
        }
        let n = want.min(self.ahead.len());
        let chunk: Vec<u8> = self.ahead.drain(..n).collect();
        self.offset += chunk.len() as u64;
        Ok(chunk)
    }

    /// Наступна порція джерела, не менша за `want`, якщо файл не скінчився.
    async fn read_more(&mut self, want: usize) -> VfsResult<Vec<u8>> {
        match &mut self.kind {
            Kind::Seekable(Seekable::File { file, .. }) => {
                use std::io::Read as _;
                let mut buf = vec![0u8; want];
                let mut read = 0;
                while read < want {
                    match file.read(&mut buf[read..]) {
                        Ok(0) => break,
                        Ok(n) => read += n,
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(err) => return Err(err.into()),
                    }
                }
                buf.truncate(read);
                Ok(buf)
            }
            Kind::Seekable(Seekable::Sftp(reader)) => reader.read(want).await,
            // Потік — шматками не менше `CHUNK`; вікно (сторінка переглядача) —
            // рівно запитане (codeReview261012 R-12).
            Kind::Seekable(Seekable::Ops { server, path }) => {
                let want = if self.windowed { want } else { want.max(CHUNK) };
                crate::ops::backend()?.read_range(server, path, self.offset, want).await
            }
            Kind::Seekable(seekable @ Seekable::Markdown { .. }) => seekable.read_at(self.offset, want).await,
            Kind::Member { stream, .. } => stream.read(want).await,
            Kind::Channel(stream) => {
                use futures::StreamExt as _;
                let Some(rx) = stream else { return Ok(Vec::new()) };
                match rx.next().await {
                    Some(Piece::Chunk(chunk, ack)) => {
                        let _ = ack.send(());
                        Ok(chunk)
                    }
                    Some(Piece::End) => {
                        *stream = None;
                        Ok(Vec::new())
                    }
                    // Передавальний кінець кинуто без `end`.
                    None => Err(VfsError::Cancelled),
                }
            }
        }
    }

    /// Решта вікна цілком.
    pub async fn read_to_end(mut self) -> VfsResult<Vec<u8>> {
        self.read_to_end_mut().await
    }

    pub async fn read_to_end_mut(&mut self) -> VfsResult<Vec<u8>> {
        let mut all = Vec::new();
        loop {
            let chunk = self.next(CHUNK).await?;
            if chunk.is_empty() {
                return Ok(all);
            }
            all.extend_from_slice(&chunk);
        }
    }
}

/// Відкритий архів, у якому `inner` — звичайний файл.
async fn archive_file(file: &VfsPath, inner: &str, transfer: &crate::Transfer) -> VfsResult<ArchiveRef> {
    let archive = Box::pin(crate::open::open_archive(file, transfer)).await?;
    let entry = crate::entries_in(&archive.index, inner.rsplit_once('/').map_or("", |(parent, _)| parent));
    if !entry.iter().any(|e| e.path == *inner && !e.is_dir && !e.is_symlink) {
        return Err(VfsError::Unsupported);
    }
    Ok(archive)
}

impl Seekable {
    /// Місце для читання з довільного місця від `offset`; член архіву — з
    /// розпакованої копії. Друге — чи джерело розріджене.
    async fn open(place: &VfsPath, offset: u64, transfer: &crate::Transfer) -> VfsResult<(Self, bool)> {
        match place {
            VfsPath::Local(local) => {
                use std::io::Seek as _;
                let mut file = open_regular(local)?;
                let sparse = crate::target::is_sparse(&file, &file.metadata()?);
                if offset > 0 {
                    file.seek(std::io::SeekFrom::Start(offset))?;
                }
                Ok((Seekable::File { file, _work: None }, sparse))
            }
            VfsPath::Archive { .. } if let Some((server, path)) = crate::ops::on_host(place) => Ok((Seekable::Ops { server, path }, false)),
            VfsPath::Archive { file, inner } => {
                let archive = archive_file(file, inner, transfer).await?;
                let copy = crate::open::OpenArchive::member(&archive, inner, transfer).await?;
                let (mut seekable, sparse) = Box::pin(Self::open(&VfsPath::Local(copy), offset, transfer)).await?;
                if let Seekable::File { _work, .. } = &mut seekable {
                    *_work = Some(archive);
                }
                Ok((seekable, sparse))
            }
            VfsPath::Sftp { server, path } => Ok((Seekable::Sftp(crate::sftp::Reader::open(server, path, offset).await?), false)),
            // Хост перевіряє вид сам, цією ж функцією (`Files.read`), і
            // розрідженість каже теж він (EN-2.1, R-133).
            VfsPath::Ops { server, path } => {
                let sparse = crate::is_sparse(place).await.unwrap_or(false);
                Ok((Seekable::Ops { server: server.clone(), path: crate::ops::host_local(path) }, sparse))
            }
            VfsPath::Markdown { file, inner } if !inner.is_empty() => {
                let doc = crate::open::markdown_snapshot(file).await?;
                let entry = crate::markdown::find(&doc.index, inner).ok_or(VfsError::NotFound)?;
                Ok((Seekable::Markdown { doc: doc.doc.clone(), range: entry.range.clone() }, false))
            }
            VfsPath::Markdown { .. } => Err(VfsError::Unsupported),
        }
    }
}

/// Відкрите читання з довільного місця: переглядач Opsbox (`read_at` є
/// лише тут, TS-5.1).
pub struct Window(Seekable);

impl Window {
    /// Місце `place` для читання з довільного місця.
    pub async fn open(place: &VfsPath) -> VfsResult<Self> {
        Ok(Self(Seekable::open(place, 0, &crate::Transfer::quiet()).await?.0))
    }

    /// `count` байтів від `offset`; коротше — лише на кінці файла.
    pub async fn read_at(&self, offset: u64, count: usize) -> VfsResult<Vec<u8>> {
        self.0.read_at(offset, count).await
    }
}

/// Відкрите читання місця для тих, хто сам веде читання (bigjob place-io
/// OP-2.1): вікно `len` байтів від `offset`, `len` 0 — до кінця файла.
/// `Files.read`, пошук файлів, порівняння.
pub async fn read(path: &VfsPath, offset: u64, len: u64) -> VfsResult<Source> {
    Source::open(path, Access::Window { offset, len }, &crate::Transfer::quiet()).await
}

/// Уміст файла цілком.
pub async fn read_all(path: &VfsPath) -> VfsResult<Vec<u8>> {
    read_all_under(path, &crate::Transfer::quiet()).await
}

/// Те саме під передачею `transfer`: скасована зупиняє читання на найближчому
/// шматку — `Cancelled`.
pub async fn read_all_under(path: &VfsPath, transfer: &crate::Transfer) -> VfsResult<Vec<u8>> {
    let mut source = Source::open(path, Access::Window { offset: 0, len: 0 }, transfer).await?;
    let mut all = Vec::new();
    loop {
        transfer.control.check().await?;
        let chunk = source.next(CHUNK).await?;
        if chunk.is_empty() {
            return Ok(all);
        }
        all.extend_from_slice(&chunk);
    }
}

#[cfg(test)]
mod tests {
    // Тести готують файли самі.
    #![allow(clippy::disallowed_methods)]
    use super::*;

    /// Скасована передача спиняє читання файла цілком (FO-7.8).
    #[test]
    fn cancelled_transfer_stops_whole_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "text").unwrap();
        let (path, transfer) = (VfsPath::Local(file), crate::Transfer::quiet());
        assert_eq!(crate::block_on(read_all_under(&path, &transfer)).unwrap(), b"text");
        transfer.control.cancel();
        assert!(matches!(crate::block_on(read_all_under(&path, &transfer)), Err(VfsError::Cancelled)));
    }
}
