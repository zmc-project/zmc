//! Одна ціль на запис вмісту (bigjob place-io OP-1.1): `TargetFile` — єдиний,
//! хто відкриває локальний файл людини на запис. Ним пишуть усі маршрути в
//! локальну ціль: диск → диск, архів, SFTP і `ops://` → диск, Save. Тому
//! гарантії однакові скрізь:
//!
//! - ціль відкривається першим записом, тобто після першого шматка джерела:
//!   джерело, що не читається, наявної цілі не обрізає (VO-2.6);
//! - Replace, Append і Resume — тут і лише тут; Append і Resume — `O_APPEND`,
//!   а не `seek` у кінець; Resume читає джерело від довжини цілі (`offset`) і
//!   хід рахує від неї;
//! - «нова й повна» — лише після перевіреного закриття (`copy.c:1138`), а з
//!   `sync` — ще й після `fsync` (SPEC §45.2);
//! - звіт передачі (`Report`) ціль веде сама: крок і чи її відкрито на запис.
//!   Ціль, кинута без `finish`, лишається «недописаною» в звіті — помилка
//!   після відкриття каже `TargetState::Incomplete`;
//! - джерело розріджене (`make_holes`) — нульові блоки потоку стають дірками,
//!   як у `cp --sparse=auto` (DR-204).

// Тут — дозволений записувач вмісту файлів людини (`clippy.toml`, OP-1.4):
// решта коду відкриває локальну ціль лише через `TargetFile`.
#![allow(clippy::disallowed_methods)]

