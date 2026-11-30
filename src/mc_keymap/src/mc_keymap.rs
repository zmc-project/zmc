//! Читач keymap у форматі MC (§6.3 специфікації).
//!
//! Формат: INI, секція — контекст, рядок — `Команда = клавіша; клавіша`.
//! Крейт не знає ні про GPUI, ні про наші дії: він лише розбирає текст.

/// Один рядок keymap: контекст, іменована команда, послідовності клавіш.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub context: String,
    pub command: String,
    /// Кожен елемент — окрема прив'язка до тієї самої команди (K-3).
    pub keystrokes: Vec<String>,
}

/// Розбирає keymap. Невідомі рядки не валять розбір: попередження і далі
/// (N-2.4) — зіпсований конфіг не має блокувати запуск.
pub fn parse(source: &str) -> Vec<Binding> {
    let mut bindings = Vec::new();
    let mut context = String::new();

    for (number, raw) in source.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            context = name.trim().to_string();
            continue;
        }
        let Some((command, keys)) = line.split_once('=') else {
            log::warn!("keymap: рядок {} не розібрано: {raw}", number + 1);
            continue;
        };
        if context.is_empty() {
            log::warn!("keymap: рядок {} поза секцією", number + 1);
            continue;
        }
        let keystrokes: Vec<String> = keys
            .split(';')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .filter_map(|k| match translate(k) {
                Some(k) => Some(k),
                None => {
                    log::warn!("keymap: невідома клавіша «{k}» у рядку {}", number + 1);
                    None
                }
            })
            .collect();
        if keystrokes.is_empty() {
            continue;
        }
        bindings.push(Binding {
            context: context.clone(),
            command: command.trim().to_string(),
            keystrokes,
        });
    }
    bindings
}

