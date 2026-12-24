//! Провайдер tar (F-11.2, I-21.10): архів як каталог, лише читання. Індекс
//! читається одним проходом і кешується (I-21.11).

use std::path::Path;

use futures::{AsyncRead, StreamExt};

/// Запис усередині архіву.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveEntry {
    /// Шлях усередині архіву, без початкового `./` і без кінцевого `/`.
    pub path: String,
    pub size: u64,
    pub mode: u32,
    pub mtime: i64,
    pub is_dir: bool,
    pub is_symlink: bool,
    /// Ціль: симлінка — як записана; жорсткого посилання — шлях запису-цілі
    /// в архіві (розмір і вміст — від нього).
    pub link: Option<String>,
    /// Жорстке посилання на `link`.
    pub hard_link: bool,
    /// Порядковий номер запису tar, з якого читається вміст: остання версія
    /// шляху (`tar -r`), для жорсткого посилання — остання версія цілі.
    /// Копіювання члена йде до нього одним проходом (codeReview261018
    /// R-30). `None` — каталог, якого в архіві явно нема.
    pub data: Option<usize>,
    /// Спецфайл (FIFO, пристрій): тип і номер пристрою (`rdev`) — копія
    /// відтворює його, а не кладе порожній звичайний файл (VO-5.3, R-234).
    pub special: Option<(crate::FileType, u64)>,
}

impl ArchiveEntry {
    pub fn name(&self) -> &str {
        self.path.rsplit_once('/').map(|(_, n)| n).unwrap_or(&self.path)
    }

    pub fn parent(&self) -> &str {
        self.path.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
    }
}

/// Чи схожий файл на архів, який ми вміємо відкривати (F-11.10).
pub fn is_archive(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // Суфікси секцій `utar://` у `mc.ext.ini`.
    [
        ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz", ".tbz2", ".tb2", ".tar.xz", ".txz", ".tar.zst",
        ".tzst", ".tar.lz", ".tar.lzma", ".tlz", ".tar.lz4", ".tlz4", ".tar.lzo", ".tzo",
    ]
    .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// Префікс шляху VFS у синтаксисі MC (F-11.10):
/// `/шлях/архів.tar/utar://всередині`.
pub fn display_path(archive: &Path, inner: &str) -> String {
    if inner.is_empty() {
        format!("{}/utar://", archive.display())
    } else {
        format!("{}/utar://{inner}", archive.display())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compression {
    None,
    Gzip,
    Bzip2,
    /// Стиснення, яке розпаковує зовнішня програма, як `sfs.ini` MC
    /// (`uxz/1 xz -d < %1 > %3`): декодерів цих форматів у залежностях нема.
    External(&'static str),
}

/// `get_compression_type` (`lib/util.c:727`): за сигнатурою на початку
/// файла, `.lzma` і `.tlz` — за ім'ям (у LZMA сигнатури нема).
fn compression_of(path: &Path) -> Compression {
    let mut magic = [0u8; 6];
    let read = std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read(&mut f, &mut magic))
        .unwrap_or(0);
    let m = &magic[..read];
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if m.starts_with(&[0x1f, 0x8b]) || m.starts_with(&[0x1f, 0x9e]) {
        Compression::Gzip
    } else if m.len() >= 4 && m.starts_with(b"BZh") && (b'1'..=b'9').contains(&m[3]) {
        Compression::Bzip2
    } else if m.starts_with(&[0x04, 0x22, 0x4d, 0x18]) {
        Compression::External("lz4")
    } else if m.starts_with(b"LZIP") {
        Compression::External("lzip")
    } else if m.starts_with(b"\xffLZMA\0") {
        Compression::External("lzma")
    } else if m.starts_with(b"\x89LZO\0\r") {
        Compression::External("lzop")
    } else if m.starts_with(b"\xfd7zXZ\0") {
        Compression::External("xz")
    } else if m.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Compression::External("zstd")
    } else if name.ends_with(".lzma") || name.ends_with(".tlz") {
        Compression::External("lzma")
    } else {
        Compression::None
    }
}

/// Вивід розпаковувача; процес зупиняється разом із читачем. Кінець виводу
/// — ще не успіх: розпаковувач, що впав чи знайшов обрізаний архів, теж
/// закриває stdout, тож на кінці потоку чекаємо процес і ненульовий код
/// перетворюємо на помилку читання з хвостом його stderr.
struct Unpacker {
    program: &'static str,
    child: std::process::Child,
    stdout: futures::io::AllowStdIo<std::process::ChildStdout>,
    /// Потік, що вичитує stderr (інакше повний канал зупинив би процес) і
    /// лишає хвіст для повідомлення.
    stderr: Option<std::thread::JoinHandle<Vec<u8>>>,
    /// Код виходу вже перевірено.
    finished: bool,
}

/// Скільки останніх байтів stderr розпаковувача йде в повідомлення.
const STDERR_TAIL: usize = 4096;

impl Unpacker {
    /// Вичитує stderr процесу до кінця, лишаючи останні [`STDERR_TAIL`] байтів.
    fn drain_stderr(mut stderr: std::process::ChildStderr) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            use std::io::Read as _;
            let mut tail = Vec::new();
            let mut chunk = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&chunk[..n]);
                if tail.len() > STDERR_TAIL {
                    tail.drain(..tail.len() - STDERR_TAIL);
                }
            }
            tail
        })
    }

    /// Чекає процес; ненульовий код — помилка з хвостом stderr.
    fn check_exit(&mut self) -> std::io::Result<()> {
        self.finished = true;
        let status = self.child.wait()?;
        if status.success() {
            return Ok(());
        }
        let tail = self.stderr.take().and_then(|handle| handle.join().ok()).unwrap_or_default();
        let tail = String::from_utf8_lossy(&tail);
        let tail = tail.trim();
        let mut message = format!("{} failed ({status})", self.program);
        if !tail.is_empty() {
            message.push('\n');
            message.push_str(tail);
        }
        Err(std::io::Error::other(message))
    }
}

