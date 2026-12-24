//! `LineAxer` — перенос рядків редактора «сокирою»: рівно по колонці, хоч
//! посеред слова (DR-051); переглядача — по словах на всю ширину, без
//! відступу й гачків (DR-061). Латка `patches/zed/0001-external-line-wrapper.patch`
//! дає кожному редактору Zed свій переносник.
//!
//! Розкладка екранного рядка:
//! - розірваний рядок займає всі колонки, крім останньої — там гачок ↩;
//! - продовження: колонка 1 порожня, у колонці 2 гачок ↪, текст з колонки 3.
//!   Ці дві колонки — відступ продовження (`next_indent`), який Zed малює
//!   пробілами: курсор на них не стає, у текст вони не потрапляють.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{Boundary, LineFragment, LineWrapper, Pixels};
use mc_textfile::chunk::ChunkCounter;

/// Відступ продовження: порожня колонка і колонка гачка ↪.
pub const CONTINUATION_INDENT: u32 = 2;

/// Ширина знакомісця сітки ZMC (біти `f32`): у колонках рахується все.
static CELL_WIDTH: AtomicU32 = AtomicU32::new(0);

pub struct LineAxer;

impl LineAxer {
    /// Ширина знакомісця — сіткова (`TextMetrics::cell_width`): кегль
    /// редактора підігнаний під неї. Ставиться при старті.
    pub fn install(cell_width: Pixels) {
        CELL_WIDTH.store(f32::from(cell_width).to_bits(), Ordering::Relaxed);
    }

    /// Ширина знакомісця сітки.
    pub fn cell_width() -> Pixels {
        gpui::px(f32::from_bits(CELL_WIDTH.load(Ordering::Relaxed)))
    }

    /// Колонок у рядку екрана за шириною переносу Zed: `wrap_width` — ширина
    /// тексту мінус дві колонки запасу справа (`extended_right` у
    /// `EditorElement`), а ми займаємо рядок до кінця — тож ті дві колонки
    /// повертаємо.
    pub fn columns(wrap_width: Pixels) -> usize {
        let cell = f32::from_bits(CELL_WIDTH.load(Ordering::Relaxed));
        if cell <= 0. {
            return 0;
        }
        (f32::from(wrap_width) / cell).floor() as usize + 2
    }

    /// Переносник редактора (`words == false`) чи переглядача (`true`).
    pub fn wrapper(words: bool) -> editor::display_map::ExternalLineWrapper {
        if words { Self::wrap_words } else { Self::wrap }
    }

    /// Переглядач: по словах, на всю ширину, продовження — з першої колонки.
    fn wrap_words(fragments: &[LineFragment], wrap_width: Pixels, measure: &mut LineWrapper) -> Vec<Boundary> {
        let cell = f32::from_bits(CELL_WIDTH.load(Ordering::Relaxed));
        if cell <= 0. {
            return Vec::new();
        }
        let columns = Self::columns(wrap_width);
        let cells = |width: Pixels| (f32::from(width) / cell).round() as usize;
        let mut chunks = ChunkCounter::default();
        let mut items = Vec::new();
        for fragment in fragments {
            match fragment {
                LineFragment::Text { text } => {
                    for c in text.chars() {
                        let chunk = chunks.step_char(c);
                        items.push(WordItem { len: c.len_utf8(), width: cells(measure.width_for_char(c)), space: c == ' ' || c == '\t', chunk });
                    }
                }
                LineFragment::Element { width, len_utf8 } => {
                    let chunk = chunks.step(element_counted(*len_utf8));
                    items.push(WordItem { len: *len_utf8, width: cells(*width), space: false, chunk });
                }
            }
        }
        word_boundaries(items.into_iter(), columns)
    }

    /// Межі переносу одного рядка на `LineAxer::columns` колонок.
    fn wrap(fragments: &[LineFragment], wrap_width: Pixels, measure: &mut LineWrapper) -> Vec<Boundary> {
        let cell = f32::from_bits(CELL_WIDTH.load(Ordering::Relaxed));
        if cell <= 0. {
            return Vec::new();
        }
        let columns = Self::columns(wrap_width);
        let cells = |width: Pixels| (f32::from(width) / cell).round() as usize;
        let items = fragments.iter().flat_map(|fragment| -> Box<dyn Iterator<Item = (usize, Item)>> {
            match fragment {
                LineFragment::Text { text } => {
                    Box::new(text.chars().map(|c| (c.len_utf8(), Item::Char(c))))
                }
                LineFragment::Element { width, len_utf8 } => {
                    Box::new(std::iter::once((*len_utf8, Item::Width(*width))))
                }
            }
        });
        let mut chunks = ChunkCounter::default();
        let widths = items.map(|(len, item)| {
            let (width, chunk) = match item {
                Item::Char(c) => (cells(measure.width_for_char(c)), chunks.step_char(c)),
                Item::Width(width) => (cells(width), chunks.step(element_counted(len))),
            };
            (len, width, chunk)
        });
        boundaries(widths, columns)
    }
}

