//! Макроси MC (`expand_format`, `usermenu.c`) для дій `mc.ext.ini`: `%f`,
//! `%d`, `%t`, запити `%{…}`, `%view`. Меню користувача у форматі MC прибрано
//! (`user-menu-commands.md`): його пункти стали командами.
//!
//! Модуль не знає про UI: відомості про панелі дає [`PanelInfo`].

/// Що макроси знають про панель.
#[derive(Debug, Clone, Default)]
pub struct PanelInfo {
    /// Каталог панелі.
    pub cwd: String,
    /// Ім'я запису під курсором.
    pub name: Option<String>,
    /// `st_mode` запису під курсором (`lstat`: посилання — посилання).
    pub mode: Option<u32>,
    /// Імена позначених записів.
    pub marked: Vec<String>,
}

/// Панелі для макросів: мала літера — активна, велика — сусідня.
pub struct MacroContext<'a> {
    pub current: &'a PanelInfo,
    pub other: Option<&'a PanelInfo>,
}

/// `name_quote`: екранування для shell — правило `mc_paths::shell::name_quote`
/// для тексту.
pub fn name_quote(s: &str) -> String {
    mc_paths::shell::name_quote(s.as_bytes())
}

/// Частина команди: текст або запит параметра `%{…}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    /// Підпис запиту й чи екранувати відповідь.
    Prompt { label: String, quote: bool },
}

/// Скрипт пункту з місцями для параметрів.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    pub pieces: Vec<Piece>,
    /// `%view`: вивід у переглядач.
    pub view: bool,
    /// `%u` / `%U`: зняти позначення в активній / сусідній панелі.
    pub unmark_current: bool,
    pub unmark_other: bool,
}

impl Script {
    /// Запити `%{…}` по черзі.
    pub fn prompts(&self) -> Vec<String> {
        self.pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Prompt { label, .. } => Some(label.clone()),
                Piece::Text(_) => None,
            })
            .collect()
    }

    /// Текст скрипту з відповідями на запити.
    pub fn text(&self, answers: &[String]) -> String {
        let mut out = String::new();
        let mut answers = answers.iter();
        for piece in &self.pieces {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Prompt { quote, .. } => {
                    let answer = answers.next().map(String::as_str).unwrap_or("");
                    if *quote {
                        out.push_str(&name_quote(answer));
                    } else {
                        out.push_str(answer);
                    }
                }
            }
        }
        out
    }
}

/// `expand_format`: `%f`, `%d`, `%t`… — мала літера для активної панелі, велика
/// для сусідньої.
pub fn expand_format(key: char, quote: bool, ctx: &MacroContext) -> Option<String> {
    if key == '%' {
        return Some("%".into());
    }
    let q = |s: &str| if quote { name_quote(s) } else { s.to_string() };
    let panel = if key.is_ascii_lowercase() {
        Some(ctx.current)
    } else {
        ctx.other
    }?;
    let name = panel.name.clone().unwrap_or_default();
    let value = match key.to_ascii_lowercase() {
        'f' | 'p' => q(&name),
        'x' => q(name.rsplit_once('.').map_or("", |(_, ext)| ext)),
        'n' => {
            let base = name.rsplit_once('.').map_or(name.as_str(), |(b, _)| b);
            q(base)
        }
        'd' => q(&panel.cwd),
        's' if panel.marked.is_empty() => q(&name),
        's' | 't' | 'u' => panel.marked.iter().map(|m| format!("{} ", q(m))).collect(),
        'v' => panel
            .marked
            .iter()
            .map(|m| format!("{}/{} ", q(&panel.cwd), q(m)))
            .collect(),
        _ => return Some(format!("%{key}")),
    };
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn макроси() {
        let file = PanelInfo {
            cwd: "/tmp".into(),
            name: Some("a b.txt".into()),
            mode: Some(0o100644),
            marked: vec![],
        };
        let ctx = MacroContext {
            current: &file,
            other: None,
        };
        assert_eq!(expand_format('f', true, &ctx).as_deref(), Some("a\\ b.txt"));
        assert_eq!(expand_format('f', false, &ctx).as_deref(), Some("a b.txt"));
        assert_eq!(expand_format('x', true, &ctx).as_deref(), Some("txt"));
        assert_eq!(expand_format('D', true, &ctx), None);
    }

    #[test]
    fn перевід_рядка_в_імені_лишається_у_shell() {
        // R-07: ім'я з переводом рядка після підстановки в bash і sh — те саме ім'я.
        for shell in ["sh", "bash"] {
            let name = "a\nb c";
            let out = std::process::Command::new(shell).arg("-c").arg(format!("printf %s {}", name_quote(name))).output().unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), name, "{shell}");
        }
    }

    #[test]
    fn екранування_як_name_quote() {
        assert_eq!(name_quote("-x y"), "./-x\\ y");
        assert_eq!(name_quote("~home"), "\\~home");
        assert_eq!(name_quote("a~b"), "a~b");
    }
}
