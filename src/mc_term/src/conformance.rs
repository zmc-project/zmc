//! Спільні перевірки реалізацій `Emulator` (TM-7.1): корпус потоків,
//! мітки OSC 133 і OSC 7, наскрізні номери логічних рядків, швидкість. Беруть
//! творця емулятора, тож тести `mc_term` і стенд кандидатів ганяють буквально ті
//! самі перевірки. Провал — `Err` з поясненням, а не паніка: стенд збирає
//! таблицю по всіх кандидатах.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::emulator::{Emulator, Event, LineNo, Maker, Mark, MarkKind, Screen, Style, Width, cell_text};

/// Розмір екрана корпусу.
pub const COLS: u16 = 80;
pub const ROWS: u16 = 24;

/// Каталог корпусу: записані потоки `*.bin` і очікувані стани `*.expect`.
pub fn streams_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/streams")
}

/// Потоки корпусу за іменем.
pub fn streams() -> Vec<PathBuf> {
    let mut streams: Vec<PathBuf> = std::fs::read_dir(streams_dir())
        .map(|dir| dir.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "bin")).collect())
        .unwrap_or_default();
    streams.sort();
    streams
}

/// Стан емулятора текстом — те, що звіряється з `*.expect`.
pub fn dump(emulator: &dyn Emulator, events: &[Event], replies: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut screen = Screen::default();
    emulator.screen(&mut screen);
    let mut out = String::new();
    let c = screen.cursor;
    let _ = writeln!(
        out,
        "size {}x{} cursor {},{} {:?} visible={} blink={} alt={} modes={:#x} history={}",
        screen.cols,
        screen.rows.len(),
        c.row,
        c.col,
        c.shape,
        c.visible,
        c.blink,
        screen.alt,
        screen.modes,
        screen.history
    );
    out.push_str("--- screen\n");
    for (index, row) in screen.rows.iter().enumerate() {
        let text: String = row
            .cells
            .iter()
            .filter(|cell| cell.width != Width::Tail)
            .flat_map(|cell| std::iter::once(cell.c).chain(cell.extra.iter().copied()))
            .collect();
        let _ = writeln!(out, "{index:2} {}:{}{}|{}", row.line.0, row.offset, if row.wrap { "+" } else { "" }, text.trim_end());
    }
    out.push_str("--- styles\n");
    for (index, row) in screen.rows.iter().enumerate() {
        let mut start = 0;
        while start < row.cells.len() {
            let style = row.cells[start].style;
            let mut end = start;
            while end + 1 < row.cells.len() && row.cells[end + 1].style == style {
                end += 1;
            }
            if style != Style::default() {
                let _ = writeln!(out, "{index}:{start}-{end} {style:?}");
            }
            start = end + 1;
        }
    }
    if !screen.links.is_empty() {
        out.push_str("--- links\n");
        for link in &screen.links {
            let _ = writeln!(out, "{link}");
        }
    }
    // Події екрана й події власнику Terminal віддає різним адресатам: порядок —
    // лише всередині кожної групи.
    let owner = |event: &&Event| matches!(event, Event::Mark(_) | Event::Cwd(_));
    out.push_str("--- events\n");
    for event in events.iter().filter(|event| !owner(event)) {
        let _ = writeln!(out, "{event:?}");
    }
    out.push_str("--- marks\n");
    for event in events.iter().filter(owner) {
        let _ = writeln!(out, "{event:?}");
    }
    out.push_str("--- replies\n");
    let _ = writeln!(out, "{}", replies.escape_ascii());
    let (first, end) = (emulator.first_line(), emulator.end_line());
    let _ = writeln!(out, "--- lines {}..{}", first.0, end.0);
    for (index, cells) in emulator.lines(first, end.0.saturating_sub(first.0) as usize).unwrap_or_default().iter().enumerate() {
        let _ = writeln!(out, "{}: {}", first.0 + index as u64, cell_text(cells));
    }
    out
}

