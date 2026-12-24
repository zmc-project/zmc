//! Текст для перегляду вікном (SPEC instant-open §59.2, §59.11): індекс
//! рядків, проходи довгих рядків і перше читання вікна навколо позиції.
//! Правила одні для всіх, хто має текст цілком: файл переглядача в Opsbox
//! (диск, архів, сервер, знімок буфера) і текст репліки в Pult (FO-8.2).
//! Читання — позиційне (`ReadAt`), тож тут не важить, звідки байти.

use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use mc_textfile::chunk::{ByteCount, LineScan, chars as chunk_chars, complete_utf8_len};
use mc_textfile::search::SearchOptions;

use crate::{VfsError, VfsResult};

/// Позиційне читання тексту; помилка читання — помилка, а не кінець файла
/// (OP-2.3).
pub type ReadAt<'a> = dyn Fn(u64, usize) -> VfsResult<Vec<u8>> + 'a;

/// Скільки читати за раз, рахуючи рядки.
const CHUNK: usize = 1 << 20;

/// Вікно не тягнеться далі назад, ніж на стільки, якщо початок рядка
/// ближче (FO-2.4).
pub const WINDOW_BACK: u64 = 64 << 10;
/// Рядок, початок якого далі, ріжеться посередині (FO-2.2).
pub const CUT_LIMIT: u64 = 256 << 10;

/// Перше читання вікна файла (`ViewFile.window`, SPEC instant-open FO-11.5):
/// байти `[start, end)`; `cut` — `start` посеред рядка, на межі шматка, і
/// тоді `utf8` — сторінка вікна, а `chars` і `bytes` — довжина рядка перед
/// `start` у знаках і байтах файла (FO-2.3, FO-3.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileWindow {
    pub start: u64,
    pub end: u64,
    pub data: Vec<u8>,
    pub cut: bool,
    pub utf8: bool,
    pub chars: u64,
    pub bytes: u64,
}

/// Індекс рядків тексту: відомі місця — зсув і скільки переводів рядка до
/// нього. Перехід рахує від найближчого відомого місця, а пораховане по
/// дорозі лишається для наступних. Файл, що виріс на місці, індексу не
/// псує; що вкоротився — місця за кінцем геть.
#[derive(Clone, Default)]
pub struct LineIndex {
    /// (зсув, переводів рядка до нього), за зсувом; (0, 0) — завжди.
    marks: Vec<(u64, u64)>,
}

impl LineIndex {
    fn note(&mut self, offset: u64, lines: u64) {
        if offset == 0 {
            return;
        }
        match self.marks.binary_search_by_key(&offset, |(at, _)| *at) {
            Ok(_) => {}
            Err(index) => self.marks.insert(index, (offset, lines)),
        }
    }

    /// Місця, пораховані копією індексу, — сюди; за кінцем `size` — ні.
    pub fn merge(&mut self, other: LineIndex, size: u64) {
        for (at, lines) in other.marks.into_iter().filter(|(at, _)| *at <= size) {
            self.note(at, lines);
        }
    }

    /// Файл тепер `size` байтів: місця за кінцем — геть.
    pub fn fit(&mut self, size: u64) {
        self.marks.retain(|(at, _)| *at <= size);
    }

    /// Номер рядка (з нуля), у якому лежить `offset`: переводи рядка до
    /// нього, від найближчого відомого місця — вперед чи назад.
    pub fn line_of(&mut self, read_at: &ReadAt, size: u64, offset: u64) -> VfsResult<u64> {
        let end = offset.min(size);
        let after = self.marks.partition_point(|(at, _)| *at <= end);
        let below = after.checked_sub(1).map_or((0, 0), |index| self.marks[index]);
        if below.0 == end {
            return Ok(below.1);
        }
        let above = self.marks.get(after).copied();
        if let Some((top, top_lines)) = above
            && top - end < end - below.0
        {
            // Назад від відомого місця за `end`.
            let mut at = top;
            let mut lines = top_lines;
            while at > end {
                let from = at.saturating_sub(CHUNK as u64).max(end);
                let want = (at - from) as usize;
                // Байт за шматком — щоб знати, чи `\r` у кінці стоїть перед `\n`.
                let mut chunk = read_at(from, want + usize::from(at < size))?;
                if chunk.len() < want {
                    return Err(VfsError::Changed("the file has become shorter".into()));
                }
                let next = chunk.get(want).copied();
                chunk.truncate(want);
                lines = lines.saturating_sub(breaks(&chunk, next));
                at = from;
                self.note(at, lines);
            }
            return Ok(lines);
        }
        let (mut at, mut lines) = below;
        while at < end {
            let want = ((end - at) as usize).min(CHUNK);
            let mut chunk = read_at(at, want + 1)?;
            if chunk.is_empty() {
                break;
            }
            let next = chunk.get(want).copied();
            chunk.truncate(want);
            lines += breaks(&chunk, next);
            at += chunk.len() as u64;
            self.note(at, lines);
        }
        Ok(lines)
    }

