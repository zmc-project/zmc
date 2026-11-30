//! Полотно Run screen (SPEC §37.9): Opsbox шле Pult сітку
//! емулятора Run кадрами, Pult лише малює. Кадр — різниця з останнім
//! надісланим станом; поки Pult не прийняв два кадри, зміни накопичуються, тож
//! програма не гальмує, а проміжні стани пропускаються.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use mc_proto::opsbox_capnp::screen_sink;
use mc_term::{Color, CursorShape, LineNo, Style, Width};

use crate::session::ConnId;
use crate::slot::Slot;

use crate::server::spawn_local;

/// Кадрів без підтвердження (SH-10.3).
const IN_FLIGHT: u8 = 2;
/// Найменший інтервал між кадрами і затримка першого кадру після тиші.
const INTERVAL: Duration = Duration::from_millis(16);
const SETTLE: Duration = Duration::from_millis(3);
/// Найдовша затримка кадрів на ході мосту (NF-4.2).
const HOLD_MAX: Duration = Duration::from_millis(100);

use mc_frame::{MAX_LEN, Run, RunKind};

/// Ключ стилю кадру — стиль клітинки емулятора.
type StyleKey = Style;

/// Звідки Frames бере екран: Terminal Run чи Shell (TM-6.1). Посилання
/// слабке: Terminal тримає власник.
#[derive(Default)]
pub enum Source {
    #[default]
    None,
    Terminal(Weak<mc_term::Terminal>),
}

/// Що Frames і Run читають з емулятора.
pub trait Readable {
    fn screen(&self, out: &mut mc_term::Screen);
    fn first_line(&self) -> LineNo;
    fn end_line(&self) -> LineNo;
    fn lines(&self, from: LineNo, count: usize) -> Result<Vec<Vec<mc_term::Cell>>, mc_term::Gone>;
    fn view(&self) -> mc_term::View;
    /// Номер стану (NF-2.1); джерело без номерів — 0.
    fn seq(&self) -> u64 {
        0
    }
}

impl Readable for mc_term::Terminal {
    fn screen(&self, out: &mut mc_term::Screen) {
        mc_term::Terminal::screen(self, out);
    }
    fn first_line(&self) -> LineNo {
        mc_term::Terminal::first_line(self)
    }
    fn end_line(&self) -> LineNo {
        mc_term::Terminal::end_line(self)
    }
    fn lines(&self, from: LineNo, count: usize) -> Result<Vec<Vec<mc_term::Cell>>, mc_term::Gone> {
        mc_term::Terminal::lines(self, from, count)
    }
    fn view(&self) -> mc_term::View {
        mc_term::Terminal::view(self)
    }
    fn seq(&self) -> u64 {
        mc_term::Terminal::seq(self)
    }
}

impl Source {
    fn with<R>(&self, f: impl FnOnce(&dyn Readable) -> R) -> Option<R> {
        match self {
            Source::None => None,
            Source::Terminal(terminal) => terminal.upgrade().map(|terminal| f(&*terminal)),
        }
    }
}

/// Рядок, як його бачить Pult.
#[derive(Clone, PartialEq, Default)]
struct Row {
    text: String,
    runs: Vec<u32>,
    wrap: bool,
    /// Місце в документі: логічний рядок і знак (SH-10.7).
    line: u32,
    offset: u32,
}

/// Що надіслано одному полотну.
#[derive(Default)]
struct Sent {
    rows: Vec<Row>,
    cols: usize,
    styles: HashMap<StyleKey, u16>,
    cursor: Option<(usize, usize, u8, bool, bool)>,
    modes: u32,
    title: Option<String>,
    /// Номер стану останнього надісланого кадру (NF-2.3).
    seq: u64,
}

/// Знімок полотна для нового приймача (SPEC §40.1): нічого не
/// надіслано, тож наступний кадр — повний.
impl crate::slot::Current<screen_sink::Client> for Screens {
    fn current(&self, _: &Slot<screen_sink::Client>) {
        *self.sent.borrow_mut() = Sent::default();
        self.in_flight.set(0);
        self.dirty.set(true);
    }
}

