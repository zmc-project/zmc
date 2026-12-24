//! Спільне між потоками одного Opsbox. Кожна сесія живе у своєму потоці й
//! ні з ким не перетинається; спільні лише перелік сесій (куди віддати
//! повторне підключення), розпаковані валізи (одна робоча копія історії на
//! валізу, P-10.4), розсилка змін валізи й історії іншим сесіям тієї самої
//! валізи (P-11.1) і рішення «пора виходити» (P-4.7). Буфери файлів —
//! окремий потік документів (`docs.rs`, `DocsHub`).

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;

use crate::session::Shared;

/// Скільки чекати на першу сесію: `serve`, до якого ніхто не прийшов, не
/// має жити вічно.
const FIRST_SESSION: Duration = Duration::from_secs(30);

/// Повідомлення потоку сесії від інших.
pub enum Bus {
    /// Інша сесія тієї самої валізи змінила її файл.
    Valise { file: String, content: Vec<u8> },
    /// Закрити сесію, якщо до неї не під'єднано вікна (список сесій, F8):
    /// відповідь — коли потік справді закрив сесію чи вирішив не закривати
    /// (PT-5.5).
    Close(futures::channel::oneshot::Sender<CloseOutcome>),
}

/// Чому сесію закрив цей процес (PT-5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// Простій без вікна (EK-5.8).
    Idle,
    /// `closeSession` з'єднання, що сесії не тримало (F8 у списку сесій).
    ClosedFromList,
    /// Close свого вікна.
    ClosedByWindow,
}

/// Що вийшло з закриття сесії (PT-5.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    Closed,
    /// Сесії вже нема.
    Gone,
    /// Сесію тримає вікно на машині.
    Held(String),
}

/// Потік сесії очима інших: стан і особу сесії пише сам об'єкт сесії
/// (SPEC §38 SC-4.4).
struct Entry {
    shared: Arc<Mutex<Shared>>,
    /// Повторні підключення до сесії.
    streams: UnboundedSender<UnixStream>,
    bus: UnboundedSender<Bus>,
}

pub struct Hub {
    sessions: Mutex<HashMap<u64, Entry>>,
    /// Сесії, закриті цим процесом, і чому (PT-5.4): до кінця процесу.
    ended: Mutex<HashMap<u64, SessionEnd>>,
    next_id: AtomicU64,
    unpacked: Mutex<HashMap<String, crate::valise::Files>>,
    /// Живі потоки сесій (і ті, де сесії ще нема).
    threads: AtomicUsize,
    /// Повернення копій на місце, що йдуть (bigjob quit-debts QD-3.1): вихід
    /// Opsbox чекає їх, і тимчасовий корінь не прибирається з-під них.
    returns: AtomicUsize,
    /// Сесія вже була.
    had_session: AtomicBool,
    started: Instant,
    /// Потік документів: сюди — кінець пари сокетів нового потоку сесії.
    docs: OnceLock<UnboundedSender<(UnixStream, u64)>>,
}

static HUB: OnceLock<Hub> = OnceLock::new();

/// Перший номер сесії цього запуску: секунди Unix за модулем мільйона,
/// помножені на тисячу, — номери двох запусків збігаються, лише якщо між
/// ними менше секунди й по тисячі сесій у кожному.
fn first_session_id() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    (now % 1_000_000) * 1_000 + 1
}

pub fn hub() -> &'static Hub {
    HUB.get_or_init(|| Hub {
        sessions: Mutex::default(),
        ended: Mutex::default(),
        // Номери не повторюються між запусками Opsbox: інакше вікно з номером
        // старого вікна потрапляв би в чужу сесію нового процесу
        // (codeReview261008 WGF #54). Молодші біти секунд Unix: номер
        // лишається коротким у списку сесій і в імені сокета команд.
        next_id: AtomicU64::new(first_session_id()),
        unpacked: Mutex::default(),
        threads: AtomicUsize::new(0),
        returns: AtomicUsize::new(0),
        had_session: AtomicBool::new(false),
        started: Instant::now(),
        docs: OnceLock::new(),
    })
}

impl Entry {
    fn shared(&self) -> Shared {
        self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

impl Hub {
    pub fn next_session(&self) -> u64 {
        self.had_session.store(true, Ordering::Relaxed);
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Сесії з диска (bigjob screen-cache EK-5.4): нові номери — більші за
    /// найбільший прочитаний, і Opsbox уже мав сесії.
    pub fn restored_up_to(&self, id: u64) {
        if id == 0 {
            return;
        }
        self.had_session.store(true, Ordering::Relaxed);
        self.next_id.fetch_max(id + 1, Ordering::Relaxed);
    }

    pub fn register(&self, id: u64, shared: Arc<Mutex<Shared>>, streams: UnboundedSender<UnixStream>, bus: UnboundedSender<Bus>) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.insert(id, Entry { shared, streams, bus });
        }
    }

    /// Сесію `id` закрито з причиною `why`: процес її пам'ятає (PT-5.4).
    pub fn unregister(&self, id: u64, why: SessionEnd) {
        if let Ok(mut ended) = self.ended.lock() {
            ended.insert(id, why);
        }
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(&id);
        }
    }

    /// Чому закрито сесію `id`; `None` — цей процес її не закривав.
    pub fn ended(&self, id: u64) -> Option<SessionEnd> {
        self.ended.lock().ok()?.get(&id).copied()
    }

