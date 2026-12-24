//! Метрики моноширинного тексту, ширина символів і обрізання (§4 специфікації).
//!
//! Єдине джерело правди про те, скільки знакомісць займає рядок і скільки
//! пікселів займає знакомісце. Усе, що вирівнює колонки, рахує через цей модуль.

pub mod column;
/// Текст людини — з `mc_textfile::usertext`, де його бачить і Opsbox (SPEC §44).
pub use mc_textfile::usertext;
pub mod sgr;
pub mod raster;

use gpui::{App, Font, FontFeatures, FontStyle, FontWeight, Pixels, SharedString, px};

/// Метрики шрифту панелей (I-4.2). Перераховуються при зміні шрифту або кегля.
#[derive(Clone, Debug)]
pub struct TextMetrics {
    pub font: Font,
    pub font_size: Pixels,
    /// Ширина одного знакомісця.
    pub cell_width: Pixels,
    /// Advance шрифта при `font_size`. Кегль підібраний так, що це рівно
    /// `cell_width`: і текст GPUI, і редактор Zed лягають у сітку.
    pub advance: Pixels,
    pub line_height: Pixels,
    /// Товщина штриха рамки. Береться від кегля, як товщина гліфа
    /// псевдографіки: інакше при більшому шрифті рамка лишається волосяною.
    /// Квантована до цілих **пристроєвих** пікселів — інакше при масштабі
    /// екрана 1.25 двійка перетворюється на 2.5 і лінія розмазується.
    pub line_thickness: Pixels,
    /// Скільки пристроєвих пікселів у логічному. Потрібен, щоб класти лінії
    /// на цілі пікселі.
    pub scale: f32,
    /// Шрифт людини не моноширинний і замінений (I-4.4): попередження для
    /// людини, а не лише в журнал (R-109).
    pub warning: Option<String>,
    /// З чого метрики збудовано: шрифт людини, шрифт за замовчуванням, кегль —
    /// щоб перебудувати їх під інший масштаб (`with_scale`).
    requested: (SharedString, SharedString, Pixels),
}

impl TextMetrics {
    /// `default_family` — шрифт за замовчуванням ZMC, на який відкочується
    /// немоноширинний шрифт людини (I-4.4); не моноширинний і він — вбудований
    /// `Zed Plex Mono`.
    pub fn new(family: impl Into<SharedString>, default_family: impl Into<SharedString>, font_size: Pixels, scale: f32, cx: &App) -> Self {
        let (family, default_family) = (family.into(), default_family.into());
        let requested = (family.clone(), default_family.clone(), font_size);
        // I-4.3: лігатури вимкнені — вони міняють advance і ламають колонки.
        let font = Font {
            family,
            features: FontFeatures::disable_ligatures(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };
        let text_system = cx.text_system();
        let mut font_id = text_system.resolve_font(&font);
        let scale = if scale > 0. { scale } else { 1. };

        // I-4.4: перевірка моноширинності — advance кількох гліфів має збігатися.
        let check_mono = |fid| -> bool {
            let probes = ['M', 'i', '0', '|'];
            let widths: Vec<f32> = probes.iter().filter_map(|&ch| {
                text_system.advance(fid, font_size, ch).ok().map(|s| s.width.to_f64() as f32)
            }).collect();
            if widths.len() < 2 { return true; }
            let (min, max) = widths.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &w| (lo.min(w), hi.max(w)));
            (max - min) <= 1.0
        };
        let mut warning = None;
        let font = if !check_mono(font_id) {
            let with_family = |family: SharedString| Font { family, ..font.clone() };
            let mut fallback = with_family(default_family);
            font_id = text_system.resolve_font(&fallback);
            if !check_mono(font_id) {
                fallback = with_family("Zed Plex Mono".into());
                font_id = text_system.resolve_font(&fallback);
            }
            warning = Some(format!("font \"{}\" is not monospaced; using \"{}\"", font.family, fallback.family));
            fallback
        } else {
            font
        };

        // Як у VTE (gnome-terminal) з хинтингом: знакомісце — advance шрифта,
        // округлений до найближчого пристроєвого пікселя (11,46 → 11), рядок —
        // ascent і descent, кожне округлене вгору. Тоді сітка ZMC і
        // gnome-terminal з тим самим шрифтом однакові за будь-якого dpi.
        let device_ceil = |value: Pixels| px((value.to_f64() as f32 * scale).ceil() / scale);
        let advance = text_system
            .em_advance(font_id, font_size)
            .unwrap_or(font_size * 0.6);
        let cell_width = px(((advance.to_f64() as f32 * scale).round()).max(1.) / scale);
        let ascent = text_system.ascent(font_id, font_size).abs();
        let descent = text_system.descent(font_id, font_size).abs();
        // Звичайний текст GPUI кладе гліфи з природним advance, а клітинки
        // тексту в нас — рівно в знакомісцях: якщо advance ширший за
        // знакомісце, кінець рядка обрізається. Кегль масштабується так, щоб
        // advance став рівно знакомісцем (гліфи на кілька відсотків менші,
        // як у редакторі — DR-049); висота рядка — від заданого кегля.
        let font_size = font_size * (cell_width / advance);
        // Гліфи цього зменшеного кегля FreeType растеризує в природному
        // розмірі, по центру знакомісця, — як VTE (DR-062).
        raster::set_grid(
            font_size.to_f64() as f32 * scale,
            (advance / cell_width) as f32,
            cell_width.to_f64() as f32 * scale,
        );
        let advance = cell_width;
        // Штрих гліфа псевдографіки — близько 1/8 кегля. Точніше сказати
        // нічого: `typographic_bounds` на Linux повертає габарит шрифта, а не
        // гліфа, тож справжню смугу штриха в комірці спитати нема в кого.
        let thickness_device = ((font_size.to_f64() as f32 * scale) / 8.).round().max(1.);
        Self {
            font,
            font_size,
            advance,
            cell_width,
            // Цілими пристроєвими пікселями: GPUI кладе рядок тексту на цілі
            // пікселі, і дробова висота рядка розійшлася б з нашою арифметикою
            // рядків (позиції діалогів, сітка екрана) на пів рядка до низу.
            line_height: device_ceil(ascent) + device_ceil(descent),
            line_thickness: px(thickness_device / scale),
            scale,
            warning,
            requested,
        }
    }

