//! Вигляд документа: тема, перерахована в пікселі й шрифти (`doc/MarkdownRender.md`).

use std::rc::Rc;
use std::sync::Arc;

use gpui::{Font, FontStyle, FontWeight, Hsla, Pixels, SharedString, StrikethroughStyle, TextRun, UnderlineStyle, px};
use mc_markdown::Style;
use mc_theme::markdown::{Colors, MarkdownTheme, Metrics, Syntax};

/// З чого зроблено вигляд: інше щось із цього — інший вигляд і новий
/// розклад.
#[derive(Clone)]
struct Key {
    theme: Rc<MarkdownTheme>,
    points: f32,
    grid: SharedString,
    scale: f32,
    skin: (Hsla, Hsla),
}

pub(crate) struct Look {
    key: Key,
    pub m: Metrics,
    pub colors: Colors,
    text: Font,
    mono: Font,
    pub syntax: Arc<theme::SyntaxTheme>,
    /// Заливка знайденого.
    pub found: Hsla,
    /// Заливка виділеного, що пішло в PRIMARY (PriSel, I-4.17).
    pub primary: Hsla,
}

/// Шрифт і колір тексту, від яких відступають риси відтинків.
#[derive(Clone, Copy)]
pub(crate) struct Base {
    pub size: Pixels,
    pub line: Pixels,
    pub color: Hsla,
    pub bold: bool,
    pub italic: bool,
}

impl Look {
    /// `grid` — шрифт і масштаб вікна.
    pub fn new(theme: &Rc<MarkdownTheme>, points: f32, grid: &mc_text::TextMetrics, skin: &mc_theme::Theme) -> Self {
        let font = |family: SharedString| Font { family, features: Default::default(), fallbacks: None, weight: FontWeight::NORMAL, style: FontStyle::Normal };
        Self {
            key: Key { theme: theme.clone(), points, grid: grid.font.family.clone(), scale: grid.scale, skin: Self::skin(skin) },
            m: theme.metrics(points, grid.scale),
            colors: theme.colors.clone(),
            text: font(theme.text_font.clone().into()),
            mono: font(theme.code_font.clone().map_or_else(|| grid.font.family.clone(), Into::into)),
            syntax: Arc::new(match &theme.syntax {
                Syntax::Editor => mc_theme::syntax_theme(&skin.palette),
                Syntax::Tags { default, tags } => mc_theme::syntax_theme_tags(*default, tags),
            }),
            found: skin.palette.yellow.opacity(0.5),
            primary: skin.primary_selection.bg.opacity(crate::selection::PRIMARY_TINT),
        }
    }

    /// Що вигляд бере зі скіна.
    fn skin(skin: &mc_theme::Theme) -> (Hsla, Hsla) {
        (skin.palette.yellow, skin.primary_selection.bg)
    }

    /// Той самий вигляд.
    pub fn is(&self, theme: &Rc<MarkdownTheme>, points: f32, grid: &mc_text::TextMetrics, skin: &mc_theme::Theme) -> bool {
        Rc::ptr_eq(&self.key.theme, theme) && self.key.points == points && self.key.grid == grid.font.family && self.key.scale == grid.scale && self.key.skin == Self::skin(skin)
    }

    /// Найближче ціле число пікселів екрана (MR-6.6).
    pub fn snap(&self, value: Pixels) -> Pixels {
        px((f32::from(value) * self.key.scale).round() / self.key.scale)
    }

    pub fn body(&self) -> Base {
        Base { size: self.m.text, line: self.m.text_line, color: self.colors.text, bold: false, italic: false }
    }

    pub fn heading(&self, level: u8) -> Base {
        let index = usize::from(level.clamp(1, 6)) - 1;
        Base { size: self.m.headings[index], line: self.m.heading_lines[index], color: self.colors.heading, bold: true, italic: false }
    }

    /// Відтинок тексту з рисами `style`.
    pub fn run(&self, len: usize, base: &Base, style: Style) -> TextRun {
        let mut font = if style.code { self.mono.clone() } else { self.text.clone() };
        if base.bold || style.strong {
            font.weight = FontWeight::BOLD;
        }
        if (base.italic || style.emphasis) && !style.code {
            font.style = FontStyle::Italic;
        }
        let color = if style.link {
            self.colors.link
        } else if style.code {
            self.colors.inline_code_text
        } else if style.strong {
            self.colors.strong
        } else {
            base.color
        };
        TextRun {
            len,
            font,
            color,
            background_color: None,
            underline: style.link.then_some(UnderlineStyle { thickness: px(1.), color: Some(self.colors.link), wavy: false }),
            strikethrough: style.strike.then_some(StrikethroughStyle { thickness: px(1.), color: Some(color) }),
        }
    }

    /// Код у блоці кольором `color`.
    pub fn code(&self, len: usize, color: Option<Hsla>) -> TextRun {
        TextRun { len, font: self.mono.clone(), color: color.unwrap_or(self.colors.text), background_color: None, underline: None, strikethrough: None }
    }
}

/// Колонка тексту — від ширини вікна: на широкому — частка вікна з теми, на
/// вузькому (`narrow_below`) — уся ширина з полями (DR-090).
pub(crate) fn column_width(window: Pixels, m: &Metrics) -> Pixels {
    if window >= m.narrow_below { window * m.column_width } else { window }
}