impl AsyncRead for Unpacker {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let n = futures::ready!(std::pin::Pin::new(&mut self.stdout).poll_read(cx, buf))?;
        if n == 0 && !buf.is_empty() && !self.finished {
            self.check_exit()?;
        }
        std::task::Poll::Ready(Ok(n))
    }
}

impl Drop for Unpacker {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// Розпакований потік із межею обсягу (I-21.20): прочитано більше за
/// `budget` — помилка [`ExpansionLimit`]. Межу тримають і заголовки GNU long
/// name та PAX, які `async_tar` читає сам, цілком у пам'ять, до того як
/// цикл індексу побачить хоч один запис.
struct Bounded {
    inner: Box<dyn AsyncRead + Unpin + Send>,
    read: u64,
    budget: u64,
}

/// Розпаковано більше, ніж дозволяє `max_expansion`.
#[derive(Debug)]
struct ExpansionLimit(u64);

impl std::fmt::Display for ExpansionLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unpacked size exceeds {} times the archive size", self.0)
    }
}

impl std::error::Error for ExpansionLimit {}

/// Чи помилка — межа обсягу [`Bounded`].
fn is_expansion_limit(err: &std::io::Error) -> bool {
    err.get_ref().is_some_and(|inner| inner.is::<ExpansionLimit>())
}

impl AsyncRead for Bounded {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let n = futures::ready!(std::pin::Pin::new(&mut self.inner).poll_read(cx, buf))?;
        self.read = self.read.saturating_add(n as u64);
        if self.read > self.budget {
            return std::task::Poll::Ready(Err(std::io::Error::other(ExpansionLimit(self.budget))));
        }
        std::task::Poll::Ready(Ok(n))
    }
}

/// Найменша межа обсягу потоку: дрібний архів із заголовками tar на
/// кожен запис не впирається в неї ще до заявлених розмірів.
const MIN_BUDGET: u64 = 64 << 20;

/// Розпакований потік архіву, не більший за `max_expansion` × розмір
/// архіву (і не менший за [`MIN_BUDGET`]).
async fn open_stream(path: &Path, max_expansion: u64) -> anyhow::Result<Box<dyn AsyncRead + Unpin + Send>> {
    let archive_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let budget = archive_size.saturating_mul(max_expansion).max(MIN_BUDGET);
    let inner = open_raw_stream(path).await?;
    Ok(Box::new(Bounded { inner, read: 0, budget }))
}

/// Розпакований потік архіву без межі обсягу.
async fn open_raw_stream(path: &Path) -> anyhow::Result<Box<dyn AsyncRead + Unpin + Send>> {
    let compression = compression_of(path);
    if let Compression::External(program) = compression {
        let mut child = std::process::Command::new(program)
            .arg("-dc")
            .stdin(std::fs::File::open(path)?)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|err| anyhow::anyhow!("Cannot run {program}\n{err}"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("Cannot run {program}"))?;
        let stderr = child.stderr.take().map(Unpacker::drain_stderr);
        return Ok(Box::new(Unpacker {
            program,
            child,
            stdout: futures::io::AllowStdIo::new(stdout),
            stderr,
            finished: false,
        }));
    }
    let file = smol_file(path).await?;
    Ok(match compression {
        Compression::None | Compression::External(_) => Box::new(file),
        // Усі члени gzip і всі потоки bzip2 (`pbzip2`, зліплені архіви), як
        // `bzip2 -d` у MC: типово декодер зупиняється після першого
        // (codeReview261006 #19).
        Compression::Gzip => {
            let mut decoder = async_compression::futures::bufread::GzipDecoder::new(futures::io::BufReader::new(file));
            decoder.multiple_members(true);
            Box::new(decoder)
        }
        Compression::Bzip2 => {
            let mut decoder = async_compression::futures::bufread::BzDecoder::new(futures::io::BufReader::new(file));
            decoder.multiple_members(true);
            Box::new(decoder)
        }
    })
}

async fn smol_file(path: &Path) -> anyhow::Result<futures::io::AllowStdIo<std::fs::File>> {
    let file = std::fs::File::open(path)?;
    Ok(futures::io::AllowStdIo::new(file))
}

/// Ліміти проти zip-бомб і шкідливих архівів (F-11.15, N-5.3, I-21.20).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_entries: usize,
    pub max_depth: usize,
    /// Скільки разів розпакований вміст може перевищити розмір архіву.
    pub max_expansion: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 1_000_000,
            // `node_modules` у тарболі npm буває глибоким; обмеження — від
            // зловмисного, а не від звичайного архіву.
            max_depth: 256,
            // Логи й дампи стискаються в сотні разів; індекс лише підсумовує
            // заявлені розміри, пам'яті на це не йде.
            max_expansion: 1000,
        }
    }
}