    /// Ті самі метрики під інший масштаб екрана: знакомісце, рядок і штрих
    /// квантуються до пристроєвих пікселів, тож новий масштаб — нові метрики.
    pub fn with_scale(&self, scale: f32, cx: &App) -> Self {
        let (family, default_family, font_size) = self.requested.clone();
        Self::new(family, default_family, font_size, scale, cx)
    }

    /// Кладе координату на цілий пристроєвий піксель: інакше лінія завтовшки
    /// в піксель розмазується на два напівпрозорих.
    pub fn snap(&self, value: Pixels) -> Pixels {
        px((value.to_f64() as f32 * self.scale).round() / self.scale)
    }

    /// Скільки знакомісць влізе в задану ширину.
    pub fn columns_in(&self, width: Pixels) -> usize {
        if self.cell_width <= px(0.) {
            return 0;
        }
        (width / self.cell_width).floor() as usize
    }

    /// Ширина заданої кількості знакомісць у пікселях.
    pub fn width_of(&self, columns: usize) -> Pixels {
        self.cell_width * columns as f32
    }
}


/// Ширина рядка в знакомісцях (I-4.5): широкі символи — 2, комбінуючі — 0.
pub fn display_width(s: &str) -> usize {
    column::display_width(s)
}

/// Перші `columns` знакомісць рядка, без позначки обрізання і не розриваючи
/// широкий символ — коли поверх решти малюється інше (`[*][X]` редактора).
pub fn cut_right(s: &str, columns: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let w = char_width(ch);
        if used + w > columns {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

/// Обрізає рядок справа до `columns` знакомісць, не розриваючи широкий символ
/// (I-4.6). Обрізаний рядок закінчується `~`, як у MC.
pub fn truncate_right(s: &str, columns: usize) -> String {
    if display_width(s) <= columns {
        return s.to_string();
    }
    if columns == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let w = char_width(ch);
        if used + w > columns.saturating_sub(1) {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('~');
    out
}

/// Обрізає рядок зліва (для шляхів у заголовку панелі, F-1.10).
pub fn truncate_left(s: &str, columns: usize) -> String {
    if display_width(s) <= columns {
        return s.to_string();
    }
    if columns == 0 {
        return String::new();
    }
    let mut tail: Vec<char> = Vec::new();
    let mut used = 0usize;
    for ch in s.chars().rev() {
        let w = char_width(ch);
        if used + w > columns.saturating_sub(1) {
            break;
        }
        tail.push(ch);
        used += w;
    }
    let mut out = String::from("~");
    out.extend(tail.into_iter().rev());
    out
}

/// Обрізає посередині (`str_trunc` MC): `mc_textfile::column`.
pub fn truncate_middle(s: &str, columns: usize) -> String {
    column::truncate_middle(s, columns)
}

/// Обрізає зліва з трьома крапками на початку (`str_term_trim`,
/// `lib/strutil/strutilutf8.c:758`) — так MC ріже шлях у рамці панелі.
pub fn trim_left(s: &str, columns: usize) -> String {
    let total = display_width(s);
    if total <= columns {
        return s.to_string();
    }
    if columns <= 3 {
        return ".".repeat(columns);
    }
    let skip = total - columns + 3;
    let mut chars = s.chars();
    let mut skipped = 0usize;
    while skipped < skip {
        let Some(ch) = chars.next() else { break };
        skipped += char_width(ch);
    }
    format!("...{}", chars.as_str())
}

/// Доповнює рядок пробілами справа до заданої ширини.
pub fn pad_right(s: &str, columns: usize) -> String {
    let w = display_width(s);
    let mut out = s.to_string();
    if w < columns {
        out.extend(std::iter::repeat_n(' ', columns - w));
    }
    out
}

/// Доповнює рядок пробілами зліва (для чисел).
pub fn pad_left(s: &str, columns: usize) -> String {
    let w = display_width(s);
    if w >= columns {
        return s.to_string();
    }
    let mut out: String = std::iter::repeat_n(' ', columns - w).collect();
    out.push_str(s);
    out
}

/// Прибирає позначку гарячої літери MC (`&`) з підпису. `&&` — сам амперсанд.
///
/// Підписи зберігаються дослівно як у MC (`N_("&Copy")`), щоб їх можна було
/// звіряти з сирцями; підсвічування літери — окремий крок.
/// Підпис, розрізаний на частини навколо гарячої літери (`hotkey_new` MC):
/// до неї, сама літера, після неї. Без `&` уся мітка — перша частина.
/// У `&Cancel` гарячої літери нема: клавіша Cancel — Esc, а `Alt-c` у полі
/// вводу — копіювання (DR-517); підпис у сирцях лишається дослівно як у MC.
pub fn split_hotkey(label: &str) -> (String, Option<String>, String) {
    if label == "&Cancel" {
        return (strip_hotkey(label), None, String::new());
    }
    let mut start = String::new();
    let mut chars = label.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
                start.push('&');
                continue;
            }
            if let Some(hot) = chars.next() {
                let end: String = chars.collect();
                return (start, Some(hot.to_string()), strip_hotkey(&end));
            }
        } else {
            start.push(ch);
        }
    }
    (start, None, String::new())
}