/// Frames Run чи Shell (TM-6): під'єднане полотно й кадри йому. Слухач
/// екрана свого Terminal (TM-6.3).
pub struct Screens {
    me: Weak<Screens>,
    sink: Slot<screen_sink::Client>,
    sent: RefCell<Sent>,
    in_flight: Cell<u8>,
    dirty: Cell<bool>,
    scheduled: Cell<bool>,
    last: Cell<Option<Instant>>,
    source: RefCell<Source>,
    /// Буфер стану екрана: кадр шістдесят разів на секунду не виділяє
    /// пам'ять наново.
    buffer: RefCell<mc_term::Screen>,
    /// Знімок скінченого Run (OP-8.13): з нього — кадр полотна, що
    /// під'єдналось пізніше.
    last_frame: RefCell<Option<LastFrame>>,
    /// Останній заголовок програми (OSC 0/2): полотно, що під'єдналось
    /// пізніше, бачить його й без нової зміни (CS-4.2).
    title: RefCell<Option<String>>,
    /// Події з минулого кадру: новий заголовок, дзвінок, буфер обміну.
    new_title: RefCell<Option<String>>,
    bell: Cell<bool>,
    clipboard: RefCell<Option<String>>,
    /// Хід мосту (NF-4.1): кадри притримано до мітки `B`; номер затримки —
    /// щоб таймер старої не зняв нову.
    held: Cell<Option<u64>>,
    holds: Cell<u64>,
}