use std::io::{Read as _, Seek as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::{Report, Step, Transfer, TransferError, TransferOptions, WriteMode};

/// Блок пошуку нулів для дірок: `ST_NBLOCKSIZE`, як у `sparse_copy`.
const HOLE_BLOCK: usize = 512;

/// Найменший і найбільший блок передачі з локального джерела.
const MIN_BLOCK: usize = 64 * 1024;
const MAX_BLOCK: usize = 1024 * 1024;

/// Локальна ціль запису вмісту.
pub struct TargetFile {
    path: PathBuf,
    how: WriteMode,
    opts: TransferOptions,
    report: Arc<Report>,
    /// Відкрита ціль; `None` — ще не відкривалась (перший запис попереду).
    file: Option<std::fs::File>,
    /// Звідки пишемо: довжина цілі для Resume, інакше 0.
    offset: u64,
    /// Скільки байтів записала ця ціль.
    written: u64,
    /// Нульові блоки — діркою, а не записом (`make_holes`).
    holes: bool,
    /// Нулі, прийняті, але ще не відбиті в цілі: дірка стає, лише коли за
    /// нею приходять дані чи `finish` (DR-204).
    zeros: u64,
}

impl TargetFile {
    /// Ціль `path` способом `how`. Файл ще не відкривається — це робить перший
    /// запис чи `finish` (VO-2.6). `report` — звіт передачі, яку ціль
    /// завершує; без передачі — свій (`Arc::default()`).
    pub fn new(path: &Path, how: WriteMode, opts: TransferOptions, report: Arc<Report>) -> Self {
        // Продовжуємо з того місця, на якому обірвалося минулого разу.
        let offset = match how {
            WriteMode::Resume => std::fs::metadata(path).map_or(0, |meta| meta.len()),
            WriteMode::Replace | WriteMode::Append | WriteMode::Create => 0,
        };
        Self { path: path.to_path_buf(), how, opts, report, file: None, offset, written: 0, holes: false, zeros: 0 }
    }

    /// Джерело розріджене: нульові блоки потоку — дірками в цілі
    /// (`copy-file-data.c:538`, `make_holes` при `--sparse=auto`). Блок —
    /// `ST_NBLOCKSIZE` (512), сусідні нульові зливаються в одну дірку
    /// (`sparse_copy`, `copy-file-data.c:208`).
    pub fn make_holes(&mut self) {
        self.holes = true;
    }

    /// Звідки читати джерело: 0, для Resume — довжина цілі.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Хід файла: від довжини цілі при Resume плюс записане й прийняті
    /// нулі майбутньої дірки.
    pub fn done(&self) -> u64 {
        self.offset + self.written + self.zeros
    }

    /// Шматок у ціль; перший відкриває її.
    pub fn write(&mut self, chunk: &[u8]) -> Result<(), TransferError> {
        let report = self.report.clone();
        self.opened()?;
        report.step(Step::WriteTarget);
        if !self.holes {
            self.put(chunk)?;
        } else {
            // Ділянки шматка: нульова — у відкладену дірку, з даними —
            // записом після неї.
            let mut rest = chunk;
            while !rest.is_empty() {
                let zero = rest[0] == 0 && rest[..rest.len().min(HOLE_BLOCK)].iter().all(|byte| *byte == 0);
                let mut run = 0;
                while run < rest.len() {
                    let block = &rest[run..rest.len().min(run + HOLE_BLOCK)];
                    if block.iter().all(|byte| *byte == 0) != zero {
                        break;
                    }
                    run += block.len();
                }
                if zero {
                    self.zeros += run as u64;
                } else {
                    self.put(&rest[..run])?;
                }
                rest = &rest[run..];
            }
        }
        Ok(())
    }

    /// Дані — у ціль, після відкладеної дірки.
    fn put(&mut self, data: &[u8]) -> Result<(), TransferError> {
        let report = self.report.clone();
        self.skip_zeros(false).map_err(|err| report.error(err.into()))?;
        let file = self.file.as_mut().expect("ціль відкрито в write");
        file.write_all(data).map_err(|err| report.error(err.into()))?;
        self.written += data.len() as u64;
        Ok(())
    }

    /// Відкладені нулі — діркою. Replace пише з позиції файла: зсув і є
    /// дірка, а наприкінці (`at_end`) довжину ставить `set_len`. Append і
    /// Resume пишуть з `O_APPEND` у кінець, хоч куди стоїть позиція, тож дірку
    /// дає подовження файла (`ftruncate`, `copy-file-data.c:611`). Нулі, за
    /// якими нічого не прийшло, у цілі не відбиті: обірвана передача лишає
    /// ціль рівно з прийнятими даними, і Resume бере їх наново від її
    /// довжини.
    fn skip_zeros(&mut self, at_end: bool) -> std::io::Result<()> {
        if self.zeros == 0 {
            return Ok(());
        }
        let zeros = self.zeros;
        let file = self.file.as_mut().expect("ціль відкрито");
        match self.how {
            WriteMode::Replace | WriteMode::Create => {
                let end = file.seek(std::io::SeekFrom::Current(zeros as i64))?;
                if at_end {
                    file.set_len(end)?;
                }
            }
            WriteMode::Append | WriteMode::Resume => {
                let end = file.metadata()?.len();
                file.set_len(end + zeros)?;
            }
        }
        self.written += zeros;
        self.zeros = 0;
        Ok(())
    }

    /// Вміст локального файла `source` (VO-2.5, `copy_file_file`): блок — за
    /// `blksize`; клон, розріджений файл і резерв місця — лише для
    /// переписування. Між блоками — хід і керування задачею в потоці операції
    /// (SPEC §41.2). Повертає хід файла (`done`).
    pub fn copy_from(&mut self, source: &Path, t: &Transfer) -> Result<u64, TransferError> {
        let report = self.report.clone();
        let fail = |err: std::io::Error| report.error(err.into());
        report.step(Step::OpenSource);
        let mut reader = std::fs::File::open(source).map_err(fail)?;
        let meta = reader.metadata().map_err(fail)?;
        let block = (meta.blksize() as usize).clamp(MIN_BLOCK, MAX_BLOCK);
        if self.offset > 0 {
            reader.seek(std::io::SeekFrom::Start(self.offset)).map_err(fail)?;
        }
        let mut buf = vec![0u8; block];
        report.step(Step::ReadSource);
        let mut read = reader.read(&mut buf).map_err(fail)?;
        if matches!(self.how, WriteMode::Replace | WriteMode::Create) && self.copy_whole(&mut reader, &meta, block, t)? {
            return Ok(self.done());
        }
        while read > 0 {
            self.write(&buf[..read])?;
            (t.progress)(self.done());
            t.control.check_blocking().map_err(|err| report.error(err))?;
            report.step(Step::ReadSource);
            read = reader.read(&mut buf).map_err(fail)?;
        }
        Ok(self.done())
    }

    /// Переписування цілком без блоків: клон чи розріджена копія. `false` —
    /// жодне не підійшло, копіювати блоками (з резервом місця, якщо треба).
    fn copy_whole(&mut self, reader: &mut std::fs::File, meta: &std::fs::Metadata, block: usize, t: &Transfer) -> Result<bool, TransferError> {
        let report = self.report.clone();
        let stop = |err: crate::VfsError| report.error(err);
        let (opts, len) = (self.opts, meta.len());
        let writer = self.opened()?;
        // `copy_file_file` (`file.c:2662`): спершу клон — вміст спільний на
        // рівні ФС, байти не переносяться.
        // SAFETY: обидва дескриптори живі, поки живі `reader` і `writer`.
        if opts.clone && unsafe { libc::ioctl(writer.as_raw_fd(), libc::FICLONE, reader.as_raw_fd()) } == 0 {
            self.written = len;
            (t.progress)(len);
            t.control.check_blocking().map_err(stop)?;
            return Ok(true);
        }
        // I-12.22: у розрідженого файла зайнято менше блоків, ніж треба на
        // його розмір, — копіюються лише ділянки з даними.
        if is_sparse(reader, meta) {
            copy_sparse(reader, writer, len, block, t, &report)?;
            self.written = len;
            return Ok(true);
        }
        // `vfs_preallocate`: ФС без `fallocate` — копіюємо без резерву.
        if opts.preallocate && len > 0 {
            // SAFETY: дескриптор живий, поки живий `writer`.
            let _ = unsafe { libc::posix_fallocate(writer.as_raw_fd(), 0, len as libc::off_t) };
        }
        // Перший блок уже прочитано, і зміщення джерела — після нього: клон і
        // розріджена копія беруть файл від початку, блоки — далі за ним.
        Ok(false)
    }

    /// Ціль дописано: закрити з перевіркою, з `sync` — після `fsync`.
    /// Порожнє джерело теж створює (обрізає) ціль. Повертає записане цією
    /// ціллю.
    pub fn finish(mut self, sync: bool) -> Result<u64, TransferError> {
        let report = self.report.clone();
        self.opened()?;
        report.step(Step::WriteTarget);
        self.skip_zeros(true).map_err(|err| report.error(err.into()))?;
        let file = self.file.take().expect("ціль відкрито вище");
        finish_file(file, sync).map_err(|err| report.error(err.into()))?;
        Ok(self.written)
    }

    /// Відкрита ціль: перший виклик відкриває її способом `how`.
    fn opened(&mut self) -> Result<&mut std::fs::File, TransferError> {
        if self.file.is_none() {
            self.report.step(Step::CreateTarget);
            // Нова ціль — одразу з правами джерела (R-28): недописана копія
            // секрету не буває доступнішою за нього. Наявній права не міняє.
            let mut options = std::fs::File::options();
            if let Some(mode) = self.opts.create_mode {
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode & 0o7777);
            }
            let file = match self.how {
                WriteMode::Replace => options.write(true).create(true).truncate(true).open(&self.path),
                WriteMode::Create => options.write(true).create_new(true).open(&self.path),
                // Дописування у файл, якого нема, — створює його.
                WriteMode::Append | WriteMode::Resume => options.append(true).create(true).open(&self.path),
            }
            .map_err(|err| self.report.error(err.into()))?;
            // Що було в цілі до дописування — з цього дескриптора, а не за
            // ім'ям: відкат обріже лише його (R-01).
            if self.how == WriteMode::Append
                && let Ok(meta) = file.metadata()
            {
                self.report.appended(crate::Anchor { size: meta.len(), id: Some((meta.dev(), meta.ino())) });
            }
            self.report.created();
            self.file = Some(file);
        }
        Ok(self.file.as_mut().expect("ціль відкрито вище"))
    }
}