pub fn strip_hotkey(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut rest = label.chars();
    while let Some(ch) = rest.next() {
        if ch != '&' {
            out.push(ch);
        } else if rest.as_str().starts_with('&') {
            rest.next();
            out.push('&');
        }
    }
    out
}

/// Одна ширина знака на весь ZMC (B-125): `mc_textfile::column`.
pub fn char_width(ch: char) -> usize {
    column::char_width(ch)
}

/// Кольоровий шрифт емодзі (B-062). Без нього cosmic-text бере 😀 і ❤ з
/// DejaVu Sans чи Symbola, які в його черзі стоять раніше.
pub const EMOJI_FONT: &str = "Noto Color Emoji";

/// Чи малюється графема як емодзі, а не текстом — як у gnome-terminal:
/// знак із емодзі-презентацією (у блоках символів і піктограм такі знаки
/// широкі, W за East Asian Width) або будь-який знак із селектором U+FE0F.
/// Текстові знаки на кшталт ™, ▶ чи ❤ без селектора лишаються текстом.
pub fn is_emoji(grapheme: &str) -> bool {
    let Some(first) = grapheme.chars().next() else {
        return false;
    };
    let pictographic = matches!(first as u32, 0x2300..=0x2BFF | 0x1F000..=0x1FAFF);
    grapheme.contains('\u{FE0F}') || pictographic && char_width(first) == 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn емодзі_відрізняються_від_текстових_знаків() {
        for emoji in ["😀", "🎉", "✅", "👍", "❤\u{FE0F}", "👍🏽"] {
            assert!(is_emoji(emoji), "{emoji}");
        }
        for text in ["a", "™", "▶", "❤", "中", "─", ""] {
            assert!(!is_emoji(text), "{text}");
        }
    }

    #[test]
    fn широкі_символи_рахуються_як_два() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("日本"), 4);
    }

    #[test]
    fn обрізання_не_розриває_широкий_символ() {
        // 日 займає 2; у 3 знакомісця влазить "日" + "~".
        assert_eq!(truncate_right("日本語", 3), "日~");
        assert_eq!(display_width(&truncate_right("日本語", 3)), 3);
    }

    #[test]
    fn позначка_гарячої_літери_прибирається() {
        assert_eq!(strip_hotkey("&Copy"), "Copy");
        assert_eq!(strip_hotkey("e&xecute/search by owner"), "execute/search by owner");
        assert_eq!(strip_hotkey("Rock && Roll"), "Rock & Roll");
    }

    #[test]
    fn шлях_обрізається_зліва() {
        assert_eq!(truncate_left("/home/user/docs", 8), "~er/docs");
    }

    #[test]
    fn обрізання_посередині_як_str_trunc() {
        assert_eq!(truncate_middle("short", 12), "short");
        // 12 колонок: 6 з початку, `~`, 5 з кінця.
        assert_eq!(truncate_middle("very_long_file_name.tar.gz", 12), "very_l~ar.gz");
        assert_eq!(display_width(&truncate_middle("very_long_file_name.tar.gz", 12)), 12);
        assert_eq!(display_width(&truncate_middle("日本語日本語日本語", 7)), 7);
    }

    #[test]
    fn обрізання_зліва_крапками_як_str_term_trim() {
        assert_eq!(trim_left("/home/user/docs", 20), "/home/user/docs");
        assert_eq!(trim_left("/home/user/docs", 10), "...er/docs");
        assert_eq!(trim_left("/home/user/docs", 2), "..");
    }
}
