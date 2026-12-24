//! Текстовий файл без GPUI (bigjob pult-opsbox P-6.3): кодова сторінка й
//! переноси рядків. Ним користуються обидві частини: Opsbox читає й пише
//! файл, Pult показує текст. Байти в текст і назад — лише `decode`
//! і `encode` (SPEC one-path OP-3.1); сам запис — `mc_vfs::write_all` (SPEC §45.2).

pub mod chunk;
pub mod column;
pub mod fileoffset;
pub mod usertext;
pub mod place;
pub mod position;
pub mod search;

pub use text::LineEnding;

/// Позиція у файлі (OP-8.11) — одна для бази позицій Opsbox, протоколу й
/// екранів: рядок з 1 (у переглядача 0 — «невідомий»), колонка, зсув
/// верхнього рядка в байтах і закладки редактора (рядки з нуля).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePos {
    pub line: i64,
    pub column: i64,
    pub offset: u64,
    pub bookmarks: Vec<u32>,
}

impl Default for FilePos {
    fn default() -> Self {
        Self { line: 1, column: 0, offset: 0, bookmarks: Vec::new() }
    }
}

/// Знак кожного байта однобайтової сторінки через iconv; `None` у таблиці —
/// байт, якого сторінка не має. `None` — iconv такої сторінки не знає.
pub fn codepage_chars(name: &str) -> Option<[Option<char>; 256]> {
    let to = std::ffi::CString::new("UTF-8").ok()?;
    let from = std::ffi::CString::new(name).ok()?;
    // SAFETY: обидва імені — коректні C-рядки; дескриптор закривається нижче.
    let cd = unsafe { libc::iconv_open(to.as_ptr(), from.as_ptr()) };
    if cd as isize == -1 {
        return None;
    }
    let mut table = [None; 256];
    for (byte, slot) in table.iter_mut().enumerate() {
        let mut input = [byte as u8];
        let mut output = [0u8; 8];
        let mut in_ptr = input.as_mut_ptr().cast::<libc::c_char>();
        let mut out_ptr = output.as_mut_ptr().cast::<libc::c_char>();
        let (mut in_left, mut out_left) = (1usize, output.len());
        // SAFETY: вказівники дивляться в живі буфери з правильними розмірами.
        let res = unsafe { libc::iconv(cd, &mut in_ptr, &mut in_left, &mut out_ptr, &mut out_left) };
        if res != usize::MAX {
            let written = output.len() - out_left;
            *slot = std::str::from_utf8(&output[..written]).ok().and_then(|s| s.chars().next());
        }
        // Стан перетворення скидається перед наступним байтом.
        // SAFETY: нульові вказівники — документований спосіб скинути стан.
        unsafe {
            libc::iconv(cd, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        }
    }
    // SAFETY: дескриптор відкрито вище.
    unsafe { libc::iconv_close(cd) };
    Some(table)
}

/// Однобайтова кодова сторінка файла: буфер тримає текст, файл — байти цієї
/// сторінки. Байт, якого сторінка не має, стає знаком приватної зони
/// `U+F700 + байт` і пишеться назад тим самим байтом: читання й запис без
/// втрат.
#[derive(Clone)]
pub struct Charset {
    pub name: String,
    decode: std::sync::Arc<[char; 256]>,
    encode: std::sync::Arc<std::collections::HashMap<char, u8>>,
}

impl std::fmt::Debug for Charset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

impl Charset {
    /// Зі знаків байтів (`codepage_chars`).
    pub fn new(name: &str, chars: &[Option<char>; 256]) -> Self {
        let mut decode = ['\0'; 256];
        let mut encode = std::collections::HashMap::new();
        for (byte, c) in chars.iter().enumerate() {
            let c = c.unwrap_or_else(|| char::from_u32(0xF700 + byte as u32).unwrap_or('?'));
            decode[byte] = c;
            encode.entry(c).or_insert(byte as u8);
        }
        Self {
            name: name.to_string(),
            decode: std::sync::Arc::new(decode),
            encode: std::sync::Arc::new(encode),
        }
    }

    /// Сторінка за іменем iconv: `Ok(None)` — UTF-8 (порожнє ім'я теж),
    /// `Ok(Some)` — сторінка, `Err` — iconv такої не знає. Невідома назва не
    /// стає UTF-8 мовчки: формат документа міняється лише разом із вдалим
    /// перетворенням (R-12).
    pub fn named(name: &str) -> Result<Option<Self>, String> {
        if name.is_empty() || name.eq_ignore_ascii_case("UTF-8") {
            return Ok(None);
        }
        codepage_chars(name).map(|chars| Some(Self::new(name, &chars))).ok_or_else(|| format!("Unknown codepage: {name}"))
    }

    pub fn decode(&self, bytes: &[u8]) -> String {
        bytes.iter().map(|b| self.decode[*b as usize]).collect()
    }

    /// Знак одного байта.
    pub fn decode_byte(&self, byte: u8) -> char {
        self.decode[byte as usize]
    }

    /// Знак, якого в сторінці нема, — `?`.
    pub fn encode(&self, text: &str) -> Vec<u8> {
        text.chars().map(|c| self.encode.get(&c).copied().unwrap_or(b'?')).collect()
    }
}

/// Як байти файла стають текстом буфера і назад: кодова сторінка й
/// переноси рядків (SPEC one-path OP-3.1).
#[derive(Clone, Debug, Default)]
pub struct TextFormat {
    /// Сторінка файла не в UTF-8; `None` — UTF-8.
    pub charset: Option<Charset>,
    pub line_ending: LineEnding,
    /// Переноси — одиночні CR (старий Mac): `LineEnding` їх не знає.
    pub cr_breaks: bool,
}

impl TextFormat {
    /// Той самий формат з переносами `lb` (`edit->lb` MC): 1 — LF,
    /// 2 — CR LF, 3 — CR; інше — як були.
    pub fn with_line_breaks(&self, lb: u8) -> Self {
        let (line_ending, cr_breaks) = match lb {
            1 => (LineEnding::Unix, false),
            2 => (LineEnding::Windows, false),
            3 => (LineEnding::Unix, true),
            _ => (self.line_ending, self.cr_breaks),
        };
        Self { charset: self.charset.clone(), line_ending, cr_breaks }
    }
}

/// Як читати байти: визначити формат (UTF-8, а ні — запасною сторінкою;
/// без неї — помилка) чи прочитати відомим форматом документа.
#[derive(Clone, Copy)]
pub enum Reading<'a> {
    Detect(Option<&'a Charset>),
    As(&'a TextFormat),
}

/// Уміст файла як текст буфера. Створює його лише `decode`: текст файла
/// документ приймає тільки так, і обійти перетворювач не скомпілюється
/// (OP-3.3). Вивід програми (Sort, Alt-u, `%b`) — інший вхід: його
/// декодує `decode_output` форматом документа, а що `mc_shell` не робить
/// цього сам (`from_utf8_lossy`), тримає перевірка приймання OP-10, а не
/// компілятор (OP-3.6).
#[derive(Clone)]
pub struct Decoded {
    /// Текст із переносами `\n`.
    text: String,
    format: TextFormat,
}

impl Decoded {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn format(&self) -> &TextFormat {
        &self.format
    }

    pub fn into_parts(self) -> (String, TextFormat) {
        (self.text, self.format)
    }
}

impl std::fmt::Debug for Decoded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoded").field("len", &self.text.len()).field("format", &self.format).finish()
    }
}

