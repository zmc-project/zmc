//! Відкриті об'єкти місць (bigjob entities EN-1): відкритий архів
//! (`OpenArchive`) і відкритий документ Markdown (`OpenMarkdown`) — пара
//! «ключ місця + відбиток». Реєстр відкритих об'єктів один; закріплення
//! (`hold`) тримає ключ, робота (`ArchiveRef`) — конкретну версію.
//!
//! Об'єкт «у роботі», коли його ключ закріплений або його хтось читає
//! (`strong_count > 1`). Звільнення — реєстр відпускає сильний вказівник і
//! лишає `Weak`: хто ще читає стару версію, дочитує її, а нове відкриття
//! того самого місця бере живий об'єкт лише за збігу відбитка.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use crate::{Meta, Stamp, TempDir, VfsError, VfsPath, VfsResult};

/// Лічильник уживання для LRU.
fn next_use() -> u64 {
    static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    CLOCK.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Скільки відкритих архівів і документів тримати (індекс великого архіву —
/// мегабайти записів).
const OPEN_LIMIT: usize = 8;

/// Скільки розпакованих членів тримати на всі архіви разом.
const MEMBER_LIMIT: usize = 8;

/// Архів без роботи довше за це звільняється (FL-1.2, DR-197; OP-2.4), як
/// `vfs_timeout` MC. Закріплений простій не звільняє.
pub(crate) const ARCHIVE_IDLE: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Відкритий архів (місце — ключ реєстру): локальний файл (сам архів на
/// диску чи копія з сервера), відбиток оригіналу, індекс і розпаковані
/// члени.
pub(crate) struct OpenArchive {
    stamp: Stamp,
    local: PathBuf,
    /// Копія архіву, що лежить не на диску: її каталог живе з об'єктом.
    _copy: Option<TempDir>,
    pub(crate) index: Arc<Vec<crate::ArchiveEntry>>,
    pub(crate) truncated: Option<String>,
    /// Розпаковані члени (читання з довільного місця): ім'я в архіві —
    /// копія чи розпакування, що йде (TS-5.2).
    members: Mutex<HashMap<String, Member>>,
    /// Коли з архівом востаннє закінчили працювати.
    last: Mutex<Instant>,
}

/// Слот члена: розпаковується (тих, хто чекає, будить той, хто розпаковує)
/// чи готовий.
enum Member {
    Unpacking(Vec<futures::channel::oneshot::Sender<()>>),
    Ready { _dir: TempDir, path: PathBuf, used: u64 },
}

/// Розпакування члена, яке веде цей виклик: за будь-якого кінця без
/// готової копії `Drop` прибирає слот і будить тих, хто чекає, — вони
/// розпаковують самі (як `Opening` реєстру).
struct Unpacking<'a> {
    archive: &'a OpenArchive,
    inner: String,
    done: bool,
}

impl Unpacking<'_> {
    fn finish(mut self, dir: TempDir, path: PathBuf) {
        self.done = true;
        if let Ok(mut members) = self.archive.members.lock()
            && let Some(Member::Unpacking(waiters)) = members.insert(self.inner.clone(), Member::Ready { _dir: dir, path, used: next_use() })
        {
            for waiter in waiters {
                let _ = waiter.send(());
            }
        }
    }
}

impl Drop for Unpacking<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Ok(mut members) = self.archive.members.lock()
            && let Some(Member::Unpacking(waiters)) = members.remove(&self.inner)
        {
            for waiter in waiters {
                let _ = waiter.send(());
            }
        }
    }
}

impl OpenArchive {
    pub(crate) fn local(&self) -> &Path {
        &self.local
    }

    fn touch(&self) {
        if let Ok(mut last) = self.last.lock() {
            *last = Instant::now();
        }
    }