/// Ім'я запису архіву — шлях усередині архіву за I-21.3: порожні частини й
/// `.` геть (`./a`, `a//b`, `a/./b`, `a/` → `a`, `a/b`). Інакше індекс дає
/// каталог без імені чи `.`, і план копіювання приєднує його назад до того
/// самого каталогу без кінця (R-99). Абсолютний шлях лишається абсолютним —
/// його відкидає `is_safe_entry_path`.
fn entry_path(name: &str) -> String {
    let parts: Vec<&str> = name.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    let path = parts.join("/");
    if name.starts_with('/') { format!("/{path}") } else { path }
}

/// Перевіряє ім'я запису: `..` і абсолютний шлях виводять за межі цілі
/// (N-5.4, path traversal).
pub fn is_safe_entry_path(path: &str) -> bool {
    !path.starts_with('/')
        && !path.split('/').any(|part| part == "..")
        && !path.contains('\0')
}

/// Будує індекс архіву (I-21.11). Потокове стиснення не дає довільного
/// доступу, тому індекс читається одним проходом.
pub async fn read_index(archive: &Path) -> anyhow::Result<Vec<ArchiveEntry>> {
    Ok(read_index_with(archive, Limits::default()).await?.0)
}

/// Індекс і причина, з якої його обрізано (ліміти I-21.19), якщо обрізано:
/// панель має сказати, що показує не все.
pub async fn read_index_checked(archive: &Path) -> anyhow::Result<(Vec<ArchiveEntry>, Option<String>)> {
    read_index_with(archive, Limits::default()).await
}

pub async fn read_index_with(
    archive: &Path,
    limits: Limits,
) -> anyhow::Result<(Vec<ArchiveEntry>, Option<String>)> {
    let mut truncated = None;
    let archive_size = std::fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
    let mut unpacked = 0u64;
    let stream = open_stream(archive, limits.max_expansion).await?;
    let tar = async_tar::Archive::new(stream);
    let mut entries = tar.entries()?;
    let mut out = Vec::new();
    // Номер запису в потоці — рахуються всі, і пропущені теж, як у `locate`.
    let mut ordinal = 0usize;
    // Записи з іменем, пропущені теж: ліміти — і на них.
    let mut seen = 0usize;
    while let Some(entry) = entries.next().await {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if is_expansion_limit(&err) => {
                log::warn!("архів {}: підозріле розширення, обриваю", archive.display());
                truncated = Some(format!(
                    "unpacked size exceeds {} times the archive size; the rest is not shown",
                    limits.max_expansion
                ));
                break;
            }
            Err(err) => return Err(err.into()),
        };
        let this = ordinal;
        ordinal += 1;
        let header = entry.header();
        let path = entry_path(&entry_name(&entry.path_bytes()));
        if path.is_empty() {
            continue;
        }
        // Ліміти — до пропуску: інакше мільйони записів `../x` по гігабайту
        // розпаковуються й пропускаються без жодної межі.
        if seen >= limits.max_entries {
            log::warn!("архів {}: перевищено кількість записів", archive.display());
            truncated = Some(format!("only the first {} entries are shown", limits.max_entries));
            break;
        }
        seen += 1;
        let size = header.size().unwrap_or(0);
        unpacked = unpacked.saturating_add(size);
        if archive_size > 0 && unpacked / archive_size.max(1) > limits.max_expansion {
            log::warn!("архів {}: підозріле розширення, обриваю", archive.display());
            truncated = Some(format!(
                "unpacked size exceeds {} times the archive size; the rest is not shown",
                limits.max_expansion
            ));
            break;
        }
        // N-5.4: запис, що виводить за межі цілі, до індексу не потрапляє.
        if !is_safe_entry_path(&path) {
            log::warn!("архів {}: пропущено небезпечний запис {path}", archive.display());
            continue;
        }
        // Надто глибокий запис пропускається сам — решта архіву лишається.
        if path.split('/').count() > limits.max_depth {
            log::warn!("архів {}: перевищено глибину вкладеності", archive.display());
            truncated.get_or_insert_with(|| format!("entries deeper than {} levels are not shown", limits.max_depth));
            continue;
        }
        let kind = header.entry_type();
        // Ціль — тим самим правилом, що ім'я запису: байти не в UTF-8 не стають
        // U+FFFD (FL-1.4, R-396). Ціль жорсткого лінка — ім'я іншого запису,
        // тож і нормалізується так само; ціль символьного — текст лінка.
        let link = if kind.is_hard_link() {
            entry.link_name_bytes().map(|l| entry_path(&entry_name(&l)))
        } else if kind.is_symlink() {
            entry.link_name_bytes().map(|l| entry_name(&l).trim_start_matches("./").trim_end_matches('/').to_string())
        } else {
            None
        };
        let special = if kind.is_fifo() {
            Some((crate::FileType::Fifo, 0))
        } else if kind.is_character_special() || kind.is_block_special() {
            let device = |field: std::io::Result<Option<u32>>| u64::from(field.ok().flatten().unwrap_or(0));
            let rdev = libc::makedev(device(header.device_major()) as u32, device(header.device_minor()) as u32);
            Some((if kind.is_character_special() { crate::FileType::CharDev } else { crate::FileType::BlockDev }, rdev as u64))
        } else {
            None
        };
        out.push(ArchiveEntry {
            special,
            size,
            mode: header.mode().unwrap_or(0o644),
            mtime: header.mtime().unwrap_or(0) as i64,
            is_dir: kind.is_dir(),
            is_symlink: kind.is_symlink(),
            hard_link: kind.is_hard_link() && link.is_some(),
            link,
            path,
            data: Some(this),
        });
    }
    resolve_hard_links(&mut out);
    resolve_data(&mut out);
    Ok((out, truncated))
}

