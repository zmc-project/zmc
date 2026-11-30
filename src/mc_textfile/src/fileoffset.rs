//! Дві системи відліку (SPEC instant-open FO-3): зміщення у файлі — байт
//! файла, з `\r`, у кодуванні файла; точка тексту — рядок і байт UTF-8 у
//! тексті, де переноси нормалізовані до `\n`. Переводяться вони лише тут
//! (P-7.2a): вікно — за своїми байтами, редактор — за текстом і `TextFormat`.

use crate::{Charset, LineEnding, TextFormat};

/// Межі рядків у байтах файла: переносом є `\n`, `\r\n` і самотній `\r`,
/// як у `decode` (FO-3.2). Для кожного рядка — `(початок, кінець без
/// переносу, кінець з переносом)`.
fn lines(bytes: &[u8]) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        if at > bytes.len() {
            return None;
        }
        let start = at;
        let mut i = start;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => {
                    at = i + 1;
                    return Some((start, i, i + 1));
                }
                b'\r' => {
                    let end = if bytes.get(i + 1) == Some(&b'\n') { i + 2 } else { i + 1 };
                    at = end;
                    return Some((start, i, end));
                }
                _ => i += 1,
            }
        }
        at = bytes.len() + 1;
        Some((start, bytes.len(), bytes.len()))
    })
}

/// Байтів UTF-8 у декодованих `bytes`.
fn decoded_len(bytes: &[u8], charset: Option<&Charset>) -> usize {
    match charset {
        Some(charset) => charset.decode(bytes).len(),
        None => bytes.len(),
    }
}

/// Зміщення в `bytes` → точка тексту: рядок від їхнього початку і байт UTF-8
/// у рядку тексту. Зміщення всередині переносу — кінець рядка.
pub fn point_of_offset(bytes: &[u8], charset: Option<&Charset>, offset: usize) -> (u32, usize) {
    let offset = offset.min(bytes.len());
    let (mut row, mut start, mut i) = (0u32, 0usize, 0usize);
    while i < offset {
        match bytes[i] {
            b'\n' => i += 1,
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                if i + 1 >= offset {
                    return (row, decoded_len(&bytes[start..i], charset));
                }
                i += 2;
            }
            b'\r' => i += 1,
            _ => {
                i += 1;
                continue;
            }
        }
        row += 1;
        start = i;
    }
    (row, decoded_len(&bytes[start..offset], charset))
}

/// Точка тексту → зміщення в `bytes`; за кінцем рядка — його кінець, за
/// останнім рядком — кінець байтів.
pub fn offset_of_point(bytes: &[u8], charset: Option<&Charset>, row: u32, col: usize) -> usize {
    let Some((start, end, _)) = lines(bytes).nth(row as usize) else {
        return bytes.len();
    };
    let line = &bytes[start..end];
    match charset {
        None => start + col.min(line.len()),
        Some(charset) => {
            let mut used = 0;
            for (i, c) in charset.decode(line).chars().enumerate() {
                if used >= col {
                    return start + i;
                }
                used += c.len_utf8();
            }
            end
        }
    }
}

/// Байтів у файлі, які займає текст буфера `text` у форматі `format`:
/// перенос — `\r\n` чи `\r`, знак — байт сторінки чи UTF-8 (FO-3.5).
pub fn encoded_len(text: &str, format: &TextFormat) -> u64 {
    let newline = if !format.cr_breaks && format.line_ending == LineEnding::Windows { 2 } else { 1 };
    text.chars()
        .map(|c| match c {
            '\n' => newline,
            _ if format.charset.is_some() => 1,
            c => c.len_utf8() as u64,
        })
        .sum()
}

/// Зміщення у файлі → байт у тексті буфера, що йде шматками `chunks`
/// (`Rope::chunks`): перший знак, що починається не раніше `offset`.
pub fn text_offset_of_file<'a>(chunks: impl Iterator<Item = &'a str>, format: &TextFormat, offset: u64) -> usize {
    let newline = if !format.cr_breaks && format.line_ending == LineEnding::Windows { 2 } else { 1 };
    let (mut file, mut text) = (0u64, 0usize);
    for chunk in chunks {
        for c in chunk.chars() {
            if file >= offset {
                return text;
            }
            file += match c {
                '\n' => newline,
                _ if format.charset.is_some() => 1,
                c => c.len_utf8() as u64,
            };
            text += c.len_utf8();
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_і_самотній_cr_переноси() {
        let bytes = b"ab\r\ncd\ref\ngh";
        assert_eq!(point_of_offset(bytes, None, 0), (0, 0));
        assert_eq!(point_of_offset(bytes, None, 2), (0, 2));
        assert_eq!(point_of_offset(bytes, None, 3), (0, 2), "між \\r і \\n — кінець рядка");
        assert_eq!(point_of_offset(bytes, None, 4), (1, 0));
        assert_eq!(point_of_offset(bytes, None, 7), (2, 0));
        assert_eq!(point_of_offset(bytes, None, 10), (3, 0));
        assert_eq!(point_of_offset(bytes, None, 12), (3, 2));
        assert_eq!(offset_of_point(bytes, None, 1, 1), 5);
        assert_eq!(offset_of_point(bytes, None, 3, 9), 12);
        assert_eq!(offset_of_point(bytes, None, 7, 0), 12);
        assert_eq!(point_of_offset(b"a\n", None, 2), (1, 0));
    }

    #[test]
    fn сторінка_переводить_знаки() {
        let mut chars = [None; 256];
        for b in 0..128u32 {
            chars[b as usize] = char::from_u32(b);
        }
        chars[0xC0] = Some('А');
        let charset = Charset::new("TEST", &chars);
        let bytes = [b'x', 0xC0, b'y'];
        assert_eq!(point_of_offset(&bytes, Some(&charset), 2), (0, 3));
        assert_eq!(offset_of_point(&bytes, Some(&charset), 0, 3), 2);
    }

    #[test]
    fn текст_редактора_у_зміщення_файла() {
        let windows = TextFormat { line_ending: LineEnding::Windows, ..TextFormat::default() };
        assert_eq!(encoded_len("ab\ncd", &windows), 6);
        assert_eq!(text_offset_of_file(["ab\n", "cd"].into_iter(), &windows, 4), 3);
        let unix = TextFormat::default();
        assert_eq!(encoded_len("ї\n", &unix), 3);
        assert_eq!(text_offset_of_file(["ї\nx"].into_iter(), &unix, 3), 3);
    }
}