    /// Розпакований член `inner` — з кешу чи щойно: копія для читання з
    /// довільного місця (переглядач, Resume). Межа `MEMBER_LIMIT` — на всі
    /// архіви: читач тримає відкритий дескриптор, тож витіснення безпечне.
    /// Розпакування йде фазою передачі `transfer`: хід, Abort і Suspend
    /// діють (codeReview261012 R-13). Два одночасні читання розпаковують
    /// член раз: друге чекає на слот першого (TS-5.2, R-40); свого Abort той,
    /// хто чекає, не бачить, доки розпакування не скінчиться.
    pub(crate) async fn member(this: &ArchiveRef, inner: &str, transfer: &crate::Transfer) -> VfsResult<PathBuf> {
        let unpacking = loop {
            let waiting = {
                let Ok(mut members) = this.members.lock() else { return Err(VfsError::Protocol("poisoned".into())) };
                match members.get_mut(inner) {
                    Some(Member::Ready { path, used, .. }) if path.exists() => {
                        *used = next_use();
                        return Ok(path.clone());
                    }
                    Some(Member::Unpacking(waiters)) => {
                        let (tx, rx) = futures::channel::oneshot::channel();
                        waiters.push(tx);
                        Some(rx)
                    }
                    _ => {
                        members.insert(inner.to_string(), Member::Unpacking(Vec::new()));
                        None
                    }
                }
            };
            match waiting {
                Some(woken) => {
                    let _ = woken.await;
                }
                None => break Unpacking { archive: this, inner: inner.to_string(), done: false },
            }
        };
        let dir = TempDir::new()?;
        let path = dir.path().join(inner.rsplit('/').next().unwrap_or("file"));
        let source = crate::Source::member(this.clone(), inner).await?;
        let t = transfer.phase();
        let target = crate::Target::open(&VfsPath::Local(path.clone()), crate::WriteMode::Replace, crate::TransferOptions::default(), t.report.clone()).await?;
        crate::pump(source, target, &t).await.map_err(|err| err.error)?;
        unpacking.finish(dir, path.clone());
        trim_members();
        Ok(path)
    }
}

/// Відкритий документ Markdown: байти документа й індекс розділів (MD-4.2).
pub(crate) struct OpenMarkdown {
    stamp: Stamp,
    pub(crate) meta: Meta,
    pub(crate) doc: Arc<Vec<u8>>,
    pub(crate) index: Arc<Vec<crate::markdown::MdEntry>>,
}

/// Робота з конкретною версією архіву: поки клон живе, архів «у роботі»;
/// `Drop` ставить мітку кінця роботи — від неї рахується простій (OP-2.6).
#[derive(Clone)]
pub(crate) struct ArchiveRef(Arc<OpenArchive>);

impl std::ops::Deref for ArchiveRef {
    type Target = OpenArchive;

    fn deref(&self) -> &OpenArchive {
        &self.0
    }
}

impl Drop for ArchiveRef {
    fn drop(&mut self) {
        self.0.touch();
    }
}

#[derive(Clone)]
enum Obj {
    Archive(Arc<OpenArchive>),
    Markdown(Arc<OpenMarkdown>),
}

enum WeakObj {
    Archive(Weak<OpenArchive>),
    Markdown(Weak<OpenMarkdown>),
}

impl Obj {
    fn downgrade(&self) -> WeakObj {
        match self {
            Obj::Archive(a) => WeakObj::Archive(Arc::downgrade(a)),
            Obj::Markdown(m) => WeakObj::Markdown(Arc::downgrade(m)),
        }
    }

    /// Хтось, крім реєстру, з об'єктом працює.
    fn busy(&self) -> bool {
        match self {
            Obj::Archive(a) => Arc::strong_count(a) > 1,
            Obj::Markdown(m) => Arc::strong_count(m) > 1,
        }
    }
}

impl WeakObj {
    fn upgrade(&self) -> Option<Obj> {
        match self {
            WeakObj::Archive(a) => a.upgrade().map(Obj::Archive),
            WeakObj::Markdown(m) => m.upgrade().map(Obj::Markdown),
        }
    }
}

enum State {
    /// Відкриття йде; тих, хто чекає, будить охоронець власника.
    Opening(Vec<futures::channel::oneshot::Sender<()>>),
    Open {
        /// `None` — звільнено: доживає з тими, хто його ще читає.
        strong: Option<Obj>,
        weak: WeakObj,
        used: u64,
    },
}

/// Реєстр відкритих об'єктів: ключ — корінь місця (`…/utar://`,
/// `…/md://`).
fn registry() -> &'static Mutex<HashMap<VfsPath, State>> {
    static REGISTRY: OnceLock<Mutex<HashMap<VfsPath, State>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

fn archive_key(file: &VfsPath) -> VfsPath {
    VfsPath::Archive { file: Box::new(file.clone()), inner: String::new() }
}

fn markdown_key(file: &VfsPath) -> VfsPath {
    VfsPath::Markdown { file: Box::new(file.clone()), inner: String::new() }
}

/// Файл, на якому стоїть ключ реєстру.
fn key_file(key: &VfsPath) -> Option<&VfsPath> {
    match key {
        VfsPath::Archive { file, .. } | VfsPath::Markdown { file, .. } => Some(file),
        _ => None,
    }
}

enum Lookup {
    Found(Obj),
    Wait(futures::channel::oneshot::Receiver<()>),
    Mine(Opening),
}

