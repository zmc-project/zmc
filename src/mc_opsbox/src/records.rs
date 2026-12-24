//! Записи потоків до bash (bigjob opsbox-protocol PT-2.23–PT-2.27): FIFO
//! відповіді мосту Shell і stdout Parent shell кадрування не мають, тож bash
//! пише в них записи з довжиною, а Opsbox читає їх одним читачем на потік.
//!
//! Запис — заголовок із трьох полів, кожне закінчене NUL: номер запиту, вид,
//! довжина вмісту в байтах; далі рівно стільки байтів вмісту і завершальний
//! NUL. Вид `file` вмісту в потоці не має: відповідь лежить у файлі
//! `answer.<номер>` службового каталогу, а довжина — його розмір; у потоці
//! після заголовка — лише завершальний NUL. Вміст нульових байтів не має:
//! змінні bash їх не вміщують.
//!
//! Тут же ознака «скасовано» запиту до bash (PT-2.7): спільна для того, хто
//! чекає відповіді, і задачі, що веде хід.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use futures::AsyncReadExt as _;
use futures::channel::{mpsc, oneshot};

/// Межа запису, який ядро пише в FIFO цілим і не перемішує з іншими
/// (`PIPE_BUF` Linux): довша відповідь мосту йде файлом (PT-2.25).
pub const PIPE_BUF: usize = 4096;

/// Найдовше поле заголовка: номер у `u64` — 20 цифр.
const FIELD_MAX: usize = 24;

/// Вид запису (PT-2.24).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Номер підпроцесу доповнення.
    Pid,
    /// Відповідь.
    Reply,
    /// Відповідь у файлі `answer.<номер>`.
    File,
    /// Підпроцес скасовано.
    Killed,
}

impl Kind {
    fn parse(field: &[u8]) -> Option<Self> {
        match field {
            b"pid" => Some(Self::Pid),
            b"reply" => Some(Self::Reply),
            b"file" => Some(Self::File),
            b"killed" => Some(Self::Killed),
            _ => None,
        }
    }
}

/// Розібраний запис: для `file` — уже вміст файла.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub nonce: u64,
    pub kind: Kind,
    pub body: Vec<u8>,
}

impl Record {
    /// Номер підпроцесу із запису `pid`; зіпсований — 0.
    pub fn pid(&self) -> i32 {
        std::str::from_utf8(&self.body).ok().and_then(|text| text.parse().ok()).unwrap_or(0)
    }
}