/// Жорстке посилання в tar — запис нульового розміру з іменем цілі: розмір
/// і права беруться із запису-цілі, вміст витягується з нього.
fn resolve_hard_links(entries: &mut [ArchiveEntry]) {
    let targets: std::collections::HashMap<String, (u64, u32)> = entries
        .iter()
        .filter(|e| !e.hard_link && !e.is_dir && !e.is_symlink)
        .map(|e| (e.path.clone(), (e.size, e.mode)))
        .collect();
    for entry in entries.iter_mut().filter(|e| e.hard_link) {
        if let Some((size, mode)) = entry.link.as_ref().and_then(|l| targets.get(l)) {
            entry.size = *size;
            entry.mode = *mode;
        }
    }
}

/// Запис із вмістом кожного шляху — як `locate`: остання версія, а якщо
/// вона — жорстке посилання, то остання версія цілі.
fn resolve_data(entries: &mut [ArchiveEntry]) {
    let last: std::collections::HashMap<String, usize> = entries.iter().enumerate().map(|(index, e)| (e.path.clone(), index)).collect();
    let data: Vec<Option<usize>> = entries
        .iter()
        .map(|entry| {
            let latest = &entries[last[&entry.path]];
            if !latest.hard_link {
                return latest.data;
            }
            let target = latest.link.as_ref().and_then(|link| last.get(link)).map(|index| &entries[*index])?;
            (!target.hard_link).then_some(target.data).flatten()
        })
        .collect();
    for (entry, data) in entries.iter_mut().zip(data) {
        entry.data = data;
    }
}

/// Номер запису tar з вмістом члена `inner` за індексом; `None` — індекс
/// його не знає (обрізаний), тоді шукає `locate`.
pub(crate) fn data_ordinal(index: &[ArchiveEntry], inner: &str) -> Option<usize> {
    index.iter().rev().find(|entry| entry.path == inner).and_then(|entry| entry.data)
}

/// Записи безпосередньо в каталозі `dir` усередині архіву.
/// Проміжні каталоги, яких немає в індексі явно, добудовуються: у tar вони
/// не обов'язкові.
pub fn entries_in(index: &[ArchiveEntry], dir: &str) -> Vec<ArchiveEntry> {
    let mut out: Vec<ArchiveEntry> = Vec::new();
    // Множини, а не перебір: великий архів із широким каталогом — сотні
    // тисяч записів на сотні підкаталогів на кожен Enter.
    let mut seen_dirs: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let explicit_dirs: std::collections::HashSet<&str> =
        index.iter().filter(|e| e.is_dir).map(|e| e.path.as_str()).collect();

    for entry in index {
        let Some(rest) = strip_prefix_dir(&entry.path, dir) else {
            continue;
        };
        match rest.split_once('/') {
            // Прямий нащадок.
            None => out.push(entry.clone()),
            // Глибший запис: показуємо проміжний каталог один раз.
            Some((first, _)) => {
                if !seen_dirs.insert(first) {
                    continue;
                }
                let path = if dir.is_empty() {
                    first.to_string()
                } else {
                    format!("{dir}/{first}")
                };
                if !explicit_dirs.contains(path.as_str()) {
                    out.push(ArchiveEntry {
                        path,
                        size: 0,
                        mode: 0o755,
                        mtime: entry.mtime,
                        is_dir: true,
                        link: None,
                        hard_link: false,
                        is_symlink: false,
                        data: None,
                        special: None,
                    });
                }
            }
        }
    }

    // Дублікати від `tar -r`: лишається остання версія — пізніші записи
    // спершу, сортування стабільне, `dedup` лишає першого.
    out.reverse();
    out.sort_by_cached_key(|e| (!e.is_dir, e.name().to_lowercase()));
    out.dedup_by(|a, b| a.path == b.path);
    out
}

/// Чи є в архіві каталог `dir`: явний запис каталогу чи добудований —
/// хтось лежить під ним (`entries_in`).
pub fn has_dir(index: &[ArchiveEntry], dir: &str) -> bool {
    dir.is_empty() || index.iter().any(|entry| (entry.is_dir && entry.path == dir) || strip_prefix_dir(&entry.path, dir).is_some_and(|rest| !rest.is_empty()))
}

fn strip_prefix_dir<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    if dir.is_empty() {
        return Some(path);
    }
    path.strip_prefix(dir)?.strip_prefix('/')
}

/// Ім'я запису архіву текстом — `name::encode` (codeReview261006-1100 WGF #46).
pub(crate) fn entry_name(bytes: &[u8]) -> String {
    crate::name::encode(bytes)
}

