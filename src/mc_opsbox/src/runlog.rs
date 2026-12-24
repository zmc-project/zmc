//! Вивід Run (SPEC §37 SH-4.7, SH-9.3): файл логічних рядків із
//! кольорами SGR і без інших керуючих послідовностей. Run пише його в кінці з
//! емулятора: кінцевий вигляд екрана, правило «кадр», фільтр рамок.

use std::cell::Cell;
use std::io::Write as _;
use std::path::PathBuf;

/// Файл виводу й індекс його рядків.
pub struct Log {
    pub path: PathBuf,
    file: Option<std::fs::File>,
    /// Зсув початку кожного рядка.
    offsets: Vec<u64>,
    size: u64,
    /// Два порожні рядки поспіль — в один (SH-9.3).
    last_empty: bool,
    /// Межа розміру одного запису (SH-4.8): запис пишеться на кінці Run, і
    /// вивід понад бюджет лишає хвіст на половину бюджету, щоб один запис не
    /// займав `/tmp` — часто tmpfs, тобто пам'ять машини (R-162).
    limit: u64,
    /// Рядків, відрізаних з голови межею: номер рядка, дописаного `push`, —
    /// `pushed() - cut` (знімок скінченого Run, DR-431).
    cut: u64,
}

impl Log {
    pub fn create(path: PathBuf, limit: u64) -> std::io::Result<Self> {
        let file = mc_paths::scratch::create(&path)?;
        Ok(Self { path, file: Some(file), offsets: Vec::new(), size: 0, last_empty: false, limit, cut: 0 })
    }

    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Скільки рядків дописано за весь запис, разом із відрізаними.
    pub fn pushed(&self) -> u64 {
        self.cut + self.offsets.len() as u64
    }

    /// Скільки рядків відрізано з голови.
    pub fn cut(&self) -> u64 {
        self.cut
    }

    /// Дописати рядок (без `\n`).
    pub fn push(&mut self, line: &[u8]) {
        let empty = visible_empty(line);
        if empty && self.last_empty {
            return;
        }
        self.last_empty = empty;
        let Some(file) = self.file.as_mut() else { return };
        if file.write_all(line).and_then(|()| file.write_all(b"\n")).is_err() {
            return;
        }
        self.offsets.push(self.size);
        self.size += line.len() as u64 + 1;
        if self.limit > 0 && self.size > self.limit {
            self.cut_head();
        }
    }

    /// Понад межу — старша половина рядків геть, як прокрутка термінала:
    /// хвіст переписується в новий файл. Переписується половина межі на
    /// кожну половину межі дописаного — копіювання не росте з виводом.
    fn cut_head(&mut self) {
        use std::io::{Read as _, Seek as _};
        let keep_from = self.offsets.partition_point(|offset| *offset < self.size - self.limit / 2);
        let Some(&base) = self.offsets.get(keep_from) else { return };
        let copied = (|| -> std::io::Result<std::fs::File> {
            let mut from = std::fs::File::open(&self.path)?;
            from.seek(std::io::SeekFrom::Start(base))?;
            let mut buf = Vec::new();
            from.read_to_end(&mut buf)?;
            mc_paths::scratch::replace(&self.path, &buf)
        })();
        let Ok(file) = copied else { return };
        self.file = Some(file);
        self.offsets.drain(..keep_from);
        self.cut += keep_from as u64;
        for offset in &mut self.offsets {
            *offset -= base;
        }
        self.size -= base;
    }

    /// Знімок для читання поза потоком сесії: потік сесії не читає диска
    /// (codeReview261008 WGF #59) — пошук і рядки закінченого Run ідуть у
    /// пул потоків.
    pub fn reader(&self) -> Reader {
        Reader { path: self.path.clone(), offsets: self.offsets.clone(), size: self.size }
    }

    /// Run скінчився: запису більше не буде, дескриптор — геть; рядки
    /// читаються за шляхом (SPEC §40.2).
    pub fn close(&mut self) {
        self.file = None;
    }

    /// Звільнити місце (SH-4.8): файл геть, рядків нема.
    pub fn drop_output(&mut self) {
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
        self.offsets.clear();
        self.size = 0;
    }

}

/// Знімок логу Run, який можна віддати в інший потік.
pub struct Reader {
    path: PathBuf,
    offsets: Vec<u64>,
    size: u64,
}

