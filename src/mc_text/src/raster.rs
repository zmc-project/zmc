//! Растеризація гліфів через FreeType, як у gnome-terminal (DR-062).
//!
//! GPUI на Linux малює гліфи swash: за контуром, без підтягування висот до
//! пікселів. На звичайних екранах (≈125 DPI) літери виходять нижчі, м'якші й
//! світліші, ніж у gnome-terminal на тому самому шрифті. Тут — FreeType
//! (через font-kit, що вже є в графі GPUI) з легким хинтингом
//! (`FT_LOAD_TARGET_LIGHT`, hintslight fontconfig / GNOME) і сірим
//! згладжуванням; гліфи кегля сітки — у природному розмірі, як у VTE (див.
//! `GRID`). Латка `patches/zed/0002-external-glyph-rasterizer.patch`
//! дає в `gpui_wgpu` гачок, у який це ставиться при старті.
//!
//! Субпіксельне згладжування (B-109) — коли його вмикають налаштування робочого
//! столу (`desktop_lcd`): FreeType малює гліф утричі ширшим із тим самим
//! легким хинтингом, а фільтр LCD і складання трійок у RGB — тут, як
//! `FT_RENDER_MODE_LCD` (режим LCD font-kit бере ширину бітмапа в субпікселях
//! за ширину в пікселях).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use font_kit::canvas::{Canvas, Format, RasterizationOptions};
use font_kit::hinting::HintingOptions;
use font_kit::loaders::freetype::Font;
use gpui_wgpu::ExternalGlyph;
use pathfinder_geometry::rect::RectI;
use pathfinder_geometry::transform2d::Transform2F;
use pathfinder_geometry::vector::{Vector2F, Vector2I};

/// Запас полотна навколо меж font-kit, у пікселях пристрою: хинтинг зсуває
/// краї гліфа щонайбільше на піксель.
const PAD: i32 = 2;

/// Кегль сітки ZMC у пікселях пристрою, у скільки разів природний кегль
/// більший за нього і ширина знакомісця в пікселях пристрою (біти `f32`).
/// Текст GPUI розкладає за природним advance, тому кегль сітки зменшено до
/// рівно знакомісця (`TextMetrics::new`); VTE натомість малює гліфи в
/// природному розмірі й ставить їх у знакомісця. Щоб літери були такі самі,
/// гліфи цього кегля растеризуються в природному розмірі, по центру
/// знакомісця.
static GRID: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];

/// Реєструє кегль сітки (`TextMetrics::new`).
pub(crate) fn set_grid(size: f32, k: f32, cell: f32) {
    for (slot, value) in GRID.iter().zip([size, k, cell]) {
        slot.store(value.to_bits(), Ordering::Relaxed);
    }
}

fn grid() -> Option<(f32, f32, f32)> {
    let [size, k, cell] = GRID.each_ref().map(|slot| f32::from_bits(slot.load(Ordering::Relaxed)));
    (size > 0. && k > 1.).then_some((size, k, cell))
}

thread_local! {
    /// Шрифти FreeType за файлом і номером обличчя. Свої в кожному потоці:
    /// бібліотека FreeType у font-kit — `thread_local`, а `FT_Face` не
    /// можна передавати між потоками.
    static FONTS: RefCell<HashMap<(usize, u32), Option<Font>>> = RefCell::new(HashMap::new());
}

/// Порядок субпікселів екрана: 0 — сіре згладжування, 1 — RGB, 2 — BGR; і
/// фільтр LCD: 0 — без фільтра, 1 — типовий, 2 — легкий.
static LCD: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(1)];

/// Субпіксельне згладжування з налаштувань робочого столу.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lcd {
    /// Порядок субпікселів зліва направо: `true` — BGR.
    pub bgr: bool,
    pub filter: LcdFilter,
}

/// Фільтр LCD (`lcdfilter` fontconfig): ваги сусідніх субпікселів.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LcdFilter {
    None,
    Default,
    Light,
}

impl LcdFilter {
    /// Ваги `FT_LCD_FILTER_*` (сума — 256): від субпікселя за два ліворуч до
    /// двох праворуч.
    fn weights(self) -> [u32; 5] {
        match self {
            LcdFilter::None => [0, 0, 256, 0, 0],
            LcdFilter::Default => [8, 77, 86, 77, 8],
            LcdFilter::Light => [0, 85, 86, 85, 0],
        }
    }
}