/// Потік — у свіжий емулятор шматками по `chunk` байтів.
pub fn run(make: Maker, bytes: &[u8], chunk: usize) -> String {
    let mut emulator = make(COLS, ROWS);
    let (mut events, mut replies) = (Vec::new(), Vec::new());
    for piece in bytes.chunks(chunk.max(1)) {
        emulator.feed(piece);
        emulator.take_events(&mut events);
        emulator.take_replies(&mut replies);
    }
    dump(&*emulator, &events, &replies)
}

/// Один потік корпусу: стан цілим шматком і шматками по 7 байтів однаковий і
/// дорівнює очікуваному. Розбіжність — поруч у `<потік>.<name>.actual`.
pub fn corpus_stream(name: &str, make: Maker, stream: &Path) -> Result<(), String> {
    let bytes = std::fs::read(stream).map_err(|err| err.to_string())?;
    let whole = run(make, &bytes, bytes.len());
    let chunked = run(make, &bytes, 7);
    let expect = stream.with_extension("expect");
    let expected = std::fs::read_to_string(&expect).unwrap_or_default();
    let actual = expect.with_extension(format!("{name}.actual"));
    if whole != chunked {
        #[allow(clippy::disallowed_methods)]
        let _ = std::fs::write(&actual, format!("{whole}\n=== шматками по 7 байтів ===\n{chunked}"));
        return Err(format!("шматками інакше, ніж цілим (diff -u {} {})", expect.display(), actual.display()));
    }
    if whole != expected {
        #[allow(clippy::disallowed_methods)]
        let _ = std::fs::write(&actual, &whole);
        return Err(format!("≠ очікуваного: {} рядків різні (diff -u {} {})", differing_lines(&expected, &whole), expect.display(), actual.display()));
    }
    let _ = std::fs::remove_file(&actual);
    Ok(())
}

fn differing_lines(a: &str, b: &str) -> usize {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let common = a.iter().zip(&b).filter(|(x, y)| x != y).count();
    common + a.len().abs_diff(b.len())
}

