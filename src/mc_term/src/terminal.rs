//! Terminal (TM-4): Pty й Emulator разом. Один цикл в одному місці: читає
//! pty, віддає байти емулятору (крізь фільтр власника, якщо він є), пише
//! відповіді програмі назад, дочитує pty після виходу процесу. Події екрана
//! йдуть слухачеві, події життя й змісту — каналом власнику.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use crate::emulator::{self, Cell as ScreenCell, DocPoint, Emulator, Features, Gone, LineNo, Mark, Palette, Screen, View};
use crate::pty::{Command, Handle, Pty};

/// Скільки Terminal дочитує pty після виходу процесу: нащадки, що тримають
/// термінал, на довше вихід не затримують (SH-4.5).
const DRAIN: Duration = Duration::from_millis(100);

/// Найбільший шматок читання й запису.
const CHUNK: usize = 64 * 1024;

/// Слухач екрана (TM-4.3) — Frames. Terminal кличе його лише після `feed`,
/// коли вже відпустив свій стан. Методи, крім `exited`, нічого не будують:
/// запам'ятовують подію й планують кадр; екран читається пізніше.
pub trait ScreenListener {
    /// Екран змінився.
    fn changed(&self);
    /// OSC 0/2; порожній — скидання.
    fn title(&self, title: String);
    fn bell(&self);
    /// OSC 52.
    fn clipboard(&self, text: String);
    /// Процес вийшов і pty дочитано: останній стан екрана — зараз.
    fn exited(&self, code: i32);
}

/// Крок фільтра байтів (TM-4.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Віддати емулятору стільки байтів.
    Feed(usize),
    /// Пропустити стільки байтів: емулятор їх не бачить.
    Skip(usize),
    /// Решту притримати й приклеїти перед наступним шматком.
    Wait,
}

/// Фільтр байтів перед емулятором (TM-4.5): отримує решту шматка й вузький
/// погляд на курсор, повертає крок.
pub trait FeedFilter {
    fn step(&self, rest: &[u8], view: View) -> Step;
}

/// Подія власнику Terminal (TM-4.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Мітка OSC 133.
    Mark(Mark),
    /// Каталог програми, OSC 7.
    Cwd(String),
    /// Програма взяла альтернативний екран чи віддала його.
    AltScreen(bool),
    /// Процес вийшов, pty дочитано: код (сигнал — 128 + номер).
    Exited(i32),
}

/// Програма чекає вводу з термінала (TM-4.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    /// Рядок курсора до курсора.
    pub question: String,
    /// Відлуння вимкнене.
    pub secret: bool,
}

/// Сигнальна клавіша термінала (PT-2.39): Ctl-c, Ctl-\, Ctl-z.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Interrupt,
    Quit,
    Suspend,
}

impl Control {
    /// Байт клавіші: його бачить програма, що вимкнула сигнали.
    pub fn byte(self) -> u8 {
        match self {
            Control::Interrupt => 0x03,
            Control::Quit => 0x1c,
            Control::Suspend => 0x1a,
        }
    }

    /// Сигнал і керуючий знак термінала, що його дає.
    fn signal(self) -> (i32, usize) {
        match self {
            Control::Interrupt => (libc::SIGINT, libc::VINTR),
            Control::Quit => (libc::SIGQUIT, libc::VQUIT),
            Control::Suspend => (libc::SIGTSTP, libc::VSUSP),
        }
    }
}

/// Що, крім команди, Terminal бере при створенні.
pub struct Options {
    pub listener: Rc<dyn ScreenListener>,
    pub filter: Option<Rc<dyn FeedFilter>>,
    pub palette: Option<Palette>,
}