/// Ціль запису місця (bigjob entities EN-2.2): узагальнення `TargetFile` на
/// всі види. `open` лінивий — дає зсув для Resume і відмовляє, де запис
/// неможливий, а файла не відкриває: перший запис відкриває ціль, тож
/// порядок «спершу шматок джерела, потім ціль» (VO-2.6) тримає тип. Кінець —
/// перевірене закриття (`finish`) чи скасування (`abort`).
pub struct Target {
    kind: TargetKind,
    report: Arc<Report>,
    how: WriteMode,
    /// Звідки пишемо: довжина цілі для Resume, інакше 0.
    offset: u64,
    /// Скільки байтів прийняла ціль.
    written: u64,
    holes: bool,
    /// «Нова й повна» — лише після `fsync` (SPEC §45.2).
    sync: bool,
    /// Права нової цілі (`TransferOptions::create_mode`, R-28).
    create_mode: Option<u32>,
    /// Атрибути після закриття (`TransferOptions::attributes`, PT-6.18).
    attributes: crate::Attributes,
}

enum TargetKind {
    Local(TargetFile),
    /// Сервер SFTP — суцільно, без дірок; відкривається першим записом.
    Sftp { server: crate::Server, path: String, file: Option<crate::sftp::Writer> },
    /// Хост `ops://`: ціль пише його Opsbox (`Files.write`), відкриваючи її
    /// першим шматком; право перевіряє і він.
    Ops { server: crate::Server, path: crate::VfsPath, writer: Option<Box<dyn crate::ops::RemoteTarget>> },
    /// Розділ документа Markdown: байти збираються, а `finish` у мить
    /// запису звіряє квиток писця `seen` з поточним документом (правило цілі,
    /// SPEC section-write SW-1.2), пише документ ціллю файла і дає квиток
    /// наступного запису (SW-1.4).
    Markdown { file: crate::VfsPath, inner: String, seen: Option<crate::Stamp>, data: Vec<u8> },
    /// Шматки — у канал (вихід `Files.read`: Opsbox шле їх у `ByteSink`).
    Channel(futures::channel::mpsc::Sender<Vec<u8>>),
}

/// Приймальний кінець цілі-каналу.
pub type ChunkReceiver = futures::channel::mpsc::Receiver<Vec<u8>>;