/// Ставить растеризатор у GPUI. `ZMC_SWASH=1` — лишити swash (для порівняння).
/// `Some` — субпіксельне згладжування: GPUI має просити субпіксельні гліфи
/// (`TextRenderingMode::Subpixel`).
pub fn install() -> Option<Lcd> {
    if std::env::var_os("ZMC_SWASH").is_some() {
        return None;
    }
    let lcd = desktop_lcd();
    if let Some(lcd) = lcd {
        LCD[0].store(if lcd.bgr { 2 } else { 1 }, Ordering::Relaxed);
        LCD[1].store(lcd.filter as u8, Ordering::Relaxed);
    }
    gpui_wgpu::set_external_glyph_rasterizer(rasterize);
    lcd
}

fn lcd() -> Option<Lcd> {
    let filter = match LCD[1].load(Ordering::Relaxed) {
        0 => LcdFilter::None,
        2 => LcdFilter::Light,
        _ => LcdFilter::Default,
    };
    match LCD[0].load(Ordering::Relaxed) {
        1 => Some(Lcd { bgr: false, filter }),
        2 => Some(Lcd { bgr: true, filter }),
        _ => None,
    }
}

/// Субпіксельне згладжування за налаштуваннями робочого столу, як їх бачить
/// GTK, а з ним gnome-terminal: спершу конфігурація fontconfig (`rgba`,
/// `lcdfilter` — Plasma пише їх туди), далі ресурси X `Xft.rgba` /
/// `Xft.lcdfilter` (Plasma і GNOME на X11), далі GNOME `font-antialiasing` і
/// `font-rgba-order`. Вертикальний порядок (vrgb, vbgr) і вимкнене
/// згладжування — сіре. `ZMC_LCD=rgb|bgr|none` — замість налаштувань.
pub fn desktop_lcd() -> Option<Lcd> {
    if let Some(value) = std::env::var_os("ZMC_LCD") {
        return order(&value.to_string_lossy()).flatten().map(|bgr| Lcd { bgr, filter: LcdFilter::Default });
    }
    let run = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .ok()
    };
    // Три запити — разом: старт не чекає їх по черзі.
    let fc = run("fc-match", &["-v", "monospace"]);
    let xrdb = std::env::var_os("DISPLAY").and_then(|_| run("xrdb", &["-query"]));
    let gnome = run("gsettings", &["get", "org.gnome.desktop.interface", "font-antialiasing"]);
    let gnome_order = run("gsettings", &["get", "org.gnome.desktop.interface", "font-rgba-order"]);
    let output = |child: Option<std::process::Child>| {
        child
            .and_then(|child| child.wait_with_output().ok())
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default()
    };
    let (fc, xrdb, gnome, gnome_order) = (output(fc), output(xrdb), output(gnome), output(gnome_order));
    resolve(&fc, &xrdb, &gnome, &gnome_order)
}

/// `Some(Some(bgr))` — горизонтальний порядок, `Some(None)` — сіре,
/// `None` — не задано.
fn order(value: &str) -> Option<Option<bool>> {
    match value.trim().trim_matches('\'') {
        "rgb" | "1" => Some(Some(false)),
        "bgr" | "2" => Some(Some(true)),
        "vrgb" | "vbgr" | "none" | "3" | "4" | "5" | "grayscale" => Some(None),
        _ => None,
    }
}

fn filter(value: &str) -> Option<LcdFilter> {
    match value.trim() {
        "0" | "lcdnone" => Some(LcdFilter::None),
        "1" | "3" | "lcddefault" | "lcdlegacy" => Some(LcdFilter::Default),
        "2" | "lcdlight" => Some(LcdFilter::Light),
        _ => None,
    }
}

/// Вибір із виводу `fc-match -v`, `xrdb -query` і двох `gsettings get`.
fn resolve(fc: &str, xrdb: &str, gnome: &str, gnome_order: &str) -> Option<Lcd> {
    // `fc-match -v`: `\trgba: 1(i)(w)` — лише якщо задано конфігурацією.
    let fc_value = |key: &str| {
        fc.lines()
            .filter_map(|line| line.trim().strip_prefix(key)?.strip_prefix(':'))
            .map(|rest| rest.trim().split('(').next().unwrap_or("").to_string())
            .next()
    };
    let xrdb_value = |key: &str| {
        xrdb.lines().filter_map(|line| line.strip_prefix(key)?.strip_prefix(':')).map(|v| v.trim().to_string()).next()
    };
    let (rgba, lcdfilter) = match fc_value("rgba").as_deref().and_then(order) {
        Some(rgba) => (rgba, fc_value("lcdfilter").as_deref().and_then(filter)),
        None => match xrdb_value("Xft.rgba").as_deref().and_then(order) {
            Some(rgba) => (rgba, xrdb_value("Xft.lcdfilter").as_deref().and_then(filter)),
            None if gnome.trim() == "'rgba'" => (order(gnome_order).flatten(), None),
            None => (None, None),
        },
    };
    let lcdfilter = lcdfilter.or_else(|| fc_value("lcdfilter").as_deref().and_then(filter));
    rgba.map(|bgr| Lcd { bgr, filter: lcdfilter.unwrap_or(LcdFilter::Default) })
}