impl Screens {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            sink: Slot::default(),
            sent: RefCell::default(),
            in_flight: Cell::new(0),
            dirty: Cell::new(false),
            scheduled: Cell::new(false),
            last: Cell::new(None),
            source: RefCell::default(),
            buffer: RefCell::default(),
            last_frame: RefCell::default(),
            title: RefCell::default(),
            new_title: RefCell::default(),
            bell: Cell::new(false),
            clipboard: RefCell::default(),
            held: Cell::new(None),
            holds: Cell::new(0),
        })
    }

    /// Номер стану, який зараз показав би кадр (NF-2.4): з емулятора, а
    /// скінченого Run — зі знімка.
    pub fn seq(&self) -> u64 {
        if let Some(last) = self.last_frame.borrow().as_ref() {
            return last.picture.seq;
        }
        self.source.borrow().with(|source| source.seq()).unwrap_or(0)
    }

    /// Хід мосту почався (NF-4.1): кадри — після `unhold` чи за
    /// `HOLD_MAX`.
    pub fn hold(&self) {
        let number = self.holds.get() + 1;
        self.holds.set(number);
        self.held.set(Some(number));
        let me = self.me.clone();
        spawn_local(async move {
            smol::Timer::after(HOLD_MAX).await;
            if let Some(screen) = me.upgrade()
                && screen.held.get() == Some(number)
            {
                screen.unhold();
            }
        });
    }

    /// Мітка `B` після ходу мосту чи вихід (NF-4.1, NF-4.2): притримане —
    /// одним кадром.
    pub fn unhold(&self) {
        if self.held.take().is_some() && self.dirty.get() {
            self.schedule();
        }
    }

    pub fn set_source(&self, source: Source) {
        *self.source.borrow_mut() = source;
    }

    /// Нове полотно: перший кадр — повний.
    pub fn attach(&self, owner: ConnId, sink: screen_sink::Client) {
        // Нова епоха: кадри в дорозі старого полотна вже не рахуються (SC-5.4).
        self.sink.attach(Some(owner), sink, self);
        self.mark_changed();
    }

    pub fn release(&self) {
        self.sink.take();
    }

    /// З'єднання `owner` відпустило полотно чи скінчилось: лише своє.
    pub fn disconnected(&self, owner: ConnId) {
        self.sink.clear(owner);
    }

    /// Екран змінився: кадр — коли дозволить керування потоком.
    pub fn mark_changed(&self) {
        if !self.sink.is_set() {
            return;
        }
        self.dirty.set(true);
        self.schedule();
    }

    /// Run скінчився: знімок екрана — синхронно, повз керування потоком і
    /// таймер; полотну, що є, — останній кадр, і воно відпускається.
    /// Пізніше під'єднане полотно отримає той самий знімок (OP-8.13).
    pub fn finished(&self) {
        // Вихід знімає затримку мосту (NF-4.2): останній кадр — одразу.
        self.held.set(None);
        let mut map = HashMap::new();
        let mut styles = Vec::new();
        let picture = self.picture(&mut map, &mut styles);
        let title = self.title(self.new_title.take());
        if let Some(picture) = picture {
            *self.last_frame.borrow_mut() = Some(LastFrame { picture, styles, title });
        }
        // Свіжий знімок — полотну цілком.
        *self.sent.borrow_mut() = Sent::default();
        self.dirty.set(true);
        self.send();
        self.release();
    }

    fn schedule(&self) {
        if self.scheduled.get() || self.in_flight.get() >= IN_FLIGHT {
            return;
        }
        self.scheduled.set(true);
        let wait = match self.last.get() {
            Some(last) if last.elapsed() < INTERVAL => INTERVAL - last.elapsed(),
            _ => SETTLE,
        };
        let me = self.me.clone();
        spawn_local(async move {
            smol::Timer::after(wait).await;
            let Some(screen) = me.upgrade() else { return };
            screen.scheduled.set(false);
            screen.send();
        });
    }

    fn send(&self) {
        // Хід мосту (NF-4.1): зміна лишається `dirty`, кадр — на `unhold`.
        if self.held.get().is_some() {
            return;
        }
        if !self.sink.is_set() || !self.dirty.replace(false) {
            return;
        }
        let sent = self.sink.try_ask(|sink| {
            let mut request = sink.frame_request();
            self.build(request.get().init_frame()).then(|| request.send().promise)
        });
        let Some((epoch, sent)) = sent else { return };
        self.in_flight.set(self.in_flight.get() + 1);
        self.last.set(Some(Instant::now()));
        let me = self.me.clone();
        spawn_local(async move {
            let ok = sent.await.is_ok();
            let Some(screen) = me.upgrade() else { return };
            // Відповідь кадру старої епохи нового полотна не стосується;
            // невдача вже зняла приймач своєї епохи.
            if screen.sink.epoch() != Some(epoch) {
                return;
            }
            screen.in_flight.set(screen.in_flight.get().saturating_sub(1));
            if !ok {
                return;
            }
            if screen.dirty.get() {
                screen.schedule();
            }
        });
    }

    /// Кадр: що змінилося з останнього надісланого. Скінчений Run — зі
    /// знімка (OP-8.13): емулятора вже нема.
    fn build(&self, frame: mc_proto::opsbox_capnp::frame::Builder) -> bool {
        let mut sent = self.sent.borrow_mut();
        if let Some(last) = self.last_frame.borrow().as_ref() {
            // Полотно отримує знімок цілком: свої стилі й усі рядки.
            if sent.styles.is_empty() && sent.rows.is_empty() {
                sent.styles = last.styles.iter().copied().collect();
                return write_frame(&mut sent, last.picture.clone(), last.styles.clone(), last.title.clone(), false, None, frame);
            }
            return false;
        }
        let mut new_styles = Vec::new();
        let Some(picture) = self.picture(&mut sent.styles, &mut new_styles) else { return false };
        let title = self.title(self.new_title.take());
        write_frame(&mut sent, picture, new_styles, title, self.bell.take(), self.clipboard.take(), frame)
    }

    /// Заголовок для кадру: нова зміна запам'ятовується, без неї — останній відомий.
    fn title(&self, changed: Option<String>) -> Option<String> {
        if changed.is_some() {
            *self.title.borrow_mut() = changed;
        }
        self.title.borrow().clone()
    }

    /// Екран з джерела; джерела вже нема — `None`.
    fn picture(&self, styles: &mut HashMap<StyleKey, u16>, new_styles: &mut Vec<(StyleKey, u16)>) -> Option<Picture> {
        let mut buffer = self.buffer.borrow_mut();
        let (first, seq) = self.source.borrow().with(|source| {
            source.screen(&mut buffer);
            (source.first_line(), source.seq())
        })?;
        Some(picture(&buffer, first, seq, styles, new_styles))
    }
}

/// Слухач екрана Terminal (TM-4.3): лише запам'ятовує подію й планує кадр;
/// `exited` знімає останній екран одразу.
impl mc_term::ScreenListener for Screens {
    fn changed(&self) {
        self.mark_changed();
    }

    fn title(&self, title: String) {
        *self.new_title.borrow_mut() = Some(title);
    }

    fn bell(&self) {
        self.bell.set(true);
    }

    fn clipboard(&self, text: String) {
        *self.clipboard.borrow_mut() = Some(text);
    }

