//! Шматок рядка — одиниця переносу (SPEC instant-open FO-9.6). Рядок, довший
//! за `CHUNK` враховуваних знаків, ділиться на шматки від свого початку, і
//! кожен шматок переноситься окремо. Тоді вікно файла, що ріже рядок на межі
//! шматка, переносить його так само, як повний буфер.
//!
//! Враховуваний знак — будь-який, крім пропусків і керівних (U+0000…U+0020,
//! U+007F). Табуляція не рахується, тож лік не залежить від того, як Zed
//! розгорнув її в пробіли; не-ASCII рахується, тож шматок займає щонайбільше
//! 64 КіБ UTF-8 плюс пропуски.
//!
//! Лік у тексті (`ChunkCounter`, `chunk_starts`, `chunk_starts_back`) веде
//! переносник і Pult, лік у байтах файла (`ByteCount`, `scan_line`) — Opsbox,
//! не декодуючи: межі однакові, коли однакова сторінка.

/// Враховуваних знаків у шматку.
pub const CHUNK: usize = 16_384;

/// Чи рахується знак у шматку.
pub fn counted(c: char) -> bool {
    c > ' ' && c != '\u{7f}'
}

/// Лік шматків уздовж рядка: `step` для кожного знака по порядку каже, чи
/// перед ним стоїть межа шматка.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChunkCounter {
    count: usize,
}

impl ChunkCounter {
    /// Наступний знак рядка; `true` — межа шматка стоїть перед ним.
    pub fn step(&mut self, counted: bool) -> bool {
        if !counted {
            return false;
        }
        let boundary = self.count > 0 && self.count.is_multiple_of(CHUNK);
        self.count += 1;
        boundary
    }

    pub fn step_char(&mut self, c: char) -> bool {
        self.step(counted(c))
    }
}

/// Межі шматків рядка `line` (без переносу) — байти UTF-8 від його початку.
pub fn chunk_starts(line: &str) -> Vec<usize> {
    let mut counter = ChunkCounter::default();
    line.char_indices().filter(|(_, c)| counter.step_char(*c)).map(|(i, _)| i).collect()
}

/// Межі шматків у тексті `before`, що стоїть перед справжньою межею шматка
/// (чи перед кінцем рядка, якщо від нього рахувати не можна): лік назад,
/// кожна межа — перед K-м враховуваним знаком від попередньої (FO-2.5).
/// Найближча до кінця — перша. Текст має не містити переносу рядка: початок
/// рядка шукає викликач, і якщо він у прочитаному, шматок 0 починається з
/// нього, а не з першого враховуваного знака.
pub fn chunk_starts_back(before: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut count = 0;
    for (i, c) in before.char_indices().rev() {
        if counted(c) {
            count += 1;
            if count == CHUNK {
                starts.push(i);
                count = 0;
            }
        }
    }
    starts
}

/// Лік у байтах файла: UTF-8 чи однобайтова сторінка (FO-9.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteCount {
    Utf8,
    SingleByte,
}

impl ByteCount {
    /// Чи починає байт враховуваний знак: ASCII 0x21–0x7E; в UTF-8 — ще
    /// перший байт не-ASCII знака, в однобайтовій сторінці — будь-який
    /// байт понад 0x7F.
    pub fn counted(self, b: u8) -> bool {
        match self {
            Self::Utf8 => matches!(b, 0x21..=0x7E | 0xC0..=0xFF),
            Self::SingleByte => matches!(b, 0x21..=0x7E | 0x80..=0xFF),
        }
    }

    /// Чи починає байт знак: в UTF-8 — усі, крім продовжень 0x80–0xBF, в
    /// однобайтовій сторінці — кожен.
    pub fn starts_char(self, b: u8) -> bool {
        match self {
            Self::Utf8 => !matches!(b, 0x80..=0xBF),
            Self::SingleByte => true,
        }
    }
}

/// Знаків у байтах `bytes` за ліком `count` (FO-3.2). Байти рахує той, хто
/// знає межі: їх стільки, скільки довжина.
pub fn chars(count: ByteCount, bytes: &[u8]) -> u64 {
    bytes.iter().filter(|&&b| count.starts_char(b)).count() as u64
}

/// Межа шматка в рядку файла: зміщення від початку рядка (воно ж довжина
/// рядка перед нею в байтах) і довжина в знаках (FO-3.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cut {
    pub offset: u64,
    pub chars: u64,
}

/// Прохід рядка файла від початку: межі шматків за обома ліками й чи
/// складається пройдене в UTF-8 (FO-2.3).
#[derive(Clone, Debug, Default)]
pub struct LineScan {
    pub utf8: Vec<Cut>,
    pub single: Vec<Cut>,
    /// Пройдено байтів від початку рядка.
    pub len: u64,
    /// Пройдене складається в UTF-8; неповний знак у кінці — ще не помилка.
    pub utf8_valid: bool,
    counters: [(usize, u64); 2],
    /// Байти незакінченого знака UTF-8 на межі блоків.
    pending: Vec<u8>,
}

impl LineScan {
    pub fn new() -> Self {
        Self { utf8_valid: true, ..Self::default() }
    }