impl Target {
    /// Ціль `place` способом `how`. Корінь документа й архів — відмова тут
    /// («копіювати в документ не можна» вже тримає `prepare_target`); Append і
    /// Resume у розділ — теж.
    pub async fn open(place: &crate::VfsPath, how: WriteMode, opts: TransferOptions, report: Arc<Report>) -> crate::VfsResult<Self> {
        use crate::VfsPath;
        let (kind, offset) = match place {
            VfsPath::Local(path) => {
                let file = TargetFile::new(path, how, opts, report.clone());
                let offset = file.offset();
                (TargetKind::Local(file), offset)
            }
            VfsPath::Sftp { server, path } => {
                // Довжина цілі — за симлінком, як і запис.
                let offset = match how {
                    WriteMode::Resume => crate::sftp::metadata(server, path, true).await.map_or(0, |meta| meta.size),
                    _ => 0,
                };
                (TargetKind::Sftp { server: server.clone(), path: path.clone(), file: None }, offset)
            }
            VfsPath::Ops { server, path } => {
                let offset = match how {
                    WriteMode::Resume => crate::ops::backend()?.metadata(server, &crate::ops::host_local(path), true).await.map_or(0, |meta| meta.size),
                    _ => 0,
                };
                (TargetKind::Ops { server: server.clone(), path: crate::ops::host_local(path), writer: None }, offset)
            }
            VfsPath::Markdown { file, inner } if !inner.is_empty() && matches!(how, WriteMode::Replace | WriteMode::Create) => {
                (TargetKind::Markdown { file: (**file).clone(), inner: inner.clone(), seen: opts.seen, data: Vec::new() }, 0)
            }
            VfsPath::Markdown { .. } | VfsPath::Archive { .. } => return Err(crate::VfsError::Unsupported),
        };
        Ok(Self { kind, report, how, offset, written: 0, holes: false, sync: false, create_mode: opts.create_mode, attributes: opts.attributes })
    }

    /// Ціль-канал: шматки отримує приймальний кінець; `capacity` — скільки
    /// шматків може чекати.
    pub fn channel(capacity: usize) -> (Self, ChunkReceiver) {
        let (tx, rx) = futures::channel::mpsc::channel(capacity);
        let target = Self {
            kind: TargetKind::Channel(tx),
            report: Arc::default(),
            how: WriteMode::Replace,
            offset: 0,
            written: 0,
            holes: false,
            sync: false,
            create_mode: None,
            attributes: crate::Attributes::default(),
        };
        (target, rx)
    }

    /// Звідки читати джерело: 0, для Resume — довжина цілі.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Хід файла: від довжини цілі при Resume плюс прийняте.
    pub fn done(&self) -> u64 {
        match &self.kind {
            TargetKind::Local(file) => file.done(),
            _ => self.offset + self.written,
        }
    }

    pub fn report(&self) -> &Arc<Report> {
        &self.report
    }

    /// Джерело розріджене: нульові блоки — дірками там, де вид їх уміє
    /// (диск, хост `ops://`); SFTP — суцільно.
    pub fn make_holes(&mut self) {
        self.holes = true;
        if let TargetKind::Local(file) = &mut self.kind {
            file.make_holes();
        }
    }

    /// Закриття — після `fsync`: там, де після запису знищується інша копія
    /// нового вмісту (Save, Move між ФС). Ставиться до першого запису: хост
    /// `ops://` дізнається про це, відкриваючи ціль.
    pub fn set_sync(&mut self, sync: bool) {
        self.sync = sync;
    }

    /// Шматок у ціль; перший відкриває її.
    pub async fn write(&mut self, chunk: &[u8]) -> crate::VfsResult<()> {
        match &mut self.kind {
            TargetKind::Local(file) => file.write(chunk).map_err(|err| err.error)?,
            TargetKind::Sftp { server, path, file } => {
                if file.is_none() {
                    self.report.step(Step::CreateTarget);
                    let opened = crate::sftp::Writer::open(server, path, self.how, self.create_mode).await?;
                    if let Some(anchor) = opened.anchor() {
                        self.report.appended(anchor);
                    }
                    *file = Some(opened);
                    self.report.created();
                }
                self.report.step(Step::WriteTarget);
                file.as_mut().expect("ціль відкрито вище").write(chunk.to_vec()).await?;
            }
            TargetKind::Ops { server, path, writer } => {
                if writer.is_none() {
                    self.report.step(Step::CreateTarget);
                    let opened = crate::ops::backend()?.open_target(server, path, self.how, self.sync, self.holes, self.create_mode).await?;
                    // Хост назвав інше місце, ніж ми читаємо: ціль змінилась
                    // між відкриттям і першим шматком.
                    if opened.offset() != self.offset {
                        return Err(crate::VfsError::Protocol("the target has changed".into()));
                    }
                    *writer = Some(opened);
                }
                self.report.step(Step::WriteTarget);
                writer.as_mut().expect("ціль відкрито вище").write(chunk.to_vec()).await?;
            }
            TargetKind::Markdown { data, .. } => data.extend_from_slice(chunk),
            TargetKind::Channel(tx) => {
                use futures::SinkExt as _;
                tx.send(chunk.to_vec()).await.map_err(|_| crate::VfsError::Cancelled)?;
            }
        }
        self.written += chunk.len() as u64;
        Ok(())
    }