/// Гліф `glyph_id` розміром `pixel_size` пікселів пристрою, зсунутий праворуч
/// на `offset_x` (субпіксельна позиція). `None` — FreeType не впорався, GPUI
/// малює swash.
fn rasterize(font_data: &[u8], face_index: u32, glyph_id: u32, pixel_size: f32, offset_x: f32, subpixel: bool) -> Option<ExternalGlyph> {
    // Дані шрифту живуть, поки шрифт завантажено в GPUI, — адреса стала.
    let key = (font_data.as_ptr() as usize, face_index);
    FONTS.with(|fonts| {
        let mut fonts = fonts.borrow_mut();
        let font = fonts
            .entry(key)
            .or_insert_with(|| Font::from_bytes(Arc::new(font_data.to_vec()), face_index).ok())
            .as_ref()?;
        // Кегль сітки — у природному розмірі, по центру знакомісця.
        let (pixel_size, offset_x) = match grid() {
            Some((size, k, cell)) if (pixel_size - size).abs() < 0.01 => {
                (pixel_size * k, offset_x - cell * (k - 1.) / 2.)
            }
            _ => (pixel_size, offset_x),
        };
        let hinting = HintingOptions::Vertical(pixel_size);
        let raster = RasterizationOptions::GrayscaleAa;
        if subpixel && let Some(lcd) = lcd() {
            return rasterize_lcd(font, glyph_id, pixel_size, offset_x, lcd);
        }
        let shift = Transform2F::from_translation(Vector2F::new(offset_x, 0.));
        // Межі font-kit — за контуром без хинтингу, а малює FreeType з
        // хинтингом: при дробовому масштабі край на базовій лінії (низ `L`,
        // загин `t`) зсувається на піксель і випадав за полотно. Тому
        // полотно — із запасом, а гліф — обрізаний до того, що намальовано.
        let bounds = font
            .raster_bounds(glyph_id, pixel_size, shift, hinting, raster)
            .ok()?;
        let empty = empty_glyph();
        if bounds.width() <= 0 || bounds.height() <= 0 {
            // Пробіл і подібне — порожній гліф.
            return Some(empty);
        }
        let pad = Vector2I::splat(PAD);
        let area = RectI::new(bounds.origin() - pad, bounds.size() + pad * 2);
        let mut canvas = Canvas::new(area.size(), Format::A8);
        let place = Transform2F::from_translation(-area.origin().to_f32()) * shift;
        font.rasterize_glyph(&mut canvas, glyph_id, pixel_size, place, hinting, raster)
            .ok()?;
        let (width, height) = (area.width() as usize, area.height() as usize);
        let rows: Vec<&[u8]> = canvas.pixels.chunks(canvas.stride).take(height).map(|row| &row[..width]).collect();
        let inked = |row: &&[u8]| row.iter().any(|&c| c != 0);
        let (Some(first), Some(last)) = (rows.iter().position(inked), rows.iter().rposition(inked)) else {
            return Some(empty);
        };
        let column_inked = |x: usize| rows[first..=last].iter().any(|row| row[x] != 0);
        let left = (0..width).find(|&x| column_inked(x))?;
        let right = (0..width).rfind(|&x| column_inked(x))?;
        let mut data = Vec::with_capacity((right - left + 1) * (last - first + 1));
        for row in &rows[first..=last] {
            data.extend_from_slice(&row[left..=right]);
        }
        Some(ExternalGlyph {
            left: area.origin_x() + left as i32,
            top: -(area.origin_y() + first as i32),
            width: (right - left + 1) as u32,
            height: (last - first + 1) as u32,
            data,
            subpixel: false,
        })
    })
}

fn empty_glyph() -> ExternalGlyph {
    ExternalGlyph {
        left: 0,
        top: 0,
        width: 0,
        height: 0,
        data: Vec::new(),
        subpixel: false,
    }
}

