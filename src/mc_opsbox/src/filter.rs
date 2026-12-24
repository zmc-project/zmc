//! Команда фільтрованого перегляду (`%view{…}`, Filtered view; bigjob
//! entities EN-5): окрема мала сутність у реєстрі сесії, а не Run. `sh -c
//! команда` у своїй групі процесів, stdin `/dev/null`, сирий stdout — у свій
//! файл, stderr — у підсумок. Живе з сесією, а не з'єднанням: приймач —
//! `Slot` зі знімком (розмір, кінець), тож обрив виводу не обрізає;
//! переглядач закрито — `forget`. Вивід читається зі зворотним тиском, як
//! трубу читає MC: команда пише в файл лише на [`AHEAD`] попереду того, що
//! запитав переглядач, а далі чекає на трубі.
//!
//! У протоколі команда — об'єкт довгої дії `Filter` (bigjob opsbox-protocol
//! PT-2.10, PT-6.25, R-136): `forget` і `output` — його методи, а вивід
//! переглядач читає лише з `ViewFile`, який дає `output` (PT-12.28): шлях
//! файла виводу з протоколу зник.

use std::cell::{Cell, RefCell};
use std::io::Read as _;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use mc_proto::opsbox_capnp::{filter, filter_sink};

use crate::server::spawn_local;
use crate::session::ConnId;
use crate::slot::Slot;

/// На скільки байтів вивід може йти попереду запитаного переглядачем:
/// `zcat` великого дампа не розпаковує весь файл у `/tmp` (tmpfs, тобто
/// пам'ять), поки людина дивиться на перший екран.
const AHEAD: u64 = 4 << 20;

/// Межа, до якої потік читання пише вивід, і сигнал, що вона зросла.
#[derive(Default)]
struct Demand {
    upto: std::sync::Mutex<u64>,
    grew: std::sync::Condvar,
}

impl Demand {
    fn raise(&self, upto: u64) {
        if let Ok(mut current) = self.upto.lock()
            && *current < upto
        {
            *current = upto;
            self.grew.notify_all();
        }
    }

    /// Чекати, поки межа не стане більшою за `written` чи не скажуть
    /// зупинитись.
    fn wait_above(&self, written: u64, stopped: &AtomicBool) {
        let Ok(mut upto) = self.upto.lock() else { return };
        while *upto <= written && !stopped.load(Ordering::Relaxed) {
            match self.grew.wait_timeout(upto, std::time::Duration::from_millis(250)) {
                Ok((next, _)) => upto = next,
                Err(_) => return,
            }
        }
    }
}

/// Що шле потік читання команди на потік RPC.
enum Progress {
    Grew(u64),
    Finished(String, End),
}

/// Чому скінчилась команда (PT-6.10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Вийшла сама, з кодом.
    Exited(i32),
    /// Її вбив сигнал.
    Signalled(i32),
    /// Вивід не записався: текст помилки; вивід неповний.
    OutputFailed(String),
}

/// Команда сесії.
pub struct FilterCore {
    pub id: u64,
    stop: Arc<AtomicBool>,
    pid: u32,
    /// Команда скінчилась: її номер міг дістатися чужій групі процесів
    /// того самого користувача (codeReview261006 WGF #70).
    ended: Arc<AtomicBool>,
    /// Файл виводу у своєму каталозі: `forget` прибирає його одразу (він
    /// на tmpfs, у пам'яті).
    output: mc_vfs::TempCopy,
    size: Cell<u64>,
    /// Підсумок скінченої: stderr і причина кінця (§0.4, п. 5).
    finished: RefCell<Option<(String, End)>>,
    sink: Slot<filter_sink::Client>,
    demand: Arc<Demand>,
    /// Копії, що перейшли до команди (TS-3.1): повертаються на її кінці й на
    /// `forget`.
    copies: RefCell<Vec<crate::copies::OwnedCopy>>,
    /// Хто чекає кінця команди (`drained`).
    waiters: RefCell<Vec<futures::channel::oneshot::Sender<()>>>,
}

impl FilterCore {
    /// Записано виводу.
    pub fn size(&self) -> u64 {
        self.size.get()
    }

    pub fn output(&self) -> &std::path::Path {
        self.output.path()
    }

    pub fn attach(&self, conn: ConnId, sink: filter_sink::Client) {
        self.sink.attach(Some(conn), sink, self);
    }

    pub fn disconnected(&self, conn: ConnId) {
        self.sink.clear(conn);
    }

