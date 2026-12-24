//! Геометрія виділення без GPUI: вертикальний блок у колонках екрана,
//! шматки, склеювання тексту, доповнення (SPEC I-19.8,
//! I-19.8a). Усе — у байтах тексту.

use std::ops::Range;

use mc_textfile::usertext::UserText as _;

/// Колонка екрана кожного знака рядка: `(байт, колонка)`, плюс кінець рядка.
/// Табуляція — до наступної кратної `tab`, широкі знаки — дві колонки.
fn columns(line: &str, tab: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(line.len() + 1);
    let mut col = 0;
    for (i, c) in line.char_indices() {
        out.push((i, col));
        col += if c == '\t' {
            tab.max(1) - col % tab.max(1)
        } else {
            mc_text::char_width(c)
        };
    }
    out.push((line.len(), col));
    out
}

/// Колонка екрана байта `at` рядка.
pub fn col_of(line: &str, at: usize, tab: usize) -> usize {
    columns(line, tab)
        .into_iter()
        .find(|(i, _)| *i >= at)
        .map_or(0, |(_, c)| c)
}

/// Байт першого знака рядка з колонкою не менше `col`; `None` — рядок
/// коротший (тоді повертається і колонка його кінця).
fn byte_at_col(line: &str, col: usize, tab: usize) -> Result<usize, usize> {
    let cols = columns(line, tab);
    let end = cols.last().map_or(0, |(_, c)| *c);
    match cols.iter().find(|(_, c)| *c >= col) {
        Some((i, _)) if *i < line.len() || end >= col => Ok(*i),
        _ => Err(end),
    }
}

/// Рядки тексту з їхнім початком у байтах (без `\n`).
fn lines(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        out.push((start, line));
        start += line.len() + 1;
    }
    out
}

/// Номер рядка байта `at`.
pub fn row_of(text: &str, at: usize) -> usize {
    text.before(text.clip(at)).bytes().filter(|b| *b == b'\n').count()
}

/// Байт рядка `row` на колонці `col` (або кінець рядка, якщо він коротший);
/// рядка нема — кінець тексту.
pub fn offset_at(text: &str, row: usize, col: usize, tab: usize) -> usize {
    match lines(text).get(row) {
        Some((start, line)) => start + byte_at_col(line, col, tab).unwrap_or(line.len()),
        None => text.len(),
    }
}

/// Вертикальний блок (`column_highlight`): рядки від `a` до `b`, колонки між
/// колонками `a` і `b`. Знак виділено, якщо його колонка `x` у
/// `[min, max)` (`editdraw.c:582`). Рядок без таких знаків — порожній
/// діапазон на своєму місці: F5 вставляє і його.
pub fn column_ranges(text: &str, a: usize, b: usize, tab: usize) -> Vec<Range<usize>> {
    let all = lines(text);
    let (ra, rb) = (row_of(text, a), row_of(text, b));
    let (ca, cb) = (
        col_of(all[ra].1, a - all[ra].0, tab),
        col_of(all[rb].1, b - all[rb].0, tab),
    );
    let (c1, c2) = (ca.min(cb), ca.max(cb));
    let (r1, r2) = (ra.min(rb), ra.max(rb));
    all[r1..=r2]
        .iter()
        .map(|(start, line)| {
            let cols = columns(line, tab);
            let from = cols.iter().find(|(_, c)| *c >= c1).map_or(line.len(), |(i, _)| *i);
            let to = cols.iter().find(|(_, c)| *c >= c2).map_or(line.len(), |(i, _)| *i);
            start + from..start + to.max(from)
        })
        .collect()
}

/// Ширина вертикального блоку в колонках.
pub fn column_width(text: &str, a: usize, b: usize, tab: usize) -> usize {
    let all = lines(text);
    let (ra, rb) = (row_of(text, a), row_of(text, b));
    let ca = col_of(all[ra].1, a - all[ra].0, tab);
    let cb = col_of(all[rb].1, b - all[rb].0, tab);
    ca.abs_diff(cb)
}