impl Reader {
    pub fn lines(&self, from: usize, count: usize) -> Vec<Vec<u8>> {
        read_lines(&self.path, &self.offsets, self.size, from, count)
    }

    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    /// Перший рядок від `from`, що містить `text` без урахування регістру й
    /// кольорів.
    pub fn search(&self, text: &str, from: usize) -> Option<usize> {
        let needle = text.to_lowercase();
        let total = self.len();
        let mut at = from;
        while at < total {
            let chunk = self.lines(at, 512);
            if chunk.is_empty() {
                return None;
            }
            for (k, line) in chunk.iter().enumerate() {
                if String::from_utf8_lossy(&strip_sgr(line)).to_lowercase().contains(&needle) {
                    return Some(at + k);
                }
            }
            at += chunk.len();
        }
        None
    }
}

/// Рядки `from..from + count` файла за індексом зміщень.
fn read_lines(path: &std::path::Path, offsets: &[u64], size: u64, from: usize, count: usize) -> Vec<Vec<u8>> {
    use std::io::{Read as _, Seek as _};
    let end = (from + count).min(offsets.len());
    if from >= end {
        return Vec::new();
    }
    let start = offsets[from];
    let stop = offsets.get(end).copied().unwrap_or(size);
    let mut buf = vec![0u8; (stop - start) as usize];
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if file.seek(std::io::SeekFrom::Start(start)).is_err() || file.read_exact(&mut buf).is_err() {
        return Vec::new();
    }
    buf.split(|b| *b == b'\n').take(end - from).map(<[u8]>::to_vec).collect()
}

fn visible_empty(line: &[u8]) -> bool {
    strip_sgr(line).iter().all(|b| *b == b' ' || *b == b'\t')
}

/// Рядок без SGR.
pub fn strip_sgr(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        if line[i] == 0x1b && line.get(i + 1) == Some(&b'[') {
            let mut j = i + 2;
            while j < line.len() && !(0x40..=0x7e).contains(&line[j]) {
                j += 1;
            }
            i = j + 1;
            continue;
        }
        out.push(line[i]);
        i += 1;
    }
    out
}

/// Кінець керуючої послідовності, що починається з ESC на `i`; `None` — не
/// дочитана.
pub fn escape_end(data: &[u8], i: usize) -> Option<usize> {
    let kind = *data.get(i + 1)?;
    match kind {
        b'[' => {
            let mut j = i + 2;
            loop {
                let b = *data.get(j)?;
                if (0x40..=0x7e).contains(&b) {
                    return Some(j + 1);
                }
                j += 1;
            }
        }
        b']' | b'P' | b'_' | b'^' => {
            let mut j = i + 2;
            loop {
                let b = *data.get(j)?;
                if b == 0x07 {
                    return Some(j + 1);
                }
                if b == 0x1b {
                    data.get(j + 1)?;
                    return Some(j + 2);
                }
                j += 1;
            }
        }
        b'(' | b')' | b'*' | b'+' | b'#' | b'%' => data.get(i + 2).map(|_| i + 3),
        _ => Some(i + 2),
    }
}

/// Фільтр байтів Run перед емулятором (SH-9.3, TM-4.4): ознаки
/// правила «кадр» і фільтра рамок; `CSI 3J` відкидається (SH-4.6). Run
/// читає ознаки, коли пише журнал.
#[derive(Default)]
pub struct Watcher {
    /// Програма хоч раз позиціювала курсор абсолютно.
    pub positioned: Cell<bool>,
    /// На основному екрані курсор стрибнув угору на півекрана й більше.
    pub jumped: Cell<bool>,
}

impl Watcher {
    /// Перед позиціюванням на рядок `row` (з 1): курсор зараз на `cursor` (з 0),
    /// екран `rows` рядків, `alt` — альтернативний екран.
    pub fn goto(&self, row: u16, cursor: usize, rows: usize, alt: bool) {
        self.positioned.set(true);
        let target = row as usize - 1;
        if !alt && cursor >= target && cursor - target >= rows / 2 && rows > 1 {
            self.jumped.set(true);
        }
    }
}

