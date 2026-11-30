//! Логічні рядки з SGR (TM-6.3): журнал Runs і файл виводу пишуться з
//! клітинок емулятора; разом — ознаки для фільтра рамок (SH-9.3).

use crate::emulator::{Cell, Color, Style};

/// Рядок для журналу: текст із SGR, текст без нього і частка непробільних
/// знаків на кольоровому тлі.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScreenLine {
    pub sgr: Vec<u8>,
    pub text: String,
    pub on_background: usize,
    pub visible: usize,
}

/// Вигляд знака в журналі: кольори знака й тла і прапорці, які пише SGR.
#[derive(Clone, Copy, Default, PartialEq)]
struct LogStyle {
    fg: Color,
    bg: Color,
    flags: u16,
}

const SHOWN: [(u16, &str); 7] = [
    (Style::BOLD, "1"),
    (Style::DIM, "2"),
    (Style::ITALIC, "3"),
    (Style::UNDERLINE, "4"),
    (Style::INVERSE, "7"),
    (Style::HIDDEN, "8"),
    (Style::STRIKEOUT, "9"),
];

impl LogStyle {
    fn of(style: &Style) -> Self {
        let mask = SHOWN.iter().fold(0, |mask, (flag, _)| mask | flag);
        Self { fg: style.fg, bg: style.bg, flags: style.flags & mask }
    }

    /// Тло не за замовчуванням (фільтр рамок).
    fn has_background(&self) -> bool {
        self.bg != Color::Default || self.flags & Style::INVERSE != 0
    }

    fn write(&self, out: &mut Vec<u8>) {
        let mut codes = vec!["0".to_string()];
        for (flag, code) in SHOWN {
            if self.flags & flag != 0 {
                codes.push(code.into());
            }
        }
        if let Some(code) = color_code(self.fg, false) {
            codes.push(code);
        }
        if let Some(code) = color_code(self.bg, true) {
            codes.push(code);
        }
        out.extend_from_slice(format!("\x1b[{}m", codes.join(";")).as_bytes());
    }
}

/// SGR кольору: 16 іменованих, 256 і truecolor; типовий — без коду.
fn color_code(color: Color, background: bool) -> Option<String> {
    let base = if background { 40 } else { 30 };
    Some(match color {
        Color::Default => return None,
        Color::Named(index @ 0..8) => format!("{}", base + index as usize),
        Color::Named(index) => format!("{}", base + 60 + (index as usize).saturating_sub(8)),
        Color::Indexed(index) => format!("{};5;{index}", base + 8),
        Color::Rgb(rgb) => format!("{};2;{};{};{}", base + 8, rgb.r, rgb.g, rgb.b),
    })
}

/// Логічний рядок клітинками — у рядок журналу. Пробіли типового вигляду в
/// кінці — геть.
pub fn render(cells: &[Cell]) -> ScreenLine {
    let mut end = cells.len();
    while end > 0 && {
        let cell = &cells[end - 1];
        cell.c == ' ' && LogStyle::of(&cell.style) == LogStyle::default()
    } {
        end -= 1;
    }
    let mut current = ScreenLine::default();
    let mut style = LogStyle::default();
    let mut buf = [0u8; 4];
    for cell in &cells[..end] {
        if cell.chars() == 0 {
            continue;
        }
        let cell_style = LogStyle::of(&cell.style);
        if cell_style != style {
            cell_style.write(&mut current.sgr);
            style = cell_style;
        }
        for c in std::iter::once(&cell.c).chain(cell.extra.iter()) {
            current.sgr.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            current.text.push(*c);
        }
        if cell.c != ' ' {
            current.visible += 1;
            if cell_style.has_background() {
                current.on_background += 1;
            }
        }
    }
    if style != LogStyle::default() {
        current.sgr.extend_from_slice(b"\x1b[0m");
    }
    current
}
