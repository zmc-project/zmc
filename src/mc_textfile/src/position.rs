//! Позиція у файлі з виводу `grep -n` чи компілятора (CMD-SPEC CX-5.1):
//! розбирає Opsbox, що панелізує вивід, показує панель.

/// Позиція в файлі (CX-5.1): рядок і колонка з 1 та текст рядка з виводу.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub column: Option<u32>,
    pub text: String,
}

impl Position {
    /// Місце в тексті: рядок і колонка виводу — з 1, колонка — у знаках
    /// (CX-5.1); без колонки — початок рядка.
    pub fn text_pos(&self) -> crate::column::TextPos {
        crate::column::TextPos::at_line(self.line.max(1), crate::column::CharCol::new(self.column.map_or(0, |c| c.saturating_sub(1)) as usize))
    }

    /// Місце у файлі (SPEC first-stage-edit FS-1.3): рядок з 1 і колонка в
    /// знаках з 1 — у рядок з нуля й знак з нуля.
    pub fn place(&self) -> crate::place::FilePlace {
        crate::place::FilePlace::at_line(u64::from(self.line.max(1)), self.column.map_or(0, |c| c.saturating_sub(1)) as usize)
    }

    /// `ім'я:рядок[:колонка][:текст]` — як рядок виводу.
    pub fn suffixed(&self, name: &str) -> String {
        let mut out = format!("{name}:{}", self.line);
        if let Some(column) = self.column {
            out.push_str(&format!(":{column}"));
        }
        if !self.text.is_empty() {
            out.push(':');
            out.push_str(&self.text);
        }
        out
    }
}

/// `файл:рядок[:колонка][:текст]` (`grep -n`, компілятор) — ім'я й позиція
/// (CX-5.1). Рядок, що цілком є наявним файлом, — файл без позиції (CI-5.3);
/// інакше перший `:число`, перед яким наявний файл.
pub fn split_position(line: &str, exists: impl Fn(&str) -> bool) -> (String, Option<Position>) {
    if exists(line) {
        return (line.to_string(), None);
    }
    // Число з початку тексту і решта після нього; за числом — кінець чи `:`.
    fn number(text: &str) -> Option<(u32, &str)> {
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        let (digits, rest) = text.split_at_checked(digits)?;
        let end_ok = !digits.is_empty() && (rest.is_empty() || rest.starts_with(':'));
        end_ok.then(|| digits.parse().ok().map(|n| (n, rest))).flatten()
    }
    for (at, _) in line.match_indices(':') {
        let Some((name, rest)) = line.split_at_checked(at) else { continue };
        let rest = rest.strip_prefix(':').unwrap_or(rest);
        let Some((row, rest)) = number(rest).filter(|_| !name.is_empty() && exists(name)) else {
            continue;
        };
        let mut rest = rest.strip_prefix(':').unwrap_or("");
        let mut column = None;
        if let Some((col, after)) = number(rest) {
            column = Some(col);
            rest = after.strip_prefix(':').unwrap_or("");
        }
        return (
            name.to_string(),
            Some(Position {
                line: row,
                column,
                text: rest.to_string(),
            }),
        );
    }
    (line.to_string(), None)
}