    /// Рядків у файлі, як у Zed: переносів плюс один (FO-11.1).
    pub fn lines(&mut self, read_at: &ReadAt, size: u64) -> VfsResult<u64> {
        Ok(self.line_of(read_at, size, size)? + 1)
    }

    /// Зсув початку рядка `line` (з одиниці): від найдальшого відомого місця
    /// перед ним. Файл скінчився раніше — його кінець.
    pub fn line_offset(&mut self, read_at: &ReadAt, size: u64, line: u64) -> VfsResult<u64> {
        let wanted = line.saturating_sub(1);
        if wanted == 0 {
            return Ok(0);
        }
        // Останнє місце, до якого переводів менше, ніж треба: шуканий
        // перевід — за ним.
        let before = self.marks.partition_point(|(_, lines)| *lines < wanted);
        let (mut at, lines) = before.checked_sub(1).map_or((0, 0), |index| self.marks[index]);
        let mut remaining = wanted - lines;
        while at < size {
            let mut chunk = read_at(at, CHUNK + 1)?;
            if chunk.is_empty() {
                break;
            }
            let next = (chunk.len() > CHUNK).then(|| chunk[CHUNK]);
            chunk.truncate(CHUNK);
            if let Some(index) = line_start_in(&chunk, next, &mut remaining) {
                let start = at + index as u64;
                self.note(start, wanted);
                return Ok(start);
            }
            at += chunk.len() as u64;
            self.note(at, wanted - remaining);
        }
        Ok(at.min(size))
    }
}

/// Переносів у шматку (FO-3.3): `\n`, `\r\n` і самотній `\r`, як у `decode`.
/// `next` — байт за шматком: `\r` у кінці перед `\n` наступного шматка —
/// не перенос, його рахує той `\n`.
fn breaks(chunk: &[u8], next: Option<u8>) -> u64 {
    let after = |i: usize| chunk.get(i + 1).copied().or(next);
    chunk.iter().enumerate().filter(|(i, b)| **b == b'\n' || **b == b'\r' && after(*i) != Some(b'\n')).count() as u64
}

/// Початок рядка після `remaining`-го переносу в шматку (FO-3.3); не
/// знайдено — `remaining` зменшено на переноси шматка.
fn line_start_in(chunk: &[u8], next: Option<u8>, remaining: &mut u64) -> Option<usize> {
    let after = |i: usize| chunk.get(i + 1).copied().or(next);
    for (i, b) in chunk.iter().enumerate() {
        let is_break = *b == b'\n' || *b == b'\r' && after(i) != Some(b'\n');
        if is_break {
            *remaining -= 1;
            if *remaining == 0 {
                return Some(i + 1);
            }
        }
    }
    None
}

/// Пройдені довгі рядки: межі шматків від початку рядка (FO-11.5).
#[derive(Default)]
pub struct Scans(Vec<(u64, LineScan)>);

impl Scans {
    /// Прохід рядка від `line_start` щонайменше до `upto`: від уже
    /// пройденого, якщо він є.
    fn scan(&mut self, read_at: &ReadAt, line_start: u64, upto: u64) -> VfsResult<LineScan> {
        let index = match self.0.iter().position(|(start, _)| *start == line_start) {
            Some(index) => index,
            None => {
                if self.0.len() >= 4 {
                    self.0.remove(0);
                }
                self.0.push((line_start, LineScan::new()));
                self.0.len() - 1
            }
        };
        let scan = &mut self.0[index].1;
        while line_start + scan.len < upto {
            let want = ((upto - line_start - scan.len) as usize).min(CHUNK);
            let chunk = read_at(line_start + scan.len, want)?;
            if chunk.is_empty() {
                break;
            }
            scan.feed(&chunk);
        }
        Ok(scan.clone())
    }
}