pub struct Terminal {
    pty: Pty,
    emulator: RefCell<Box<dyn Emulator>>,
    listener: Rc<dyn ScreenListener>,
    filter: Option<Rc<dyn FeedFilter>>,
    owner: smol::channel::Sender<Event>,
    /// Байти, які фільтр притримав до наступного шматка.
    held: RefCell<Vec<u8>>,
    /// Ще не записаний ввід програмі.
    input: RefCell<VecDeque<u8>>,
    /// Шматок, який цикл запису зараз пише в pty.
    inflight: Cell<bool>,
    /// Шматок, що пишеться, відкинуто: ставить `control` синхронно, до
    /// `tcflush`, а цикл запису перевіряє перед кожним `write` (R-171) —
    /// канал лише будить цикл, що чекає місця в pty.
    dropped: Cell<bool>,
    /// Ті, хто чекає, поки ввід дописано (`flushed`).
    flushed: RefCell<Vec<smol::channel::Sender<()>>>,
    wake: smol::channel::Sender<()>,
    /// Відкинути шматок, що пишеться (сигнальна клавіша, PT-2.39).
    discard: smol::channel::Sender<()>,
    alt: Cell<bool>,
    size: Cell<(u16, u16)>,
    /// Номер стану (NF-2.1): росте з кожним розібраним шматком і зміною
    /// розміру. Кадр і подія несуть його, щоб Pult застосовував подію не
    /// раніше за кадр, що її показує.
    seq: Cell<u64>,
    /// Знищення Terminal зупиняє цикл.
    _stop: smol::channel::Sender<()>,
}

impl Terminal {
    /// Запускає процес. Результат: Terminal, канал подій власнику і цикл, який
    /// власник має запустити на своєму виконавці.
    pub fn spawn(command: Command, options: Options) -> std::io::Result<(Rc<Self>, smol::channel::Receiver<Event>, impl Future<Output = ()> + 'static)> {
        let (cols, rows) = (command.cols.max(2), command.rows.max(1));
        let (pty, exit) = Pty::spawn(Command { cols, rows, ..command })?;
        let mut emulator = emulator::emulator(cols, rows);
        emulator.set_palette(options.palette);
        let (owner, events) = smol::channel::unbounded();
        let (wake, woken) = smol::channel::bounded(1);
        let (discard, discarded) = smol::channel::bounded(1);
        let (stop, stopped) = smol::channel::bounded(1);
        let handle = pty.handle();
        let terminal = Rc::new(Self {
            pty,
            emulator: RefCell::new(emulator),
            listener: options.listener,
            filter: options.filter,
            owner,
            held: RefCell::default(),
            input: RefCell::default(),
            inflight: Cell::new(false),
            dropped: Cell::new(false),
            flushed: RefCell::default(),
            wake,
            discard,
            alt: Cell::new(false),
            size: Cell::new((cols, rows)),
            seq: Cell::new(0),
            _stop: stop,
        });
        let weak = Rc::downgrade(&terminal);
        let drive = async move {
            let handle = Rc::new(handle);
            smol::future::zip(read_loop(weak.clone(), handle.clone(), exit, stopped), write_loop(weak, handle, woken, discarded)).await;
        };
        Ok((terminal, events, drive))
    }

    pub fn pid(&self) -> u32 {
        self.pty.pid()
    }

    /// Текст на екран повз програму й фільтр — як ехо оболонки до запуску
    /// програми (рядок команди Run, B-167). Кличеться до першого виводу.
    pub fn preface(&self, bytes: &[u8]) {
        self.emulator.borrow_mut().feed(bytes);
        self.after_feed();
    }

    /// Ввід програмі.
    pub fn write(&self, bytes: &[u8]) {
        self.queue(bytes);
    }

    /// У вводі ще лежить незаписане.
    pub fn pending_input(&self) -> bool {
        !self.input.borrow().is_empty() || self.inflight.get()
    }

