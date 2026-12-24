//! Ім'я в шляху, що тримає текст (archReview261124 Н5, `EntryName`): ім'я
//! файла в Unix — байти, а шлях архіву, документа, сервера й хоста `ops://`
//! тримає `String`. Байти не в UTF-8 кодуються оборотно знаками приватної
//! області Unicode (U+F700 + байт), а не U+FFFD: два різні імена не
//! збігаються, і на межі з диском хоста ім'я повертається тими самими байтами.

const BASE: u32 = 0xF700;

/// Байти імені — текстом шляху.
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(err) => {
                let (good, bad) = rest.split_at(err.valid_up_to());
                out.push_str(std::str::from_utf8(good).unwrap_or_default());
                let skip = err.error_len().unwrap_or(bad.len()).max(1);
                for byte in bad.iter().take(skip) {
                    out.push(char::from_u32(BASE + u32::from(*byte)).unwrap_or('?'));
                }
                rest = bad.get(skip..).unwrap_or_default();
            }
        }
    }
    out
}

/// Текст шляху — назад байтами імені (обернене до `encode`).
pub fn decode(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        match u32::from(ch).checked_sub(BASE).filter(|byte| *byte <= 0xFF) {
            Some(byte) => out.push(byte as u8),
            None => out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

/// Перевід рядка й повернення каретки — тим самим знаком приватної області,
/// що й байти не в UTF-8 (форма `stored`, R-208): рядок файла, у якому лежить
/// шлях, не розривається.
pub fn encode_breaks(text: &str) -> String {
    text.chars().map(|c| if c == '\n' || c == '\r' { private(c as u8) } else { c }).collect()
}

/// Обернене до [`encode_breaks`].
pub fn decode_breaks(text: &str) -> String {
    let (lf, cr) = (private(b'\n'), private(b'\r'));
    text.chars().map(|c| if c == lf { '\n' } else if c == cr { '\r' } else { c }).collect()
}

fn private(byte: u8) -> char {
    char::from_u32(BASE + u32::from(byte)).unwrap_or('?')
}

/// Шлях на диску з тексту шляху (хост `ops://`).
pub fn to_path(text: &str) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    std::path::PathBuf::from(std::ffi::OsString::from_vec(decode(text)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn туди_й_назад() {
        let bytes = b"caf\xe9 \xd0\xb0".to_vec();
        let text = encode(&bytes);
        assert_eq!(decode(&text), bytes);
        assert_eq!(encode("ім'я".as_bytes()), "ім'я");
        assert_ne!(encode(b"\xff"), encode(b"\xfe"));
    }
}