    /// Ціль дописано: перевірене закриття, з `sync` — після `fsync`. Порожнє
    /// джерело теж створює (обрізає) ціль. Атрибути (`TransferOptions::
    /// attributes`) — після закриття, в порядку I-12.23; їхні збої мовчки,
    /// як у рушія (VO-5.8).
    pub async fn finish(self) -> crate::VfsResult<()> {
        let (report, sync, attributes, sent) = (self.report.clone(), self.sync, self.attributes, self.written);
        match self.kind {
            TargetKind::Local(file) => {
                let path = crate::VfsPath::Local(file.path.clone());
                file.finish(sync).map_err(|err| err.error)?;
                after_close(&path, attributes).await;
            }
            TargetKind::Sftp { server, path, file } => {
                let file = match file {
                    Some(file) => file,
                    None => {
                        report.step(Step::CreateTarget);
                        let file = crate::sftp::Writer::open(&server, &path, self.how, self.create_mode).await?;
                        if let Some(anchor) = file.anchor() {
                            report.appended(anchor);
                        }
                        report.created();
                        file
                    }
                };
                report.step(Step::WriteTarget);
                // `fsync@openssh.com`; сервер без розширення — прийнята межа:
                // тоді `sync_all` нічого не шле (SPEC §45.2).
                file.finish(sync).await?;
                after_close(&crate::VfsPath::Sftp { server, path }, attributes).await;
            }
            TargetKind::Ops { server, path, writer } => {
                let writer = match writer {
                    Some(writer) => writer,
                    None => {
                        report.step(Step::CreateTarget);
                        crate::ops::backend()?.open_target(&server, &path, self.how, self.sync, self.holes, self.create_mode).await?
                    }
                };
                report.step(Step::WriteTarget);
                let written = writer.finish(attributes).await;
                if let Some(anchor) = written.as_ref().ok().and_then(|w| w.appended) {
                    report.appended(anchor);
                }
                if host_touched(&written, sent) {
                    report.created();
                }
                let written = written?;
                if let Some(err) = written.error {
                    // Ціль не відкривалась: хост відмовив до запису (право
                    // писати, PT-6.16) — це створення цілі, а не запис.
                    if !written.touched {
                        report.step(Step::CreateTarget);
                    }
                    return Err(err);
                }
                for failure in written.attributes {
                    log::debug!("attributes of {}: {:?}: {}", path.display(), failure.step, failure.error);
                }
            }
            TargetKind::Markdown { file, inner, seen, data } => {
                report.step(Step::WriteTarget);
                // Квиток — в мить запису (SW-1.2): документ той, з якого
                // писець узяв ім'я, і розділ під ним той самий.
                let (doc, entry) = crate::vfs::section_fits(&file, &inner, seen).await?;
                let updated = crate::markdown::replace(&doc.doc, entry.range.clone(), &data);
                let section = entry.range.start..entry.range.start + (updated.len() + entry.range.len() - doc.doc.len());
                // Сам документ пише ціль файла; індекс — заново (MD-9.3), і з
                // нього — квиток наступного запису (SW-1.4).
                let written = Box::pin(crate::write_all(&file, updated.clone(), None)).await;
                if let Err(err) = written {
                    crate::open::markdown_forget(&file);
                    return Err(err);
                }
                report.stamped(crate::vfs::section_written(&file, &inner, &updated, section).await);
            }
            TargetKind::Channel(mut tx) => {
                use futures::SinkExt as _;
                let _ = tx.close().await;
            }
        }
        Ok(())
    }

    /// Запис кинуто посеред: ціль лишається недописаною (Resume бере її
    /// від довжини). Хост `ops://` відповідає звітом — чи ціль відкривалась
    /// і чим скінчився запис: його помилка — справжня причина збою запису.
    pub async fn abort(self) -> Option<crate::VfsError> {
        match self.kind {
            TargetKind::Ops { writer: Some(writer), .. } => {
                let written = writer.abort().await;
                if let Some(anchor) = written.as_ref().ok().and_then(|w| w.appended) {
                    self.report.appended(anchor);
                }
                if host_touched(&written, self.written) {
                    self.report.created();
                } else if written.as_ref().is_ok_and(|w| w.error.is_some()) {
                    // Хост відмовив до запису (право писати, PT-6.16): це
                    // створення цілі, а не запис.
                    self.report.step(Step::CreateTarget);
                }
                written.ok().and_then(|w| w.error)
            }
            TargetKind::Sftp { file: Some(file), .. } => {
                file.abort().await;
                None
            }
            _ => None,
        }
    }
}

/// Закрити файл цілі з перевіркою: кінець місця чи помилку пристрою
/// файлова система може повідомити лише тут (`copy.c:1138`). `sync` —
/// спершу `fsync` (I-12.25: на кожен скопійований файл його не робимо).
/// Атрибути цілі після закриття (PT-6.18): збої — у журнал, рушій їх не
/// показує (VO-5.8).
pub(crate) async fn after_close(path: &crate::VfsPath, attributes: crate::Attributes) {
    if attributes.is_empty() {
        return;
    }
    match Box::pin(set_written_attributes(path, attributes)).await {
        Ok(failures) => {
            for failure in failures {
                log::debug!("attributes of {}: {:?}: {}", path.display(), failure.step, failure.error);
            }
        }
        Err(err) => log::debug!("attributes of {}: {err}", path.display()),
    }
}