/// Байти файла — текстом буфера. Переноси будь-якого виду стають `\n`;
/// відомий формат дає сторінку (UTF-8, що не складається, — помилка, а не
/// знаки заміни) і переноси для запису.
pub fn decode(bytes: Vec<u8>, reading: Reading<'_>) -> Result<Decoded, String> {
    let charset = match reading {
        Reading::Detect(fallback) => fallback,
        Reading::As(format) => format.charset.as_ref(),
    };
    let (mut text, used) = match (reading, charset) {
        // Сторінка документа читає й те, що випадково складається в UTF-8.
        (Reading::As(_), Some(charset)) => (charset.decode(&bytes), Some(charset.clone())),
        _ => match String::from_utf8(bytes) {
            Ok(text) => (text, None),
            Err(err) => match charset {
                Some(charset) => (charset.decode(err.as_bytes()), Some(charset.clone())),
                None => return Err("File is not valid UTF-8".into()),
            },
        },
    };
    let format = match reading {
        Reading::Detect(_) => TextFormat {
            charset: used,
            line_ending: LineEnding::detect(&text),
            cr_breaks: !text.contains('\n') && text.contains('\r'),
        },
        Reading::As(format) => format.clone(),
    };
    LineEnding::normalize(&mut text);
    Ok(Decoded { text, format })
}