/// Поле з самих цифр — число.
fn number(field: &[u8]) -> Option<u64> {
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// Що дав черговий розбір буфера.
enum Step {
    Record(Record),
    /// Запис не пройшов перевірки: відкинути до найближчого NUL.
    Skip,
    /// Запис ще не прийшов цілим.
    More,
}

/// Розбір записів із байтів потоку (PT-2.26). Запис, що не пройшов перевірки,
/// відкидається до найближчого NUL, і розбір іде далі з наступного: сміття
/// від перерваного запису не зсуває наступних відповідей.
pub struct Parser {
    buf: Vec<u8>,
    /// Службовий каталог із файлами `answer.<номер>`; нема — запис `file`
    /// у цьому потоці не буває (Parent).
    answers: Option<PathBuf>,
    /// Найдовший вміст запису в потоці: у FIFO мосту — `PIPE_BUF`.
    max: usize,
}

impl Parser {
    pub fn new(answers: Option<PathBuf>, max: usize) -> Self {
        Self { buf: Vec::new(), answers, max }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Наступний цілий запис; `None` — треба ще байтів.
    pub fn next(&mut self) -> Option<Record> {
        loop {
            match self.step() {
                Step::Record(record) => return Some(record),
                Step::More => return None,
                Step::Skip => self.skip(),
            }
        }
    }

    /// Відкинути до найближчого NUL включно (нема — усе, що є).
    fn skip(&mut self) {
        let end = self.buf.iter().position(|byte| *byte == 0).map_or(self.buf.len(), |at| at + 1);
        log::warn!("opsbox: зіпсований запис у потоці до bash — відкинуто {end} байтів");
        self.buf.drain(..end);
    }

    fn step(&mut self) -> Step {
        if self.buf.is_empty() {
            return Step::More;
        }
        // Заголовок: три поля до NUL, кожне не довше за FIELD_MAX.
        let mut fields = [(0, 0); 3];
        let mut at = 0;
        for field in &mut fields {
            let rest = &self.buf[at..];
            match rest.iter().take(FIELD_MAX).position(|byte| *byte == 0) {
                Some(len) => {
                    *field = (at, at + len);
                    at += len + 1;
                }
                None if rest.len() < FIELD_MAX => return Step::More,
                None => return Step::Skip,
            }
        }
        let field = |index: usize| &self.buf[fields[index].0..fields[index].1];
        let (Some(nonce), Some(kind), Some(len)) = (number(field(0)), Kind::parse(field(1)), number(field(2))) else {
            return Step::Skip;
        };
        let Ok(len) = usize::try_from(len) else { return Step::Skip };
        // Вміст у потоці: у `file` — нема.
        let inline = if kind == Kind::File { 0 } else { len };
        if inline > self.max {
            return Step::Skip;
        }
        let end = at + inline;
        // NUL раніше кінця вмісту — запис обірвано, далі вже інший.
        let seen = &self.buf[at..self.buf.len().min(end + 1)];
        if let Some(nul) = seen.iter().position(|byte| *byte == 0) {
            if nul < inline {
                return Step::Skip;
            }
        } else if self.buf.len() > end {
            // Після вмісту — не NUL.
            return Step::Skip;
        }
        if self.buf.len() <= end {
            return Step::More;
        }
        let body = match kind {
            Kind::File => match self.answer(nonce, len) {
                Some(body) => body,
                None => return Step::Skip,
            },
            _ => self.buf[at..end].to_vec(),
        };
        if kind == Kind::Killed {
            // Скасоване фонове доповнення могло лишити свій файл недописаним.
            self.remove_answer(nonce);
        }
        self.buf.drain(..=end);
        Step::Record(Record { nonce, kind, body })
    }

    /// Вміст файла `answer.<номер>`, якщо його розмір — довжина із запису; файл
    /// прибирається в кожному разі.
    fn answer(&self, nonce: u64, len: usize) -> Option<Vec<u8>> {
        let path = self.answers.as_ref()?.join(format!("answer.{nonce}"));
        let body = std::fs::read(&path).ok();
        let _ = std::fs::remove_file(&path);
        body.filter(|body| body.len() == len)
    }

    fn remove_answer(&self, nonce: u64) {
        if let Some(dir) = &self.answers {
            let _ = std::fs::remove_file(dir.join(format!("answer.{nonce}")));
        }
    }
}

/// Читач записів одного потоку (PT-2.26).
pub struct Reader<R> {
    inner: R,
    parser: Parser,
}

impl<R: futures::AsyncRead + Unpin> Reader<R> {
    pub fn new(inner: R, parser: Parser) -> Self {
        Self { inner, parser }
    }

    /// Наступний запис; `None` — потік скінчився чи не читається.
    pub async fn next(&mut self) -> Option<Record> {
        loop {
            if let Some(record) = self.parser.next() {
                return Some(record);
            }
            if !self.fill().await {
                return None;
            }
        }
    }

    /// Пропустити все до `marker` включно (мітка готовності Parent: усе, що
    /// надрукував `.bashrc`, — до неї); далі в потоці лише записи.
    pub async fn skip_past(&mut self, marker: &[u8]) -> bool {
        loop {
            let buf = &mut self.parser.buf;
            if let Some(at) = buf.windows(marker.len()).position(|window| window == marker) {
                buf.drain(..at + marker.len());
                return true;
            }
            if buf.len() > 1 << 20 {
                buf.drain(..buf.len() - marker.len());
            }
            if !self.fill().await {
                return false;
            }
        }
    }

    async fn fill(&mut self) -> bool {
        let mut chunk = [0u8; 16 << 10];
        match self.inner.read(&mut chunk).await {
            Ok(n) if n > 0 => {
                self.parser.feed(&chunk[..n]);
                true
            }
            _ => false,
        }
    }
}

/// Хто чекає записів потоку за номером запиту (PT-2.26): запис із номером,
/// якого ніхто не чекає, відкидається.
#[derive(Default)]
pub struct Table {
    waiting: RefCell<HashMap<u64, mpsc::UnboundedSender<Record>>>,
}

impl Table {
    /// Чекати записів запиту `nonce`, поки живе `Waiter`.
    pub fn wait(self: &Rc<Self>, nonce: u64) -> Waiter {
        let (send, receive) = mpsc::unbounded();
        self.waiting.borrow_mut().insert(nonce, send);
        Waiter { nonce, receive, table: Rc::downgrade(self) }
    }

    /// Запис — тому, хто чекає його номера; `false` — нікому.
    pub fn deliver(&self, record: Record) -> bool {
        let waiting = self.waiting.borrow();
        match waiting.get(&record.nonce) {
            Some(send) => send.unbounded_send(record).is_ok(),
            None => {
                log::debug!("opsbox: запис {} {:?} нічий — відкинуто", record.nonce, record.kind);
                false
            }
        }
    }
}

/// Записи одного запиту; кинутий — номер більше ніхто не чекає.
pub struct Waiter {
    nonce: u64,
    receive: mpsc::UnboundedReceiver<Record>,
    table: Weak<Table>,
}

impl Waiter {
    pub async fn next(&mut self) -> Option<Record> {
        use futures::StreamExt as _;
        self.receive.next().await
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        if let Some(table) = self.table.upgrade() {
            table.waiting.borrow_mut().remove(&self.nonce);
        }
    }
}

/// Читач потоку роздає записи тим, хто чекає, доки потік живий і `stop` не
/// кинуто (FIFO мосту відкритий і на запис, тож кінця файла не буває).
pub async fn pump<R: futures::AsyncRead + Unpin>(mut reader: Reader<R>, table: Weak<Table>, mut stop: oneshot::Receiver<()>) {
    use futures::FutureExt as _;
    loop {
        let record = {
            let next = reader.next().fuse();
            futures::pin_mut!(next);
            futures::select! {
                record = next => record,
                _ = stop => return,
            }
        };
        let (Some(record), Some(table)) = (record, table.upgrade()) else { return };
        table.deliver(record);
    }
}

/// Файл запиту мосту Shell (PT-2.27): номер, вид і поля, кожне закінчене NUL.
pub fn request_file(nonce: u64, fields: &[&[u8]]) -> Vec<u8> {
    let mut data = nonce.to_string().into_bytes();
    data.push(0);
    for field in fields {
        data.extend_from_slice(field);
        data.push(0);
    }
    data
}

/// Запит до Parent у stdin (PT-2.27): номер, вид і кількість полів, далі
/// поля, кожне закінчене NUL. Цикл Parent читає запит цілим, перш ніж
/// розбирати вид, тож запит невідомого виду не зсуває наступних.
pub fn request_record(nonce: u64, kind: &[u8], fields: &[&[u8]]) -> Vec<u8> {
    let mut data = format!("{nonce}\0").into_bytes();
    data.extend_from_slice(kind);
    data.push(0);
    data.extend_from_slice(fields.len().to_string().as_bytes());
    data.push(0);
    for field in fields {
        data.extend_from_slice(field);
        data.push(0);
    }
    data
}

/// Ознака «скасовано» запиту до bash (PT-2.7, PT-3.16, PT-4.4): спільна для
/// виклику, що чекає відповіді, і задачі, що веде хід. Скасування з відомим
/// номером підпроцесу шле його дереву сигнал одразу; номер, що прийшов після
/// скасування, отримує сигнал тієї ж миті.
pub struct Cancel {
    cancelled: Cell<bool>,
    pid: Cell<i32>,
    /// Shell — `SIGTERM` (пастка фонового доповнення пише `killed`), Parent —
    /// `SIGKILL` (Parent сам пише `killed` після `wait`).
    signal: i32,
}

impl Cancel {
    pub fn cancelled(&self) -> bool {
        self.cancelled.get()
    }

    fn cancel(&self) {
        if !self.cancelled.replace(true) {
            self.kill();
        }
    }

    /// Номер підпроцесу прийшов (запис `pid`).
    pub fn started(&self, pid: i32) {
        if pid <= 0 {
            return;
        }
        self.pid.set(pid);
        if self.cancelled.get() {
            self.kill();
        }
    }

    /// Дерево підпроцесу — сигналом, якщо номер відомий (скасування, збій
    /// ходу).
    pub fn kill(&self) {
        let pid = self.pid.get();
        if pid > 0 {
            crate::bashcomplete::signal_tree(pid, self.signal);
        }
    }
}

/// Відповідь запиту до bash, якої чекає виклик: кинута до відповіді —
/// скасування (PT-2.7). `T` — відповідь каналу (Shell — вміст чи `None`,
/// Parent — ще й причина невдалого старту); задача, що кинула канал без
/// відповіді, дає `T::default()`.
pub struct Pending<T = Option<Vec<u8>>> {
    receive: oneshot::Receiver<T>,
    cancel: Rc<Cancel>,
    settled: bool,
}

/// Новий запит: ознака для задачі, що веде хід, канал її відповіді й
/// майбутнє для виклику.
pub fn pending<T>(signal: i32) -> (Rc<Cancel>, oneshot::Sender<T>, Pending<T>) {
    let cancel = Rc::new(Cancel { cancelled: Cell::new(false), pid: Cell::new(0), signal });
    let (send, receive) = oneshot::channel();
    (cancel.clone(), send, Pending { receive, cancel, settled: false })
}

impl<T: Default> std::future::Future for Pending<T> {
    type Output = T;

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        use futures::FutureExt as _;
        match self.receive.poll_unpin(cx) {
            std::task::Poll::Ready(answer) => {
                self.settled = true;
                std::task::Poll::Ready(answer.unwrap_or_default())
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl<T> Drop for Pending<T> {
    /// Кинутий виклик — скасування, але лише поки відповіді нема: відповідь,
    /// що вже лежить у каналі, означає, що підпроцес скінчився, і сигнал за
    /// його номером дістався б чужому (AO-2.5, R-451).
    fn drop(&mut self) {
        if !self.settled && !matches!(self.receive.try_recv(), Ok(Some(_))) {
            self.cancel.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    fn record(nonce: u64, kind: &str, body: &[u8]) -> Vec<u8> {
        let mut data = format!("{nonce}\0{kind}\0{}\0", body.len()).into_bytes();
        data.extend_from_slice(body);
        data.push(0);
        data
    }

    fn all(parser: &mut Parser) -> Vec<Record> {
        std::iter::from_fn(|| parser.next()).collect()
    }

    /// AO-2.5: відповідь уже в каналі — кинутий виклик сигналу не шле.
    #[test]
    fn кинутий_після_відповіді_не_вбиває() {
        let mut child = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        let (cancel, send, waiting) = pending::<Option<Vec<u8>>>(libc::SIGKILL);
        cancel.started(child.id() as i32);
        let _ = send.send(Some(b"done".to_vec()));
        drop(waiting);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(matches!(child.try_wait(), Ok(None)), "підпроцес живий");
        let _ = child.kill();
        let _ = child.wait();
        // А без відповіді — скасування з сигналом.
        let mut child = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        let (cancel, _send, waiting) = pending::<Option<Vec<u8>>>(libc::SIGKILL);
        cancel.started(child.id() as i32);
        drop(waiting);
        let status = child.wait().unwrap();
        assert!(!status.success(), "скасування вбило підпроцес");
    }

    #[test]
    fn цілий_запис_і_по_байту() {
        let mut stream = record(7, "pid", b"1234");
        stream.extend(record(7, "reply", "{\"кандидат\":1}".as_bytes()));
        let mut parser = Parser::new(None, PIPE_BUF);
        parser.feed(&stream);
        let got = all(&mut parser);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].nonce, got[0].kind, got[0].pid()), (7, Kind::Pid, 1234));
        assert_eq!(got[1].body, "{\"кандидат\":1}".as_bytes());
        // Той самий потік по байту — ті самі записи.
        let mut parser = Parser::new(None, PIPE_BUF);
        let mut got = Vec::new();
        for byte in &stream {
            parser.feed(std::slice::from_ref(byte));
            got.extend(all(&mut parser));
        }
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].kind, Kind::Reply);
    }

    #[test]
    fn обрізаний_запис_не_зсуває_наступних() {
        let mut stream = b"5\0reply\x00100\0abc".to_vec();
        stream.extend(record(6, "reply", b"xyz"));
        stream.extend(record(7, "reply", b"q"));
        stream.extend(record(8, "killed", b""));
        let mut parser = Parser::new(None, PIPE_BUF);
        parser.feed(&stream);
        let got = all(&mut parser);
        assert!(got.iter().all(|record| record.nonce != 5), "{got:?}");
        assert!(got.iter().any(|record| record.nonce == 7 && record.body == b"q"), "{got:?}");
        assert!(got.iter().any(|record| record.nonce == 8 && record.kind == Kind::Killed), "{got:?}");
        // Обрізаний наприкінці — чекає решти, нічого не віддає.
        let mut parser = Parser::new(None, PIPE_BUF);
        parser.feed(b"9\0reply\x005\0ab");
        assert!(parser.next().is_none());
        parser.feed(b"cde\0");
        assert_eq!(parser.next().map(|record| record.body), Some(b"abcde".to_vec()));
    }

    #[test]
    fn сміття_між_записами() {
        let mut stream = b"garbage\0\x01\x02 no nul here".to_vec();
        stream.push(0);
        stream.extend(record(1, "reply", b"one"));
        stream.extend(b"12\0what\x003\0abc\0");
        stream.extend(record(2, "reply", b"two"));
        // Після вмісту — не NUL.
        stream.extend(b"3\0reply\x001\0ab\0");
        stream.extend(record(4, "reply", b"four"));
        let mut parser = Parser::new(None, PIPE_BUF);
        parser.feed(&stream);
        let got: Vec<(u64, Vec<u8>)> = all(&mut parser).into_iter().map(|record| (record.nonce, record.body)).collect();
        assert_eq!(got, vec![(1, b"one".to_vec()), (2, b"two".to_vec()), (4, b"four".to_vec())]);
    }

    #[test]
    fn довгий_запис_у_fifo_відкидається() {
        let mut stream = record(1, "reply", &vec![b'x'; PIPE_BUF + 1]);
        stream.extend(record(2, "reply", b"ok"));
        let mut parser = Parser::new(None, PIPE_BUF);
        parser.feed(&stream);
        let got = all(&mut parser);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].nonce, 2);
    }

    #[test]
    fn запис_file_з_розміром() {
        let dir = std::env::temp_dir().join(format!("zmc-records-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("answer.3"), b"0123456789").unwrap();
        std::fs::write(dir.join("answer.4"), b"short").unwrap();
        std::fs::write(dir.join("answer.5"), b"partial").unwrap();
        let mut stream = b"3\0file\x0010\0\0".to_vec();
        // Розмір не збігається з довжиною — запис відкидається.
        stream.extend(b"4\0file\x0099\0\0");
        stream.extend(record(5, "killed", b""));
        stream.extend(record(6, "reply", b"after"));
        let mut parser = Parser::new(Some(dir.clone()), PIPE_BUF);
        parser.feed(&stream);
        let got = all(&mut parser);
        assert_eq!(got[0], Record { nonce: 3, kind: Kind::File, body: b"0123456789".to_vec() });
        assert!(!got.iter().any(|record| record.nonce == 4), "{got:?}");
        assert!(got.iter().any(|record| record.nonce == 5 && record.kind == Kind::Killed));
        assert_eq!(got.last().map(|record| record.nonce), Some(6));
        // Файли прочитаних, відкинутих і скасованих — прибрано.
        assert!(!dir.join("answer.3").exists() && !dir.join("answer.4").exists() && !dir.join("answer.5").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn чужий_номер_відкидається() {
        let table = Rc::new(Table::default());
        let mut mine = table.wait(10);
        assert!(!table.deliver(Record { nonce: 9, kind: Kind::Killed, body: Vec::new() }));
        assert!(table.deliver(Record { nonce: 10, kind: Kind::Reply, body: b"x".to_vec() }));
        let got = smol::block_on(mine.next());
        assert_eq!(got.map(|record| record.body), Some(b"x".to_vec()));
        drop(mine);
        // Кинутий — номер більше нічий.
        assert!(!table.deliver(Record { nonce: 10, kind: Kind::Killed, body: Vec::new() }));
    }

    #[test]
    fn запит_parent() {
        assert_eq!(request_record(3, b"r", &[b"2", b"a", b"b"]), b"3\0r\x003\x002\0a\0b\0".to_vec());
        assert_eq!(request_file(4, &[b"parse", b"x"]), b"4\0parse\0x\0".to_vec());
    }
}
