//! Кольори трьох палітр за назвою (`doc/Palettes.md`): Radix Colors і дві
//! 16-кольорові палітри термінала — GNOME Terminal і IBM VGA.
//!
//! Назва — `палітра.колір[.крок][ / відсоток непрозорості]`:
//! `radix.blueDark.6`, `gnome.brightcyan`, `vga.blue / 50`. Палітра завжди
//! явна.

use gpui::Hsla;

/// Назви 16 кольорів ANSI в порядку ANSI — як у скінах MC.
pub const ANSI_NAMES: [&str; 16] = [
    "black",
    "red",
    "green",
    "brown",
    "blue",
    "magenta",
    "cyan",
    "lightgray",
    "gray",
    "brightred",
    "brightgreen",
    "yellow",
    "brightblue",
    "brightmagenta",
    "brightcyan",
    "white",
];

/// Палітра GNOME Terminal: 16 кольорів ANSI, потім текст і тло термінала за
/// замовчуванням (`default_fg`, `default_bg`). Значення зняті піксель у піксель
/// зі знімка `doc/gnome-terminal-colors.png` (`script/terminal-colors.sh`),
/// світлий профіль — чорне по білому.
pub const GNOME: [u32; 18] = [
    0x171421, 0xC01C28, 0x26A269, 0xA2734C, 0x12488B, 0xA347BA, 0x2AA1B3, 0xD0CFCC, //
    0x5E5C64, 0xF66151, 0x33DA7A, 0xE9AD0C, 0x2A7BDE, 0xC061CB, 0x33C7DE, 0xFFFFFF, //
    0x171421, 0xFFFFFF,
];

/// Палітра IBM VGA — як MC виглядав у DOS: текстовий режим, світло-сіре по
/// чорному.
pub const VGA: [u32; 18] = [
    0x000000, 0x800000, 0x008000, 0x808000, 0x000080, 0x800080, 0x008080, 0xC0C0C0, //
    0x808080, 0xFF0000, 0x00FF00, 0xFFFF00, 0x0000FF, 0xFF00FF, 0x00FFFF, 0xFFFFFF, //
    0xC0C0C0, 0x000000,
];

/// Колір палітри термінала за назвою: 16 ANSI, `default_fg`, `default_bg`.
fn ansi(table: &[u32; 18], name: &str) -> Option<u32> {
    match name {
        "default_fg" => Some(table[16]),
        "default_bg" => Some(table[17]),
        _ => ANSI_NAMES.iter().position(|n| *n == name).map(|i| table[i]),
    }
}

/// `0xRRGGBB` за назвою без непрозорості: `radix.blue.6`, `gnome.cyan`.
pub fn rgb_of(name: &str) -> Result<u32, String> {
    let (palette, rest) = name.split_once('.').ok_or(format!("expected 'palette.color', got '{name}'"))?;
    match palette {
        "radix" => {
            let (scale, step) = rest.split_once('.').ok_or(format!("radix needs a step: 'radix.{rest}.1…12'"))?;
            let steps = crate::radix::scale(scale).ok_or(format!("'{scale}' is not a Radix Colors scale"))?;
            let step: usize = step.parse().ok().filter(|s| (1..=12).contains(s)).ok_or(format!("step must be 1–12 in '{name}'"))?;
            Ok(steps[step - 1])
        }
        "gnome" | "vga" => {
            let table = if palette == "gnome" { &GNOME } else { &VGA };
            ansi(table, rest).ok_or(format!("'{rest}' is not a color of the {palette} palette"))
        }
        _ => Err(format!("unknown palette '{palette}' (radix, gnome, vga)")),
    }
}

/// Колір за назвою, з непрозорістю: `radix.cyanDark.11 / 25`.
pub fn color(text: &str) -> Result<Hsla, String> {
    let (name, alpha) = match text.split_once('/') {
        Some((name, alpha)) => {
            // 0…100, як крок шкали поруч: 250, від'ємне чи NaN — помилка, а не
            // повна непрозорість чи невидимість (codeReview260929 WGF #99).
            let alpha: f32 = alpha
                .trim()
                .parse()
                .ok()
                .filter(|a: &f32| (0.0..=100.0).contains(a))
                .ok_or(format!("opacity must be 0–100 in '{text}'"))?;
            (name.trim(), alpha / 100.)
        }
        None => (text.trim(), 1.),
    };
    let color: Hsla = gpui::rgb(rgb_of(name)?).into();
    Ok(color.opacity(alpha))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn назви_трьох_палітр() {
        assert_eq!(rgb_of("radix.blueDark.6"), Ok(0x104D87));
        assert_eq!(rgb_of("radix.slate.12"), Ok(0x1C2024));
        assert_eq!(rgb_of("gnome.blue"), Ok(0x12488B));
        assert_eq!(rgb_of("vga.blue"), Ok(0x000080));
        assert_eq!(rgb_of("gnome.default_bg"), Ok(0xFFFFFF));
        assert_eq!(color("radix.cyanDark.11 / 25").map(|c| c.a), Ok(0.25));
        assert!(color("radix.blue.11 / 250").is_err());
        assert!(color("radix.blue.11 / -5").is_err());
        assert!(color("radix.blue.11 / NaN").is_err());
    }

    #[test]
    fn помилки_назв() {
        for bad in ["blue", "radix.blue", "radix.blue.13", "radix.nope.3", "gnome.nope", "xterm.blue", "gnome.blue.3"] {
            assert!(rgb_of(bad).is_err(), "{bad}");
        }
    }
}