    /// Переглядач читає вивід до `upto`: команда може писати далі, на
    /// [`AHEAD`] попереду.
    pub fn want(&self, upto: u64) {
        self.demand.raise(upto.saturating_add(AHEAD));
    }

    /// Робота над усім виводом — пошук до кінця, перехід на рядок, число
    /// рядків — бачить не лише вже записане: команда пише без зворотного
    /// тиску, а результат готовий, коли вона скінчилась (як MC читає трубу
    /// далі, `search.c:294-328`, R-66). Кинута команда (`forget`) теж кінець.
    pub fn drained(&self) -> impl std::future::Future<Output = ()> + use<> {
        self.want(u64::MAX);
        let (done, wait) = futures::channel::oneshot::channel();
        if self.finished.borrow().is_some() {
            let _ = done.send(());
        } else {
            self.waiters.borrow_mut().push(done);
        }
        async move {
            let _ = wait.await;
        }
    }

    fn finish(&self, stderr: String, end: End) {
        *self.finished.borrow_mut() = Some((stderr.clone(), end.clone()));
        send_finished(&self.sink, stderr, end);
        self.give_back();
        for done in self.waiters.take() {
            let _ = done.send(());
        }
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.demand.grew.notify_all();
        if !self.ended.load(Ordering::Relaxed) {
            kill_group(self.pid);
        }
    }

    /// Копії — назад власнику місця (TS-3.3): кінець команди чи `forget`.
    fn give_back(&self) {
        let copies = std::mem::take(&mut *self.copies.borrow_mut());
        if copies.is_empty() {
            return;
        }
        // Повернення стартує тут, а не з першим опитуванням задачі (QD-3.1).
        let returned = crate::copies::give_back(copies);
        spawn_local(async move {
            for failure in returned.await {
                log::warn!("copy of {:?} is not written back: {}; kept in {}", failure.place, failure.error, failure.kept.display());
            }
        });
    }
}

impl Drop for FilterCore {
    fn drop(&mut self) {
        self.stop();
        crate::copies::give_back_detached(std::mem::take(self.copies.get_mut()));
    }
}

/// Знімок новому приймачеві: розмір і кінець, якщо він уже був.
impl crate::slot::Current<filter_sink::Client> for FilterCore {
    fn current(&self, slot: &Slot<filter_sink::Client>) {
        let size = self.size.get();
        if size > 0 {
            slot.call(move |sink| {
                let mut request = sink.grew_request();
                request.get().set_size(size);
                request.send().promise
            });
        }
        if let Some((stderr, end)) = self.finished.borrow().clone() {
            send_finished(slot, stderr, end);
        }
    }
}

fn send_finished(slot: &Slot<filter_sink::Client>, stderr: String, end: End) {
    slot.call(move |sink| {
        let mut request = sink.finished_request();
        request.get().set_stderr(stderr.as_str());
        let mut out = request.get().init_end();
        match &end {
            End::Exited(code) => out.set_exited(*code),
            End::Signalled(signal) => out.set_signalled(*signal),
            End::OutputFailed(text) => out.set_output_failed(text.as_str()),
        }
        request.send().promise
    });
}

/// Вивід команди — у файл, зі зворотним тиском, доки труба не скінчилась чи
/// не сказали зупинитись; `grew` — новий розмір файла. Запис, що не вдався, —
/// текст помилки (PT-6.10).
fn pump(stdout: &mut impl std::io::Read, file: &mut impl std::io::Write, demand: &Demand, stopped: &AtomicBool, mut grew: impl FnMut(u64)) -> Option<String> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        // Зворотний тиск: далі запиту переглядача з запасом — ні.
        demand.wait_above(written, stopped);
        if stopped.load(Ordering::Relaxed) {
            return None;
        }
        match stdout.read(&mut buf) {
            Ok(0) | Err(_) => return None,
            Ok(n) => {
                if let Err(err) = file.write_all(&buf[..n]) {
                    return Some(err.to_string());
                }
                written += n as u64;
                grew(written);
            }
        }
    }
}

/// Причина кінця команди: вивід не записався — `OutputFailed`, хоч би з яким
/// кодом вона вийшла (її вбили ми); інакше — код чи сигнал.
fn end_of(failed: Option<String>, status: std::io::Result<std::process::ExitStatus>) -> End {
    use std::os::unix::process::ExitStatusExt as _;
    match (failed, status) {
        (Some(text), _) => End::OutputFailed(text),
        (None, Ok(status)) => match (status.code(), status.signal()) {
            (Some(code), _) => End::Exited(code),
            (None, Some(signal)) => End::Signalled(signal),
            (None, None) => End::Exited(-1),
        },
        (None, Err(_)) => End::Exited(-1),
    }
}