    /// Ввід дописано в pty (зворотний тиск потоку вводу, PT-2.38): поки
    /// програма не читає і pty повний, майбутнє чекає. Terminal зник —
    /// готово.
    pub fn flushed(&self) -> impl Future<Output = ()> + 'static + use<> {
        let waiter = (self.pending_input()).then(|| {
            let (send, receive) = smol::channel::bounded(1);
            self.flushed.borrow_mut().push(send);
            receive
        });
        async move {
            if let Some(receive) = waiter {
                let _ = receive.recv().await;
            }
        }
    }

    fn notify_flushed(&self) {
        if self.pending_input() {
            return;
        }
        for waiter in self.flushed.borrow_mut().drain(..) {
            let _ = waiter.try_send(());
        }
    }

    /// Сигнальна клавіша (PT-2.39) — те, що зробив би драйвер термінала.
    /// Сигнали ввімкнено (`ISIG`) і клавіша — керуючий знак термінала:
    /// сигнал групі переднього плану, непрочитаний ввід — геть (якщо не
    /// `NOFLSH`), і наш, і в черзі веденого кінця. Сигнали вимкнено (сирий
    /// режим: `vim`, `less`, `mc`): байт клавіші — звичайним вводом.
    pub fn control(&self, key: Control) {
        let (signal, index) = key.signal();
        let termios = self.pty.termios();
        let signals = termios.is_some_and(|t| t.c_lflag & libc::ISIG != 0 && t.c_cc[index] == key.byte());
        if !signals {
            self.queue(&[key.byte()]);
            return;
        }
        if termios.is_some_and(|t| t.c_lflag & libc::NOFLSH == 0) {
            self.input.borrow_mut().clear();
            if self.inflight.get() {
                self.dropped.set(true);
                let _ = self.discard.try_send(());
            }
            self.pty.flush_input();
            self.notify_flushed();
        }
        let group = self.pty.foreground().unwrap_or(self.pty.pid() as i32);
        // SAFETY: сигнал групі переднього плану нашого термінала.
        unsafe { libc::kill(-group, signal) };
    }

    /// Чи термінал у звичайному, канонічному режимі, поки передній план — сама
    /// група процесу термінала; `None` — попереду інша група, тож над програмою
    /// стоїть оболонка з job control (SH-4.10).
    pub fn cooked(&self) -> Option<bool> {
        if self.pty.foreground() != Some(self.pty.pid() as i32) {
            return None;
        }
        self.pty.termios().map(|t| t.c_lflag & libc::ICANON != 0)
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let size = (cols.max(2), rows.max(1));
        if self.size.replace(size) == size {
            return;
        }
        self.pty.resize(size.0, size.1);
        self.emulator.borrow_mut().resize(size.0, size.1);
        self.seq.set(self.seq.get() + 1);
        self.listener.changed();
    }

    pub fn set_palette(&self, palette: Palette) {
        self.emulator.borrow_mut().set_palette(Some(palette));
    }

    /// Сигнал групі процесів: процес — лідер своєї сесії.
    pub fn signal(&self, signal: i32) {
        // SAFETY: сигнал групі процесів термінала.
        unsafe { libc::kill(-(self.pty.pid() as i32), signal) };
    }

    pub fn screen(&self, out: &mut Screen) {
        self.emulator.borrow().screen(out);
    }

    /// Номер стану емулятора (NF-2.1): екран, знятий зараз `screen`, показує
    /// саме цей стан.
    pub fn seq(&self) -> u64 {
        self.seq.get()
    }

    pub fn view(&self) -> View {
        self.emulator.borrow().view()
    }

    pub fn lines(&self, from: LineNo, count: usize) -> Result<Vec<Vec<ScreenCell>>, Gone> {
        self.emulator.borrow().lines(from, count)
    }

    pub fn first_line(&self) -> LineNo {
        self.emulator.borrow().first_line()
    }

    /// Кінцевий текст основного екрана (`Emulator::final_lines`).
    pub fn final_lines(&self) -> Vec<Vec<ScreenCell>> {
        self.emulator.borrow().final_lines()
    }

    pub fn end_line(&self) -> LineNo {
        self.emulator.borrow().end_line()
    }

    /// Непорожніх рядків основного екрана (`Emulator::filled_rows`).
    pub fn filled_rows(&self) -> usize {
        self.emulator.borrow().filled_rows()
    }

    pub fn text(&self, from: DocPoint, to: DocPoint) -> String {
        self.emulator.borrow().text(from, to)
    }

    pub fn supports(&self) -> Features {
        self.emulator.borrow().supports()
    }

    /// Програма чекає вводу (TM-4.6, SH-8.9): нитка процесу термінала стоїть
    /// у читанні pts, термінал у канонічному режимі, ввід уже дочитано.
    /// Нащадок, чий `/proc` закритий (setuid: `sudo`, `su`, R-09), читання не
    /// показує — тоді рішення за самим станом термінала: канонічний режим,
    /// вимкнене відлуння й порожня черга нашого вводу — питання-секрет.
    pub fn waiting(&self) -> Option<Waiting> {
        let target = self.pty.pts();
        let mut closed = false;
        let reading = crate::procs::descendants(self.pty.pid()).into_iter().any(|pid| match crate::procs::reads(pid, target) {
            Some(reads) => reads,
            None => {
                closed = true;
                false
            }
        });
        let termios = self.pty.termios();
        // Програма в «сирому» режимі (vim, меню) читає клавіші — це не питання.
        if !termios.is_some_and(|t| t.c_lflag & libc::ICANON != 0) || self.pending_input() {
            return None;
        }
        let secret = termios.is_some_and(|t| t.c_lflag & libc::ECHO == 0);
        if !reading && !(closed && secret) {
            return None;
        }
        Some(Waiting { question: self.emulator.borrow().cursor_text(), secret })
    }

    fn queue(&self, bytes: &[u8]) {
        self.input.borrow_mut().extend(bytes);
        let _ = self.wake.try_send(());
    }

    /// Шматок з pty: крізь фільтр — емулятору.
    fn output(&self, chunk: &[u8]) {
        let mut emulator = self.emulator.borrow_mut();
        let mut data = std::mem::take(&mut *self.held.borrow_mut());
        data.extend_from_slice(chunk);
        match &self.filter {
            None => emulator.feed(&data),
            Some(filter) => {
                let mut pos = 0;
                while pos < data.len() {
                    match filter.step(&data[pos..], emulator.view()) {
                        Step::Feed(n) if n > 0 => {
                            let end = (pos + n).min(data.len());
                            emulator.feed(&data[pos..end]);
                            pos = end;
                        }
                        Step::Skip(n) if n > 0 => pos = (pos + n).min(data.len()),
                        _ => {
                            *self.held.borrow_mut() = data[pos..].to_vec();
                            break;
                        }
                    }
                }
            }
        }
        drop(emulator);
        self.after_feed();
    }

    /// Після `feed`, стан відпущено: відповіді — програмі, події — слухачеві й
    /// власнику.
    fn after_feed(&self) {
        self.seq.set(self.seq.get() + 1);
        let (mut replies, mut events) = (Vec::new(), Vec::new());
        let alt = {
            let mut emulator = self.emulator.borrow_mut();
            emulator.take_replies(&mut replies);
            emulator.take_events(&mut events);
            emulator.view().alt
        };
        if !replies.is_empty() {
            self.queue(&replies);
        }
        for event in events {
            match event {
                emulator::Event::Title(title) => self.listener.title(title),
                emulator::Event::Bell => self.listener.bell(),
                emulator::Event::Clipboard(text) => self.listener.clipboard(text),
                emulator::Event::Mark(mark) => {
                    let _ = self.owner.try_send(Event::Mark(mark));
                }
                emulator::Event::Cwd(cwd) => {
                    let _ = self.owner.try_send(Event::Cwd(cwd));
                }
            }
        }
        if alt != self.alt.replace(alt) {
            let _ = self.owner.try_send(Event::AltScreen(alt));
        }
        self.listener.changed();
    }

    /// Процес вийшов, pty дочитано: притримане фільтром — емулятору як є,
    /// слухачеві — `exited`, власнику — код.
    fn finish(&self, code: i32) {
        let held = std::mem::take(&mut *self.held.borrow_mut());
        if !held.is_empty() {
            self.emulator.borrow_mut().feed(&held);
            self.after_feed();
        }
        self.listener.exited(code);
        let _ = self.owner.try_send(Event::Exited(code));
    }
}