    fn exited(&self, _code: i32) {
        self.finished();
    }
}

/// Екран Run так, як його бачить Pult: розмір, рядки, курсор і режими.
#[derive(Clone)]
struct Picture {
    cols: usize,
    lines: Vec<Row>,
    cursor: (usize, usize, u8, bool, bool),
    modes: u32,
    /// Номер стану емулятора, з якого знято екран (NF-2.2).
    seq: u64,
}

/// Знімок скінченого Run (OP-8.13): той самий формат рядків, свої стилі й
/// заголовок; емулятор після нього не тримається.
struct LastFrame {
    picture: Picture,
    styles: Vec<(StyleKey, u16)>,
    title: Option<String>,
}

/// Екран емулятора: стилі — номерами з `styles`, ще не відомі — і в
/// `new_styles`. Протокол рахує логічні рядки від найстарішого наявного
/// (TM-6.1): місце рядка — `LineNo − first`.
fn picture(screen: &mc_term::Screen, first: LineNo, seq: u64, styles: &mut HashMap<StyleKey, u16>, new_styles: &mut Vec<(StyleKey, u16)>) -> Picture {
    let mut lines = Vec::with_capacity(screen.rows.len());
    for row in &screen.rows {
        let line = row.line.0.saturating_sub(first.0).min(u32::MAX as u64) as u32;
        let mut out = Row { wrap: row.wrap, line, offset: row.offset, ..Row::default() };
        let mut current: Option<Run> = None;
        let flush = |out: &mut Row, current: &mut Option<Run>| {
            if let Some(run) = current.take() {
                out.runs.push(run.pack());
            }
        };
        for cell in &row.cells {
            if cell.width == Width::Tail {
                continue;
            }
            let key = cell.style;
            let style = match styles.get(&key) {
                Some(id) => *id,
                None => {
                    let id = styles.len() as u16 + 1;
                    styles.insert(key, id);
                    new_styles.push((key, id));
                    id
                }
            };
            let style = if key == StyleKey::default() { 0 } else { style };
            let kind = if !cell.extra.is_empty() {
                RunKind::Combined
            } else if cell.width == Width::Two {
                RunKind::Wide
            } else {
                RunKind::Normal
            };
            if kind == RunKind::Combined {
                flush(&mut out, &mut current);
                out.text.push(cell.c);
                out.text.extend(cell.extra.iter());
                out.runs.push(Run { style, kind, len: 1 + cell.extra.len() as u32 }.pack());
                continue;
            }
            match &mut current {
                Some(run) if run.style == style && run.kind == kind && run.len < MAX_LEN => run.len += 1,
                _ => {
                    flush(&mut out, &mut current);
                    current = Some(Run { style, kind, len: 1 });
                }
            }
            out.text.push(cell.c);
        }
        flush(&mut out, &mut current);
        lines.push(out);
    }
    let cursor = screen.cursor;
    let shape = match cursor.shape {
        CursorShape::Block => 0,
        CursorShape::Underline => 1,
        CursorShape::Beam => 2,
        CursorShape::Hollow => 3,
        CursorShape::Hidden => 4,
    };
    Picture { cols: screen.cols, lines, cursor: (cursor.row, cursor.col, shape, cursor.visible, cursor.blink), modes: screen.modes, seq }
}

