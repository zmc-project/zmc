//! Пошук `mc_search` чотирьох типів (`editsearch.c`, `viewer/search.c`):
//! вираз для рушія і пошук у тексті чи у файлі вікнами. Без GPUI — ним
//! шукає й Opsbox у файлі переглядача (P-6.2).

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use regex::bytes::{Regex, RegexBuilder};

/// `edit_search_options`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// 0 — Normal, 1 — Regex, 2 — Hex, 3 — Wildcard.
    pub kind: usize,
    pub checks: [bool; 6],
}

impl SearchOptions {
    pub fn case_sens(&self) -> bool {
        self.checks[0]
    }
    pub fn backwards(&self) -> bool {
        self.checks[1]
    }
    pub fn in_selection(&self) -> bool {
        self.checks[2]
    }
    pub fn whole_words(&self) -> bool {
        self.checks[3]
    }
    pub fn whole_lines(&self) -> bool {
        self.checks[5]
    }
}

/// `mc_search__glob_translate_to_regex`.
fn glob_to_regex(glob: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    let mut escaped = false;
    for c in glob.chars() {
        if escaped {
            out.push_str(&regex::escape(&c.to_string()));
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '*' => out.push_str(if inside { ".*" } else { "(.*)" }),
            '?' => out.push_str(if inside { "." } else { "(.)" }),
            ',' if inside => out.push('|'),
            '{' => {
                out.push('(');
                inside = true;
            }
            '}' if inside => {
                out.push(')');
                inside = false;
            }
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out
}

/// `mc_search__hex_translate_to_regex`: байти числами, рядки в лапках.
fn hex_to_regex(hex: &str) -> Result<String, String> {
    let bytes = hex.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c.is_ascii_hexdigit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            let value = hex.get(start..i).and_then(|digits| u32::from_str_radix(digits, 16).ok()).unwrap_or(u32::MAX);
            if value > 255 {
                return Err("Number out of range".into());
            }
            out.push_str(&format!("\\x{value:02X}"));
        } else if c == b'"' {
            let mut j = i + 1;
            // Кожен байт — `\xNN`: крапка й дужки в лапках — самі знаки, а
            // кирилиця — її байти UTF-8 (codeReview260927 WGF #59).
            while j < bytes.len() && bytes[j] != b'"' {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 1;
                }
                out.push_str(&format!("\\x{:02X}", bytes[j]));
                j += 1;
            }
            if j >= bytes.len() {
                return Err("Unmatched quotes character".into());
            }
            i = j + 1;
        } else {
            return Err("Invalid character".into());
        }
    }
    Ok(out)
}

/// Вираз для `mc_search_run`.
pub fn build(pattern: &str, options: &SearchOptions) -> Result<Regex, String> {
    let source = match options.kind {
        1 => pattern.to_string(),
        2 => hex_to_regex(pattern)?,
        3 => glob_to_regex(pattern),
        _ => regex::escape(pattern),
    };
    // `$` перед `\r\n`, а `.` не бере `\r` (FO-3.4): шукають по рядках без
    // `\r`. Hex шукає байти як є.
    RegexBuilder::new(&source)
        .case_insensitive(!options.case_sens() && options.kind != 2)
        .unicode(options.kind != 2)
        .multi_line(true)
        .crlf(options.kind != 2)
        .build()
        .map_err(|_| "Regular expression error".to_string())
}

/// `whole_words`: по обидва боки — не буква, не цифра й не `_`.
fn whole_word(text: &[u8], range: &Range<usize>) -> bool {
    // Знак, а не байт: кирилиця й інші письма — теж частини слова
    // (codeReview260927 WGF #55).
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let before = {
        let head = &text[range.start.saturating_sub(4)..range.start];
        // Останній цілий знак перед збігом.
        (0..head.len()).find_map(|i| std::str::from_utf8(&head[i..]).ok()).and_then(|s| s.chars().next_back())
    };
    let after = {
        let tail = &text[range.end.min(text.len())..(range.end + 4).min(text.len())];
        (1..=tail.len()).rev().find_map(|n| std::str::from_utf8(&tail[..n]).ok()).and_then(|s| s.chars().next())
    };
    !word(before) && !word(after)
}