fn kill_group(pid: u32) {
    // SAFETY: сигнал групі процесів команди (своя група — `process_group(0)`).
    unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
}

/// Команди сесії.
#[derive(Default)]
pub struct Filters {
    next: Cell<u64>,
    list: RefCell<Vec<Rc<FilterCore>>>,
}

impl Filters {
    /// Запускає `sh -c command` у каталозі `cwd` з копіями `copies`, що
    /// переходять до неї (TS-3.2); не запустилась — копії падають.
    pub fn start(&self, command: &str, cwd: &std::path::Path, conn: ConnId, sink: filter_sink::Client, copies: Vec<crate::copies::OwnedCopy>) -> mc_vfs::VfsResult<Rc<FilterCore>> {
        use std::os::unix::process::CommandExt as _;
        let output = mc_vfs::TempCopy::file(std::ffi::OsStr::new("filtered"), b"")?;
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(cwd)
            // Своя група процесів: зупинка зупиняє весь конвеєр, а не лише `sh`.
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let mut file = mc_paths::scratch::create(output.path())?;
        let id = self.next.get() + 1;
        self.next.set(id);
        let core = Rc::new(FilterCore {
            id,
            stop: Arc::new(AtomicBool::new(false)),
            pid: child.id(),
            ended: Arc::new(AtomicBool::new(false)),
            output,
            size: Cell::new(0),
            finished: RefCell::new(None),
            sink: Slot::default(),
            demand: Arc::new(Demand { upto: std::sync::Mutex::new(AHEAD), grew: std::sync::Condvar::new() }),
            copies: RefCell::new(copies),
            waiters: RefCell::default(),
        });
        core.attach(conn, sink);
        let (sender, receiver) = smol::channel::unbounded::<Progress>();
        let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(std::io::Error::other("no pipes").into());
        };
        let (stopped, ended_flag, pid, demand) = (core.stop.clone(), core.ended.clone(), core.pid, core.demand.clone());
        std::thread::spawn(move || {
            let errors = std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                text
            });
            let failed = pump(&mut stdout, &mut file, &demand, &stopped, |written| {
                let _ = sender.send_blocking(Progress::Grew(written));
            });
            // Зупинено чи запис не вдався (диск повний): команда інакше чекала
            // б на повній трубі вічно.
            if stopped.load(Ordering::Relaxed) || failed.is_some() {
                kill_group(pid);
            }
            drop(stdout);
            let status = child.wait();
            // Процес скінчився: його номер уже не наш — сигналів групі більше нема.
            ended_flag.store(true, Ordering::Relaxed);
            let _ = sender.send_blocking(Progress::Finished(errors.join().unwrap_or_default(), end_of(failed, status)));
        });
        let weak = Rc::downgrade(&core);
        spawn_local(async move {
            while let Ok(progress) = receiver.recv().await {
                let Some(core) = weak.upgrade() else { return };
                match progress {
                    Progress::Grew(mut size) => {
                        // Шматки, що набігли, — одним повідомленням.
                        let mut finished = None;
                        while let Ok(more) = receiver.try_recv() {
                            match more {
                                Progress::Grew(more) => size = more,
                                Progress::Finished(stderr, end) => finished = Some((stderr, end)),
                            }
                        }
                        core.size.set(size);
                        core.sink.call(move |sink| {
                            let mut request = sink.grew_request();
                            request.get().set_size(size);
                            request.send().promise
                        });
                        if let Some((stderr, end)) = finished {
                            core.finish(stderr, end);
                            return;
                        }
                    }
                    Progress::Finished(stderr, end) => {
                        core.finish(stderr, end);
                        return;
                    }
                }
            }
        });
        self.list.borrow_mut().push(core.clone());
        Ok(core)
    }

    pub fn find(&self, id: u64) -> Option<Rc<FilterCore>> {
        self.list.borrow().iter().find(|core| core.id == id).cloned()
    }

    /// Переглядач закрито: команда зупиняється, копії — назад, файл
    /// виводу — геть.
    pub fn forget(&self, id: u64) -> bool {
        let gone = {
            let mut list = self.list.borrow_mut();
            let Some(at) = list.iter().position(|core| core.id == id) else { return false };
            list.remove(at)
        };
        gone.give_back();
        true
    }

    /// Звірка після повернення у свою сесію: команди, яких вікно не тримає,
    /// — геть (EN-5.2).
    pub fn held(&self, held: &[u64]) {
        let stale: Vec<u64> = self.list.borrow().iter().filter(|core| !held.contains(&core.id)).map(|core| core.id).collect();
        for id in stale {
            self.forget(id);
        }
    }

    /// Сесію підхопило інше вікно чи вона закривається: переглядачі старого
    /// вікна не відновлюються — усі команди геть (EN-5.2).
    pub fn forget_all(&self) {
        for id in self.ids() {
            self.forget(id);
        }
    }

    fn ids(&self) -> Vec<u64> {
        self.list.borrow().iter().map(|core| core.id).collect()
    }

    pub fn disconnected(&self, conn: ConnId) {
        for core in self.list.borrow().iter() {
            core.disconnected(conn);
        }
    }
}

