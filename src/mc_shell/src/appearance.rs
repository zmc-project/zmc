//! Тема (скін) і її застосування. Діалогу «Appearance» нема: пункт меню
//! відкриває `appearance.conf` (DR-055).

use super::*;

/// Тема за іменем (V-4.1): `gnome` і `vga` вбудовані, решта — файл
/// `themes/<ім'я>.toml` поруч із конфігом; немає файлу — еталонна. Без
/// тіней (`shadows = false`) тінь прозора.
/// Тема й попередження про скін (нема файла, невідома палітра) — людині.
pub(crate) fn build_theme(name: &str, shadows: bool) -> (Theme, Vec<String>) {
    let file = McShell::config_dir().join(format!("themes/{name}.toml"));
    let file = file.fs_path();
    let (mut theme, warnings) = match mc_theme::Palette::by_theme_name(name) {
        Some(palette) => (Theme::from_palette(palette), Vec::new()),
        // `default` — еталонна тема й без файла: про неї не сповіщаємо.
        None if (name.is_empty() || name == "default") && !file.exists() => (Theme::mc_default(), Vec::new()),
        None => Theme::load_checked(file),
    };
    if !shadows {
        theme.shadow = mc_theme::Style::new(gpui::transparent_black(), gpui::transparent_black());
    }
    (theme, warnings)
}

impl McShell {
    /// Тема Markdown `[Markdown] theme` з файла (`doc/MarkdownRender.md`):
    /// свій у `~/.config/zmc/markdown/`, інакше вбудований. Тема, що не
    /// читається, — сповіщення й перша вбудована.
    pub(crate) fn load_markdown_theme(
        name: &str,
        config_dir: &std::path::Path,
    ) -> (std::rc::Rc<mc_theme::markdown::MarkdownTheme>, Option<String>) {
        match mc_theme::markdown::load(name, &config_dir.join("markdown")) {
            Ok(theme) => (std::rc::Rc::new(theme), None),
            Err(error) => {
                let (_, text) = mc_theme::markdown::BUILTIN[0];
                let theme = mc_theme::markdown::MarkdownTheme::parse(text).expect("вбудована тема розбирається");
                (std::rc::Rc::new(theme), Some(error))
            }
        }
    }

    /// Перечитує тему Markdown із файла: зміна файла теми видна при
    /// наступному відкритті Markdown, Alt+M і зміні `appearance.conf`.
    pub(crate) fn reload_markdown_theme(&mut self, cx: &mut Context<Self>) {
        let (theme, error) = Self::load_markdown_theme(&self.conf.config().appearance.markdown_theme, Self::config_dir().fs_path());
        self.markdown_theme = theme;
        mc_theme::apply_to_zed(&self.theme, &self.markdown_theme.colors, self.conf.config().editor.syntax_highlighting, cx);
        mc_editor::syntax_theme_changed(cx);
        if let Some(error) = error {
            self.notice(error, cx);
        }
        cx.notify();
    }

    /// MarkdownStyle (Alt+M у переглядачі): наступна тема з `[Markdown]
    /// themes` після поточної; вибір пишеться в `appearance.conf`.
    pub(crate) fn markdown_style(&mut self, _: &MarkdownStyle, _w: &mut Window, cx: &mut Context<Self>) {
        let themes = &self.conf.config().appearance.markdown_themes;
        let Some(first) = themes.first() else {
            return;
        };
        let next = themes
            .iter()
            .position(|t| *t == self.conf.config().appearance.markdown_theme)
            .and_then(|i| themes.get(i + 1))
            .unwrap_or(first)
            .clone();
        self.conf_update(|config| config.appearance.markdown_theme = next, cx);
    }

    /// Ctrl+= / Ctrl+- у переглядачі Markdown: кегль тексту на пункт
    /// більший чи менший; пишеться в `appearance.conf`.
    pub(crate) fn markdown_font_bigger(&mut self, _: &MarkdownFontBigger, _w: &mut Window, cx: &mut Context<Self>) {
        self.markdown_font_step(1., cx);
    }

    pub(crate) fn markdown_font_smaller(&mut self, _: &MarkdownFontSmaller, _w: &mut Window, cx: &mut Context<Self>) {
        self.markdown_font_step(-1., cx);
    }

    fn markdown_font_step(&mut self, delta: f32, cx: &mut Context<Self>) {
        if self.active_markdown().is_none() {
            return;
        }
        self.conf_update(|config| {
            let size = &mut config.appearance.markdown_font_size;
            *size = (*size + delta).clamp(6., 48.);
        }, cx);
    }

    pub(crate) fn appearance_box(&mut self, _: &OptionsAppearance, window: &mut Window, cx: &mut Context<Self>) {
        self.open_conf("appearance.conf", window, cx);
    }

    /// `skin_apply`: нова тема видна одразу, і панелям, і редактору.
    pub(crate) fn apply_theme(&mut self, name: &str, shadows: bool, cx: &mut Context<Self>) {
        let (theme, warnings) = build_theme(name, shadows);
        self.theme = theme;
        for warning in warnings {
            self.notice(warning, cx);
        }
        mc_theme::apply_to_zed(&self.theme, &self.markdown_theme.colors, self.conf.config().editor.syntax_highlighting, cx);
        mc_editor::syntax_theme_changed(cx);
        cx.notify();
    }
}
