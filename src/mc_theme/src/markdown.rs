//! Теми рендеру Markdown (`doc/MarkdownRender.md`): кольори — кроки шкал Radix
//! Colors та інших палітр за назвою (`doc/Palettes.md`), власних кольорів у темі нема; кеглі й відступи — відсотки від базового кегля, інтервали —
//! множники. Тема читається з файла; вбудовані теми лежать файлами в сирцях і
//! розгортаються в каталог даних, як помічники `ext.d` (DR-036).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui::{Hsla, Pixels, px};

/// Вбудовані теми: ім'я й текст файла.
pub const BUILTIN: [(&str, &str); 2] = [
    ("midnight", include_str!("../assets/markdown/midnight.toml")),
    ("light", include_str!("../assets/markdown/light.toml")),
];

/// Кольори елементів.
#[derive(Clone, Debug)]
pub struct Colors {
    pub background: Hsla,
    pub text: Hsla,
    pub heading: Hsla,
    /// `**strong**`; у темі необов'язковий — тоді колір тексту.
    pub strong: Hsla,
    pub rule: Hsla,
    pub table_rule: Hsla,
    pub table_header_rule: Hsla,
    pub code_block_background: Hsla,
    pub code_block_border: Hsla,
    pub inline_code_background: Hsla,
    pub inline_code_border: Hsla,
    pub inline_code_text: Hsla,
    pub quote_border: Hsla,
    pub quote_text: Hsla,
    pub link: Hsla,
    pub selection: Hsla,
}

/// Підсвітка коду в блоках.
#[derive(Clone, Debug)]
pub enum Syntax {
    /// Кольори редактора поточного скіна.
    Editor,
    /// Свої кольори тегів; тег без свого — `default`.
    Tags { default: Hsla, tags: HashMap<String, Hsla> },
}

/// Шість заголовків, текст і код.
#[derive(Clone, Copy, Debug)]
struct Scaled {
    text: f32,
    code: f32,
    headings: [f32; 6],
}

/// Відступи — відсотки від базового кегля.
#[derive(Clone, Copy, Debug, Default)]
struct Spacing {
    document_top: f32,
    document_bottom: f32,
    block: f32,
    heading_before: f32,
    heading_after: f32,
    code_block_padding_x: f32,
    code_block_padding_y: f32,
    code_block_margin: f32,
    code_block_radius: f32,
    inline_code_outset: f32,
    list_marker: f32,
    list_disc: f32,
    table_cell_padding_x: f32,
    table_cell_padding_y: f32,
    column_margin: f32,
}

#[derive(Clone, Debug)]
pub struct MarkdownTheme {
    pub name: String,
    pub colors: Colors,
    pub syntax: Syntax,
    pub text_font: String,
    /// `None` — шрифт сітки ZMC.
    pub code_font: Option<String>,
    sizes: Scaled,
    line_heights: Scaled,
    spacing: Spacing,
    /// Частка вікна під колонку на широкому вікні.
    column_width: f32,
    /// Від якої ширини вікно широке — відсоток від базового кегля.
    narrow_below: f32,
}

/// Тема, перерахована в цілі пікселі для базового кегля.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub text: Pixels,
    pub code: Pixels,
    pub headings: [Pixels; 6],
    pub text_line: Pixels,
    pub code_line: Pixels,
    pub heading_lines: [Pixels; 6],
    pub document_top: Pixels,
    pub document_bottom: Pixels,
    pub block: Pixels,
    pub heading_before: Pixels,
    pub heading_after: Pixels,
    pub code_block_padding_x: Pixels,
    pub code_block_padding_y: Pixels,
    pub code_block_margin: Pixels,
    pub code_block_radius: Pixels,
    pub inline_code_outset: Pixels,
    pub list_marker: Pixels,
    pub list_disc: Pixels,
    pub table_cell_padding_x: Pixels,
    pub table_cell_padding_y: Pixels,
    pub column_margin: Pixels,
    pub narrow_below: Pixels,
    pub column_width: f32,
}

/// Пікселі без дробової частини: пункт — 4/3 пікселя.
fn pixels(points: f32, percent: f32) -> Pixels {
    px((points * 4. / 3. * percent / 100.).round())
}