/// Перше читання вікна тексту розміром `size` навколо `pos` (FO-2.4,
/// FO-11.5): `start` — початок рядка не далі за 64 КіБ перед `pos` (чи
/// найближчий, до 256 КіБ); а нема — межа шматка довгого рядка. Сторінку
/// такого вікна вирішує префікс рядка й прочитане (FO-2.3): межі-кандидати
/// обох ліків, читання від ранішої. Текст, чия сторінка відома (`utf8` —
/// знімок буфера, текст репліки), має одного кандидата. Кінець — на межі
/// знака (FO-2.2).
pub fn window_of(read_at: &ReadAt, size: u64, pos: u64, after: u64, utf8: Option<bool>, index: &Mutex<LineIndex>, scans: &Mutex<Scans>) -> VfsResult<FileWindow> {
    let end = pos.min(size).saturating_add(after).min(size);
    // Кінець файла (Ctl-End): позиція за останнім байтом — порожній рядок
    // після переносу в кінці, і вікно, що з нього починається, порожнє.
    // Вікно будується навколо останнього байта, тож перед кінцем є текст
    // (R-138, FO-10).
    let pos = if pos >= size { size.saturating_sub(1) } else { pos };
    let back_from = pos.saturating_sub(CUT_LIMIT);
    // З байтом за `pos`: `\r` перед ним — перенос, лише якщо далі не `\n`.
    let before = read_at(back_from, (pos - back_from) as usize + 1)?;
    let upto = ((pos - back_from) as usize).min(before.len());
    // Початки рядків перед `pos`, у межах прочитаного.
    let mut starts: Vec<u64> = (back_from == 0).then_some(0).into_iter().collect();
    for (i, b) in before[..upto].iter().enumerate() {
        let is_break = *b == b'\n' || *b == b'\r' && before.get(i + 1).is_none_or(|n| *n != b'\n');
        if is_break {
            starts.push(back_from + i as u64 + 1);
        }
    }
    // Неповний знак у кінці відрізається лише в UTF-8: в однобайтовій
    // сторінці межа знака — будь-який байт (FO-2.2).
    let trimmed = |from: u64, mut data: Vec<u8>| {
        if from + (data.len() as u64) < size && utf8 != Some(false) {
            data.truncate(complete_utf8_len(&data));
        }
        data
    };
    if !starts.is_empty() {
        let start = starts.iter().copied().find(|s| *s + WINDOW_BACK >= pos).unwrap_or(*starts.last().unwrap_or(&0));
        let data = trimmed(start, read_at(start, (end - start) as usize)?);
        let utf8 = utf8.unwrap_or_else(|| std::str::from_utf8(&data).is_ok());
        return Ok(FileWindow { start, end: start + data.len() as u64, data, cut: false, utf8, chars: 0, bytes: 0 });
    }
    let broken = || VfsError::Io("the line index is broken".into());
    // Довгий рядок: його початок — з індексу рядків.
    let line_start = {
        let mut index = index.lock().map_err(|_| broken())?;
        let line = index.line_of(read_at, size, pos)?;
        index.line_offset(read_at, size, line + 1)?
    };
    let scan = scans.lock().map_err(|_| VfsError::Io("the line scans are broken".into()))?.scan(read_at, line_start, pos)?;
    let cut = |count: ByteCount| scan.cut_before(count, pos - line_start).unwrap_or_default();
    let (utf8_cut, single_cut) = (cut(ByteCount::Utf8), cut(ByteCount::SingleByte));
    let from = match utf8 {
        Some(true) => line_start + utf8_cut.offset,
        Some(false) => line_start + single_cut.offset,
        None => line_start + utf8_cut.offset.min(single_cut.offset),
    };
    let read = trimmed(from, read_at(from, (end - from) as usize)?);
    let utf8 = utf8.unwrap_or_else(|| {
        let utf8_at = (line_start + utf8_cut.offset - from) as usize;
        scan.utf8_valid && read.get(utf8_at..).is_some_and(|tail| std::str::from_utf8(tail).is_ok())
    });
    let (count, chosen) = if utf8 { (ByteCount::Utf8, utf8_cut) } else { (ByteCount::SingleByte, single_cut) };
    let mut start = line_start + chosen.offset;
    let mut chars = chosen.chars;
    // Суцільний пропуск: межа шматка далі за 256 КіБ — межа знака (FO-2.2,
    // допустима відмінність FO-7.7).
    if pos - start > CUT_LIMIT {
        let mut at = pos - WINDOW_BACK;
        while count == ByteCount::Utf8 && at < pos && read.get((at - from) as usize).is_some_and(|b| b & 0xC0 == 0x80) {
            at += 1;
        }
        chars += chunk_chars(count, &read[(start - from) as usize..(at - from) as usize]);
        start = at;
    }
    let data = read[(start - from) as usize..].to_vec();
    Ok(FileWindow { start, end: start + data.len() as u64, data, cut: start > line_start, utf8, chars, bytes: start - line_start })
}