/// Відкриття, яке веде цей виклик: за будь-якого кінця — готово, помилка,
/// скасування, кинутий future — `Drop` прибирає слот і будить тих, хто
/// чекає; без готового об'єкта вони відкривають самі.
struct Opening {
    key: VfsPath,
    done: bool,
}

impl Opening {
    fn finish(mut self, obj: Obj) {
        self.done = true;
        if let Ok(mut registry) = registry().lock() {
            let waiters = match registry.insert(self.key.clone(), State::Open { weak: obj.downgrade(), strong: Some(obj), used: next_use() }) {
                Some(State::Opening(waiters)) => waiters,
                _ => Vec::new(),
            };
            for waiter in waiters {
                let _ = waiter.send(());
            }
            trim_open(&mut registry);
        }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Ok(mut registry) = registry().lock()
            && let Some(State::Opening(waiters)) = registry.remove(&self.key)
        {
            for waiter in waiters {
                let _ = waiter.send(());
            }
        }
    }
}

/// Живий об'єкт за ключем, якщо `accept` його бере; інакше — чекати чужого
/// відкриття чи вести своє.
fn lookup(key: &VfsPath, accept: impl Fn(&Obj) -> bool) -> Lookup {
    let Ok(mut registry) = registry().lock() else {
        return Lookup::Mine(Opening { key: key.clone(), done: true });
    };
    match registry.get_mut(key) {
        Some(State::Opening(waiters)) => {
            let (tx, rx) = futures::channel::oneshot::channel();
            waiters.push(tx);
            return Lookup::Wait(rx);
        }
        Some(State::Open { strong, weak, used }) => {
            if let Some(obj) = weak.upgrade()
                && accept(&obj)
            {
                *used = next_use();
                *strong = Some(obj.clone());
                return Lookup::Found(obj);
            }
        }
        None => {}
    }
    registry.insert(key.clone(), State::Opening(Vec::new()));
    Lookup::Mine(Opening { key: key.clone(), done: false })
}

/// Об'єкт за ключем: живий, що підходить, чужий, щойно відкритий, чи свій.
async fn open_object<F, Fut>(key: VfsPath, accept: impl Fn(&Obj) -> bool, build: F) -> VfsResult<Obj>
where
    F: Fn() -> Fut,
    Fut: Future<Output = VfsResult<Obj>>,
{
    loop {
        match lookup(&key, &accept) {
            Lookup::Found(obj) => return Ok(obj),
            Lookup::Wait(woken) => {
                let _ = woken.await;
            }
            Lookup::Mine(opening) => {
                let obj = build().await?;
                opening.finish(obj.clone());
                return Ok(obj);
            }
        }
    }
}

/// Відкритий архів `file` (OP-2.4): архів, що лежить не на диску, —
/// копією, яку завантажує `transfer`, якщо вона є (хід, Abort і Suspend
/// передачі діють і тут). Друге відкриття того самого архіву чекає на
/// перше, а не робить другої копії.
pub(crate) async fn open_archive(file: &VfsPath, transfer: &crate::Transfer) -> VfsResult<ArchiveRef> {
    let stamp = Stamp::of(&Box::pin(crate::metadata(file, true)).await?);
    let accept = |obj: &Obj| matches!(obj, Obj::Archive(a) if a.stamp == stamp);
    let build = || async {
        let (local, copy) = match file {
            VfsPath::Local(path) => (path.clone(), None),
            _ => {
                let dir = TempDir::new()?;
                let local = dir.path().join(file.file_name().unwrap_or_else(|| "archive".into()));
                // Внутрішня копія джерела — під своїм звітом: вона не робить
                // ціль недописаною (OP-2.4).
                let t = transfer.phase();
                let target = crate::Target::open(&VfsPath::Local(local.clone()), crate::WriteMode::Replace, crate::TransferOptions::default(), t.report.clone()).await?;
                let source = Box::pin(crate::Source::open(file, crate::Access::Stream { from: 0 }, &t)).await?;
                crate::pump(source, target, &t).await.map_err(|err| err.error)?;
                (local, Some(dir))
            }
        };
        let (index, truncated) = crate::read_index_checked(&local).await.map_err(|err| VfsError::Protocol(err.to_string()))?;
        start_sweeper();
        Ok(Obj::Archive(Arc::new(OpenArchive {
            stamp,
            local,
            _copy: copy,
            index: Arc::new(index),
            truncated,
            members: Mutex::new(HashMap::new()),
            last: Mutex::new(Instant::now()),
        })))
    };
    match open_object(archive_key(file), accept, build).await? {
        Obj::Archive(archive) => Ok(ArchiveRef(archive)),
        Obj::Markdown(_) => Err(VfsError::Unsupported),
    }
}