/// `edit_find`: вперед — перший збіг із початком у `[from, hi)`; назад —
/// останній із початком у `[lo, from]`.
pub fn find(
    re: &Regex,
    text: &[u8],
    options: &SearchOptions,
    from: usize,
    lo: usize,
    hi: usize,
) -> Option<Range<usize>> {
    let hi = hi.min(text.len());
    let ok = |r: &Range<usize>| !options.whole_words() || whole_word(text, r);
    if options.backwards() {
        let mut best = None;
        let mut at = lo;
        while at <= from.min(hi) {
            let Some(m) = re.find_at(&text[..hi], at) else {
                break;
            };
            if m.start() > from {
                break;
            }
            let r = m.range();
            if ok(&r) {
                best = Some(r.clone());
            }
            at = r.start + 1;
        }
        best
    } else {
        let mut at = from;
        while at <= hi {
            let m = re.find_at(&text[..hi], at)?;
            let r = m.range();
            if ok(&r) {
                return Some(r);
            }
            at = r.start + 1;
        }
        None
    }
}


/// Вікно читання для пошуку в файлі й перекриття між вікнами: знахідка
/// довша за перекриття на межі вікон губиться.
const CHUNK: usize = 8 << 20;
const OVERLAP: usize = 64 << 10;

/// Прочитане вікно для пошуку (FO-3.4): самотній `\r` — перенос, як `\n`
/// (довжина та сама); сторінка `charset` — декодовано в UTF-8 з картою
/// «байт файла → байт тексту».
struct Searched {
    text: Vec<u8>,
    /// Байт тексту, з якого починається кожен байт файла, і кінець тексту.
    starts: Option<Vec<usize>>,
}

impl Searched {
    fn new(mut bytes: Vec<u8>, charset: Option<&crate::Charset>, hex: bool) -> Self {
        if hex {
            return Self { text: bytes, starts: None };
        }
        for i in 0..bytes.len() {
            if bytes[i] == b'\r' && bytes.get(i + 1) != Some(&b'\n') {
                bytes[i] = b'\n';
            }
        }
        let Some(charset) = charset else {
            return Self { text: bytes, starts: None };
        };
        let mut text = String::with_capacity(bytes.len());
        let mut starts = Vec::with_capacity(bytes.len() + 1);
        for b in &bytes {
            starts.push(text.len());
            text.push(charset.decode_byte(*b));
        }
        starts.push(text.len());
        Self { text: text.into_bytes(), starts: Some(starts) }
    }

    fn to_text(&self, at: usize) -> usize {
        self.starts.as_ref().map_or(at, |starts| starts[at.min(starts.len() - 1)])
    }

    fn to_file(&self, at: usize) -> usize {
        self.starts.as_ref().map_or(at, |starts| starts.partition_point(|start| *start < at))
    }

    fn find(&self, re: &Regex, options: &SearchOptions, from: usize, lo: usize, hi: usize) -> Option<Range<usize>> {
        let r = find(re, &self.text, options, self.to_text(from), self.to_text(lo), self.to_text(hi))?;
        Some(self.to_file(r.start)..self.to_file(r.end))
    }
}