enum Item {
    Char(char),
    Width(Pixels),
}

/// Невидимий знак Zed віддає елементом, без самого знака (`push_fragments`,
/// `wrap_map.rs`): на 1 байт — керівний C0 чи DEL, не рахується в шматку; на
/// 2 й більше — не-ASCII, рахується (FO-9.7).
fn element_counted(len_utf8: usize) -> bool {
    len_utf8 >= 2
}

/// Знак для переносу по словах: байти, колонки, чи пропуск, чи перед ним
/// межа шматка (FO-9.6).
#[derive(Clone, Copy)]
struct WordItem {
    len: usize,
    width: usize,
    space: bool,
    chunk: bool,
}

/// Межі переносу по словах: рядок рветься після останнього пробілу, що
/// влазить; слово, довше за рядок, — рубається. Продовження — без
/// відступу. Межа шматка (FO-9.6) завжди починає новий рядок екрана.
fn word_boundaries(items: impl Iterator<Item = WordItem>, columns: usize) -> Vec<Boundary> {
    let columns = columns.max(1);
    let items: Vec<_> = items.collect();
    let mut result = Vec::new();
    // Початок поточного екранного рядка: індекс знака і байт.
    let (mut start, mut used) = (0usize, 0usize);
    // Останній пробіл у рядку: індекс знака після нього.
    let mut after_space: Option<usize> = None;
    let offsets: Vec<usize> = items
        .iter()
        .scan(0, |at, item| {
            let here = *at;
            *at += item.len;
            Some(here)
        })
        .collect();
    let mut i = 0;
    while i < items.len() {
        let WordItem { width, space, chunk, .. } = items[i];
        if chunk {
            if i > start {
                result.push(Boundary { ix: offsets[i], next_indent: 0 });
            }
            start = i;
            used = 0;
            after_space = None;
        } else if used > 0 && used + width > columns && !space {
            let at = match after_space {
                Some(at) if at > start => at,
                _ => i,
            };
            result.push(Boundary {
                ix: offsets[at],
                next_indent: 0,
            });
            used = items[at..i].iter().map(|item| item.width).sum();
            start = at;
            after_space = None;
        }
        used += width;
        if space {
            after_space = Some(i + 1);
        }
        i += 1;
    }
    result
}