/// Перевірка: назва й функція.
pub type Check = (&'static str, fn(Maker) -> Result<(), String>);

/// Перевірки міток OSC 133, OSC 7 і наскрізних номерів (TM-7.1).
pub const CHECKS: &[Check] = &[
    ("мітки: вид, код, місце, рядок", marks_basic),
    ("мітки: розірвана між feed, BEL і ST, D без коду", marks_torn),
    ("мітки: рядок сітки не зсувається з прокруткою", marks_grid_row),
    ("каталог OSC 7", cwd),
    ("номери після обрізання прокрутки", numbers_after_trim),
    ("рядок без початку відсутній цілком", partial_line_gone),
    ("мітка у великому шматку має номер", mark_in_big_chunk),
    ("мітка перед альтернативним екраном у тому самому шматку має номер", mark_before_alt_screen),
    ("зміна розміру не зсуває номерів", resize_keeps_numbers),
];

macro_rules! ensure_eq {
    ($left:expr, $right:expr, $($what:tt)+) => {
        match (&$left, &$right) {
            (left, right) => {
                if left != right {
                    return Err(format!("{}: {:?} ≠ {:?}", format!($($what)+), left, right));
                }
            }
        }
    };
}

macro_rules! ensure {
    ($cond:expr, $($what:tt)+) => {
        if !$cond {
            return Err(format!($($what)+));
        }
    };
}

fn feed(emulator: &mut dyn Emulator, bytes: &[u8]) -> Vec<Event> {
    emulator.feed(bytes);
    let mut events = Vec::new();
    emulator.take_events(&mut events);
    emulator.take_replies(&mut Vec::new());
    events
}

fn marks(events: &[Event]) -> Vec<Mark> {
    events.iter().filter_map(|event| if let Event::Mark(mark) = event { Some(mark.clone()) } else { None }).collect()
}

fn text(emulator: &dyn Emulator, line: u64) -> Option<String> {
    emulator.lines(LineNo(line), 1).ok()?.first().map(|cells| cell_text(cells))
}

fn marks_basic(make: Maker) -> Result<(), String> {
    let mut emulator = make(80, 24);
    let events = feed(&mut *emulator, b"\x1b]133;A\x07$ \x1b]133;B;zmc=k;n=7\x07echo hi\r\n\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07");
    let mark = |kind, exit, row, col, line| Mark { kind, exit, key: None, prompt: None, row, col, grid_row: row as u64, line: Some(LineNo(line)) };
    // Номер запрошення й ключ Shell — з параметрів мітки `B` (SL-3.3, R-10).
    let b = Mark { key: Some("k".into()), prompt: Some(7), ..mark(MarkKind::B, None, 0, 2, 0) };
    ensure_eq!(
        marks(&events),
        vec![mark(MarkKind::A, None, 0, 0, 0), b, mark(MarkKind::C, None, 1, 0, 1), mark(MarkKind::D, Some(0), 2, 0, 2)],
        "мітки"
    );
    Ok(())
}

/// Запрошення у два рядки в нижньому рядку екрана: перевід рядка між `A` і
/// `B` прокручує екран, і обидві мітки на екрані в тому самому рядку, а рядки
/// сітки різняться на один (PT-3.11).
fn marks_grid_row(make: Maker) -> Result<(), String> {
    let mut emulator = make(20, 3);
    let got = marks(&feed(&mut *emulator, b"1\r\n2\r\n\x1b]133;A\x07top\r\n$ \x1b]133;B\x07"));
    ensure_eq!(got.iter().map(|m| (m.kind, m.row, m.grid_row)).collect::<Vec<_>>(), vec![(MarkKind::A, 2, 2), (MarkKind::B, 2, 3)], "рядки міток");
    Ok(())
}

fn marks_torn(make: Maker) -> Result<(), String> {
    let mut emulator = make(80, 24);
    ensure!(marks(&feed(&mut *emulator, b"x\x1b]13")).is_empty(), "мітка до кінця послідовності");
    let torn = marks(&feed(&mut *emulator, b"3;A\x07"));
    ensure_eq!(torn.iter().map(|m| (m.kind, m.col)).collect::<Vec<_>>(), vec![(MarkKind::A, 1)], "розірвана мітка");
    let st = marks(&feed(&mut *emulator, b"\x1b]133;D;7\x1b\\\x1b]133;D\x07\x1b]133;P;k=i\x07"));
    ensure_eq!(st.iter().map(|m| (m.kind, m.exit)).collect::<Vec<_>>(), vec![(MarkKind::D, Some(7)), (MarkKind::D, None)], "ST, D без коду, P без події");
    Ok(())
}

fn cwd(make: Maker) -> Result<(), String> {
    let mut emulator = make(80, 24);
    let events = feed(&mut *emulator, b"\x1b]7;file://host/tmp/dir\x07");
    ensure_eq!(events, vec![Event::Cwd("file://host/tmp/dir".into())], "події");
    Ok(())
}

fn numbers_after_trim(make: Maker) -> Result<(), String> {
    let mut emulator = make(40, 10);
    let first = marks(&feed(&mut *emulator, b"\x1b]133;A\x07mark\r\n"));
    ensure_eq!(first.first().and_then(|m| m.line), Some(LineNo(0)), "рядок мітки");
    let mut out = Vec::new();
    for n in 1..=6000 {
        out.extend_from_slice(format!("L{n}\r\n").as_bytes());
    }
    feed(&mut *emulator, &out);
    ensure_eq!(text(&*emulator, 5000).as_deref(), Some("L5000"), "рядок 5000 до обрізання");
    ensure_eq!(emulator.first_line(), LineNo(0), "перший рядок до обрізання");
    out.clear();
    for n in 6001..=12000 {
        out.extend_from_slice(format!("L{n}\r\n").as_bytes());
    }
    feed(&mut *emulator, &out);
    // Рядок мітки випав — його номера вже нема, а не чужий рядок.
    ensure!(emulator.first_line() > LineNo(0), "перший рядок після обрізання — 0");
    ensure_eq!(emulator.lines(LineNo(0), 1), Err(crate::emulator::Gone), "рядок мітки після обрізання");
    let first = emulator.first_line().0;
    for n in [first, first + 1, 11000, 12000] {
        ensure_eq!(text(&*emulator, n), Some(format!("L{n}")), "рядок {n}");
    }
    ensure_eq!(emulator.end_line(), LineNo(12001), "кінець");
    Ok(())
}

fn partial_line_gone(make: Maker) -> Result<(), String> {
    let mut emulator = make(10, 5);
    // Один логічний рядок на 10 100 рядків сітки — довший за прокрутку.
    let mut out = vec![b'x'; 10 * 10_100];
    out.extend_from_slice(b"\r\nend\r\n");
    feed(&mut *emulator, &out);
    ensure_eq!(emulator.first_line(), LineNo(1), "перший рядок");
    ensure_eq!(emulator.lines(LineNo(0), 1), Err(crate::emulator::Gone), "рядок без початку");
    ensure_eq!(text(&*emulator, 1).as_deref(), Some("end"), "рядок 1");
    Ok(())
}

fn mark_in_big_chunk(make: Maker) -> Result<(), String> {
    let mut emulator = make(40, 10);
    let mut out = b"a\r\nb\x1b]133;A\x07".to_vec();
    out.extend(std::iter::repeat_n(&b"\r\n"[..], 20_000).flatten());
    let events = feed(&mut *emulator, &out);
    ensure_eq!(marks(&events).iter().map(|m| m.line).collect::<Vec<_>>(), vec![Some(LineNo(1))], "рядок мітки");
    ensure_eq!(emulator.lines(LineNo(1), 1), Err(crate::emulator::Gone), "рядок мітки після обрізання");
    Ok(())
}

/// Мітка `C`, за якою в тому самому шматку програма взяла альтернативний
/// екран (`vim` одразу після команди), — рядок основного екрана; мітка,
/// поставлена на альтернативному, номера не має (PT-3.17).
fn mark_before_alt_screen(make: Maker) -> Result<(), String> {
    let mut emulator = make(40, 10);
    feed(&mut *emulator, b"a\r\nb\r\n$ vim\r\n");
    let events = feed(&mut *emulator, b"\x1b]133;C\x07\x1b[?1049h\x1b[Hscreen\r\n\x1b]133;A\x07");
    ensure_eq!(marks(&events).iter().map(|m| (m.kind, m.line)).collect::<Vec<_>>(), vec![(MarkKind::C, Some(LineNo(3))), (MarkKind::A, None)], "мітки");
    let events = feed(&mut *emulator, b"\x1b[?1049l\x1b]133;D;0\x07");
    ensure_eq!(marks(&events).iter().map(|m| (m.kind, m.line)).collect::<Vec<_>>(), vec![(MarkKind::D, Some(LineNo(3)))], "мітка після виходу");
    Ok(())
}

fn resize_keeps_numbers(make: Maker) -> Result<(), String> {
    let mut emulator = make(40, 10);
    let mut out = Vec::new();
    for n in 0..10_500 {
        out.extend_from_slice(format!("line {n} {}\r\n", "y".repeat(n % 50)).as_bytes());
    }
    feed(&mut *emulator, &out);
    let first = emulator.first_line();
    for (cols, rows) in [(20, 10), (80, 30), (13, 7), (40, 10)] {
        emulator.resize(cols, rows);
        ensure!(emulator.first_line() >= first, "{cols}x{rows}: перший рядок зсунувся назад");
        let first = emulator.first_line().0;
        let end = emulator.end_line().0;
        ensure_eq!(end, 10_500, "{cols}x{rows}: кінець");
        for n in [first, (first + end) / 2, end - 1] {
            let expected = format!("line {n} {}", "y".repeat(n as usize % 50));
            ensure_eq!(text(&*emulator, n), Some(expected), "{cols}x{rows}: рядок {n}");
        }
    }
    Ok(())
}

/// Виміри швидкості одного потоку (TM-7.3).
#[derive(Clone, Debug)]
pub struct Speed {
    pub stream: &'static str,
    /// Прямий `alacritty_terminal`: найкращий прогін і розкид прогонів.
    pub direct: Duration,
    pub spread: Duration,
    pub ours: Duration,
}

impl Speed {
    /// Повільніша за пряму більше, ніж на похибку виміру.
    pub fn slower(&self) -> bool {
        self.ours > self.direct + self.spread
    }
}

/// Шматок, яким Terminal читає pty.
const CHUNK: usize = 64 * 1024;
const SPEED_COLS: u16 = 120;
const SPEED_ROWS: u16 = 40;
/// Прогонів кожного вимірювання.
const RUNS: usize = 5;

/// Потоки швидкості: `seq 3000000` і великий лог з кольорами.
pub fn speed_streams() -> Vec<(&'static str, Vec<u8>)> {
    let mut seq = Vec::with_capacity(30 << 20);
    for i in 1..=3_000_000u32 {
        seq.extend_from_slice(i.to_string().as_bytes());
        seq.extend_from_slice(b"\r\n");
    }
    let mut log = Vec::with_capacity(60 << 20);
    for i in 0..500_000u32 {
        let level = match i % 7 {
            0 => "\x1b[1;31mERROR\x1b[0m",
            1 | 2 => "\x1b[33mWARN \x1b[0m",
            _ => "\x1b[32mINFO \x1b[0m",
        };
        log.extend_from_slice(
            format!(
                "\x1b[2m2026-10-25 09:{:02}:{:02}.{:03}\x1b[0m {level} \x1b[36mworker-{}\x1b[0m request {i} took \x1b[1m{}ms\x1b[0m status=\x1b[38;5;{}m{}\x1b[0m\r\n",
                i / 60 % 60,
                i % 60,
                i % 1000,
                i % 16,
                i % 997,
                16 + i % 216,
                200 + i % 5
            )
            .as_bytes(),
        );
    }
    vec![("seq 3000000", seq), ("кольоровий лог", log)]
}

fn runs(mut run: impl FnMut() -> Duration) -> (Duration, Duration) {
    let all: Vec<Duration> = (0..RUNS).map(|_| run()).collect();
    let best = all.iter().min().copied().unwrap_or_default();
    let worst = all.iter().max().copied().unwrap_or_default();
    (best, worst - best)
}

/// Прямо в `alacritty_terminal`, без обгортки: найкращий прогін і розкид.
pub fn direct(data: &[u8]) -> (Duration, Duration) {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::{Config, Term, test::TermSize};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
    runs(|| {
        let config = Config { scrolling_history: crate::alacritty::SCROLLBACK, ..Config::default() };
        let mut term = Term::new(config, &TermSize::new(SPEED_COLS as usize, SPEED_ROWS as usize), VoidListener);
        let mut parser: Processor<StdSyncHandler> = Processor::new();
        let start = Instant::now();
        for chunk in data.chunks(CHUNK) {
            parser.advance(&mut term, chunk);
        }
        start.elapsed()
    })
}

/// Через реалізацію: найкращий прогін.
pub fn through(make: Maker, data: &[u8]) -> Duration {
    runs(|| {
        let mut emulator = make(SPEED_COLS, SPEED_ROWS);
        let (mut events, mut replies) = (Vec::new(), Vec::new());
        let start = Instant::now();
        for chunk in data.chunks(CHUNK) {
            emulator.feed(chunk);
            emulator.take_events(&mut events);
            emulator.take_replies(&mut replies);
        }
        start.elapsed()
    })
    .0
}

/// Швидкість реалізації на обох потоках проти прямого `alacritty_terminal`.
pub fn speed(make: Maker) -> Vec<Speed> {
    speed_streams()
        .into_iter()
        .map(|(stream, data)| {
            let (direct, spread) = direct(&data);
            Speed { stream, direct, spread, ours: through(make, &data) }
        })
        .collect()
}