/// Атрибути записаного файла (bigjob item-target IT-2.1): одне правило для
/// кінця запису локальної цілі й приймача запису хоста `ops://`. Записано
/// через симлінк — у файл, на який він веде (FL-2.6): атрибути належать
/// цьому файлу, а не посиланню, яке `set_attributes` інакше зачепив би своїм
/// `NOFOLLOW` (R-232, R-01).
pub async fn set_written_attributes(path: &crate::VfsPath, attributes: crate::Attributes) -> crate::VfsResult<Vec<crate::AttributeFailure>> {
    let resolved = match path {
        crate::VfsPath::Local(local) => std::fs::canonicalize(local).ok().map(crate::VfsPath::Local),
        _ => None,
    };
    let path = resolved.as_ref().unwrap_or(path);
    Box::pin(crate::set_attributes(path, attributes)).await
}

fn finish_file(file: std::fs::File, sync: bool) -> std::io::Result<()> {
    use std::os::fd::IntoRawFd as _;
    if sync {
        file.sync_all()?;
    }
    let fd = file.into_raw_fd();
    // SAFETY: дескриптор наш і закривається рівно раз.
    if unsafe { libc::close(fd) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Джерело розріджене: та сама прикмета, що в `cp --sparse=auto`, —
/// блоків менше, ніж на розмір (`copy-file-data.c:466`), — і справді є дірка
/// (`SEEK_HOLE`, `:475–489`). Одна для локального й потокового маршруту
/// (codeReview261011 R-09): на ФС зі стисненням добре стиснений файл з
/// нулями — суцільний, і ціль не дістає дірок замість зарезервованого
/// місця (DR-204).
pub(crate) fn is_sparse(file: &std::fs::File, meta: &std::fs::Metadata) -> bool {
    let len = meta.len();
    meta.is_file() && len > 0 && meta.blocks().saturating_mul(512) < len && has_hole(file, len)
}

/// Чи в файлі є дірка до кінця. Блоків менше, ніж на розмір, буває й від
/// стиснення ФС (ZFS, btrfs) — це не розріджений файл (codeReview260929
/// WGF #73). ФС без `SEEK_HOLE` чи помилка пошуку — «дірок нема», і
/// копіювання йде звичайним циклом (WGF #72). Зміщення читання лишається,
/// де було.
fn has_hole(file: &std::fs::File, len: u64) -> bool {
    let fd = file.as_raw_fd();
    // SAFETY: дескриптор живий, поки живий `file`; `lseek` лише пересуває
    // зміщення, і його повертаємо.
    unsafe {
        let here = libc::lseek(fd, 0, libc::SEEK_CUR);
        let hole = libc::lseek(fd, 0, libc::SEEK_HOLE);
        if here >= 0 {
            libc::lseek(fd, here, libc::SEEK_SET);
        }
        hole >= 0 && (hole as u64) < len
    }
}

/// Наступна ділянка з даними від `from`: `SEEK_DATA` — її початок,
/// `SEEK_HOLE` — кінець. Даних до кінця нема — `None`.
fn next_data(file: &std::fs::File, from: u64) -> std::io::Result<Option<(u64, u64)>> {
    let fd = file.as_raw_fd();
    // SAFETY: дескриптор живий, поки живий `file`; `lseek` лише пересуває
    // зміщення.
    let start = unsafe { libc::lseek(fd, from as libc::off_t, libc::SEEK_DATA) };
    if start < 0 {
        let err = std::io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::ENXIO) { Ok(None) } else { Err(err) };
    }
    // SAFETY: те саме.
    let end = unsafe { libc::lseek(fd, start, libc::SEEK_HOLE) };
    if end < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Some((start as u64, end as u64)))
}

/// Копія розрідженого файла (I-12.22): ділянки з даними — на ті самі
/// зміщення, дірки — зсувом без запису; довжина — `set_len`, щоб дірка в
/// кінці теж лишилась. Прогрес рахує й дірки.
fn copy_sparse(reader: &mut std::fs::File, writer: &mut std::fs::File, len: u64, block: usize, t: &Transfer, report: &Report) -> Result<(), TransferError> {
    let fail = |err: std::io::Error| report.error(err.into());
    let stop = |err: crate::VfsError| report.error(err);
    let mut buf = vec![0u8; block];
    let mut pos = 0u64;
    report.step(Step::ReadSource);
    while let Some((data, hole)) = next_data(reader, pos).map_err(fail)? {
        reader.seek(std::io::SeekFrom::Start(data)).map_err(fail)?;
        writer.seek(std::io::SeekFrom::Start(data)).map_err(fail)?;
        pos = data;
        while pos < hole {
            let want = buf.len().min((hole - pos) as usize);
            report.step(Step::ReadSource);
            let read = reader.read(&mut buf[..want]).map_err(fail)?;
            if read == 0 {
                break;
            }
            report.step(Step::WriteTarget);
            writer.write_all(&buf[..read]).map_err(fail)?;
            pos += read as u64;
            (t.progress)(pos);
            t.control.check_blocking().map_err(stop)?;
        }
    }
    report.step(Step::WriteTarget);
    writer.set_len(len).map_err(fail)?;
    (t.progress)(len);
    t.control.check_blocking().map_err(stop)?;
    Ok(())
}