/// Що розбудило цикл читання.
enum Got {
    Data(usize),
    Eof,
    Exit(i32),
    Drained,
    Stop,
}

/// Читає pty, поки процес не вийде і pty не дочитано (чи не мине `DRAIN`).
async fn read_loop(weak: Weak<Terminal>, handle: Rc<Handle>, exit: smol::channel::Receiver<i32>, stop: smol::channel::Receiver<()>) {
    use smol::future::{or, pending};
    let mut buffer = vec![0u8; CHUNK];
    let (mut eof, mut code, mut deadline) = (false, None, None::<Instant>);
    loop {
        let got = {
            let read = async {
                if eof {
                    return pending().await;
                }
                match handle.read(&mut buffer).await {
                    Ok(0) | Err(_) => Got::Eof,
                    Ok(n) => Got::Data(n),
                }
            };
            let exited = async {
                if code.is_some() {
                    return pending().await;
                }
                Got::Exit(exit.recv().await.unwrap_or(-1))
            };
            let drained = async {
                match deadline {
                    Some(at) => {
                        smol::Timer::at(at).await;
                        Got::Drained
                    }
                    None => pending().await,
                }
            };
            let stopped = async {
                let _ = stop.recv().await;
                Got::Stop
            };
            or(or(read, exited), or(drained, stopped)).await
        };
        match got {
            Got::Data(n) => {
                let Some(terminal) = weak.upgrade() else { return };
                terminal.output(&buffer[..n]);
            }
            Got::Eof => {
                eof = true;
                if code.is_some() {
                    break;
                }
            }
            Got::Exit(exit) => {
                code = Some(exit);
                if eof {
                    break;
                }
                deadline = Some(Instant::now() + DRAIN);
            }
            Got::Drained => break,
            Got::Stop => return,
        }
    }
    if let Some(terminal) = weak.upgrade() {
        terminal.finish(code.unwrap_or(-1));
    }
}