/// Субпіксельний гліф: FreeType малює його втричі ширшим із тим самим легким
/// хинтингом (хинтинг лише вертикальний — розтяг по горизонталі його не
/// ламає), фільтр LCD розмиває субпікселі по сусідах, трійки стають RGB.
fn rasterize_lcd(font: &Font, glyph_id: u32, pixel_size: f32, offset_x: f32, lcd: Lcd) -> Option<ExternalGlyph> {
    let hinting = HintingOptions::Vertical(pixel_size);
    let raster = RasterizationOptions::GrayscaleAa;
    let place = Transform2F::from_scale(Vector2F::new(3., 1.)) * Transform2F::from_translation(Vector2F::new(offset_x, 0.));
    let bounds = font.raster_bounds(glyph_id, pixel_size, place, hinting, raster).ok()?;
    if bounds.width() <= 0 || bounds.height() <= 0 {
        return Some(empty_glyph());
    }
    // Полотно — цілими пікселями (трійками субпікселів), із запасом на
    // хинтинг і на два субпікселі фільтра з кожного боку.
    let left_px = (bounds.origin_x() - PAD * 3 - 3).div_euclid(3);
    let right_px = (bounds.origin_x() + bounds.width() + PAD * 3 + 3 + 2).div_euclid(3);
    let area = RectI::new(
        Vector2I::new(left_px * 3, bounds.origin_y() - PAD),
        Vector2I::new((right_px - left_px) * 3, bounds.height() + PAD * 2),
    );
    let mut canvas = Canvas::new(area.size(), Format::A8);
    let shifted = Transform2F::from_translation(-area.origin().to_f32()) * place;
    font.rasterize_glyph(&mut canvas, glyph_id, pixel_size, shifted, hinting, raster).ok()?;
    let (sub_width, height) = (area.width() as usize, area.height() as usize);
    let width = sub_width / 3;
    let weights = lcd.filter.weights();
    let mut pixels = vec![[0u8; 3]; width * height];
    for y in 0..height {
        let row = &canvas.pixels[y * canvas.stride..y * canvas.stride + sub_width];
        for x in 0..width {
            let mut rgb = [0u8; 3];
            for (channel, value) in rgb.iter_mut().enumerate() {
                let at = (x * 3 + channel) as isize;
                let sum: u32 = (0..5)
                    .filter_map(|k| row.get(usize::try_from(at + k as isize - 2).ok()?).map(|&c| u32::from(c) * weights[k]))
                    .sum();
                *value = (sum / 256).min(255) as u8;
            }
            if lcd.bgr {
                rgb.reverse();
            }
            pixels[y * width + x] = rgb;
        }
    }
    let inked = |y: usize| pixels[y * width..(y + 1) * width].iter().any(|p| *p != [0; 3]);
    let (Some(first), Some(last)) = ((0..height).find(|&y| inked(y)), (0..height).rfind(|&y| inked(y))) else {
        return Some(empty_glyph());
    };
    let column_inked = |x: usize| (first..=last).any(|y| pixels[y * width + x] != [0; 3]);
    let left = (0..width).find(|&x| column_inked(x))?;
    let right = (0..width).rfind(|&x| column_inked(x))?;
    let mut data = Vec::with_capacity((right - left + 1) * (last - first + 1) * 4);
    for y in first..=last {
        for [r, g, b] in &pixels[y * width + left..=y * width + right] {
            data.extend_from_slice(&[*r, *g, *b, (*r).max(*g).max(*b)]);
        }
    }
    Some(ExternalGlyph {
        left: left_px + left as i32,
        top: -(area.origin_y() + first as i32),
        width: (right - left + 1) as u32,
        height: (last - first + 1) as u32,
        data,
        subpixel: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn налаштування_lcd() {
        let fc_rgb = "Pattern has 3 elts\n\trgba: 1(i)(w)\n\tlcdfilter: 2(i)(w)\n";
        let fc_none = "Pattern has 3 elts\n\tantialias: True(w)\n\tlcdfilter: 1(i)(w)\n";
        assert_eq!(resolve(fc_rgb, "", "", ""), Some(Lcd { bgr: false, filter: LcdFilter::Light }));
        assert_eq!(resolve(fc_none, "Xft.rgba:\tbgr\n", "", ""), Some(Lcd { bgr: true, filter: LcdFilter::Default }));
        assert_eq!(resolve(fc_none, "Xft.rgba:\tnone\n", "'rgba'\n", "'rgb'\n"), None);
        assert_eq!(resolve("", "", "'rgba'\n", "'rgb'\n"), Some(Lcd { bgr: false, filter: LcdFilter::Default }));
        assert_eq!(resolve("", "", "'grayscale'\n", "'rgb'\n"), None);
        assert_eq!(resolve("", "Xft.rgba:\tvrgb\n", "", ""), None);
    }
}