/// Текст шматків для кліпборда й F5: кожен шматок — з нового рядка; шматок,
/// що вже закінчується переводом рядка (цілі рядки), іде як є.
pub fn joined(text: &str, ranges: &[Range<usize>]) -> String {
    let mut out = String::new();
    for (i, range) in ranges.iter().enumerate() {
        let piece = text.part(text.clip_range(range.clone()));
        out.push_str(piece);
        if i + 1 < ranges.len() && !piece.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// Шматки, розширені до цілих рядків разом із їхнім `\n`; кілька збігів в
/// одному рядку — один шматок, сусідні рядки — окремі.
pub fn whole_lines(text: &str, ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        let range = text.clip_range(range.clone());
        let start = text.line_start(range.start);
        // Рядок останньої графеми збігу: її початок — межа знака, а не
        // `end - 1`, що в кирилиці потрапляє всередину знака.
        let tail = if range.end > range.start { text.prev_grapheme(range.end) } else { range.start }.max(start);
        let end = text.find_from("\n", tail).map_or(text.len(), |at| at.get() + 1);
        let start = start.get();
        match out.last_mut() {
            Some(prev) if prev.end > start => prev.end = prev.end.max(end),
            _ => out.push(start..end),
        }
    }
    out
}

/// Доповнення шматків у межах `scope`: проміжки між ними, без порожніх.
pub fn complement(ranges: &[Range<usize>], scope: Range<usize>) -> Vec<Range<usize>> {
    let mut sorted: Vec<Range<usize>> = ranges.to_vec();
    sorted.sort_by_key(|r| r.start);
    let mut out = Vec::new();
    let mut at = scope.start;
    for range in sorted {
        let start = range.start.clamp(scope.start, scope.end);
        if start > at {
            out.push(at..start);
        }
        at = at.max(range.end.min(scope.end));
    }
    if at < scope.end {
        out.push(at..scope.end);
    }
    out
}

/// Правки для вставки вертикального блоку `pieces` з колонки `col` рядка
/// `row` (`edit_insert_column_of_text`): короткий рядок доповнюється
/// пробілами до колонки; шматок, за яким у рядку ще є текст, — до ширини
/// блоку, і останній теж, а вставка в кінець рядка — ні
/// (`edit_append_spaces_at_eol`, R-227); рядків бракує — дописуються.
/// Позиції — в координатах `text` до правок.
pub fn column_insert(
    text: &str,
    row: usize,
    col: usize,
    pieces: &[String],
    width: usize,
    tab: usize,
) -> Vec<(Range<usize>, String)> {
    let all = lines(text);
    let mut edits = Vec::new();
    let mut tail = String::new();
    for (i, piece) in pieces.iter().enumerate() {
        let pad_to_width = |s: &mut String| {
            let w = mc_text::display_width(piece);
            s.push_str(&" ".repeat(width.saturating_sub(w)));
        };
        match all.get(row + i) {
            Some((start, line)) => {
                let (at, mut insert) = match byte_at_col(line, col, tab) {
                    Ok(at) => (at, String::new()),
                    Err(end) => (line.len(), " ".repeat(col - end)),
                };
                insert.push_str(piece);
                if at < line.len() {
                    pad_to_width(&mut insert);
                }
                edits.push((start + at..start + at, insert));
            }
            None => {
                tail.push('\n');
                tail.push_str(&" ".repeat(col));
                tail.push_str(piece);
            }
        }
    }
    if !tail.is_empty() {
        edits.push((text.len()..text.len(), tail));
    }
    edits
}

#[cfg(test)]
mod tests {
    // Зріз з одного діапазону — навмисно: функції беруть набір діапазонів.
    #![allow(clippy::single_range_in_vec_init)]
    use super::*;

    /// R-227, дані MC (`edit_insert_column_of_text.c`): посеред рядка
    /// шматок доповнюється до ширини, у кінці рядка — ні.
    #[test]
    fn колонка_доповнюється_як_у_mc() {
        let apply = |text: &str, col: usize| {
            let mut out = text.to_string();
            let mut edits = column_insert(text, 0, col, &["111".to_string(), "2".to_string()], 3, 8);
            edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
            for (range, insert) in edits {
                out.replace_range(range, &insert);
            }
            out
        };
        assert_eq!(apply("aa\nbb\n", 1), "a111a\nb2  b\n");
        assert_eq!(apply("aa\nbb\n", 2), "aa111\nbb2\n");
    }

    #[test]
    fn вертикальний_блок_по_колонках() {
        let text = "abcdef\nab\n\nорисх\n";
        // Від колонки 1 рядка 0 до колонки 4 рядка 3.
        let a = 1;
        let b = text.find("х").unwrap();
        let r = column_ranges(text, a, b, 8);
        let got: Vec<&str> = r.iter().map(|r| text.part(text.clip_range(r.clone()))).collect();
        assert_eq!(got, vec!["bcd", "b", "", "рис"]);
        assert_eq!(column_width(text, a, b, 8), 3);
    }

    /// Набір незручних рядків (PRD user-text §6): блоки, рядки й колонки
    /// на будь-яких зміщеннях, і посеред знака, не панікують.
    #[test]
    fn незручні_рядки() {
        let text = mc_textfile::usertext::AWKWARD.join("\n");
        for a in (0..=text.len()).step_by(3) {
            for b in (0..=text.len()).step_by(5) {
                let ranges = column_ranges(&text, a, b, 4);
                let _ = (column_width(&text, a, b, 4), joined(&text, &ranges), whole_lines(&text, &[a.min(b)..a.max(b)]));
                let _ = (row_of(&text, a), offset_at(&text, row_of(&text, b), b % 7, 4));
                let _ = column_insert(&text, row_of(&text, a), b % 9, &["界".to_string(), "e\u{301}".to_string()], 2, 4);
            }
        }
    }

    #[test]
    fn табуляція_рахується_колонками() {
        assert_eq!(col_of("\tx", 1, 4), 4);
        assert_eq!(col_of("ab\tx", 3, 4), 4);
    }

    #[test]
    fn шматки_склеюються_через_новий_рядок() {
        let text = "one two\nthree\n";
        assert_eq!(joined(text, &[0..3, 4..7]), "one\ntwo");
        assert_eq!(joined(text, &[0..8, 8..14]), "one two\nthree\n");
    }

    #[test]
    fn цілі_рядки_зливаються() {
        let text = "a x\nb\nc x x\nd";
        let got = whole_lines(text, &[2..3, 8..9, 10..11]);
        assert_eq!(got, vec![0..4, 6..12]);
        assert_eq!(whole_lines(text, &[12..13]), vec![12..13]);
        // Збіг, що кінчається багатобайтним знаком, не ріже знак навпіл.
        let text = "а привіт б\nдалі\n";
        let at = text.find("привіт").unwrap();
        assert_eq!(whole_lines(text, &[at..at + "привіт".len()]), vec![0..text.find('д').unwrap()]);
    }

    #[test]
    fn доповнення_в_межах() {
        assert_eq!(complement(&[2..4, 6..8], 0..10), vec![0..2, 4..6, 8..10]);
        assert_eq!(complement(&[0..10], 0..10), Vec::<Range<usize>>::new());
        assert_eq!(complement(&[], 3..5), vec![3..5]);
    }

    #[test]
    fn вставка_вертикального_блоку() {
        let text = "abcd\nx\n";
        let pieces = vec!["12".to_string(), "34".to_string(), "56".to_string()];
        let edits = column_insert(text, 0, 2, &pieces, 2, 8);
        assert_eq!(
            edits,
            vec![
                (2..2, "12".to_string()),
                (6..6, " 34".to_string()),
                (7..7, "  56".to_string()),
            ]
        );
    }
}