/// Текст цілком у пам'яті, у кодуванні й з переносами файла: знімок буфера
/// в Opsbox (FO-2.7) чи текст репліки в Pult (FO-8.2). Сторінку він знає
/// сам — сторінку документа.
pub struct TextBytes {
    bytes: Vec<u8>,
    utf8: bool,
    index: Mutex<LineIndex>,
    scans: Mutex<Scans>,
}

impl TextBytes {
    pub fn new(bytes: Vec<u8>, utf8: bool) -> Self {
        Self { bytes, utf8, index: Mutex::default(), scans: Mutex::default() }
    }

    pub fn size(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// Сторінка тексту — UTF-8.
    pub fn utf8(&self) -> bool {
        self.utf8
    }

    /// Байти `[offset, offset + count)`; `count` = 0 — до кінця.
    pub fn read(&self, offset: u64, count: u64) -> Vec<u8> {
        let start = (offset as usize).min(self.bytes.len());
        let end = if count == 0 { self.bytes.len() } else { start.saturating_add(count as usize).min(self.bytes.len()) };
        self.bytes[start..end].to_vec()
    }

    fn read_at(&self, offset: u64, count: usize) -> VfsResult<Vec<u8>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        Ok(self.read(offset, count as u64))
    }

    fn indexed<T>(&self, work: impl FnOnce(&mut LineIndex, &ReadAt, u64) -> VfsResult<T>) -> VfsResult<T> {
        let mut index = self.index.lock().map_err(|_| VfsError::Io("the line index is broken".into()))?;
        work(&mut index, &|offset, count| self.read_at(offset, count), self.size())
    }

    /// Номер рядка (з нуля), у якому лежить `offset`.
    pub fn line_of(&self, offset: u64) -> VfsResult<u64> {
        self.indexed(|index, read_at, size| index.line_of(read_at, size, offset))
    }

    /// Зсув початку рядка `line` (з одиниці).
    pub fn line_offset(&self, line: u64) -> VfsResult<u64> {
        self.indexed(|index, read_at, size| index.line_offset(read_at, size, line))
    }

    /// Рядків у тексті, як у Zed (FO-11.1).
    pub fn lines(&self) -> VfsResult<u64> {
        self.indexed(|index, read_at, size| index.lines(read_at, size))
    }

    /// Перше читання вікна навколо `pos` (FO-2.4) сторінкою тексту.
    pub fn window(&self, pos: u64, after: u64) -> VfsResult<FileWindow> {
        window_of(&|offset, count| self.read_at(offset, count), self.size(), pos, after, Some(self.utf8), &self.index, &self.scans)
    }