/// Індекс архіву і причина, з якої його обрізано (ліміти I-21.19).
pub async fn archive_index(file: &VfsPath) -> VfsResult<(Arc<Vec<crate::ArchiveEntry>>, Option<String>)> {
    let archive = open_archive(file, &crate::Transfer::quiet()).await?;
    Ok((archive.index.clone(), archive.truncated.clone()))
}

/// Документ, прочитаний із файла зараз: відбиток `meta` — узятий до
/// читання, тож зміна посеред читання дасть відбиток, що не збігається з
/// файлом, а не знімок чужих байтів під своїм відбитком.
async fn read_markdown(file: &VfsPath, meta: Meta) -> VfsResult<Arc<OpenMarkdown>> {
    let doc = Arc::new(Box::pin(crate::read_all(file)).await?);
    let index = Arc::new(crate::markdown::index(&doc).map_err(|_| VfsError::Io("Document is not UTF-8".into()))?);
    Ok(Arc::new(OpenMarkdown { stamp: Stamp::of(&meta), meta, doc, index }))
}

/// Знімок документа `file` у реєстрі; нема — документ, яким він є зараз
/// (MD-10.1). Відбиток файла цей виклик не звіряє: знімок — те, що людина
/// бачила в панелі, і stat, перегляд, правка й вирізання розділу працюють із
/// ним (DR-171). Оновлює знімок лише панель (`markdown_shown`, SPEC
/// section-write SW-2.1).
pub(crate) async fn markdown_snapshot(file: &VfsPath) -> VfsResult<Arc<OpenMarkdown>> {
    let accept = |obj: &Obj| matches!(obj, Obj::Markdown(_));
    let build = || async { Ok(Obj::Markdown(read_markdown(file, Box::pin(crate::metadata(file, true)).await?).await?)) };
    match open_object(markdown_key(file), accept, build).await? {
        Obj::Markdown(doc) => Ok(doc),
        Obj::Archive(_) => Err(VfsError::Unsupported),
    }
}

/// Документ `file`, який зараз покаже панель: незмінений не розбирається
/// вдруге, змінений — заново, і знімок реєстру стає ним (MD-10.1). Кличе
/// лише каталог панелі (`read_dir_shown`).
pub(crate) async fn markdown_shown(file: &VfsPath) -> VfsResult<Arc<OpenMarkdown>> {
    let meta = Box::pin(crate::metadata(file, true)).await?;
    let wanted = Stamp::of(&meta);
    let accept = |obj: &Obj| matches!(obj, Obj::Markdown(m) if m.stamp == wanted);
    let build = || async { Ok(Obj::Markdown(read_markdown(file, meta.clone()).await?)) };
    match open_object(markdown_key(file), accept, build).await? {
        Obj::Markdown(doc) => Ok(doc),
        Obj::Archive(_) => Err(VfsError::Unsupported),
    }
}

/// Знімок у реєстрі, не чіпаючи ні LRU, ні знімка.
fn registered(file: &VfsPath) -> Option<Arc<OpenMarkdown>> {
    let registry = registry().lock().ok()?;
    match registry.get(&markdown_key(file)) {
        Some(State::Open { weak: WeakObj::Markdown(doc), .. }) => doc.upgrade(),
        _ => None,
    }
}

/// Документ і індекс, які бачила людина, — лише якщо документ відтоді не
/// змінився (MD-9.2). Знімка нема чи документ інший — `Document has
/// changed`, і нічого не пишеться. Для F6 і F8: їхні імена — з каталогу
/// панелі, тобто зі знімка реєстру.
pub(crate) async fn markdown_unchanged(file: &VfsPath) -> VfsResult<Arc<OpenMarkdown>> {
    let meta = Box::pin(crate::metadata(file, true)).await?;
    match registered(file) {
        Some(doc) if doc.stamp == Stamp::of(&meta) => Ok(doc),
        _ => Err(VfsError::Io(DOCUMENT_CHANGED.into())),
    }
}

/// Документ для запису розділу (SPEC section-write SW-1.2): знімок
/// реєстру — квитки писців узято з нього, — а нема (LRU, Free VFSs now,
/// простій) — документ, прочитаний для цього запису. Прочитаний у реєстр не
/// кладеться: знімок панелі лишається тим, що людина бачила.
pub(crate) async fn markdown_current(file: &VfsPath) -> VfsResult<Arc<OpenMarkdown>> {
    match registered(file) {
        Some(doc) => Ok(doc),
        None => read_markdown(file, Box::pin(crate::metadata(file, true)).await?).await,
    }
}