/// Номер запису архіву, який означає `inner` (codeReview261009 #5): ім'я
/// — байтами, як у панелі (зокрема не в UTF-8); запис, дописаний `tar -r`
/// кілька разів, — остання версія, як у `tar x`; жорстке посилання — його
/// ціль (вона в архіві завжди раніше). Один пошук для View (F3), Copy (F5) і
/// копії члена.
async fn locate(archive: &Path, inner: &str) -> crate::VfsResult<usize> {
    let protocol = |err: std::io::Error| crate::VfsError::Protocol(err.to_string());
    let mut wanted = inner.to_string();
    for _ in 0..2 {
        let stream = open_stream(archive, Limits::default().max_expansion).await.map_err(|err| crate::VfsError::Protocol(err.to_string()))?;
        let tar = async_tar::Archive::new(stream);
        let mut entries = tar.entries().map_err(protocol)?;
        let mut last: Option<(usize, Option<String>)> = None;
        let mut index = 0usize;
        while let Some(entry) = entries.next().await {
            let entry = entry.map_err(protocol)?;
            let path = entry_name(&entry.path_bytes());
            if entry_path(&path) == wanted {
                let link = entry
                    .header()
                    .entry_type()
                    .is_hard_link()
                    .then(|| entry.link_name_bytes())
                    .flatten()
                    .map(|link| entry_path(&entry_name(&link)));
                last = Some((index, link));
            }
            index += 1;
        }
        match last {
            Some((index, None)) => return Ok(index),
            Some((_, Some(link))) => wanted = link,
            None => break,
        }
    }
    Err(crate::VfsError::NotFound)
}

/// Тип вхідного потоку архіву.
type Stream = Box<dyn AsyncRead + Unpin + Send>;

/// Член архіву потоком запису tar (bigjob entities EN-2.1): без
/// розпакування в кеш — лише весь файл від початку. Запис — за `locate`,
/// той самий для View (F3), Copy (F5) і копії члена.
pub(crate) struct MemberStream {
    entry: async_tar::Entry<async_tar::Archive<Stream>>,
    /// Скільки байтів даних заявляє запис і скільки вже прочитано:
    /// `async_tar` на обрізаному архіві просто кінчає запис раніше, без
    /// помилки, і без звірки копія вийшла б тихо короткою.
    expected: u64,
    read: u64,
}

/// Розмір даних запису, як їх віддає `async_tar`: розріджений GNU —
/// справжній розмір, інакше `size` з PAX чи заголовка.
async fn entry_data_size(entry: &mut async_tar::Entry<async_tar::Archive<Stream>>) -> std::io::Result<u64> {
    let header = entry.header();
    if header.entry_type().is_gnu_sparse()
        && let Some(gnu) = header.as_gnu()
    {
        return gnu.real_size();
    }
    let mut size = header.entry_size()?;
    if let Some(pax) = entry.pax_extensions().await? {
        for extension in pax.flatten() {
            if extension.key().ok() == Some("size")
                && let Some(value) = extension.value().ok().and_then(|value| value.parse().ok())
            {
                size = value;
            }
        }
    }
    Ok(size)
}

impl MemberStream {
    /// `ordinal` — номер запису з індексу; без нього — пошук `locate`.
    pub(crate) async fn open(archive: &Path, inner: &str, ordinal: Option<usize>) -> crate::VfsResult<Self> {
        let protocol = |err: std::io::Error| crate::VfsError::Protocol(err.to_string());
        let index = match ordinal {
            Some(ordinal) => ordinal,
            None => locate(archive, inner).await?,
        };
        let stream = open_stream(archive, Limits::default().max_expansion).await.map_err(|err| crate::VfsError::Protocol(err.to_string()))?;
        let tar = async_tar::Archive::new(stream);
        let mut entries = tar.entries().map_err(protocol)?;
        let mut at = 0usize;
        while let Some(entry) = entries.next().await {
            let mut entry = entry.map_err(protocol)?;
            if at == index {
                let expected = entry_data_size(&mut entry).await.map_err(protocol)?;
                return Ok(Self { entry, expected, read: 0 });
            }
            at += 1;
        }
        Err(crate::VfsError::NotFound)
    }

    /// Наступна порція, не більша за `max`; порожня — кінець запису.
    pub(crate) async fn read(&mut self, max: usize) -> crate::VfsResult<Vec<u8>> {
        use futures::AsyncReadExt as _;
        let mut buf = vec![0u8; max];
        let mut read = 0;
        while read < max {
            let n = self.entry.read(&mut buf[read..]).await.map_err(crate::VfsError::from)?;
            if n == 0 {
                if self.read < self.expected {
                    return Err(crate::VfsError::Protocol(format!(
                        "unexpected end of archive: {} of {} bytes read",
                        self.read, self.expected
                    )));
                }
                break;
            }
            read += n;
            self.read += n as u64;
        }
        buf.truncate(read);
        Ok(buf)
    }
}