/// Переводить назву клавіші MC у запис GPUI (I-6.7).
/// `ctrl-x c` — послідовність, тому пробіли всередині зберігаються.
pub fn translate(key: &str) -> Option<String> {
    let mut parts = Vec::new();
    for chord in key.split_whitespace() {
        parts.push(translate_chord(chord)?);
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn translate_chord(chord: &str) -> Option<String> {
    let mut modifiers = Vec::new();
    let mut rest = chord;
    loop {
        let lower = rest.to_ascii_lowercase();
        let found = ["ctrl-", "control-", "alt-", "meta-", "shift-"]
            .iter()
            .find(|prefix| lower.starts_with(**prefix))
            .copied();
        let Some(prefix) = found else { break };
        modifiers.push(match prefix {
            "ctrl-" | "control-" => "ctrl",
            "alt-" | "meta-" => "alt",
            _ => "shift",
        });
        rest = rest.strip_prefix(prefix).unwrap_or(rest);
    }

    let base = match rest.to_ascii_lowercase().as_str() {
        "enter" | "return" => "enter".to_string(),
        "esc" | "escape" => "escape".to_string(),
        "space" => "space".to_string(),
        "tab" => "tab".to_string(),
        "backtab" => {
            modifiers.push("shift");
            "tab".to_string()
        }
        "bs" | "backspace" => "backspace".to_string(),
        "del" | "delete" => "delete".to_string(),
        "ins" | "insert" => "insert".to_string(),
        "home" => "home".to_string(),
        "end" => "end".to_string(),
        "pgup" | "pageup" => "pageup".to_string(),
        "pgdn" | "pagedown" => "pagedown".to_string(),
        "up" => "up".to_string(),
        "down" => "down".to_string(),
        "left" => "left".to_string(),
        "right" => "right".to_string(),
        // Клавіші цифрового блоку GPUI називає без префікса `kp_`.
        // Важливо не плутати їх із символами основного ряду: ті належать
        // командному рядку (I-15.3).
        "kpplus" => "add".to_string(),
        "kpminus" => "subtract".to_string(),
        "kpasterisk" => "multiply".to_string(),
        "plus" => "+".to_string(),
        "minus" => "-".to_string(),
        "asterisk" | "star" => "*".to_string(),
        // Назви символів із `key_name_conv_tab` (`lib/tty/key.c:170`).
        "backslash" => "\\".to_string(),
        "slash" | "kpslash" => "/".to_string(),
        "dot" => ".".to_string(),
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "equal" => "=".to_string(),
        "comma" => ",".to_string(),
        "apostrophe" => "'".to_string(),
        "colon" => ":".to_string(),
        "semicolon" => ";".to_string(),
        "exclamation" => "!".to_string(),
        "question" => "?".to_string(),
        "ampersand" => "&".to_string(),
        "dollar" => "$".to_string(),
        "quota" => "\"".to_string(),
        "percent" => "%".to_string(),
        "caret" => "^".to_string(),
        "tilda" => "~".to_string(),
        "prime" => "`".to_string(),
        "underline" | "understrike" => "_".to_string(),
        "pipe" => "|".to_string(),
        "lparenthesis" => "(".to_string(),
        "rparenthesis" => ")".to_string(),
        "lbracket" => "[".to_string(),
        "rbracket" => "]".to_string(),
        "lbrace" => "{".to_string(),
        "rbrace" => "}".to_string(),
        "number" | "hash" => "#".to_string(),
        "at" => "@".to_string(),
        other => {
            // Як у MC: Shift+Fn — це F(n+10) («Convert Shift+Fn to F(n+10)»,
            // `lib/tty/key.c:1124`), тож F13..F20 — Shift+F3..F10 (R-33).
            if let Some(number) = other.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
                if (13..=20).contains(&number) {
                    modifiers.push("shift");
                    format!("f{}", number - 10)
                } else if (1..=12).contains(&number) {
                    format!("f{number}")
                } else {
                    return None;
                }
            } else if other.chars().count() == 1 {
                other.to_string()
            } else {
                return None;
            }
        }
    };

    modifiers.sort_unstable();
    modifiers.dedup();
    if modifiers.is_empty() {
        Some(base)
    } else {
        Some(format!("{}-{}", modifiers.join("-"), base))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn розбирає_секції_і_кілька_клавіш() {
        let parsed = parse(
            "# коментар\n[filemanager]\nCopy = f5\nDelete = f8; ctrl-d\n\n[panel]\nUp = up\n",
        );
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[1].context, "filemanager");
        assert_eq!(parsed[1].command, "Delete");
        assert_eq!(parsed[1].keystrokes, vec!["f8", "ctrl-d"]);
        assert_eq!(parsed[2].context, "panel");
    }

    #[test]
    fn послідовність_клавіш_зберігається() {
        assert_eq!(translate("ctrl-x c").as_deref(), Some("ctrl-x c"));
    }

    #[test]
    fn функціональні_клавіші_понад_f12() {
        // Як `mc.default.keymap`: `ViewRaw = f13` — Shift+F3, `EditNew = f14`
        // — Shift+F4, `QuitQuiet = f20` — Shift+F10.
        assert_eq!(translate("f13").as_deref(), Some("shift-f3"));
        assert_eq!(translate("f15").as_deref(), Some("shift-f5"));
        assert_eq!(translate("f20").as_deref(), Some("shift-f10"));
        assert_eq!(translate("f3").as_deref(), Some("f3"));
        assert_eq!(translate("f12").as_deref(), Some("f12"));
    }

    #[test]
    fn зіпсований_рядок_не_валить_розбір() {
        let parsed = parse("[filemanager]\nсміття без знака рівності\nCopy = f5\n");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].command, "Copy");
    }

    #[test]
    fn клавіші_цифрового_блоку_не_плутаються_з_основним_рядом() {
        assert_eq!(translate("kpplus").as_deref(), Some("add"));
        assert_eq!(translate("plus").as_deref(), Some("+"));
    }

    #[test]
    fn невідома_клавіша_пропускається() {
        let parsed = parse("[filemanager]\nCopy = невідомо; f5\n");
        assert_eq!(parsed[0].keystrokes, vec!["f5"]);
    }
}