/// Відмова запису документа, зміненого відтоді, як людина його бачила
/// (MD-9.2).
pub(crate) const DOCUMENT_CHANGED: &str = "Document has changed";

impl OpenMarkdown {
    /// Документ на диску досі той, що в знімку (MD-9.2): інакше — `Document
    /// has changed`, і нічого не пишеться. Звірка — в мить запису.
    pub(crate) async fn unchanged(&self, file: &VfsPath) -> VfsResult<()> {
        let meta = Box::pin(crate::metadata(file, true)).await?;
        if Stamp::of(&meta) == self.stamp {
            Ok(())
        } else {
            Err(VfsError::Io(DOCUMENT_CHANGED.into()))
        }
    }
}

/// Записаний документ — індекс заново за першим читанням (MD-9.3).
pub(crate) fn markdown_forget(file: &VfsPath) {
    if let Ok(mut registry) = registry().lock() {
        registry.remove(&markdown_key(file));
    }
}

/// Архіви й документи Markdown, відкриті зараз (Active VFS, B-045,
/// MD-10.1) — коренями (`…/utar://`, `…/md://`), від щойно вжитого.
pub fn cached_archives() -> Vec<VfsPath> {
    let Ok(registry) = registry().lock() else { return Vec::new() };
    let mut open: Vec<(u64, VfsPath)> = registry
        .iter()
        .filter_map(|(key, state)| match state {
            State::Open { weak, used, .. } if weak.upgrade().is_some() => Some((*used, key.clone())),
            _ => None,
        })
        .collect();
    open.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
    open.into_iter().map(|(_, key)| key).collect()
}

/// Чи ключ закріплений (`hold`).
fn is_held(key: &VfsPath, held: &[VfsPath]) -> bool {
    key_file(key).is_some_and(|file| held.contains(file))
}

/// Звільняє в реєстрі те, для чого `gone`; живий об'єкт доживає з тими, хто
/// його ще читає.
fn release(registry: &mut HashMap<VfsPath, State>, gone: impl Fn(&VfsPath, &Obj) -> bool) {
    registry.retain(|key, state| match state {
        State::Opening(_) => true,
        State::Open { strong, weak, .. } => {
            if let Some(obj) = strong.as_ref()
                && gone(key, obj)
            {
                *strong = None;
            }
            strong.is_some() || weak.upgrade().is_some()
        }
    });
}

/// LRU: понад межу кожного роду витісняється найдавніше незакріплене й не
/// зайняте.
fn trim_open(registry: &mut HashMap<VfsPath, State>) {
    let held = held();
    for archives in [true, false] {
        loop {
            let open: Vec<(u64, VfsPath, bool)> = registry
                .iter()
                .filter_map(|(key, state)| match state {
                    State::Open { strong: Some(obj), used, .. } if matches!(obj, Obj::Archive(_)) == archives => {
                        Some((*used, key.clone(), !obj.busy() && !is_held(key, &held)))
                    }
                    _ => None,
                })
                .collect();
            if open.len() <= OPEN_LIMIT {
                break;
            }
            let Some((_, oldest, _)) = open.iter().filter(|(_, _, free)| *free).min_by_key(|(used, _, _)| *used) else { break };
            let oldest = oldest.clone();
            release(registry, |key, _| *key == oldest);
        }
    }
}