/// Кадр у `frame`: що змінилося від `sent`; `false` — нічого.
fn write_frame(
    sent: &mut Sent,
    picture: Picture,
    new_styles: Vec<(StyleKey, u16)>,
    title: Option<String>,
    bell: bool,
    clipboard: Option<String>,
    mut frame: mc_proto::opsbox_capnp::frame::Builder,
) -> bool {
    let Picture { cols, lines, cursor, modes, seq } = picture;
    let rows = lines.len();
    let full = sent.rows.len() != rows || sent.cols != cols;
    if full {
        sent.rows = vec![Row { text: "\u{0}".into(), ..Row::default() }; rows];
        sent.cols = cols;
    }
    let changed: Vec<(usize, Row)> = lines.into_iter().enumerate().filter(|(row, line)| sent.rows[*row] != *line).collect();
    let title_changed = title.is_some() && title != sent.title;
    // Новий номер стану — кадр і без видимих змін (NF-2.3): подія з цим
    // номером інакше чекала б кадру, якого не буде.
    if changed.is_empty() && new_styles.is_empty() && Some(cursor) == sent.cursor && modes == sent.modes && !title_changed && !bell && clipboard.is_none() && !full && seq == sent.seq {
        return false;
    }
        frame.set_cols(cols as u16);
        frame.set_rows(rows as u16);
        frame.set_full(full);
        {
            let mut list = frame.reborrow().init_styles(new_styles.len() as u32);
            for (index, (key, id)) in new_styles.iter().enumerate() {
                let mut def = list.reborrow().get(index as u32);
                def.set_id(*id);
                write_color(def.reborrow().init_fg(), key.fg);
                write_color(def.reborrow().init_bg(), key.bg);
                write_color(def.reborrow().init_underline_color(), key.underline);
                def.set_flags(key.flags);
            }
        }
        {
            let mut list = frame.reborrow().init_lines(changed.len() as u32);
            for (index, (row, line)) in changed.iter().enumerate() {
                let mut update = list.reborrow().get(index as u32);
                update.set_row(*row as u16);
                update.set_col(0);
                update.set_wrap(line.wrap);
                update.set_line(line.line);
                update.set_offset(line.offset);
                update.set_text(line.text.as_str());
                let mut runs = update.init_runs(line.runs.len() as u32);
                for (k, value) in line.runs.iter().enumerate() {
                    runs.set(k as u32, *value);
                }
            }
        }
        {
            let mut out = frame.reborrow().init_cursor();
            out.set_row(cursor.0 as u16);
            out.set_col(cursor.1 as u16);
            out.set_shape(match cursor.2 {
                0 => mc_proto::opsbox_capnp::CursorShape::Block,
                1 => mc_proto::opsbox_capnp::CursorShape::Underline,
                2 => mc_proto::opsbox_capnp::CursorShape::Beam,
                3 => mc_proto::opsbox_capnp::CursorShape::Hollow,
                _ => mc_proto::opsbox_capnp::CursorShape::Hidden,
            });
            out.set_visible(cursor.3);
            out.set_blink(cursor.4);
        }
        frame.set_modes(modes);
        if let Some(title) = &title {
            frame.set_title(title.as_str());
            sent.title = Some(title.clone());
        } else if let Some(title) = &sent.title {
            frame.set_title(title.as_str());
        }
        frame.set_bell(bell);
        if let Some(text) = &clipboard {
            frame.set_clipboard(text.as_str());
            frame.set_has_clipboard(true);
        }
        for (row, line) in changed {
            sent.rows[row] = line;
        }
        sent.cursor = Some(cursor);
        sent.modes = modes;
        frame.set_seq(seq);
        sent.seq = seq;
    true
}