/// Команда — об'єкт протоколу `Filter` (PT-6.25): номер у реєстрі сесії.
/// Кидок capability команди не зупиняє (PT-2.33); команди, якої в реєстрі
/// вже нема (забута, сесію підхопило інше вікно), — `forget` нічого не
/// робить, `output` — відмова `notFound`.
pub struct FilterImpl {
    session: Weak<crate::session::SessionState>,
    id: u64,
}

/// Об'єкт команди `id` сесії `session`.
pub fn object(session: &Rc<crate::session::SessionState>, id: u64) -> filter::Client {
    capnp_rpc::new_client(FilterImpl { session: Rc::downgrade(session), id })
}

impl FilterImpl {
    fn core(&self) -> Option<Rc<FilterCore>> {
        self.session.upgrade().and_then(|session| session.filters.find(self.id))
    }
}

impl filter::Server for FilterImpl {
    async fn forget(self: capnp::capability::Rc<Self>, _: filter::ForgetParams, _: filter::ForgetResults) -> Result<(), capnp::Error> {
        if let Some(session) = self.session.upgrade() {
            session.filters.forget(self.id);
        }
        Ok(())
    }

    async fn output(self: capnp::capability::Rc<Self>, _: filter::OutputParams, mut results: filter::OutputResults) -> Result<(), capnp::Error> {
        let opened = match self.core() {
            Some(core) => crate::view::output(&core).await,
            None => Err(mc_vfs::VfsError::NotFound),
        };
        let mut out = results.get();
        match opened {
            Ok((file, probe)) => {
                out.set_file(capnp_rpc::new_client_from_rc(file));
                crate::view::write_probe(out.init_result().init_ok(), &probe);
            }
            Err(err) => {
                out.set_file(crate::objects::refused(err.clone()));
                mc_proto::convert::write_error(out.init_result().init_err(), &err);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Файл, на якому диск повний.
    struct Full;

    impl std::io::Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(libc::ENOSPC))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn невдалий_запис_виводу_дає_output_failed() {
        let demand = Demand { upto: std::sync::Mutex::new(AHEAD), grew: std::sync::Condvar::new() };
        let mut grew = Vec::new();
        let failed = pump(&mut &b"line\n"[..], &mut Full, &demand, &AtomicBool::new(false), |size| grew.push(size));
        let text = failed.expect("запис не вдався");
        assert!(text.contains("No space left on device"), "{text}");
        assert!(grew.is_empty());
        // Код команди, яку вбили ми, причини не міняє.
        use std::os::unix::process::ExitStatusExt as _;
        let killed = std::process::ExitStatus::from_raw(libc::SIGTERM);
        assert_eq!(end_of(Some(text.clone()), Ok(killed)), End::OutputFailed(text));
        assert_eq!(end_of(None, Ok(killed)), End::Signalled(libc::SIGTERM));
        assert_eq!(end_of(None, Ok(std::process::ExitStatus::from_raw(3 << 8))), End::Exited(3));
    }

    #[test]
    fn вивід_пишеться_цілим() {
        let demand = Demand { upto: std::sync::Mutex::new(AHEAD), grew: std::sync::Condvar::new() };
        let mut file = Vec::new();
        let mut grew = Vec::new();
        assert_eq!(pump(&mut &b"abc"[..], &mut file, &demand, &AtomicBool::new(false), |size| grew.push(size)), None);
        assert_eq!(file, b"abc");
        assert_eq!(grew, [3]);
    }
}