/// Вивід програми — текстом буфера, форматом документа `format` (OP-3.6):
/// сторінка документа, переноси — `\n`. Вивід, що в документі UTF-8 не
/// складається в UTF-8, — знаками заміни: програма не файл, і відмовити тут
/// нема кому.
pub fn decode_output(bytes: Vec<u8>, format: &TextFormat) -> String {
    let mut text = match &format.charset {
        Some(charset) => charset.decode(&bytes),
        None => String::from_utf8(bytes).unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()),
    };
    LineEnding::normalize(&mut text);
    text
}

/// Текст буфера — байтами файла: переноси такими, якими були при читанні
/// (MC пише байти як є, і CR LF файла з Windows не мусить ставати LF), і
/// сторінкою файла.
pub fn encode(text: &str, format: &TextFormat) -> Vec<u8> {
    let text = if format.cr_breaks {
        text.replace('\n', "\r")
    } else {
        match format.line_ending {
            LineEnding::Windows => text.replace('\n', "\r\n"),
            LineEnding::Unix => text.to_string(),
        }
    };
    match &format.charset {
        Some(charset) => charset.encode(&text),
        None => text.into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OP-3.6: вивід програми читається сторінкою документа, а не UTF-8, і
    /// повертається в неї тим самим `encode`.
    #[test]
    fn вивід_програми_сторінкою_документа() {
        let charset = test_charset();
        let format = TextFormat { charset: Some(charset), line_ending: LineEnding::Windows, cr_breaks: false };
        let bytes = vec![0xC0, b'\r', b'\n', b'a', b'\r', b'\n'];
        let text = decode_output(bytes.clone(), &format);
        assert_eq!(text, "А\na\n");
        assert_eq!(encode(&text, &format), bytes);
        let utf8 = TextFormat { charset: None, line_ending: LineEnding::Unix, cr_breaks: false };
        assert_eq!(decode_output(b"ok\xff\n".to_vec(), &utf8), "ok\u{fffd}\n");
    }

    #[test]
    fn сторінка_читає_й_пише_байти_без_втрат() {
        let mut chars = [None; 256];
        for b in 0..128u32 {
            chars[b as usize] = char::from_u32(b);
        }
        chars[0xC0] = Some('А');
        let charset = Charset::new("TEST", &chars);
        let bytes = [b'a', 0xC0, 0xFF, b'\n'];
        let text = charset.decode(&bytes);
        assert!(text.starts_with("aА"));
        assert_eq!(charset.encode(&text), bytes);
        assert_eq!(charset.encode("ї"), b"?");
    }

    fn test_charset() -> Charset {
        let mut chars = [None; 256];
        for b in 0..128u32 {
            chars[b as usize] = char::from_u32(b);
        }
        chars[0xC0] = Some('А');
        Charset::new("TEST", &chars)
    }

    #[test]
    fn decode_визначає_формат_і_encode_повертає_байти() {
        let decoded = decode(b"a\r\nb\r\n".to_vec(), Reading::Detect(None)).unwrap();
        assert_eq!(decoded.text(), "a\nb\n");
        assert_eq!(decoded.format().line_ending, LineEnding::Windows);
        assert_eq!(encode(decoded.text(), decoded.format()), b"a\r\nb\r\n");
        let mac = decode(b"a\rb\r".to_vec(), Reading::Detect(None)).unwrap();
        assert!(mac.format().cr_breaks);
        assert_eq!(mac.text(), "a\nb\n");
        assert_eq!(encode(mac.text(), &mac.format().with_line_breaks(1)), b"a\nb\n");
        // Не UTF-8: без запасної сторінки — помилка, з нею — її знаки.
        assert!(decode(vec![0xC0, b'\n'], Reading::Detect(None)).is_err());
        let charset = test_charset();
        let fallback = decode(vec![0xC0, b'\n'], Reading::Detect(Some(&charset))).unwrap();
        assert_eq!(fallback.text(), "А\n");
        assert_eq!(encode(fallback.text(), fallback.format()), [0xC0, b'\n']);
    }

    #[test]
    fn decode_відомим_форматом_не_дає_знаків_заміни() {
        let utf8 = TextFormat { line_ending: LineEnding::Windows, ..TextFormat::default() };
        assert!(decode(vec![0xC0, b'\n'], Reading::As(&utf8)).is_err());
        let decoded = decode(b"x\r\ny\n".to_vec(), Reading::As(&utf8)).unwrap();
        assert_eq!(decoded.text(), "x\ny\n");
        assert_eq!(decoded.format().line_ending, LineEnding::Windows, "формат документа, не файла");
        let paged = TextFormat { charset: Some(test_charset()), ..TextFormat::default() };
        assert_eq!(decode(vec![0xC0], Reading::As(&paged)).unwrap().text(), "А");
    }
}