    /// Наступні байти рядка (без переносу).
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            for (slot, count) in [ByteCount::Utf8, ByteCount::SingleByte].into_iter().enumerate() {
                let (counted_so_far, chars) = &mut self.counters[slot];
                if count.counted(b) {
                    if *counted_so_far > 0 && counted_so_far.is_multiple_of(CHUNK) {
                        let cut = Cut { offset: self.len, chars: *chars };
                        if slot == 0 { self.utf8.push(cut) } else { self.single.push(cut) }
                    }
                    *counted_so_far += 1;
                }
                *chars += u64::from(count.starts_char(b));
            }
            self.len += 1;
        }
        if self.utf8_valid {
            self.pending.extend_from_slice(bytes);
            let complete = complete_utf8_len(&self.pending);
            match std::str::from_utf8(&self.pending[..complete]) {
                Ok(_) => {
                    self.pending.drain(..complete);
                }
                Err(_) => {
                    self.utf8_valid = false;
                    self.pending.clear();
                }
            }
        }
    }

    /// Межі за ліком `count`.
    pub fn cuts(&self, count: ByteCount) -> &[Cut] {
        match count {
            ByteCount::Utf8 => &self.utf8,
            ByteCount::SingleByte => &self.single,
        }
    }

    /// Найближча межа за ліком `count`, не далі за `pos` від початку рядка.
    pub fn cut_before(&self, count: ByteCount, pos: u64) -> Option<Cut> {
        let cuts = self.cuts(count);
        let at = cuts.partition_point(|cut| cut.offset <= pos);
        at.checked_sub(1).map(|i| cuts[i])
    }
}

/// Довжина `bytes` без неповного знака UTF-8 у самому кінці (до трьох
/// байтів, яких бракує до цілого знака, FO-2.2). Поламане в кінці не
/// відрізається: це вже не обрізаний знак.
pub fn complete_utf8_len(bytes: &[u8]) -> usize {
    let len = bytes.len();
    for back in 1..=len.min(4) {
        let b = bytes[len - back];
        if b & 0xC0 == 0x80 {
            continue;
        }
        let need = match b {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return len,
        };
        return if back < need { len - back } else { len };
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn межа_перед_кожним_k_плюс_першим_враховуваним() {
        let line = "a".repeat(CHUNK * 2 + 1);
        assert_eq!(chunk_starts(&line), vec![CHUNK, CHUNK * 2]);
        // Рівно n·K знаків — межі в кінці нема.
        assert_eq!(chunk_starts(&"a".repeat(CHUNK * 2)), vec![CHUNK]);
        // Пропуски не рахуються й лишаються в попередньому шматку.
        let spaced = format!("{} \t {}", "a".repeat(CHUNK), "b");
        assert_eq!(chunk_starts(&spaced), vec![CHUNK + 3]);
    }

    #[test]
    fn лік_назад_дає_ті_самі_межі() {
        let line: String = (0..CHUNK * 3 + 5).map(|i| if i % 7 == 0 { ' ' } else { 'ж' }).collect();
        let forward = chunk_starts(&line);
        let last = *forward.last().unwrap();
        let back = chunk_starts_back(line.get(..last).expect("межа знака"));
        assert_eq!(back[0], forward[forward.len() - 2]);
        // Лік дійшов до K-го від першого враховуваного знака: це шматок 0,
        // і його початок — початок рядка, який шукає викликач.
        assert_eq!(back[1], 1);
    }

    #[test]
    fn лік_у_байтах_збігається_з_ліком_у_тексті() {
        let line: String = (0..CHUNK * 2 + 10).map(|i| ['a', 'ї', ' ', '中', '\t', '😀'][i % 6]).collect();
        let text_cuts = chunk_starts(&line);
        let mut scan = LineScan::new();
        for piece in line.as_bytes().chunks(1000) {
            scan.feed(piece);
        }
        assert!(scan.utf8_valid);
        let byte_cuts: Vec<usize> = scan.utf8.iter().map(|c| c.offset as usize).collect();
        assert_eq!(byte_cuts, text_cuts);
        let first = scan.utf8[0];
        let prefix = line.get(..first.offset as usize).expect("межа знака");
        assert_eq!(first.chars, prefix.chars().count() as u64);
    }

    #[test]
    fn однобайтова_сторінка_рахує_кожен_старший_байт() {
        let bytes: Vec<u8> = (0..CHUNK + 3).map(|i| if i % 2 == 0 { 0xC0 } else { b' ' }).collect();
        let mut scan = LineScan::new();
        scan.feed(&bytes);
        assert!(!scan.utf8_valid);
        assert!(scan.single.is_empty());
        let bytes = vec![0xE0u8; CHUNK + 1];
        let mut scan = LineScan::new();
        scan.feed(&bytes);
        assert_eq!(scan.single, vec![Cut { offset: CHUNK as u64, chars: CHUNK as u64 }]);
    }

    #[test]
    fn неповний_знак_у_кінці_відрізається() {
        let text = "аб".as_bytes();
        assert_eq!(complete_utf8_len(text), 4);
        assert_eq!(complete_utf8_len(&text[..3]), 2);
        assert_eq!(complete_utf8_len(&"😀".as_bytes()[..3]), 0);
        assert_eq!(complete_utf8_len(b"a\xff"), 2, "поламане не відрізається");
        let mut scan = LineScan::new();
        scan.feed(&text[..3]);
        scan.feed(&text[3..]);
        assert!(scan.utf8_valid, "знак через межу блоків");
    }
}