/// Послідовності CUP, HVP, VPA — окремим кроком, щоб перевірити курсор перед
/// ними; `CSI 3J` — геть; розірвана межею шматка — до наступного.
impl mc_term::FeedFilter for Watcher {
    fn step(&self, rest: &[u8], view: mc_term::View) -> mc_term::Step {
        use mc_term::Step;
        let mut i = 0;
        while i < rest.len() {
            if rest[i] != 0x1b {
                i += 1;
                continue;
            }
            let Some(end) = escape_end(rest, i) else {
                return if i > 0 { Step::Feed(i) } else { Step::Wait };
            };
            let seq = &rest[i..end];
            if seq.len() >= 3 && seq[1] == b'[' {
                let last = seq[seq.len() - 1];
                let params = &seq[2..seq.len() - 1];
                if last == b'J' && params == b"3" {
                    return if i > 0 { Step::Feed(i) } else { Step::Skip(end) };
                }
                if (last == b'H' || last == b'f' || last == b'd') && params.iter().all(|b| b.is_ascii_digit() || *b == b';') {
                    if i > 0 {
                        return Step::Feed(i);
                    }
                    let row = std::str::from_utf8(params).ok().and_then(|p| p.split(';').next()).and_then(|r| r.parse::<u16>().ok()).unwrap_or(1).max(1);
                    self.goto(row, view.cursor_row, view.rows, view.alt);
                    return Step::Feed(end);
                }
            }
            i = end;
        }
        Step::Feed(rest.len())
    }
}

/// Знак рамки.
fn is_border(c: char) -> bool {
    ('\u{2500}'..='\u{257f}').contains(&c) || matches!(c, '+' | '|' | '-' | '=')
}

/// Фільтр рамок (SH-9.3): рядок геть, коли перший і останній непробільні знаки
/// — рамка, або половина й більше непробільних знаків — на кольоровому тлі.
pub fn is_frame_line(line: &mc_term::lines::ScreenLine) -> bool {
    let trimmed = line.text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (first, last) = (trimmed.chars().next().unwrap_or(' '), trimmed.chars().last().unwrap_or(' '));
    (is_border(first) && is_border(last)) || line.on_background * 2 >= line.visible.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn лог_понад_межу_ріже_голову() {
        let dir = std::env::temp_dir().join(format!("runlog-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = Log::create(dir.join("1.log"), 100).unwrap();
        for i in 0..1000 {
            log.push(format!("рядок {i:04}").as_bytes());
        }
        assert!(log.size() <= 100, "{}", log.size());
        let total = log.len();
        let last = log.reader().lines(total - 1, 1);
        assert_eq!(String::from_utf8_lossy(&last[0]), "рядок 0999");
        assert_eq!(std::fs::metadata(dir.join("1.log")).unwrap().len(), log.size());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn файл_і_індекс() {
        let dir = std::env::temp_dir().join(format!("runlog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = Log::create(dir.join("1.log"), 0).unwrap();
        for line in [&b"a"[..], b"", b"", b"b", b"c"] {
            log.push(line);
        }
        assert_eq!(log.len(), 4);
        assert_eq!(log.reader().lines(1, 2), vec![b"".to_vec(), b"b".to_vec()]);
        assert_eq!(log.reader().search("C", 0), Some(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn стрибок_угору_і_clear() {
        use mc_term::{FeedFilter as _, Step, View};
        let watcher = Watcher::default();
        let view = View { cursor_row: 20, rows: 24, alt: false };
        assert_eq!(watcher.step(b"x\x1b[3Jy\x1b[1;1Hz", view), Step::Feed(1));
        assert_eq!(watcher.step(b"\x1b[3Jy\x1b[1;1Hz", view), Step::Skip(4));
        assert_eq!(watcher.step(b"y\x1b[1;1Hz", view), Step::Feed(1));
        assert!(!watcher.positioned.get());
        assert_eq!(watcher.step(b"\x1b[1;1Hz", view), Step::Feed(6));
        assert!(watcher.jumped.get() && watcher.positioned.get());
        assert_eq!(watcher.step(b"z\x1b[3", view), Step::Feed(1));
        assert_eq!(watcher.step(b"\x1b[3", view), Step::Wait);
    }

    #[test]
    fn рамки() {
        let line = |text: &str, bg| mc_term::lines::ScreenLine { sgr: Vec::new(), text: text.into(), on_background: bg, visible: text.trim().chars().count() };
        assert!(is_frame_line(&line("┌──────┐", 0)));
        assert!(is_frame_line(&line("  Menu items  ", 10)));
        assert!(!is_frame_line(&line("total 8", 0)));
    }
}