    /// Сесії табору: номер і те, що про неї видно, — від свіжих.
    pub fn sessions(&self) -> Vec<(u64, Shared)> {
        let mut list: Vec<_> = self
            .sessions
            .lock()
            .map(|sessions| sessions.iter().map(|(id, e)| (*id, e.shared())).collect())
            .unwrap_or_default();
        list.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
        list
    }

    /// Закрити покинуту сесію `id`: вирішує її потік (вікна нема — закриває)
    /// і відповідає, коли справді закрив (PT-5.5). Потоку нема — `Gone`.
    pub async fn close(&self, id: u64) -> CloseOutcome {
        let (reply, answer) = futures::channel::oneshot::channel();
        let sent = self.sessions.lock().ok().and_then(|sessions| sessions.get(&id).map(|entry| entry.bus.unbounded_send(Bus::Close(reply)).is_ok()));
        if sent != Some(true) {
            return CloseOutcome::Gone;
        }
        answer.await.unwrap_or(CloseOutcome::Gone)
    }

    /// Повторне підключення до сесії `id` — у її потік; `Err` — сесії нема.
    pub fn route(&self, id: u64, stream: UnixStream) -> Result<(), UnixStream> {
        let sender = self.sessions.lock().ok().and_then(|sessions| sessions.get(&id).map(|e| e.streams.clone()));
        match sender {
            Some(sender) => sender.unbounded_send(stream).map_err(|err| err.into_inner()),
            None => Err(stream),
        }
    }

    /// Ідентифікатори розпакованих валіз (позначка ● у діалозі валіз).
    pub fn unpacked_valises(&self) -> Vec<String> {
        let mut valises: Vec<String> = self
            .sessions
            .lock()
            .map(|sessions| sessions.values().filter_map(|e| e.shared().valise).collect())
            .unwrap_or_default();
        valises.sort();
        valises.dedup();
        valises
    }

    /// Робочі копії валізи; `seed` дає їх, коли валіза розпаковується в
    /// цьому Opsbox уперше.
    pub fn valise_files(&self, valise: &str, seed: impl FnOnce() -> std::io::Result<crate::valise::Files>) -> std::io::Result<crate::valise::Files> {
        let mut unpacked = self.unpacked.lock().map_err(|_| std::io::Error::other("poisoned"))?;
        if let Some(files) = unpacked.get(valise) {
            return Ok(files.clone());
        }
        let files = seed()?;
        unpacked.insert(valise.to_string(), files.clone());
        Ok(files)
    }

    /// Валіза сесії `session`, якщо сесія її вже має.
    pub fn session_valise(&self, session: u64) -> Option<String> {
        self.sessions.lock().ok()?.get(&session)?.shared().valise
    }

    pub fn known_files(&self, valise: &str) -> Option<crate::valise::Files> {
        self.unpacked.lock().ok().and_then(|unpacked| unpacked.get(valise).cloned())
    }

    /// Зміна файла валізи `valise`, розпакованої в сесії `from`, — решті
    /// сесій цієї валізи (P-11.1, PT-5.15).
    pub fn valise_changed(&self, from: u64, valise: &str, file: &str, content: &[u8]) {
        let Ok(sessions) = self.sessions.lock() else {
            return;
        };
        for (id, entry) in sessions.iter() {
            if *id != from && entry.shared().valise.as_deref() == Some(valise) {
                let _ = entry.bus.unbounded_send(Bus::Valise { file: file.to_string(), content: content.to_vec() });
            }
        }
    }

    pub fn thread_started(&self) {
        self.threads.fetch_add(1, Ordering::SeqCst);
    }

    pub fn thread_ended(&self) {
        self.threads.fetch_sub(1, Ordering::SeqCst);
    }

    /// Повернення копій почалось; кінець — коли квиток кинуто (QD-3.1).
    pub fn returning(&'static self) -> Returning {
        self.returns.fetch_add(1, Ordering::SeqCst);
        Returning(self)
    }

    /// Потік документів запущено: його вхід.
    pub fn set_docs(&self, docs: UnboundedSender<(UnixStream, u64)>) {
        let _ = self.docs.set(docs);
    }

    /// Новий кінець пари сокетів — потоку документів, для сесії `session`.
    pub fn connect_docs(&self, stream: UnixStream, session: u64) -> bool {
        self.docs.get().is_some_and(|docs| docs.unbounded_send((stream, session)).is_ok())
    }

    /// Opsbox завершується, коли закрилась остання сесія (PRD §5), жоден
    /// потік сесії не живий і жодна копія не повертається на місце (QD-3.1,
    /// R-23); до першої сесії — за `FIRST_SESSION`.
    pub fn finished(&self) -> bool {
        self.threads.load(Ordering::SeqCst) == 0
            && self.returns.load(Ordering::SeqCst) == 0
            && self.sessions.lock().is_ok_and(|sessions| sessions.is_empty())
            && (self.had_session.load(Ordering::Relaxed) || self.started.elapsed() > FIRST_SESSION)
    }
}

/// Квиток повернення копій (`Hub::returning`): поки він живий, Opsbox не
/// завершується.
pub struct Returning(&'static Hub);

impl Drop for Returning {
    fn drop(&mut self) {
        self.0.returns.fetch_sub(1, Ordering::SeqCst);
    }
}