fn write_color(mut out: mc_proto::opsbox_capnp::color::Builder, color: Color) {
    match color {
        Color::Default => {
            out.init_default();
        }
        Color::Named(index) => out.set_named(index),
        Color::Indexed(index) => out.set_indexed(index),
        Color::Rgb(rgb) => {
            let mut out = out.init_rgb();
            out.set_r(rgb.r);
            out.set_g(rgb.g);
            out.set_b(rgb.b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Переклад номерів на межі з протоколом (TM-8.8): після обрізання
    /// прокрутки `Run.lines(0, n)` — найстаріші рядки, що є, а місце рядка
    /// екрана в кадрі вказує на той самий рядок, що й `Run.lines`.
    /// Емулятор без pty — для тесту.
    impl Readable for RefCell<Box<dyn mc_term::Emulator>> {
        fn screen(&self, out: &mut mc_term::Screen) {
            self.borrow().screen(out);
        }
        fn first_line(&self) -> LineNo {
            self.borrow().first_line()
        }
        fn end_line(&self) -> LineNo {
            self.borrow().end_line()
        }
        fn lines(&self, from: LineNo, count: usize) -> Result<Vec<Vec<mc_term::Cell>>, mc_term::Gone> {
            self.borrow().lines(from, count)
        }
        fn view(&self) -> mc_term::View {
            self.borrow().view()
        }
    }

    /// NF-2.3: кадр без видимих змін іде, лише коли виріс номер стану, і
    /// несе його.
    #[test]
    fn новий_номер_без_змін_дає_кадр() {
        let emulator: RefCell<Box<dyn mc_term::Emulator>> = RefCell::new(mc_term::emulator(20, 3));
        emulator.borrow_mut().feed(b"abc");
        let mut screen = mc_term::Screen::default();
        emulator.screen(&mut screen);
        let mut sent = Sent::default();
        let mut write = |seq: u64| {
            let mut message = capnp::message::Builder::new_default();
            let frame = message.init_root::<mc_proto::opsbox_capnp::frame::Builder>();
            let picture = picture(&screen, LineNo(0), seq, &mut HashMap::new(), &mut Vec::new());
            let wrote = write_frame(&mut sent, picture, Vec::new(), None, false, None, frame);
            let seq = message.get_root_as_reader::<mc_proto::opsbox_capnp::frame::Reader>().map(|frame| frame.get_seq()).unwrap_or(0);
            (wrote, seq)
        };
        assert_eq!(write(1), (true, 1), "перший кадр");
        assert!(!write(1).0, "ні змін, ні нового номера — кадру нема");
        assert_eq!(write(2), (true, 2), "новий номер — кадр без змін");
    }

    /// Приймач кадрів для тесту: рахує їх.
    struct Counter(Rc<Cell<usize>>);

    impl screen_sink::Server for Counter {
        async fn frame(self: capnp::capability::Rc<Self>, _: screen_sink::FrameParams, _: screen_sink::FrameResults) -> Result<(), capnp::Error> {
            self.0.set(self.0.get() + 1);
            Ok(())
        }
    }

    /// NF-4.1, NF-4.2: затримка тримає кадри, `unhold` відпускає їх одним
    /// кадром, а без `unhold` вони йдуть через `HOLD_MAX`.
    #[test]
    fn затримка_тримає_й_відпускає_кадри() {
        crate::server::run_thread(async {
            let screens = Screens::new();
            let options = mc_term::Options { listener: screens.clone(), filter: None, palette: None };
            let command = mc_term::Command { program: "cat".into(), args: Vec::new(), dir: std::env::temp_dir(), env: Vec::new(), cols: 20, rows: 3 };
            let (terminal, _events, drive) = mc_term::Terminal::spawn(command, options).unwrap();
            spawn_local(drive);
            screens.set_source(Source::Terminal(Rc::downgrade(&terminal)));
            let frames = Rc::new(Cell::new(0));
            screens.attach(ConnId(1), capnp_rpc::new_client(Counter(frames.clone())));
            let settle = || smol::Timer::after(Duration::from_millis(60));
            settle().await;
            let start = frames.get();
            assert!(start >= 1, "перший кадр після під'єднання");
            screens.hold();
            terminal.write(b"one\n");
            settle().await;
            assert_eq!(frames.get(), start, "під затримкою кадрів нема");
            screens.unhold();
            settle().await;
            assert_eq!(frames.get(), start + 1, "unhold — один кадр");
            screens.hold();
            terminal.write(b"two\n");
            smol::Timer::after(HOLD_MAX + Duration::from_millis(80)).await;
            assert_eq!(frames.get(), start + 2, "затримка знялась сама");
            terminal.signal(libc::SIGKILL);
        });
    }

    #[test]
    fn кадр_і_lines_рахують_однаково() {
        let emulator: RefCell<Box<dyn mc_term::Emulator>> = RefCell::new(mc_term::emulator(40, 10));
        let mut out = Vec::new();
        for n in 0..10_500 {
            out.extend_from_slice(format!("L{n}\r\n").as_bytes());
        }
        out.extend_from_slice(b"tail");
        emulator.borrow_mut().feed(&out);
        let first = emulator.first_line();
        assert!(first > LineNo(0));
        let (lines, total) = crate::runner::doc_lines(&emulator, 0, 2);
        assert_eq!(lines, vec![format!("L{}", first.0).into_bytes(), format!("L{}", first.0 + 1).into_bytes()]);
        assert_eq!(total as u64, emulator.end_line().0 - first.0);
        let mut screen = mc_term::Screen::default();
        emulator.screen(&mut screen);
        let picture = picture(&screen, first, 0, &mut HashMap::new(), &mut Vec::new());
        for row in picture.lines.iter().filter(|row| !row.text.trim().is_empty()) {
            let (line, _) = crate::runner::doc_lines(&emulator, row.line as usize, 1);
            assert_eq!(String::from_utf8_lossy(&line[0]), row.text.trim_end(), "рядок {}", row.line);
        }
    }
}