impl MarkdownTheme {
    /// Розміри за кеглем `points`. Рядки й відступи — ціле число пікселів
    /// екрана з масштабом `scale`: інакше рядки тексту стоять нерівно, а під
    /// час гортання здригаються один відносно одного (MR-6.6).
    pub fn metrics(&self, points: f32, scale: f32) -> Metrics {
        let snap = |value: f32| px((value * scale).round() / scale);
        let font = |percent: f32| pixels(points, percent);
        let size = |percent: f32| snap(font(percent).into());
        let line = |size: Pixels, leading: f32| snap(f32::from(size) * leading);
        let text = font(self.sizes.text);
        let code = font(self.sizes.code);
        let headings = self.sizes.headings.map(font);
        let s = &self.spacing;
        Metrics {
            text,
            code,
            headings,
            text_line: line(text, self.line_heights.text),
            code_line: line(code, self.line_heights.code),
            heading_lines: std::array::from_fn(|i| line(headings[i], self.line_heights.headings[i])),
            document_top: size(s.document_top),
            document_bottom: size(s.document_bottom),
            block: size(s.block),
            heading_before: size(s.heading_before),
            heading_after: size(s.heading_after),
            code_block_padding_x: size(s.code_block_padding_x),
            code_block_padding_y: size(s.code_block_padding_y),
            code_block_margin: size(s.code_block_margin),
            code_block_radius: size(s.code_block_radius),
            inline_code_outset: size(s.inline_code_outset),
            list_marker: size(s.list_marker),
            list_disc: size(s.list_disc),
            table_cell_padding_x: size(s.table_cell_padding_x),
            table_cell_padding_y: size(s.table_cell_padding_y),
            column_margin: size(s.column_margin),
            narrow_below: size(self.narrow_below),
            column_width: self.column_width / 100.,
        }
    }

    /// Розбирає файл теми.
    pub fn parse(text: &str) -> Result<Self, String> {
        let root: toml::Table = text.parse().map_err(|e: toml::de::Error| e.message().to_string())?;
        // Невідоме — помилка, а не мовчки пропущене: інакше тема старого
        // формату (зі своїми [scales]) тихо читалася б не так.
        const KEYS: [&str; 8] = ["name", "syntax", "colors", "fonts", "sizes", "line_height", "spacing", "column"];
        if let Some(key) = root.keys().find(|k| !KEYS.contains(&k.as_str())) {
            return Err(if key == "scales" {
                "[scales] is not supported: colors are steps of Radix Colors scales (doc/MarkdownRender.md)".into()
            } else {
                format!("unknown key or section '{key}'")
            });
        }
        let name = root.get("name").and_then(|v| v.as_str()).ok_or("no `name`")?.to_string();
        let colors = table(&root, "colors")?;
        const COLORS: [&str; 16] = [
            "background", "text", "heading", "strong", "rule", "table_rule", "table_header_rule",
            "code_block_background", "code_block_border", "inline_code_background", "inline_code_border",
            "inline_code_text", "quote_border", "quote_text", "link", "selection",
        ];
        if let Some(key) = colors.keys().find(|k| !COLORS.contains(&k.as_str())) {
            return Err(format!("[colors] unknown key '{key}'"));
        }
        let color = |key: &str| -> Result<Hsla, String> {
            let value = colors.get(key).and_then(|v| v.as_str()).ok_or(format!("[colors] no `{key}`"))?;
            color_ref(value).map_err(|e| format!("[colors] {key}: {e}"))
        };
        let colors = Colors {
            background: color("background")?,
            text: color("text")?,
            heading: color("heading")?,
            strong: if colors.contains_key("strong") { color("strong")? } else { color("text")? },
            rule: color("rule")?,
            table_rule: color("table_rule")?,
            table_header_rule: color("table_header_rule")?,
            code_block_background: color("code_block_background")?,
            code_block_border: color("code_block_border")?,
            inline_code_background: color("inline_code_background")?,
            inline_code_border: color("inline_code_border")?,
            inline_code_text: color("inline_code_text")?,
            quote_border: color("quote_border")?,
            quote_text: color("quote_text")?,
            link: color("link")?,
            selection: color("selection")?,
        };
        let syntax = match root.get("syntax") {
            Some(toml::Value::String(s)) if s == "editor" => Syntax::Editor,
            Some(toml::Value::Table(t)) => {
                let mut tags = HashMap::new();
                for (tag, value) in t {
                    let value = value.as_str().ok_or(format!("[syntax] {tag}: expected a color"))?;
                    tags.insert(tag.clone(), color_ref(value).map_err(|e| format!("[syntax] {tag}: {e}"))?);
                }
                let default = tags.remove("default").ok_or("[syntax] no `default`")?;
                Syntax::Tags { default, tags }
            }
            _ => return Err("`syntax` must be \"editor\" or a [syntax] table".into()),
        };
        let fonts = table(&root, "fonts")?;
        let font = |key: &str| fonts.get(key).and_then(|v| v.as_str()).ok_or(format!("[fonts] no `{key}`"));
        let text_font = font("text")?.to_string();
        let code_font = Some(font("code")?).filter(|f| *f != "grid").map(str::to_string);
        let sizes = scaled(&root, "sizes")?;
        let line_heights = scaled(&root, "line_height")?;
        let spacing = table(&root, "spacing")?;
        let space = |key: &str| number(spacing, key).map_err(|e| format!("[spacing] {e}"));
        let spacing = Spacing {
            document_top: space("document_top")?,
            document_bottom: space("document_bottom")?,
            block: space("block")?,
            heading_before: space("heading_before")?,
            heading_after: space("heading_after")?,
            code_block_padding_x: space("code_block_padding_x")?,
            code_block_padding_y: space("code_block_padding_y")?,
            code_block_margin: space("code_block_margin")?,
            code_block_radius: space("code_block_radius")?,
            inline_code_outset: space("inline_code_outset")?,
            list_marker: space("list_marker")?,
            list_disc: space("list_disc")?,
            table_cell_padding_x: space("table_cell_padding_x")?,
            table_cell_padding_y: space("table_cell_padding_y")?,
            column_margin: space("column_margin")?,
        };
        let column = table(&root, "column")?;
        let column_width = number(column, "width").map_err(|e| format!("[column] {e}"))?;
        let narrow_below = number(column, "narrow_below").map_err(|e| format!("[column] {e}"))?;
        Ok(Self {
            name,
            colors,
            syntax,
            text_font,
            code_font,
            sizes,
            line_heights,
            spacing,
            column_width,
            narrow_below,
        })
    }
}