/// Дописує ввід у pty, поки Terminal живий. Шматок забирається з черги до
/// запису: сигнальна клавіша чистить чергу й відкидає шматок, що пишеться
/// (`discard`), не зачепивши вводу, що прийде після неї.
async fn write_loop(weak: Weak<Terminal>, handle: Rc<Handle>, woken: smol::channel::Receiver<()>, discard: smol::channel::Receiver<()>) {
    while woken.recv().await.is_ok() {
        loop {
            let chunk = {
                let Some(terminal) = weak.upgrade() else { return };
                let mut input = terminal.input.borrow_mut();
                if input.is_empty() {
                    break;
                }
                let n = input.len().min(CHUNK);
                terminal.inflight.set(true);
                terminal.dropped.set(false);
                input.drain(..n).collect::<Vec<u8>>()
            };
            // Відкидання до цього шматка його не стосується.
            while discard.try_recv().is_ok() {}
            let dropped = || weak.upgrade().is_none_or(|terminal| terminal.dropped.get());
            let written = smol::future::or(async { Some(handle.write_all(&chunk, dropped).await) }, async {
                let _ = discard.recv().await;
                None
            })
            .await;
            let Some(terminal) = weak.upgrade() else { return };
            terminal.inflight.set(false);
            if matches!(written, Some(Err(_))) {
                terminal.input.borrow_mut().clear();
                terminal.notify_flushed();
                break;
            }
            terminal.notify_flushed();
        }
    }
}

/// Terminal над справжнім pty (TM-7.2).
#[cfg(test)]
mod tests {
    use super::*;