/// Зняти дописаний шматок локальної цілі до розміру `anchor`: повтор Append
/// після збою (`mc_vfs::undo_append`). Вміст файла пише лише цей модуль
/// (OP-1.4). Відкривається без `O_TRUNC` і без створення; обрізається той
/// самий дескриптор, чия тотожність збіглася з `anchor` (R-01).
pub(crate) fn undo_append(path: &Path, anchor: crate::Anchor) -> crate::VfsResult<()> {
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    let meta = file.metadata()?;
    if anchor.id.is_some_and(|id| id != (meta.dev(), meta.ino())) {
        return Err(crate::VfsError::Io(CHANGED.into()));
    }
    Ok(file.set_len(anchor.size)?)
}

/// Чи запис на хост `ops://` відкрив ціль (FL-2.3, FL-2.4b): за звітом хоста,
/// а звіт не дійшов (обрив, загибла задача з'єднання) — щойно пішов перший
/// шматок. Одне правило для кінця й кидка запису (R-119).
fn host_touched(written: &crate::VfsResult<crate::Written>, sent: u64) -> bool {
    written.as_ref().map_or(sent > 0, |w| w.touched)
}

/// Ціль між дописуванням і повтором стала іншим файлом.
pub(crate) const CHANGED: &str = "the target file has been replaced";

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet() -> Transfer {
        Transfer::new(Arc::new(|_| {}), crate::Control::new())
    }

    /// codeReview261011 R-09: розріджене — лише з дірою; суцільний файл з
    /// нулями ним не стає. (Стиснення ФС тут не відтворити: прикмета
    /// блоків на ext4 і tmpfs не спрацьовує, тож перевіряється дорога з
    /// `SEEK_HOLE`.)
    #[test]
    fn розріджене_лише_з_дірою() {
        #![allow(clippy::disallowed_methods)]
        let dir = tempfile::tempdir().unwrap();
        let dense = dir.path().join("dense");
        std::fs::write(&dense, vec![0u8; 1 << 20]).unwrap();
        let file = std::fs::File::open(&dense).unwrap();
        assert!(!is_sparse(&file, &file.metadata().unwrap()), "суцільні нулі — не дірки");
        let holes = dir.path().join("holes");
        let file = std::fs::File::create(&holes).unwrap();
        file.set_len(8 << 20).unwrap();
        let file = std::fs::File::open(&holes).unwrap();
        let meta = file.metadata().unwrap();
        // ФС без дірок (рідко) — і прикмета блоків не спрацює.
        if meta.blocks() * 512 < meta.len() {
            assert!(is_sparse(&file, &meta), "файл з діркою — розріджений");
        }
    }

    #[test]
    fn джерело_не_читається_ціль_не_зачеплено() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t");
        std::fs::write(&target, "старе").unwrap();
        let t = quiet();
        let mut out = TargetFile::new(&target, WriteMode::Replace, TransferOptions::default(), t.report.clone());
        let err = out.copy_from(&dir.path().join("нема"), &t).unwrap_err();
        assert_eq!((err.step, err.target), (Step::OpenSource, crate::TargetState::Untouched));
        drop(out);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "старе");
    }

    #[test]
    fn докачування_від_довжини_цілі() {
        let dir = tempfile::tempdir().unwrap();
        let (source, target) = (dir.path().join("s"), dir.path().join("t"));
        std::fs::write(&source, "0123456789").unwrap();
        std::fs::write(&target, "0123").unwrap();
        let t = quiet();
        let mut out = TargetFile::new(&target, WriteMode::Resume, TransferOptions::default(), t.report.clone());
        assert_eq!(out.offset(), 4);
        assert_eq!(out.copy_from(&source, &t).unwrap(), 10, "хід — від довжини цілі");
        assert_eq!(out.finish(true).unwrap(), 6);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "0123456789");
    }

    #[test]
    fn порожнє_джерело_обрізає_ціль() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t");
        std::fs::write(&target, "старе").unwrap();
        let out = TargetFile::new(&target, WriteMode::Replace, TransferOptions::default(), Arc::default());
        assert_eq!(out.finish(false).unwrap(), 0);
        assert_eq!(std::fs::read(&target).unwrap(), b"");
    }

    /// DR-204: нульові блоки потоку розрідженого джерела — дірками; Replace
    /// з діркою в кінці, Append — подовженням з `O_APPEND`; уміст той самий.
    #[test]
    fn нульові_блоки_стають_дірками() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let mut data = vec![0u8; 4 << 20];
        data[100] = 1;
        data[2 << 20] = 2;
        let target = dir.path().join("t");
        let mut out = TargetFile::new(&target, WriteMode::Replace, TransferOptions::default(), Arc::default());
        out.make_holes();
        for chunk in data.chunks(100_000) {
            out.write(chunk).unwrap();
        }
        assert_eq!(out.finish(false).unwrap(), data.len() as u64);
        assert_eq!(std::fs::read(&target).unwrap(), data);
        let meta = std::fs::metadata(&target).unwrap();
        assert!(meta.blocks() * 512 < meta.len() / 2, "ціль розріджена: {} блоків", meta.blocks());

        let appended = dir.path().join("a");
        std::fs::write(&appended, "head").unwrap();
        let mut out = TargetFile::new(&appended, WriteMode::Append, TransferOptions::default(), Arc::default());
        out.make_holes();
        out.write(&data).unwrap();
        out.finish(false).unwrap();
        let mut expected = b"head".to_vec();
        expected.extend_from_slice(&data);
        assert_eq!(std::fs::read(&appended).unwrap(), expected);
    }

    /// DR-204: нулі, за якими нічого не прийшло, обірвана передача в цілі
    /// не лишає — Resume бере їх від її довжини.
    #[test]
    fn обірвана_передача_не_лишає_відкладених_нулів() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t");
        let mut out = TargetFile::new(&target, WriteMode::Replace, TransferOptions::default(), Arc::default());
        out.make_holes();
        out.write(b"data").unwrap();
        out.write(&[0u8; 8192]).unwrap();
        drop(out);
        assert_eq!(std::fs::read(&target).unwrap(), b"data");
        let mut out = TargetFile::new(&target, WriteMode::Resume, TransferOptions::default(), Arc::default());
        assert_eq!(out.offset(), 4);
        out.make_holes();
        out.write(&[0u8; 8192]).unwrap();
        out.write(b"tail").unwrap();
        out.finish(false).unwrap();
        let mut expected = b"data".to_vec();
        expected.extend_from_slice(&[0u8; 8192]);
        expected.extend_from_slice(b"tail");
        assert_eq!(std::fs::read(&target).unwrap(), expected);
    }

    /// codeReview261027 R-28: нова ціль створюється з правами джерела, тож
    /// недописана копія 0600 не буває 0644; наявній права не міняються.
    #[test]
    fn нова_ціль_з_правами_джерела() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("secret");
        let opts = TransferOptions { create_mode: Some(0o600), ..Default::default() };
        let mut out = TargetFile::new(&target, WriteMode::Replace, opts, Arc::default());
        out.write(b"half").unwrap();
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600, "уже під час запису");
        drop(out);
        let existing = dir.path().join("existing");
        std::fs::write(&existing, "x").unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o640)).unwrap();
        TargetFile::new(&existing, WriteMode::Replace, opts, Arc::default()).finish(false).unwrap();
        assert_eq!(std::fs::metadata(&existing).unwrap().permissions().mode() & 0o777, 0o640);
    }

    /// codeReview261027 R-01: Append у ціль-симлінк міряє справжній файл
    /// з дескриптора, відкат обрізає його до старої довжини, а не до довжини
    /// посилання; ціль, підмінена між спробами, не обрізається.
    #[test]
    fn відкат_append_той_самий_файл() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("log-2026-10.log");
        std::fs::write(&real, "старий вміст файла людини").unwrap();
        let link = dir.path().join("current.log");
        std::os::unix::fs::symlink("log-2026-10.log", &link).unwrap();
        let report: Arc<Report> = Arc::default();
        let mut out = TargetFile::new(&link, WriteMode::Append, TransferOptions::default(), report.clone());
        out.write(b"+half").unwrap();
        drop(out);
        let anchor = report.anchor().expect("Append відкрив ціль");
        assert_eq!(anchor.size, "старий вміст файла людини".len() as u64, "розмір — файла, а не посилання");
        undo_append(&link, anchor).unwrap();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "старий вміст файла людини");

        // Ім'я тепер означає інший файл: обрізання нема, помилка.
        let other = dir.path().join("other");
        std::fs::write(&other, "інший файл, довший за старий вміст").unwrap();
        std::fs::rename(&other, &real).unwrap();
        assert!(undo_append(&link, anchor).is_err());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "інший файл, довший за старий вміст");
    }

    #[test]
    fn дописування_шматками() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t");
        std::fs::write(&target, "a").unwrap();
        let report: Arc<Report> = Arc::default();
        let mut out = TargetFile::new(&target, WriteMode::Append, TransferOptions::default(), report.clone());
        assert_eq!(out.offset(), 0);
        out.write(b"b").unwrap();
        out.write(b"c").unwrap();
        assert!(report.error(crate::VfsError::Cancelled).incomplete(), "відкрита ціль без finish — недописана");
        out.finish(false).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "abc");
    }
}