    /// Пошук по рядках без `\r` сторінкою `charset` (FO-3.4).
    #[allow(clippy::too_many_arguments)]
    pub fn search(&self, pattern: &str, options: &SearchOptions, from: u64, to: u64, cancel: &AtomicBool, charset: Option<&mc_textfile::Charset>) -> VfsResult<Option<std::ops::Range<u64>>> {
        let re = mc_textfile::search::build(pattern, options).map_err(VfsError::Io)?;
        mc_textfile::search::search_file(|offset, count| self.read_at(offset, count), self.size(), &re, options, from, to, cancel, charset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Файл у пам'яті з лічильником прочитаного.
    fn reader<'a>(data: &'a [u8], read: &'a Cell<u64>) -> impl Fn(u64, usize) -> VfsResult<Vec<u8>> + 'a {
        move |offset, count| {
            let start = (offset as usize).min(data.len());
            let end = start.saturating_add(count).min(data.len());
            read.set(read.get() + (end - start) as u64);
            Ok(data[start..end].to_vec())
        }
    }

    fn text(lines: u64) -> Vec<u8> {
        (0..lines).flat_map(|i| format!("line {i}\n").into_bytes()).collect()
    }

    fn line_of_slow(data: &[u8], offset: u64) -> u64 {
        breaks(&data[..offset as usize], data.get(offset as usize).copied())
    }

    /// PT-10.6: `lineOf` далекого зсуву, потім ближчого й дальшого — файл
    /// читається від найближчого відомого місця, а не від нуля.
    #[test]
    fn індекс_рядків_рахує_від_найближчого_відомого() {
        let data = text(1_000_000);
        let size = data.len() as u64;
        let read = Cell::new(0);
        let read_at = reader(&data, &read);
        let mut index = LineIndex::default();
        let far = size / 2;
        assert_eq!(index.line_of(&read_at, size, far).unwrap(), line_of_slow(&data, far));
        // Байт за кожним шматком — щоб знати, чи `\r` у кінці перед `\n`.
        let lookahead = |len: u64| len / CHUNK as u64 + 1;
        assert!(read.get() >= far && read.get() <= far + lookahead(far), "перший раз — від початку");
        // Ближчий, але ближче до далекого, ніж до початку: назад від нього.
        read.set(0);
        let near = far - far / 4;
        assert_eq!(index.line_of(&read_at, size, near).unwrap(), line_of_slow(&data, near));
        assert!(read.get() <= far - near + CHUNK as u64 + lookahead(far - near), "читано {} замість {}", read.get(), far - near);
        // Дальший — від далекого.
        read.set(0);
        let farther = far + far / 2;
        assert_eq!(index.line_of(&read_at, size, farther).unwrap(), line_of_slow(&data, farther));
        assert!(read.get() >= farther - far && read.get() <= farther - far + lookahead(farther - far));
        // Той самий удруге — без читання.
        read.set(0);
        assert_eq!(index.line_of(&read_at, size, farther).unwrap(), line_of_slow(&data, farther));
        assert_eq!(read.get(), 0);
    }

    /// `lineOffset` після `lineOf` — від відомого місця перед рядком.
    #[test]
    fn перехід_до_рядка_від_відомого_місця() {
        let data = text(500_000);
        let size = data.len() as u64;
        let read = Cell::new(0);
        let read_at = reader(&data, &read);
        let mut index = LineIndex::default();
        let start_of = |line: u64| data.split_inclusive(|b| *b == b'\n').take(line as usize - 1).map(|l| l.len() as u64).sum::<u64>();
        assert_eq!(index.line_offset(&read_at, size, 400_000).unwrap(), start_of(400_000));
        let first = read.get();
        read.set(0);
        assert_eq!(index.line_offset(&read_at, size, 400_010).unwrap(), start_of(400_010));
        assert!(read.get() <= CHUNK as u64 + 1 && read.get() < first, "читано {} (уперше {first})", read.get());
        // Рядок 1 — нуль; за кінцем — кінець файла.
        assert_eq!(index.line_offset(&read_at, size, 1).unwrap(), 0);
        assert_eq!(index.line_offset(&read_at, size, 600_000).unwrap(), size);
        // `lineOf` початку рядка — номер рядка з нуля.
        assert_eq!(index.line_of(&read_at, size, start_of(400_010)).unwrap(), 400_009);
    }

    /// Файл вкоротився: місця за кінцем геть, рахунок — правильний.
    #[test]
    fn вкорочений_файл() {
        let data = text(100_000);
        let read = Cell::new(0);
        let mut index = LineIndex::default();
        let size = data.len() as u64;
        index.line_of(&reader(&data, &read), size, size).unwrap();
        let short = &data[..data.len() / 3];
        index.fit(short.len() as u64);
        let at = short.len() as u64 - 10;
        assert_eq!(index.line_of(&reader(short, &read), short.len() as u64, at).unwrap(), line_of_slow(short, at));
    }

    /// R-138: Ctl-End на файлі з довгим останнім рядком і переносом у кінці
    /// — вікно з текстом перед кінцем, а не порожнє.
    #[test]
    fn вікно_кінця_файла_не_порожнє() {
        for long in [100_000usize, 400_000] {
            let mut data = b"head\n".to_vec();
            data.extend(std::iter::repeat_n(b'x', long));
            data.push(b'\n');
            let size = data.len() as u64;
            let w = window(&data, size, 1000);
            assert_eq!(w.end, size);
            assert!(w.start < size - 1, "вікно [{}, {}) без тексту", w.start, w.end);
        }
    }

    fn window(data: &[u8], pos: u64, after: u64) -> FileWindow {
        let read = Cell::new(0);
        let read_at = reader(data, &read);
        window_of(&read_at, data.len() as u64, pos, after, None, &Mutex::default(), &Mutex::default()).unwrap()
    }

    /// FO-2.4: звичайний текст — від початку рядка не далі за 64 КіБ.
    #[test]
    fn вікно_з_початку_рядка() {
        let data = text(100_000);
        let pos = 500_000;
        let w = window(&data, pos, 1000);
        assert!(!w.cut);
        assert!(w.start + WINDOW_BACK >= pos && w.start <= pos);
        assert!(w.start == 0 || data[w.start as usize - 1] == b'\n');
        assert_eq!(w.end, pos + 1000);
        assert_eq!(&w.data[..], &data[w.start as usize..w.end as usize]);
    }

    /// FO-2.2, FO-2.4: довгий рядок — від межі шматка, з довжиною префікса.
    #[test]
    fn вікно_довгого_рядка_від_межі_шматка() {
        use mc_textfile::chunk::CHUNK;
        let data = format!("head\n{}", "a".repeat(2_000_000)).into_bytes();
        let pos = 1_000_000;
        let w = window(&data, pos, 4096);
        assert!(w.cut && w.utf8);
        let in_line = w.start - 5;
        assert_eq!(in_line % CHUNK as u64, 0);
        assert!(pos - w.start < CHUNK as u64);
        assert_eq!((w.chars, w.bytes), (in_line, in_line));
    }

    /// FO-2.2, FO-2.3: кінець на межі знака — кирилиця лишається UTF-8.
    #[test]
    fn кінець_читання_на_межі_знака() {
        let data = "ж".repeat(1_000_000).into_bytes();
        for after in [4097, 4098] {
            let w = window(&data, 600_000, after);
            assert!(w.utf8, "after {after}");
            assert!(std::str::from_utf8(&w.data).is_ok());
            assert_eq!(w.start % 2, 0);
        }
    }

    /// FO-2.3: префікс чистий, поламаний байт у прочитаному — запасна
    /// сторінка і межа за однобайтовим ліком.
    #[test]
    fn поламаний_байт_у_першому_читанні() {
        let mut data = "ж".repeat(500_000).into_bytes();
        data[700_000] = 0xFF;
        let w = window(&data, 699_000, 4096);
        assert!(w.cut && !w.utf8);
        let mut scan = LineScan::new();
        scan.feed(&data[..699_000]);
        assert_eq!(Some(w.start), scan.cut_before(ByteCount::SingleByte, 699_000).map(|c| c.offset));
    }

    /// FO-2.3: сторінка тексту відома (знімок буфера, репліка) — кандидат
    /// один: однобайтовий текст, що подекуди складається в UTF-8, ріжеться
    /// однобайтовим ліком, а кінець — на будь-якому байті.
    #[test]
    fn відома_сторінка_один_кандидат() {
        // «ж» у UTF-8 — два байти: однобайтовий лік бачить удвічі більше знаків.
        let data = "ж".repeat(500_000).into_bytes();
        let text = TextBytes::new(data.clone(), false);
        let w = text.window(699_001, 4097).unwrap();
        assert!(w.cut && !w.utf8);
        let mut scan = LineScan::new();
        scan.feed(&data[..699_001]);
        assert_eq!(Some(w.start), scan.cut_before(ByteCount::SingleByte, 699_001).map(|c| c.offset));
        assert_eq!(w.end, 699_001 + 4097);
    }

    #[test]
    fn crlf_і_самотній_cr_у_індексі() {
        let data = b"a\r\nb\rc\nd".to_vec();
        let read = Cell::new(0);
        let read_at = reader(&data, &read);
        let mut index = LineIndex::default();
        let size = data.len() as u64;
        assert_eq!(index.line_of(&read_at, size, 2).unwrap(), 0, "між \\r і \\n");
        assert_eq!(index.line_of(&read_at, size, 3).unwrap(), 1);
        assert_eq!(index.line_of(&read_at, size, 5).unwrap(), 2);
        assert_eq!(index.lines(&read_at, size).unwrap(), 4);
        let mut index = LineIndex::default();
        assert_eq!(index.line_offset(&read_at, size, 3).unwrap(), 5);
        assert_eq!(index.line_offset(&read_at, size, 4).unwrap(), 7);
    }

    /// Текст у пам'яті: рядки, зміщення рядка й читання — ті самі, що з
    /// файла.
    #[test]
    fn текст_у_памяті() {
        let text = TextBytes::new(b"one\ntwo\r\nthree".to_vec(), true);
        assert_eq!(text.lines().unwrap(), 3);
        assert_eq!(text.line_offset(2).unwrap(), 4);
        assert_eq!(text.line_of(10).unwrap(), 2);
        assert_eq!(text.read(4, 3), b"two");
        assert_eq!(text.read(9, 0), b"three");
    }
}