/// Пошук у файлі розміром `size` вікнами (`read_at` — позиційне читання):
/// вперед — перший збіг із початком у `[from, to)`, назад — останній із
/// початком у `[0, from]`. `cancel` перевіряється між вікнами (Abort).
/// Вікно читається з одним байтом перед собою: інакше `^` і цілі слова
/// вважали б його початок початком рядка й межею слова. Помилка читання —
/// помилка пошуку, а не «не знайдено». Сторінка `charset` — сторінка вікна,
/// з якого пошук почався; `None` — UTF-8 (FO-3.4).
#[allow(clippy::too_many_arguments)]
pub fn search_file<E>(
    read_at: impl Fn(u64, usize) -> Result<Vec<u8>, E>,
    size: u64,
    re: &Regex,
    options: &SearchOptions,
    from: u64,
    to: u64,
    cancel: &AtomicBool,
    charset: Option<&crate::Charset>,
) -> Result<Option<Range<u64>>, E> {
    let hex = options.kind == 2;
    let to = to.min(size);
    if options.backwards() {
        let mut end = (from + 1).min(size);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let start = end.saturating_sub(CHUNK as u64);
            let pad = u64::from(start > 0);
            let bytes = Searched::new(read_at(start - pad, (end - start + pad) as usize + OVERLAP)?, charset, hex);
            let limit = (from.min(end.saturating_sub(1)) - start + pad) as usize;
            let len = bytes.starts.as_ref().map_or(bytes.text.len(), |starts| starts.len() - 1);
            if let Some(r) = bytes.find(re, options, limit, pad as usize, len) {
                let base = start - pad;
                return Ok(Some(base + r.start as u64..base + r.end as u64));
            }
            if start == 0 {
                return Ok(None);
            }
            end = start;
        }
    }
    let mut start = from;
    while start < to {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let len = ((to - start) as usize).min(CHUNK);
        let pad = u64::from(start > 0);
        let bytes = Searched::new(read_at(start - pad, len + pad as usize + OVERLAP)?, charset, hex);
        let read = bytes.starts.as_ref().map_or(bytes.text.len(), |starts| starts.len() - 1);
        let hi = (len + pad as usize + OVERLAP).min(read);
        if let Some(r) = bytes.find(re, options, pad as usize, 0, hi) {
            let base = start - pad;
            let hit = base + r.start as u64..base + r.end as u64;
            return Ok((hit.start < to).then_some(hit));
        }
        start += len as u64;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(text: &str, pattern: &str, options: SearchOptions, from: u64) -> Option<Range<u64>> {
        let bytes = text.as_bytes();
        let read_at = |at: u64, len: usize| Ok::<_, ()>(bytes[at as usize..(at as usize + len).min(bytes.len())].to_vec());
        let re = build(pattern, &options).unwrap();
        search_file(read_at, bytes.len() as u64, &re, &options, from, bytes.len() as u64, &AtomicBool::new(false), None).unwrap()
    }

    /// FO-3.4: `$` перед `\r\n` і самотнім `\r`; сторінка — зміщення у файлі.
    #[test]
    fn рядки_без_cr_і_сторінка() {
        let regex = SearchOptions { kind: 1, checks: [false; 6] };
        assert_eq!(search("ab\r\ncd", "b$", regex, 0), Some(1..2));
        assert_eq!(search("ab\rcd", "^c", regex, 0), Some(3..4));
        let mut chars = [None; 256];
        for b in 0..128u32 {
            chars[b as usize] = char::from_u32(b);
        }
        chars[0xC0] = Some('А');
        let charset = crate::Charset::new("TEST", &chars);
        let bytes = [b'x', 0xC0, 0xC0, b'y'];
        let read_at = |at: u64, len: usize| Ok::<_, ()>(bytes[at as usize..(at as usize + len).min(bytes.len())].to_vec());
        let normal = SearchOptions::default();
        let re = build("АА", &normal).unwrap();
        let found = search_file(read_at, 4, &re, &normal, 0, 4, &AtomicBool::new(false), Some(&charset)).unwrap();
        assert_eq!(found, Some(1..3));
    }

    /// 260927 WGF #59: рядок у лапках hex-пошуку — байти як є.
    #[test]
    fn hex_лапки_байтами() {
        let hex = SearchOptions { kind: 2, checks: [false; 6] };
        let re = build("\"a.b\"", &hex).unwrap();
        assert!(re.is_match(b"a.b") && !re.is_match(b"axb"));
        assert!(build("\"(\"", &hex).unwrap().is_match(b"("));
        assert!(build("\"ї\" 21", &hex).unwrap().is_match("ї!".as_bytes()));
    }

    #[test]
    fn початок_вікна_не_початок_рядка() {
        let regex = SearchOptions { kind: 1, checks: [false; 6] };
        // Наступний пошук іде з байта після попереднього збігу.
        assert_eq!(search("## Title\n# x", "^#", regex.clone(), 1), Some(9..10));
        let mut words = SearchOptions::default();
        words.checks[3] = true;
        assert_eq!(search("abc bc", "bc", words.clone(), 1), Some(4..6));
        let mut back = regex;
        back.checks[1] = true;
        assert_eq!(search("## x", "^#", back, 3), Some(0..1));
    }
}

#[cfg(test)]
mod whole_word_tests {
    use super::*;

    #[test]
    fn цілі_слова_кирилицею() {
        let text = "кітка кіт".as_bytes();
        let at = "кітка ".len();
        assert!(!whole_word(text, &(0.."кіт".len())));
        assert!(whole_word(text, &(at..at + "кіт".len())));
    }
}

/// Набір незручних рядків (PRD user-text §6): пошук з кожної позиції, вперед
/// і назад, з цілими словами, не панікує, а збіг стоїть на межах знаків.
#[cfg(test)]
mod awkward_tests {
    use super::*;
    use crate::usertext::AWKWARD;

    #[test]
    fn пошук_на_незручних_рядках() {
        for kind in [0, 1, 3] {
            for (back, words) in [(false, false), (true, false), (false, true), (true, true)] {
                let mut options = SearchOptions { kind, checks: [false; 6] };
                options.checks[1] = back;
                options.checks[3] = words;
                for pattern in ["и", "x", "界", "—", "e\u{301}", "t", "ok"] {
                    let Ok(re) = build(pattern, &options) else { continue };
                    for text in AWKWARD {
                        for from in 0..=text.len() {
                            if let Some(found) = find(&re, text.as_bytes(), &options, from, 0, text.len()) {
                                assert!(text.is_char_boundary(found.start) && text.is_char_boundary(found.end), "{text:?} {pattern:?} {from}");
                            }
                        }
                    }
                }
            }
        }
    }
}