    /// Слухач, що записує події.
    #[derive(Default)]
    struct Recorder {
        changed: Cell<usize>,
        exited: RefCell<Option<i32>>,
        titles: RefCell<Vec<String>>,
    }

    impl ScreenListener for Recorder {
        fn changed(&self) {
            self.changed.set(self.changed.get() + 1);
        }
        fn title(&self, title: String) {
            self.titles.borrow_mut().push(title);
        }
        fn bell(&self) {}
        fn clipboard(&self, _: String) {}
        fn exited(&self, code: i32) {
            *self.exited.borrow_mut() = Some(code);
        }
    }

    fn command(script: &str) -> Command {
        Command { program: "bash".into(), args: vec!["-c".into(), script.into()], dir: std::env::temp_dir(), env: Vec::new(), cols: 80, rows: 24 }
    }

    fn text(terminal: &Terminal) -> String {
        let mut screen = Screen::default();
        terminal.screen(&mut screen);
        screen.rows.iter().map(|row| emulator::cell_text(&row.cells)).collect::<Vec<_>>().join("\n")
    }

    /// Запускає скрипт і тіло тесту на одному виконавці з циклом Terminal.
    fn with_terminal(script: &str, body: impl AsyncFnOnce(Rc<Terminal>, Rc<Recorder>, smol::channel::Receiver<Event>)) {
        let executor = smol::LocalExecutor::new();
        smol::block_on(executor.run(async {
            let recorder = Rc::new(Recorder::default());
            let options = Options { listener: recorder.clone(), filter: None, palette: None };
            let (terminal, events, drive) = Terminal::spawn(command(script), options).unwrap();
            executor.spawn(drive).detach();
            body(terminal, recorder, events).await;
        }));
    }