/// Точка входу для фаззингу: бере довільні байти як нестиснутий tar і
/// будує індекс із лімітами за замовчуванням. Панікує лише на справжніх
/// дефектах парсера, а не на пошкоджених даних.
pub fn fuzz_tar_index(data: &[u8]) {
    let reader = futures::io::Cursor::new(data.to_vec());
    let tar = async_tar::Archive::new(reader);
    futures::executor::block_on(async {
        let limits = Limits::default();
        let mut entries = match tar.entries() {
            Ok(e) => e,
            Err(_) => return,
        };
        let mut count = 0usize;
        while let Some(entry) = entries.next().await {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => return,
            };
            let _ = entry_name(&entry.path_bytes());
            let _ = entry.header().size();
            let _ = entry.header().mode();
            let _ = entry.header().mtime();
            count += 1;
            if count >= limits.max_entries {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;
    use std::path::PathBuf;

    /// Член архіву від початку до кінця — потоком, за номером з індексу, як
    /// копіювання; номер — той самий, що знайшов би `locate`.
    fn member(archive: &Path, inner: &str) -> Vec<u8> {
        smol::block_on(async {
            let index = read_index(archive).await.unwrap();
            let ordinal = data_ordinal(&index, inner);
            assert_eq!(ordinal, Some(locate(archive, inner).await.unwrap()), "індекс і locate — той самий запис");
            let mut stream = MemberStream::open(archive, inner, ordinal).await.unwrap();
            let mut all = Vec::new();
            loop {
                let chunk = stream.read(4096).await.unwrap();
                if chunk.is_empty() {
                    return all;
                }
                all.extend_from_slice(&chunk);
            }
        })
    }

    fn make_tar(dir: &Path, compress: bool) -> PathBuf {
        let source = dir.join("джерело");
        std::fs::create_dir_all(source.join("під")).unwrap();
        std::fs::write(source.join("верх.txt"), "верхній").unwrap();
        std::fs::write(source.join("під/глибокий.txt"), "глибокий").unwrap();
        let name = if compress { "архів.tar.gz" } else { "архів.tar" };
        let archive = dir.join(name);
        let mut command = std::process::Command::new("tar");
        command.arg(if compress { "-czf" } else { "-cf" });
        command
            .arg(&archive)
            .arg("-C")
            .arg(&source)
            .arg(".");
        assert!(command.status().unwrap().success(), "tar має зібратися");
        archive
    }

    #[test]
    fn читає_індекс_звичайного_tar() {
        let dir = tempfile::tempdir().unwrap();
        let archive = make_tar(dir.path(), false);
        let index = smol::block_on(read_index(&archive)).unwrap();
        assert!(index.iter().any(|e| e.path == "верх.txt"));
        assert!(index.iter().any(|e| e.path == "під/глибокий.txt"));
    }

    #[test]
    fn читає_індекс_стиснутого_tar() {
        let dir = tempfile::tempdir().unwrap();
        let archive = make_tar(dir.path(), true);
        let index = smol::block_on(read_index(&archive)).unwrap();
        assert!(index.iter().any(|e| e.path == "верх.txt"));
    }

    #[test]
    fn читає_tar_стиснутий_зовнішньою_програмою() {
        for (program, suffix) in [("xz", "xz"), ("zstd", "zst"), ("lz4", "lz4"), ("lzip", "lz"), ("lzop", "lzo")] {
            if std::process::Command::new(program).arg("-V").output().is_err() {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let plain = make_tar(dir.path(), false);
            let archive = dir.path().join(format!("архів.tar.{suffix}"));
            let status = std::process::Command::new(program)
                .arg("-c")
                .stdin(std::fs::File::open(&plain).unwrap())
                .stdout(std::fs::File::create(&archive).unwrap())
                .status()
                .unwrap();
            assert!(status.success());
            assert!(is_archive(&archive));
            assert_eq!(compression_of(&archive), Compression::External(program));
            let index = smol::block_on(read_index(&archive)).unwrap();
            assert!(index.iter().any(|e| e.path == "верх.txt"), "{program}");
            assert_eq!(member(&archive, "верх.txt"), "верхній".as_bytes());
        }
    }

    /// Архів із одним файлом `великий` на `size` байтів, що не стискаються.
    fn make_big_tar(dir: &Path, size: usize) -> PathBuf {
        let source = dir.join("src");
        std::fs::create_dir(&source).unwrap();
        let mut seed = 0x2545_f491_u32;
        let data: Vec<u8> = (0..size)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        std::fs::write(source.join("великий"), data).unwrap();
        let archive = dir.join("a.tar");
        assert!(std::process::Command::new("tar").arg("-cf").arg(&archive).arg("-C").arg(&source).arg("великий").status().unwrap().success());
        archive
    }

    /// Читає член до кінця; перша помилка — результат.
    fn read_member(archive: &Path, inner: &str, ordinal: Option<usize>) -> crate::VfsResult<Vec<u8>> {
        smol::block_on(async {
            let mut stream = MemberStream::open(archive, inner, ordinal).await?;
            let mut all = Vec::new();
            loop {
                let chunk = stream.read(4096).await?;
                if chunk.is_empty() {
                    return Ok(all);
                }
                all.extend_from_slice(&chunk);
            }
        })
    }

    /// Обрізаний архів: запис кінчається раніше, ніж заявлено, — помилка,
    /// а не тихо короткий файл.
    #[test]
    fn обрізаний_член_дає_помилку() {
        let dir = tempfile::tempdir().unwrap();
        let archive = make_big_tar(dir.path(), 100_000);
        let file = std::fs::OpenOptions::new().write(true).open(&archive).unwrap();
        file.set_len(512 + 50_000).unwrap();
        drop(file);
        let err = read_member(&archive, "великий", Some(0)).unwrap_err();
        assert!(matches!(&err, crate::VfsError::Protocol(text) if text.contains("unexpected end")), "{err:?}");
    }

    /// Розпаковувач, що впав на обрізаному стисненому архіві, — помилка
    /// читання з його кодом і stderr, а не кінець потоку.
    #[test]
    fn збій_розпаковувача_дає_помилку() {
        if std::process::Command::new("xz").arg("-V").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let plain = make_big_tar(dir.path(), 200_000);
        let archive = dir.path().join("a.tar.xz");
        let status = std::process::Command::new("xz")
            .arg("-c")
            .stdin(std::fs::File::open(&plain).unwrap())
            .stdout(std::fs::File::create(&archive).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let len = std::fs::metadata(&archive).unwrap().len();
        let file = std::fs::OpenOptions::new().write(true).open(&archive).unwrap();
        file.set_len(len / 2).unwrap();
        drop(file);
        let err = smol::block_on(async {
            use futures::AsyncReadExt as _;
            let mut stream = open_raw_stream(&archive).await.unwrap();
            let mut all = Vec::new();
            stream.read_to_end(&mut all).await.unwrap_err()
        });
        assert!(err.to_string().starts_with("xz failed"), "{err}");
        assert!(read_member(&archive, "великий", Some(0)).is_err());
    }

    /// Жорстке посилання — розмір і вміст цілі, симлінк — з ціллю.
    #[test]
    fn жорстке_посилання_і_симлінк() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("src");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("a.txt"), "вміст").unwrap();
        std::fs::hard_link(source.join("a.txt"), source.join("b.txt")).unwrap();
        std::os::unix::fs::symlink("a.txt", source.join("l")).unwrap();
        let archive = dir.path().join("x.tar");
        let status = std::process::Command::new("tar")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(&source)
            .args(["a.txt", "b.txt", "l"])
            .status()
            .unwrap();
        assert!(status.success());
        let index = smol::block_on(read_index(&archive)).unwrap();
        let b = index.iter().find(|e| e.path == "b.txt").unwrap();
        assert!(b.hard_link);
        assert_eq!(b.size, "вміст".len() as u64);
        let l = index.iter().find(|e| e.path == "l").unwrap();
        assert_eq!(l.link.as_deref(), Some("a.txt"));
        assert_eq!(member(&archive, "b.txt"), "вміст".as_bytes(), "жорстке посилання — його ціль");
    }

    /// 261006 #19: tar, стиснений кількома потоками bzip2 (як `pbzip2`), —
    /// увесь архів, а не перший потік.
    #[test]
    fn кілька_потоків_bzip2() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("a.txt"), "a".repeat(5000)).unwrap();
        std::fs::write(src.join("b.txt"), "b").unwrap();
        let archive = dir.path().join("m.tar.bz2");
        let script = format!(
            "tar -cf {d}/m.tar -C {s} a.txt b.txt && head -c 4096 {d}/m.tar | bzip2 > {a} && tail -c +4097 {d}/m.tar | bzip2 >> {a}",
            d = dir.path().display(),
            s = src.display(),
            a = archive.display()
        );
        assert!(std::process::Command::new("sh").arg("-c").arg(script).status().unwrap().success());
        let index = smol::block_on(read_index(&archive)).unwrap();
        let names: Vec<_> = index.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
    }

    /// 1100 WGF #46: після `tar -r` — остання версія; ім'я не в UTF-8 не
    /// зливається з іншим.
    #[test]
    fn остання_версія_і_сирі_імена() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir(&src).unwrap();
        let archive = dir.path().join("r.tar");
        std::fs::write(src.join("f"), "стара").unwrap();
        for bad in [b"x\xff".as_slice(), b"x\xfe".as_slice()] {
            std::fs::write(src.join(std::ffi::OsStr::from_bytes(bad)), "сире").unwrap();
        }
        assert!(std::process::Command::new("tar").arg("-cf").arg(&archive).arg("-C").arg(&src).arg(".").status().unwrap().success());
        std::fs::write(src.join("f"), "нова").unwrap();
        assert!(std::process::Command::new("tar").arg("-rf").arg(&archive).arg("-C").arg(&src).arg("./f").status().unwrap().success());
        let index = smol::block_on(read_index(&archive)).unwrap();
        assert_eq!(index.iter().filter(|e| e.path.starts_with('x')).count(), 2);
        let shown = entries_in(&index, "");
        let f = shown.iter().find(|e| e.path == "f").unwrap();
        assert_eq!(f.size, "нова".len() as u64);
        assert_eq!(member(&archive, "f"), "нова".as_bytes());
    }

    #[test]
    fn показує_лише_прямих_нащадків() {
        let dir = tempfile::tempdir().unwrap();
        let archive = make_tar(dir.path(), false);
        let index = smol::block_on(read_index(&archive)).unwrap();

        let root = entries_in(&index, "");
        let names: Vec<_> = root.iter().map(|e| e.name().to_string()).collect();
        assert!(names.contains(&"верх.txt".to_string()));
        assert!(names.contains(&"під".to_string()));
        assert!(!names.contains(&"глибокий.txt".to_string()), "глибше не показуємо");

        let inner = entries_in(&index, "під");
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].name(), "глибокий.txt");

        // Каталог, якого нема, і файл — не каталоги (codeReviewCases261122 R-31).
        assert!(has_dir(&index, "") && has_dir(&index, "під"));
        assert!(!has_dir(&index, "нема"));
        assert!(!has_dir(&index, "верх.txt"));
        assert!(!has_dir(&index, "пі"), "префікс імені — не каталог");
    }

    #[test]
    fn небезпечні_записи_відкидаються() {
        assert!(!is_safe_entry_path("../назовні"));
        assert!(!is_safe_entry_path("/абсолютний"));
        assert!(!is_safe_entry_path("під/../../назовні"));
        assert!(is_safe_entry_path("під/файл"));
        // R-99: порожні частини й `.` — геть, `..` лишається для відмови.
        assert_eq!(entry_path("./a//b/./c/"), "a/b/c");
        assert_eq!(entry_path("a/./"), "a");
        assert_eq!(entry_path("./"), "");
        assert_eq!(entry_path("/a//b"), "/a/b");
        assert!(!is_safe_entry_path(&entry_path("a/./../../b")));
    }

    #[test]
    fn архів_із_виходом_за_межі_не_показує_такий_запис() {
        let dir = tempfile::tempdir().unwrap();
        let payload = dir.path().join("зовні.txt");
        std::fs::write(&payload, "шкідливе").unwrap();
        let archive = dir.path().join("злий.tar");
        // tar сам дозволяє покласти запис із `../` у імені.
        let status = std::process::Command::new("tar")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.path())
            .arg("--transform")
            .arg("s|зовні.txt|../зовні.txt|")
            .arg("зовні.txt")
            .status()
            .unwrap();
        assert!(status.success());
        let index = smol::block_on(read_index(&archive)).unwrap();
        assert!(
            index.iter().all(|e| !e.path.contains("..")),
            "записи з `..` не мають потрапляти в індекс"
        );
    }

    #[test]
    fn ліміт_кількості_записів_обриває_індекс() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("багато");
        std::fs::create_dir(&source).unwrap();
        for i in 0..20 {
            std::fs::write(source.join(format!("f{i}")), "x").unwrap();
        }
        let archive = dir.path().join("багато.tar");
        assert!(
            std::process::Command::new("tar")
                .args(["-cf"])
                .arg(&archive)
                .arg("-C")
                .arg(&source)
                .arg(".")
                .status()
                .unwrap()
                .success()
        );
        let limits = Limits {
            max_entries: 5,
            ..Default::default()
        };
        let (index, truncated) = smol::block_on(read_index_with(&archive, limits)).unwrap();
        assert_eq!(index.len(), 5);
        assert!(truncated.is_some(), "обрізаний індекс має про це сказати");
    }

    /// Заголовок ustar запису `name` типу `kind` із заявленим розміром `size`.
    fn raw_header(name: &[u8], size: u64, kind: u8) -> [u8; 512] {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name);
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        // Дванадцять вісімкових цифр без нуля в кінці, як у GNU tar: 10 ГБ
        // інакше не вміщаються.
        h[124..136].copy_from_slice(format!("{size:012o}").as_bytes());
        h[136..148].copy_from_slice(b"00000000000\0");
        h[156] = kind;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        h
    }

    /// Заголовок GNU long name на 10 ГБ: `async_tar` читає його сам, цілком
    /// у пам'ять, — межа обсягу потоку обриває індекс, а не пам'ять Opsbox.
    #[test]
    fn довге_ім_я_на_гігабайти_обриває_індекс() {
        use std::io::{Read as _, Write as _};
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("bomb.tar.gz");
        let mut gzip = std::process::Command::new("gzip")
            .arg("-1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::fs::File::create(&archive).unwrap())
            .spawn()
            .unwrap();
        let mut stdin = gzip.stdin.take().unwrap();
        stdin.write_all(&raw_header(b"././@LongLink", 10 << 30, b'L')).unwrap();
        // Більше за найменшу межу потоку: 100 МБ нулів замість 10 ГБ.
        std::io::copy(&mut std::io::repeat(0).take(100 << 20), &mut stdin).unwrap();
        drop(stdin);
        assert!(gzip.wait().unwrap().success());
        let limits = Limits {
            max_expansion: 10,
            ..Default::default()
        };
        let (index, truncated) = smol::block_on(read_index_with(&archive, limits)).unwrap();
        assert!(index.is_empty());
        assert!(truncated.is_some_and(|reason| reason.contains("unpacked size")));
    }

    /// Пропущені записи `../x` рахуються в ліміт кількості.
    #[test]
    fn пропущені_записи_рахуються_в_ліміт() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("dots.tar");
        let mut data = Vec::new();
        for i in 0..20 {
            data.extend_from_slice(&raw_header(format!("../x{i}").as_bytes(), 0, b'0'));
        }
        data.extend_from_slice(&[0u8; 1024]);
        std::fs::write(&archive, data).unwrap();
        let limits = Limits {
            max_entries: 5,
            ..Default::default()
        };
        let (index, truncated) = smol::block_on(read_index_with(&archive, limits)).unwrap();
        assert!(index.is_empty());
        assert!(truncated.is_some_and(|reason| reason.contains("entries")));
    }

    #[test]
    fn синтаксис_шляху_як_у_mc() {
        assert_eq!(
            display_path(Path::new("/tmp/a.tar"), "під/файл"),
            "/tmp/a.tar/utar://під/файл"
        );
    }

    #[test]
    fn розпізнає_архіви_за_іменем() {
        assert!(is_archive(Path::new("/tmp/a.tar.gz")));
        assert!(is_archive(Path::new("/tmp/a.tgz")));
        assert!(!is_archive(Path::new("/tmp/a.txt")));
    }

    /// Фаззинг-ціль не панікує на порожніх і довільних байтах (I-23.11).
    #[test]
    fn fuzz_tar_не_панікує() {
        fuzz_tar_index(&[]);
        fuzz_tar_index(&[0xff; 512]);
        fuzz_tar_index(b"not a tar at all");
        fuzz_tar_index(&[0; 1024]);
    }
}