fn table<'a>(root: &'a toml::Table, key: &str) -> Result<&'a toml::Table, String> {
    root.get(key).and_then(|v| v.as_table()).ok_or(format!("no [{key}]"))
}

fn number(table: &toml::Table, key: &str) -> Result<f32, String> {
    match table.get(key) {
        Some(toml::Value::Integer(n)) => Ok(*n as f32),
        Some(toml::Value::Float(n)) => Ok(*n as f32),
        Some(_) => Err(format!("{key}: expected a number")),
        None => Err(format!("no `{key}`")),
    }
}

fn scaled(root: &toml::Table, key: &str) -> Result<Scaled, String> {
    let t = table(root, key)?;
    let n = |k: &str| number(t, k).map_err(|e| format!("[{key}] {e}"));
    Ok(Scaled {
        text: n("text")?,
        code: n("code")?,
        headings: [n("h1")?, n("h2")?, n("h3")?, n("h4")?, n("h5")?, n("h6")?],
    })
}

/// Колір за назвою палітри (`doc/Palettes.md`): `radix.blueDark.6`,
/// `gnome.cyan`, з непрозорістю — `radix.cyanDark.11 / 25`.
fn color_ref(text: &str) -> Result<Hsla, String> {
    crate::colors::color(text)
}

/// Каталог вбудованих тем: `$XDG_DATA_HOME/zmc/markdown`.
pub fn builtin_dir() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".local/share")
    });
    base.join("zmc").join("markdown")
}

/// Розгортає вбудовані теми, якщо їх нема або вони застаріли.
pub fn install_builtin() {
    let dir = builtin_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for (name, text) in BUILTIN {
        let path = dir.join(format!("{name}.toml"));
        if std::fs::read_to_string(&path).is_ok_and(|old| old == text) {
            continue;
        }
        let _ = mc_paths::atomic::write_atomic(&path, text.as_bytes());
    }
}

/// Тема за іменем: спершу свій файл у `user_dir`, потім вбудований.
pub fn load(name: &str, user_dir: &Path) -> Result<MarkdownTheme, String> {
    let file = format!("{name}.toml");
    let Some(path) = [user_dir.join(&file), builtin_dir().join(&file)].into_iter().find(|p| p.is_file()) else {
        // Каталог даних не записався (домівка лише для читання, повний
        // диск) — вшитий текст однаково є (codeReview260929 WGF #98).
        let (_, text) = BUILTIN.iter().find(|(builtin, _)| *builtin == name).ok_or(format!("Markdown theme '{name}' not found"))?;
        return MarkdownTheme::parse(text).map_err(|e| format!("{name}: {e}"));
    };
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    MarkdownTheme::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn вбудовані_теми_розбираються() {
        for (name, text) in BUILTIN {
            let theme = MarkdownTheme::parse(text).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(theme.name, name);
        }
    }

    #[test]
    fn пікселі_цілі() {
        let theme = MarkdownTheme::parse(BUILTIN[0].1).unwrap();
        let m = theme.metrics(12., 1.);
        assert_eq!(m.text, px(16.));
        assert_eq!(m.headings[0], px(36.));
        assert_eq!(m.code, px(14.));
        // Інтервал тексту: `midnight` — 1.4, `light` — 1.6.
        assert_eq!(m.text_line, px(22.));
        let light = MarkdownTheme::parse(BUILTIN[1].1).unwrap();
        assert_eq!(light.metrics(12., 1.).text_line, px(26.));
        let m = theme.metrics(13., 1.);
        for size in [m.text, m.code, m.text_line, m.block, m.headings[2]] {
            assert_eq!(f32::from(size).fract(), 0.);
        }
    }

    #[test]
    fn посилання_на_крок() {
        let theme = MarkdownTheme::parse(BUILTIN[1].1).unwrap();
        let slate12: Hsla = gpui::rgb(0x1C2024).into();
        assert!(color_ref("slate.12").is_err());
        assert_eq!(theme.colors.text, slate12);
        assert_eq!(theme.colors.selection.a, 0.25);
        assert!(color_ref("#FFFFFF").is_err());
        assert!(color_ref("nope.3").is_err());
        let old = format!("[scales]\ngray = []\n{}", BUILTIN[0].1);
        assert!(MarkdownTheme::parse(&old).is_err());
    }
}
