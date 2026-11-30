//! Кольори й атрибути SGR у рядку тексту (SPEC §37 SH-12.1): вивід
//! Runs лежить рядками з SGR; один розбір — для Main log, полотна й переглядача.

/// Колір: за замовчуванням, 16 іменованих, 256 індексованих чи RGB. Іменовані й
/// індексовані підставляє тема.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    #[default]
    Default,
    Named(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

pub const BOLD: u16 = 1 << 0;
pub const DIM: u16 = 1 << 1;
pub const ITALIC: u16 = 1 << 2;
pub const INVERSE: u16 = 1 << 3;
pub const HIDDEN: u16 = 1 << 4;
pub const STRIKE: u16 = 1 << 5;
pub const UNDERLINE: u16 = 1 << 6;
pub const DOUBLE_UNDERLINE: u16 = 1 << 7;
pub const UNDERCURL: u16 = 1 << 8;
pub const DOTTED_UNDERLINE: u16 = 1 << 9;
pub const DASHED_UNDERLINE: u16 = 1 << 10;
/// Будь-яке підкреслення.
pub const ANY_UNDERLINE: u16 = UNDERLINE | DOUBLE_UNDERLINE | UNDERCURL | DOTTED_UNDERLINE | DASHED_UNDERLINE;

/// Вигляд знака.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub underline_color: Color,
    pub flags: u16,
}

/// Рядок → відрізки однакового вигляду; керуюче, крім SGR, пропускається.
pub fn parse(line: &[u8]) -> Vec<(String, Style)> {
    let mut spans: Vec<(String, Style)> = Vec::new();
    let mut style = Style::default();
    let mut text = Vec::new();
    let flush = |text: &mut Vec<u8>, style: Style, spans: &mut Vec<(String, Style)>| {
        if text.is_empty() {
            return;
        }
        let piece = String::from_utf8_lossy(text).into_owned();
        text.clear();
        match spans.last_mut() {
            Some((last, last_style)) if *last_style == style => last.push_str(&piece),
            _ => spans.push((piece, style)),
        }
    };
    let mut i = 0;
    while i < line.len() {
        let b = line[i];
        if b == 0x1b && line.get(i + 1) == Some(&b'[') {
            let mut j = i + 2;
            while j < line.len() && !(0x40..=0x7e).contains(&line[j]) {
                j += 1;
            }
            if line.get(j) == Some(&b'm') {
                flush(&mut text, style, &mut spans);
                apply(&mut style, &line[i + 2..j]);
            }
            i = j + 1;
            continue;
        }
        if b < 0x20 && b != b'\t' {
            i += 1;
            continue;
        }
        text.push(b);
        i += 1;
    }
    flush(&mut text, style, &mut spans);
    spans
}

/// Рядок без SGR.
pub fn strip(line: &[u8]) -> String {
    parse(line).into_iter().map(|(text, _)| text).collect()
}

/// Параметри SGR (`1;31`, `38;5;208`, `38:2::1:2:3`, `4:3`).
fn apply(style: &mut Style, params: &[u8]) {
    let text = String::from_utf8_lossy(params);
    // Двокрапка ділить підпараметри: `4:3` — хвилясте підкреслення.
    let groups: Vec<Vec<u16>> = if text.is_empty() {
        vec![vec![0]]
    } else {
        text.split(';').map(|group| group.split(':').map(|n| n.parse().unwrap_or(0)).collect()).collect()
    };
    let mut index = 0;
    while index < groups.len() {
        let group = &groups[index];
        let code = group[0];
        match code {
            0 => *style = Style::default(),
            1 => style.flags |= BOLD,
            2 => style.flags |= DIM,
            3 => style.flags |= ITALIC,
            4 => {
                style.flags &= !ANY_UNDERLINE;
                style.flags |= match group.get(1) {
                    Some(0) => 0,
                    Some(2) => DOUBLE_UNDERLINE,
                    Some(3) => UNDERCURL,
                    Some(4) => DOTTED_UNDERLINE,
                    Some(5) => DASHED_UNDERLINE,
                    _ => UNDERLINE,
                };
            }
            7 => style.flags |= INVERSE,
            8 => style.flags |= HIDDEN,
            9 => style.flags |= STRIKE,
            21 => style.flags = (style.flags & !ANY_UNDERLINE) | DOUBLE_UNDERLINE,
            22 => style.flags &= !(BOLD | DIM),
            23 => style.flags &= !ITALIC,
            24 => style.flags &= !ANY_UNDERLINE,
            27 => style.flags &= !INVERSE,
            28 => style.flags &= !HIDDEN,
            29 => style.flags &= !STRIKE,
            30..=37 => style.fg = Color::Named((code - 30) as u8),
            39 => style.fg = Color::Default,
            40..=47 => style.bg = Color::Named((code - 40) as u8),
            49 => style.bg = Color::Default,
            59 => style.underline_color = Color::Default,
            90..=97 => style.fg = Color::Named((code - 90 + 8) as u8),
            100..=107 => style.bg = Color::Named((code - 100 + 8) as u8),
            38 | 48 | 58 => {
                // Розширений колір: `38;5;N`, `38;2;R;G;B` або через двокрапку.
                let (color, used) = if group.len() > 1 {
                    (extended(&group[1..]), 0)
                } else {
                    let rest: Vec<u16> = groups[index + 1..].iter().map(|g| g[0]).collect();
                    let color = extended(&rest);
                    let used = match rest.first() {
                        Some(5) => 2,
                        Some(2) => 4,
                        _ => 0,
                    };
                    (color, used)
                };
                if let Some(color) = color {
                    match code {
                        38 => style.fg = color,
                        48 => style.bg = color,
                        _ => style.underline_color = color,
                    }
                }
                index += used;
            }
            _ => {}
        }
        index += 1;
    }
}

fn extended(params: &[u16]) -> Option<Color> {
    match params.first()? {
        5 => Some(Color::Indexed(*params.get(1)? as u8)),
        2 => {
            // `38:2::R:G:B` має порожній ідентифікатор простору кольорів.
            let rgb: Vec<u16> = if params.len() >= 5 { params[2..5].to_vec() } else { params.get(1..4)?.to_vec() };
            Some(Color::Rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn кольори_й_атрибути() {
        let spans = parse(b"a\x1b[1;31mb\x1b[0mc\x1b[38;5;208md\x1b[48;2;1;2;3me");
        assert_eq!(spans[0], ("a".into(), Style::default()));
        assert_eq!(spans[1].1, Style { fg: Color::Named(1), flags: BOLD, ..Style::default() });
        assert_eq!(spans[2].0, "c");
        assert_eq!(spans[3].1.fg, Color::Indexed(208));
        assert_eq!(spans[4].1.bg, Color::Rgb(1, 2, 3));
    }

    #[test]
    fn підкреслення_через_двокрапку() {
        let spans = parse(b"\x1b[4:3mx\x1b[24my");
        assert_eq!(spans[0].1.flags, UNDERCURL);
        assert_eq!(spans[1].1.flags, 0);
    }

    #[test]
    fn без_sgr() {
        assert_eq!(strip(b"\x1b[32mok\x1b[0m done\x1b[K"), "ok done");
    }
}