/// Межа розпакованих членів на всі живі архіви: найдавніші — геть.
fn trim_members() {
    let archives: Vec<Arc<OpenArchive>> = registry()
        .lock()
        .map(|registry| {
            registry
                .values()
                .filter_map(|state| match state {
                    State::Open { weak: WeakObj::Archive(a), .. } => a.upgrade(),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    loop {
        let mut all: Vec<(u64, usize, String)> = Vec::new();
        for (at, archive) in archives.iter().enumerate() {
            if let Ok(members) = archive.members.lock() {
                all.extend(members.iter().filter_map(|(inner, member)| match member {
                    Member::Ready { used, .. } => Some((*used, at, inner.clone())),
                    Member::Unpacking(_) => None,
                }));
            }
        }
        if all.len() <= MEMBER_LIMIT {
            return;
        }
        let Some((_, at, inner)) = all.into_iter().min_by_key(|(used, _, _)| *used) else { return };
        let gone = archives[at].members.lock().ok().and_then(|mut members| members.remove(&inner));
        drop(gone);
    }
}

/// «Free VFSs now» (B-045, bigjob opsbox-protocol PT-6.22): архіви й
/// документи — геть, крім закріплених живими об'єктами будь-якої сесії
/// (`hold`). Той, хто зараз читає, дочитує свою версію.
pub fn free_archives() {
    let held = held();
    if let Ok(mut registry) = registry().lock() {
        release(&mut registry, |key, _| !is_held(key, &held));
    }
}

/// Звільняє архіви, що простояли `ARCHIVE_IDLE` на мить `now`, незакріплені
/// й не зайняті. Документ Markdown простоєм не звільняється (EN-1.4): простій
/// звільняє диск і пам'ять копій архівів, а знімок документа — лише байти
/// документа, яких LRU і так тримає не більше восьми; запису розділу знімок
/// не потрібен (квиток писця, SPEC section-write SW-1.2).
pub(crate) fn sweep_idle(now: Instant) {
    let held = held();
    if let Ok(mut registry) = registry().lock() {
        release(&mut registry, |key, obj| match obj {
            Obj::Archive(archive) => {
                let last = archive.last.lock().map(|last| *last).unwrap_or(now);
                !obj.busy() && !is_held(key, &held) && now.saturating_duration_since(last) >= ARCHIVE_IDLE
            }
            Obj::Markdown(_) => false,
        });
    }
}

/// Перший відкритий архів будить потік, що звільняє простійні.
pub(crate) fn start_sweeper() {
    static SWEEPER: std::sync::Once = std::sync::Once::new();
    SWEEPER.call_once(|| {
        let spawned = std::thread::Builder::new().name("archive-idle".into()).spawn(|| {
            loop {
                std::thread::sleep(ARCHIVE_IDLE / 5);
                sweep_idle(Instant::now());
            }
        });
        if let Err(err) = spawned {
            log::error!("archive idle sweeper: {err}");
        }
    });
}

/// Утримання VFS: архіви, документи й сервери, на яких стоїть місце.
/// Тримають живі об'єкти сесій — каталог панелі, вузол, файл переглядача,
/// пункт списку з місцем (bigjob opsbox-protocol PT-6.22); «Free VFSs now»
/// утримуваного не звільняє, хоч би яке вікно його показувало
/// (codeReview261006 WGF #58). Тримає ключ, а не версію: архів, що
/// змінився, лишається закріпленим.
pub struct Hold(Vec<VfsPath>);

fn holds() -> &'static Mutex<HashMap<VfsPath, usize>> {
    static HOLDS: OnceLock<Mutex<HashMap<VfsPath, usize>>> = OnceLock::new();
    HOLDS.get_or_init(Default::default)
}

/// Усе, на чому стоїть `path`: архів чи документ — разом з архівами, у яких
/// він лежить; сервер — коренем `sftp://сервер/` під будь-яким із них.
/// Ті самі ключі тримає `hold` і бере «Free VFSs now» від панелей.
pub fn under(path: &VfsPath) -> Vec<VfsPath> {
    let mut found = Vec::new();
    let mut current = Some(path.clone());
    while let Some(path) = current.take() {
        match path {
            VfsPath::Archive { file, .. } | VfsPath::Markdown { file, .. } => {
                found.push((*file).clone());
                current = Some(*file);
            }
            VfsPath::Sftp { server, .. } => found.push(VfsPath::Sftp { server, path: "/".into() }),
            // З'єднання з хостом `ops://` теж: Free VFSs now не рве його під
            // панеллю (TS-9.1).
            VfsPath::Ops { server, .. } => found.push(VfsPath::Ops { server, path: "/".into() }),
            VfsPath::Local(_) => {}
        }
    }
    found
}

/// Закріпити все, на чому стоїть `path` (`under`).
pub fn hold(path: &VfsPath) -> Hold {
    let held = under(path);
    // Локальне місце ні на чому не стоїть: без замка.
    if held.is_empty() {
        return Hold(held);
    }
    if let Ok(mut holds) = holds().lock() {
        for path in &held {
            *holds.entry(path.clone()).or_insert(0) += 1;
        }
    }
    Hold(held)
}

impl Drop for Hold {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let mut released = Vec::new();
        if let Ok(mut holds) = holds().lock() {
            for path in &self.0 {
                if let Some(count) = holds.get_mut(path) {
                    *count -= 1;
                    if *count == 0 {
                        holds.remove(path);
                        released.push(path.clone());
                    }
                }
            }
        }
        // Простій архіву рахується від зняття закріплення (OP-2.4).
        if let Ok(registry) = registry().lock() {
            for file in &released {
                if let Some(State::Open { weak: WeakObj::Archive(archive), .. }) = registry.get(&archive_key(file))
                    && let Some(archive) = archive.upgrade()
                {
                    archive.touch();
                }
            }
        }
    }
}

/// Закріплене зараз: файли архівів і документів, корені серверів.
pub fn held() -> Vec<VfsPath> {
    holds().lock().map(|holds| holds.keys().cloned().collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;
    use std::time::Duration;

    /// Тести простою звільняють усі простійні архіви процесу: паралельно
    /// вони звільняли б архіви один одного.
    pub(crate) static IDLE_TESTS: Mutex<()> = Mutex::new(());

    fn tar_with(dir: &Path, name: &str, files: &[(&str, usize)]) -> PathBuf {
        let source = dir.join(format!("{name}-src"));
        std::fs::create_dir_all(&source).unwrap();
        for (file, size) in files {
            std::fs::write(source.join(file), vec![7u8; *size]).unwrap();
        }
        let tar = dir.join(name);
        let mut command = std::process::Command::new("tar");
        command.arg("-cf").arg(&tar).arg("-C").arg(&source);
        for (file, _) in files {
            command.arg(file);
        }
        assert!(command.status().unwrap().success());
        tar
    }

    fn is_open(file: &VfsPath) -> bool {
        cached_archives().contains(&archive_key(file))
    }

    fn strong(file: &VfsPath) -> bool {
        matches!(registry().lock().unwrap().get(&archive_key(file)), Some(State::Open { strong: Some(_), .. }))
    }

    /// 261006 WGF #58: закріплене панеллю будь-якого вікна «Free VFSs now» не
    /// звільняє, відпущене — звільняє.
    #[test]
    fn закріплення_до_кінця_стеження() {
        let server = crate::Server { user: None, host: "утримання.test".into(), port: None };
        let archive = VfsPath::Archive { file: Box::new(VfsPath::Sftp { server: server.clone(), path: "/a.tar".into() }), inner: "x".into() };
        let root = VfsPath::Sftp { server, path: "/".into() };
        let first = hold(&archive);
        let second = hold(&archive);
        assert!(held().contains(&root));
        drop(first);
        assert!(held().contains(&root), "друге вікно ще тримає");
        drop(second);
        assert!(!held().contains(&root));
    }

    /// OP-2.4: простій звільняє архів, але не закріплений; відлік — від
    /// зняття закріплення. Годинник — аргументом `sweep_idle`.
    #[test]
    fn простій_звільняє_після_закріплення() {
        let _serial = IDLE_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let file = VfsPath::Local(tar_with(dir.path(), "idle.tar", &[("f", 10)]));
        crate::block_on(archive_index(&file)).unwrap();
        let panel = hold(&VfsPath::Archive { file: Box::new(file.clone()), inner: String::new() });
        sweep_idle(Instant::now() + ARCHIVE_IDLE + Duration::from_secs(1));
        assert!(strong(&file), "закріплений простій не звільняє");
        drop(panel);
        sweep_idle(Instant::now() + ARCHIVE_IDLE - Duration::from_secs(5));
        assert!(strong(&file), "відлік — від зняття закріплення");
        sweep_idle(Instant::now() + ARCHIVE_IDLE + Duration::from_secs(1));
        assert!(!is_open(&file), "простійний звільнено");
    }

    /// OP-2.6: архів, який саме читають, простій не звільняє, а відлік — від
    /// кінця читання.
    #[test]
    fn простій_рахується_від_кінця_читання() {
        let _serial = IDLE_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let file = VfsPath::Local(tar_with(dir.path(), "long.tar", &[("f", 10)]));
        let reading = crate::block_on(open_archive(&file, &crate::Transfer::quiet())).unwrap();
        sweep_idle(Instant::now() + ARCHIVE_IDLE + Duration::from_secs(1));
        assert!(strong(&file), "архів, який читають, не звільняється");
        drop(reading);
        sweep_idle(Instant::now() + ARCHIVE_IDLE - Duration::from_secs(5));
        assert!(strong(&file), "відлік — від кінця читання");
        sweep_idle(Instant::now() + ARCHIVE_IDLE + Duration::from_secs(1));
        assert!(!is_open(&file));
    }

    /// EN-1.4: документ Markdown простоєм не звільняється, і зворотний запис
    /// копії розділу через 6 хв без панелі пише за своїм квитком.
    #[test]
    fn документ_простоєм_не_звільняється() {
        let _serial = IDLE_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("d.md");
        std::fs::write(&doc, "# A\nтекст\n").unwrap();
        let file = VfsPath::Local(doc.clone());
        let root = VfsPath::Markdown { file: Box::new(file.clone()), inner: String::new() };
        let names = crate::block_on(crate::read_dir(&root)).unwrap();
        sweep_idle(Instant::now() + ARCHIVE_IDLE * 2);
        let section = VfsPath::Markdown { file: Box::new(file), inner: names[0].name.to_string_lossy().into_owned() };
        let seen = Stamp::of(&names[0].meta);
        crate::block_on(crate::write_all(&section, "новий\n".as_bytes().to_vec(), Some(seen))).unwrap();
        assert!(std::fs::read_to_string(&doc).unwrap().contains("новий"));
    }

    /// EN-1.4: Free VFSs now не рве того, що читають: читач дочитує свою
    /// версію, а реєстр її відпускає.
    #[test]
    fn звільнення_не_рве_читання() {
        let _serial = IDLE_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let file = VfsPath::Local(tar_with(dir.path(), "free.tar", &[("big", 1 << 20)]));
        let member = VfsPath::Archive { file: Box::new(file.clone()), inner: "big".into() };
        let mut source = crate::block_on(crate::read(&member, 0, 0)).unwrap();
        free_archives();
        assert!(!strong(&file), "реєстр відпустив");
        assert!(is_open(&file), "читач ще тримає версію");
        let data = crate::block_on(source.read_to_end_mut()).unwrap();
        assert_eq!(data.len(), 1 << 20);
        drop(source);
        assert!(!is_open(&file));
    }

    /// EN-1.4: два одночасні відкриття — одне; відкриття, кинуте посеред
    /// роботи, будить того, хто чекав, і той відкриває сам.
    #[test]
    fn друге_відкриття_чекає_першого() {
        let key = VfsPath::Archive { file: Box::new(VfsPath::Local("/спільне.tar".into())), inner: String::new() };
        let Lookup::Mine(first) = lookup(&key, |_| true) else { panic!("перший відкриває") };
        let Lookup::Wait(mut woken) = lookup(&key, |_| true) else { panic!("другий чекає") };
        assert!(woken.try_recv().unwrap().is_none(), "ще не розбуджено");
        drop(first);
        assert!(woken.try_recv().unwrap().is_some(), "кинуте відкриття будить");
        let Lookup::Mine(second) = lookup(&key, |_| true) else { panic!("розбуджений відкриває сам") };
        drop(second);
        assert!(!registry().lock().unwrap().contains_key(&key));
    }

    /// SPEC transitions TS-5.2 (R-40): два одночасні читання члена архіву
    /// розпаковують його раз — друге чекає на слот першого й бере ту саму
    /// копію.
    #[test]
    fn член_розпаковується_раз() {
        let dir = tempfile::tempdir().unwrap();
        let file = VfsPath::Local(tar_with(dir.path(), "once.tar", &[("big", 8 << 20)]));
        let archive = crate::block_on(open_archive(&file, &crate::Transfer::quiet())).unwrap();
        let (a, b) = std::thread::scope(|scope| {
            let first = scope.spawn(|| crate::block_on(OpenArchive::member(&archive, "big", &crate::Transfer::quiet())).unwrap());
            let second = scope.spawn(|| crate::block_on(OpenArchive::member(&archive, "big", &crate::Transfer::quiet())).unwrap());
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_eq!(a, b, "одна копія на двох");
        assert_eq!(std::fs::metadata(&a).unwrap().len(), 8 << 20);
    }

    /// EN-1.4: члени архіву — не більше межі на всі архіви, хоч ключ і
    /// закріплений.
    #[test]
    fn розпакованих_членів_не_більше_межі() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<(String, usize)> = (0..12).map(|i| (format!("m{i}"), 100)).collect();
        let names: Vec<(&str, usize)> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
        let file = VfsPath::Local(tar_with(dir.path(), "members.tar", &names));
        let _panel = hold(&VfsPath::Archive { file: Box::new(file.clone()), inner: String::new() });
        let archive = crate::block_on(open_archive(&file, &crate::Transfer::quiet())).unwrap();
        let mut copies = Vec::new();
        for (name, _) in &names {
            copies.push(crate::block_on(OpenArchive::member(&archive, name, &crate::Transfer::quiet())).unwrap());
        }
        assert!(archive.members.lock().unwrap().len() <= MEMBER_LIMIT);
        std::thread::sleep(Duration::from_millis(200));
        let alive = copies.iter().filter(|copy| copy.exists()).count();
        assert!(alive <= MEMBER_LIMIT, "{alive} копій");
    }
}