    async fn until(mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if check() {
                return true;
            }
            smol::Timer::after(Duration::from_millis(20)).await;
        }
        false
    }

    async fn exited(events: &smol::channel::Receiver<Event>) -> i32 {
        loop {
            if let Event::Exited(code) = events.recv().await.unwrap() {
                return code;
            }
        }
    }

    /// NF-2.1: номер стану росте з кожним розібраним шматком і зміною
    /// розміру; кожна зміна екрана — новий номер.
    #[test]
    fn номер_стану_росте() {
        with_terminal("printf a; sleep 0.2; printf b", async |terminal, recorder, events| {
            assert_eq!(exited(&events).await, 0);
            let fed = terminal.seq();
            assert!(fed >= 2, "два шматки — щонайменше два стани: {fed}");
            assert!(recorder.changed.get() as u64 <= fed, "кожна зміна екрана має свій номер");
            terminal.resize(100, 30);
            assert_eq!(terminal.seq(), fed + 1, "зміна розміру — новий стан");
            terminal.resize(100, 30);
            assert_eq!(terminal.seq(), fed + 1, "той самий розмір — стан той самий");
        });
    }

    #[test]
    fn відповідь_da_без_власника() {
        let script = r#"stty -icanon -echo min 1; printf '\033[c'; IFS= read -r -d c reply; printf '<%s>\n' "${reply#?}""#;
        with_terminal(script, async |terminal, recorder, events| {
            assert_eq!(exited(&events).await, 0);
            assert!(text(&terminal).contains("<[?6>"), "{}", text(&terminal));
            assert_eq!(*recorder.exited.borrow(), Some(0));
        });
    }

    #[test]
    fn питання_й_пароль() {
        with_terminal("read -p 'Name: ' name; read -s -p 'Password: ' secret; echo \"$name/$secret\"", async |terminal, _, events| {
            // Програма може вже стояти в `read`, поки питання ще не дійшло до
            // емулятора: тоді питання порожнє, і наступний такт його бачить.
            let name = Some(Waiting { question: "Name: ".into(), secret: false });
            assert!(until(|| terminal.waiting() == name).await, "питання: {:?} {}", terminal.waiting(), text(&terminal));
            terminal.write(b"bob\r");
            let password = Some(Waiting { question: "Password: ".into(), secret: true });
            assert!(until(|| terminal.waiting() == password).await, "пароль: {:?} {}", terminal.waiting(), text(&terminal));
            terminal.write(b"pw\r");
            assert_eq!(exited(&events).await, 0);
            assert!(text(&terminal).contains("bob/pw"), "{}", text(&terminal));
        });
    }

    /// Пароль через `/dev/tty`, як питають ssh, git і `getpass` (R-52).
    #[test]
    fn пароль_через_dev_tty() {
        with_terminal("stty -echo; printf 'Password: ' >/dev/tty; read -r secret </dev/tty; stty echo; echo \"<$secret>\"", async |terminal, _, events| {
            let password = Some(Waiting { question: "Password: ".into(), secret: true });
            assert!(until(|| terminal.waiting() == password).await, "пароль: {:?} {}", terminal.waiting(), text(&terminal));
            terminal.write(b"pw\r");
            assert_eq!(exited(&events).await, 0);
            assert!(text(&terminal).contains("<pw>"), "{}", text(&terminal));
        });
    }

    #[test]
    fn не_читає_не_чекає() {
        with_terminal("echo start; sleep 1", async |terminal, _, events| {
            assert!(until(|| text(&terminal).contains("start")).await);
            assert_eq!(terminal.waiting(), None);
            terminal.signal(libc::SIGTERM);
            assert_eq!(exited(&events).await, 128 + libc::SIGTERM);
        });
    }

    /// Виконавець, чий будильник на кожному опитуванні — новий об'єкт:
    /// `Waker::will_wake` між двома опитуваннями завжди хибне. Так було з
    /// async-task до DR-541 (100% ядра в Opsbox), і так законно буває, коли
    /// майбутнє опитують із різних задач.
    fn block_on_fresh_wakers<T>(future: impl Future<Output = T>) -> T {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::{Context, Poll, Wake, Waker};
        struct Shared {
            thread: std::thread::Thread,
            woken: AtomicBool,
        }
        struct Fresh(Arc<Shared>);
        impl Wake for Fresh {
            fn wake(self: Arc<Self>) {
                self.wake_by_ref();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.woken.store(true, Ordering::SeqCst);
                self.0.thread.unpark();
            }
        }
        let shared = Arc::new(Shared { thread: std::thread::current(), woken: AtomicBool::new(false) });
        let mut future = std::pin::pin!(future);
        loop {
            let waker = Waker::from(Arc::new(Fresh(shared.clone())));
            if let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
                return value;
            }
            while !shared.woken.swap(false, Ordering::SeqCst) {
                std::thread::park();
            }
        }
    }

    /// Процесорний час потоку тесту — того, що опитує цикл Terminal.
    fn thread_cpu() -> Duration {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime пише в нашу структуру.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    /// Ввід програмі, яка нічого не друкує: цикл Terminal чекає pty і не
    /// крутиться, навіть коли будильник задачі не впізнає себе
    /// (`will_wake` хибне). Задачу будить не pty (ввід, таймер) — читання pty
    /// не опитується наново без кінця.
    #[test]
    fn ввід_без_виводу_не_крутить_цикл() {
        let recorder = Rc::new(Recorder::default());
        let options = Options { listener: recorder, filter: None, palette: None };
        let (terminal, _events, drive) = Terminal::spawn(command("stty -echo; echo ready; exec sleep 30"), options).unwrap();
        let spent = block_on_fresh_wakers(smol::future::or(
            async {
                drive.await;
                Duration::MAX
            },
            async {
                assert!(until(|| text(&terminal).contains("ready")).await, "{}", text(&terminal));
                terminal.write(b"typed\r");
                let start = thread_cpu();
                smol::Timer::after(Duration::from_secs(2)).await;
                thread_cpu() - start
            },
        ));
        terminal.signal(libc::SIGKILL);
        assert!(spent < Duration::from_millis(200), "за 2 с цикл Terminal набрав {spent:?} процесорного часу");
    }
}