/// Межі переносу за шириною кожного знака в колонках (`(байтів, колонок,
/// межа шматка перед ним)`) і шириною екрана в колонках. Межа шматка
/// (FO-9.6) починає новий рядок екрана, і він розкладається як початок
/// рядка: без відступу, на `first` колонок (FO-9.8). Окремо від Zed — щоб
/// тестувати.
fn boundaries(widths: impl Iterator<Item = (usize, usize, bool)>, columns: usize) -> Vec<Boundary> {
    // Розірваний рядок — без останньої колонки (гачок ↩); продовження — ще
    // без двох перших (порожня і гачок ↪).
    let first = columns.saturating_sub(1).max(1);
    let rest = columns.saturating_sub(1 + CONTINUATION_INDENT as usize).max(1);
    let mut result: Vec<Boundary> = Vec::new();
    let (mut capacity, mut used, mut ix) = (first, 0usize, 0usize);
    for (len, width, chunk) in widths {
        if chunk {
            match result.last_mut() {
                // Рядок екрана щойно почався звичайним переносом: він і є
                // початок шматка.
                Some(last) if used == 0 && last.ix == ix => last.next_indent = 0,
                _ => result.push(Boundary { ix, next_indent: 0 }),
            }
            capacity = first;
            used = 0;
        } else if used > 0 && used + width > capacity {
            result.push(Boundary {
                ix,
                next_indent: CONTINUATION_INDENT,
            });
            capacity = rest;
            used = 0;
        }
        used += width;
        ix += len;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ascii(s: &str) -> impl Iterator<Item = (usize, usize, bool)> + '_ {
        s.chars().map(|c| (c.len_utf8(), 1, false))
    }

    #[test]
    fn рубає_посеред_слова_по_колонці() {
        // 10 колонок: перший рядок — 9 знаків, далі — по 7.
        let b = boundaries(ascii("abcdefghijklmnopqrstuvwxyz"), 10);
        let ix: Vec<_> = b.iter().map(|b| b.ix).collect();
        assert_eq!(ix, vec![9, 16, 23]);
        assert!(b.iter().all(|b| b.next_indent == 2));
    }

    #[test]
    fn короткий_рядок_не_рубається() {
        assert!(boundaries(ascii("abc"), 10).is_empty());
    }

    fn words(s: &str) -> impl Iterator<Item = WordItem> + '_ {
        s.chars().map(|c| WordItem { len: c.len_utf8(), width: 1, space: c == ' ', chunk: false })
    }

    #[test]
    fn по_словах_на_всю_ширину() {
        // 10 колонок: «alpha beta» (10) влазить; «gamma» — з нового рядка.
        let b = word_boundaries(words("alpha beta gamma"), 10);
        assert_eq!(b.iter().map(|b| b.ix).collect::<Vec<_>>(), vec![11]);
        assert!(b.iter().all(|b| b.next_indent == 0));
        // Слово, довше за рядок, рубається.
        let b = word_boundaries(words("abcdefghijkl"), 5);
        assert_eq!(b.iter().map(|b| b.ix).collect::<Vec<_>>(), vec![5, 10]);
    }

    #[test]
    fn широкий_знак_не_розривається() {
        // 5 колонок: у перший рядок (4) влазять «a» і два широкі по 2 — ні:
        // a(1)+日(2)=3, ще 本(2) дасть 5 > 4 — переноситься цілим. Продовження
        // має 2 колонки: 本 їх займає, «a» йде на наступне.
        let widths = [(1, 1, false), (3, 2, false), (3, 2, false), (1, 1, false)];
        let b = boundaries(widths.into_iter(), 5);
        assert_eq!(b.iter().map(|b| b.ix).collect::<Vec<_>>(), vec![4, 7]);
    }

    /// Шматок у вікні (початок рядка буфера) і той самий шматок у повному
    /// буфері (продовження) розкладаються однаково (FO-9.8).
    #[test]
    fn межа_шматка_як_початок_рядка() {
        use mc_textfile::chunk::{chunk_starts, CHUNK};
        let line: String = (0..CHUNK * 9 / 8 + 200).map(|i| if i % 9 == 0 { ' ' } else { 'x' }).collect();
        let cut = chunk_starts(&line)[0];
        let mut counter = ChunkCounter::default();
        let full: Vec<_> = line.chars().map(|c| (c.len_utf8(), 1, counter.step_char(c))).collect();
        let whole = boundaries(full.into_iter(), 20);
        let at_cut = whole.iter().find(|b| b.ix == cut).expect("межа шматка — межа рядка екрана");
        assert_eq!(at_cut.next_indent, 0);
        let tail: Vec<usize> = whole.iter().filter(|b| b.ix > cut).map(|b| b.ix - cut).collect();
        let mut counter = ChunkCounter::default();
        let window: Vec<_> = line.get(cut..).expect("межа знака").chars().map(|c| (c.len_utf8(), 1, counter.step_char(c))).collect();
        let alone: Vec<usize> = boundaries(window.into_iter(), 20).iter().map(|b| b.ix).collect();
        assert_eq!(tail, alone);
        // По словах так само.
        let mut counter = ChunkCounter::default();
        let full = line.chars().map(|c| WordItem { len: 1, width: 1, space: c == ' ', chunk: counter.step_char(c) });
        let whole = word_boundaries(full, 20);
        assert!(whole.iter().any(|b| b.ix == cut));
        let tail: Vec<usize> = whole.iter().filter(|b| b.ix > cut).map(|b| b.ix - cut).collect();
        let window = line.get(cut..).expect("межа знака").chars().map(|c| WordItem { len: 1, width: 1, space: c == ' ', chunk: false });
        let alone: Vec<usize> = word_boundaries(window, 20).iter().map(|b| b.ix).collect();
        assert_eq!(tail, alone);
    }

    #[test]
    fn невидимий_елемент_рахується_за_довжиною() {
        assert!(!element_counted(1));
        assert!(element_counted(2));
        assert!(element_counted(3));
    }
}
