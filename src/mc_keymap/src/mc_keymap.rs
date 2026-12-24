//! Keymap ZMC (§6.3 специфікації): розбір файла і запис клавіш.
//!
//! Формат: INI, розділ — контекст, рядок — `Команда = клавіша; клавіша`;
//! клавіші записані за PRD §7.4: `Ctl-x h`, `Alt-V`, `Sht-F3`. Крейт — єдине місце, що знає
//! цей запис: `translate` переводить його в запис GPUI для прив'язки,
//! `display` — назад, для написів (I-6.7). Ні про GPUI, ні про наші дії
//! крейт не знає: він працює з текстом.

/// Один рядок keymap: контекст, іменована команда, послідовності клавіш.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub context: String,
    pub command: String,
    /// Кожен елемент — окрема прив'язка до тієї самої команди (K-3), у
    /// записі GPUI (`ctrl-x h`).
    pub keystrokes: Vec<String>,
}

/// Розділ шпаргалки оверлея підказок клавіш (KH-3.4).
const HINTS_SECTION: &str = "hints";

/// Блок шпаргалки: назва блоку й команди в порядку людини (KH-3.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintBlock {
    pub block: String,
    pub commands: Vec<String>,
}

/// Розібраний keymap: прив'язки й властивості.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keymap {
    pub bindings: Vec<Binding>,
    /// `[hints]`: шпаргалка оверлея; `None` — розділу нема (KH-3.2).
    pub hints: Option<Vec<HintBlock>>,
}

/// Розбирає keymap. Невідомі рядки не валять розбір: попередження і далі
/// (N-2.4) — зіпсований keymap не має блокувати запуск. Попередження — у
/// журнал; keymap людини бере їх `parse_with_warnings`.
pub fn parse(source: &str) -> Keymap {
    let (keymap, warnings) = parse_with_warnings(source);
    for warning in warnings {
        log::warn!("keymap: {warning}");
    }
    keymap
}

/// `parse` з попередженнями для людини (англійською, як інтерфейс; R-108).
pub fn parse_with_warnings(source: &str) -> (Keymap, Vec<String>) {
    let mut warnings = Vec::new();
    let mut keymap = Keymap::default();
    let mut context = String::new();

    for (number, raw) in source.lines().enumerate() {
        let line = raw.trim();
        // Коментар — лише цілий рядок: `#` буває клавішею (`Alt-#`).
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            context = name.trim().to_string();
            continue;
        }
        let Some((command, keys)) = line.split_once('=') else {
            warnings.push(format!("line {}: cannot parse \"{line}\"", number + 1));
            continue;
        };
        let (command, keys) = (command.trim(), keys.trim());
        if context.is_empty() {
            warnings.push(format!("line {}: outside a section", number + 1));
            continue;
        }
        if context == HINTS_SECTION {
            let hints = keymap.hints.get_or_insert_with(Vec::new);
            let commands = keys.split(';').map(str::trim).filter(|c| !c.is_empty()).map(str::to_string);
            // Той самий блок у кількох рядках — продовження списку.
            match hints.iter_mut().find(|hint| hint.block == command) {
                Some(hint) => hint.commands.extend(commands),
                None => hints.push(HintBlock { block: command.to_string(), commands: commands.collect() }),
            }
            continue;
        }
        let keystrokes: Vec<String> = split_keys(keys)
            .into_iter()
            .filter_map(|k| match translate(&k) {
                Some(k) => Some(k),
                None => {
                    warnings.push(format!("line {}: bad key \"{k}\"", number + 1));
                    None
                }
            })
            .collect();
        if keystrokes.is_empty() {
            continue;
        }
        keymap.bindings.push(Binding { context: context.clone(), command: command.to_string(), keystrokes });
    }
    (keymap, warnings)
}

/// Клавіші рядка через `;`. `;` одразу після модифікатора — сама клавіша
/// (`Alt-;`); після клавіші, що закінчується на `+` (`Num+`, `Ctl-+`), — роздільник.
fn split_keys(keys: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    for ch in keys.chars() {
        let Some(last) = out.last_mut() else { break };
        if ch == ';' && !MODIFIERS.iter().any(|(prefix, _)| last.ends_with(prefix)) {
            out.push(String::new());
        } else {
            last.push(ch);
        }
    }
    out.into_iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect()
}

/// Модифікатори запису в обов'язковому порядку (K-14) і їхні імена в GPUI.
const MODIFIERS: [(&str, &str); 4] = [("Ctl-", "ctrl"), ("Alt-", "alt"), ("Sht-", "shift"), ("Win-", "super")];

/// Назви клавіш без регістру: запис і GPUI. Цифровий блок — `Num`, бо в
/// командному рядку його знаки діють інакше, ніж основного ряду (I-15.3).
const NAMES: [(&str, &str); 19] = [
    ("Enter", "enter"),
    ("Tab", "tab"),
    ("Esc", "escape"),
    ("Space", "space"),
    ("BkSp", "backspace"),
    ("Ins", "insert"),
    ("Del", "delete"),
    ("Home", "home"),
    ("End", "end"),
    ("PgUp", "pageup"),
    ("PgDn", "pagedown"),
    ("Up", "up"),
    ("Down", "down"),
    ("Left", "left"),
    ("Right", "right"),
    ("Num+", "add"),
    ("Num-", "subtract"),
    ("Num*", "multiply"),
    ("Num/", "divide"),
];

/// Переводить клавішу із запису PRD §7.4 у запис GPUI (I-6.7):
/// `Ctl-x h` → `ctrl-x h`, `Alt-V` → `alt-shift-v`, `Alt-?` → `alt-?`.
/// Неправильний запис (інший порядок модифікаторів, `Sht` з літерою чи
/// знаком, старий запис `ctrl-x`) — `None`.
pub fn translate(key: &str) -> Option<String> {
    let chords = key.split_whitespace().map(translate_chord).collect::<Option<Vec<_>>>()?;
    (!chords.is_empty()).then(|| chords.join(" "))
}

fn translate_chord(chord: &str) -> Option<String> {
    let mut modifiers: Vec<&str> = Vec::new();
    let mut rest = chord;
    for (prefix, gpui) in MODIFIERS {
        // `Alt-+` — Alt і клавіша `+`: модифікатор знімається, лише коли
        // за ним ще щось лишається.
        if let Some(after) = rest.strip_prefix(prefix)
            && !after.is_empty()
        {
            modifiers.push(gpui);
            rest = after;
        }
    }
    let shift = modifiers.contains(&"shift");
    let mut chars = rest.chars();
    let base = match (chars.next(), chars.next()) {
        (Some(ch), None) if ch.is_ascii_alphabetic() => {
            // Регістр літери — це Sht (K-15); `Sht` з літерою — помилка.
            if shift {
                return None;
            }
            if ch.is_ascii_uppercase() {
                modifiers.push("shift");
            }
            ch.to_ascii_lowercase().to_string()
        }
        // Знак — той, що набирається (`Alt-?`); `Sht` зі знаком — помилка.
        (Some(ch), None) if ch.is_ascii_graphic() => {
            if shift {
                return None;
            }
            ch.to_string()
        }
        _ => {
            if let Some((_, gpui)) = NAMES.iter().find(|(name, _)| *name == rest) {
                gpui.to_string()
            } else if let Some(digits) = rest.strip_prefix('F')
                && !digits.starts_with('0')
                && let Ok(n) = digits.parse::<u32>()
                && (1..=12).contains(&n)
            {
                format!("f{n}")
            } else {
                return None;
            }
        }
    };
    // Порядок — як у `Keystroke::unparse` GPUI, щоб запис був один.
    let prefix: String =
        ["ctrl", "alt", "super", "shift"].into_iter().filter(|m| modifiers.contains(m)).map(|m| format!("{m}-")).collect();
    Some(prefix + &base)
}

/// Близнюк прив'язки для фізичних F13–F20 (I-6.12, SPEC key-place KP-4.1):
/// у MC Sht-Fn — це F(n+10), тож акорд Sht-F3…Sht-F10 має пару без Sht з
/// F13…F20 (`shift-f3` → `f13`, `ctrl-shift-f10` → `ctrl-f20`). Послідовність
/// без такого акорду близнюка не має.
pub fn f13_twin(gpui: &str) -> Option<String> {
    let mut changed = false;
    let chords: Vec<String> = gpui
        .split_whitespace()
        .map(|chord| {
            let (prefix, key) = chord.rsplit_once('-').map_or(("", chord), |(prefix, key)| (prefix, key));
            let mods: Vec<&str> = prefix.split('-').filter(|m| !m.is_empty()).collect();
            let n = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (3..=10).contains(n));
            match n {
                Some(n) if mods.contains(&"shift") && !key.is_empty() => {
                    changed = true;
                    let rest: String = mods.iter().filter(|m| **m != "shift").map(|m| format!("{m}-")).collect();
                    format!("{rest}f{}", n + 10)
                }
                _ => chord.to_string(),
            }
        })
        .collect();
    changed.then(|| chords.join(" "))
}

/// Пише клавішу із запису GPUI (`ctrl-x h`, `alt-shift-v`) за PRD §7.4 —
/// для меню, підказок і повідомлень (I-6.7a): `Ctl-x h`, `Alt-V`.
pub fn display(gpui: &str) -> String {
    gpui.split_whitespace().map(display_chord).collect::<Vec<_>>().join(" ")
}

fn display_chord(chord: &str) -> String {
    let (mut ctrl, mut alt, mut shift, mut win) = (false, false, false, false);
    let mut rest = chord;
    // Префікси GPUI; `fn` клавіатура сама не шле, GPUI ставить його лише на macOS.
    while let Some((prefix, after)) = ["ctrl", "control", "alt", "shift", "super", "cmd", "win", "platform", "fn"]
        .into_iter()
        .find_map(|name| rest.strip_prefix(name)?.strip_prefix('-').filter(|after| !after.is_empty()).map(|after| (name, after)))
    {
        match prefix {
            "ctrl" | "control" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            "fn" => {}
            _ => win = true,
        }
        rest = after;
    }
    let mut chars = rest.chars();
    let key = match (chars.next(), chars.next()) {
        (Some(ch), None) if ch.is_ascii_alphabetic() => {
            let letter = if shift { ch.to_ascii_uppercase() } else { ch.to_ascii_lowercase() };
            shift = false;
            letter.to_string()
        }
        (Some(ch), None) => {
            shift = false;
            ch.to_string()
        }
        _ => match NAMES.iter().find(|(_, gpui)| *gpui == rest) {
            Some((name, _)) => name.to_string(),
            None => match rest.strip_prefix('f').filter(|n| n.parse::<u32>().is_ok()) {
                Some(n) => format!("F{n}"),
                None => {
                    let mut name = rest.chars();
                    name.next().map(|first| first.to_uppercase().chain(name).collect()).unwrap_or_default()
                }
            },
        },
    };
    let mut out = String::new();
    for (on, prefix) in [(ctrl, "Ctl-"), (alt, "Alt-"), (shift, "Sht-"), (win, "Win-")] {
        if on {
            out.push_str(prefix);
        }
    }
    out + &key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn розбирає_розділи_і_кілька_клавіш() {
        let keymap = parse("# коментар\n[filemanager]\nCopy = F5\nDelete = F8; Ctl-d\n\n[viewer]\nUp = Up\n");
        let parsed = keymap.bindings;
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[1].context, "filemanager");
        assert_eq!(parsed[1].command, "Delete");
        assert_eq!(parsed[1].keystrokes, vec!["f8", "ctrl-d"]);
        assert_eq!(parsed[2].context, "viewer");
    }

    #[test]
    fn шпаргалка() {
        assert_eq!(parse("[filemanager]\nCopy = F5\n").hints, None);
        let keymap = parse("[hints]\nFile = ChangeMode; Link\nOther panel = Swap\nFile = CompareFiles;\n");
        let hints = keymap.hints.unwrap_or_default();
        let blocks: Vec<(&str, Vec<&str>)> =
            hints.iter().map(|hint| (hint.block.as_str(), hint.commands.iter().map(String::as_str).collect())).collect();
        assert_eq!(blocks, vec![("File", vec!["ChangeMode", "Link", "CompareFiles"]), ("Other panel", vec!["Swap"])]);
        assert!(keymap.bindings.is_empty());
    }

    #[test]
    fn запис_клавіш() {
        for (ours, gpui) in [
            ("Ctl-x h", "ctrl-x h"),
            ("Ctl-x Ctl-a", "ctrl-x ctrl-a"),
            ("Alt-V", "alt-shift-v"),
            ("Alt-v", "alt-v"),
            ("Ctl-C", "ctrl-shift-c"),
            ("Alt-?", "alt-?"),
            ("Ctl-\\", "ctrl-\\"),
            ("Alt-+", "alt-+"),
            ("Alt--", "alt--"),
            ("Alt-`", "alt-`"),
            ("Sht-F3", "shift-f3"),
            ("Ctl-Sht-Enter", "ctrl-shift-enter"),
            ("Alt-Sht-Right", "alt-shift-right"),
            ("Ctl-Alt-Del", "ctrl-alt-delete"),
            ("Ctl-Alt-Sht-Win-Up", "ctrl-alt-super-shift-up"),
            ("Ins", "insert"),
            ("BkSp", "backspace"),
            ("PgDn", "pagedown"),
            ("Num+", "add"),
            ("Win-e", "super-e"),
            ("Win-E", "super-shift-e"),
            ("F12", "f12"),
        ] {
            assert_eq!(translate(ours).as_deref(), Some(gpui), "{ours}");
            assert_eq!(display(gpui), ours, "{gpui}");
        }
    }

    #[test]
    fn близнюк_f13() {
        assert_eq!(f13_twin("shift-f3").as_deref(), Some("f13"));
        assert_eq!(f13_twin("shift-f10").as_deref(), Some("f20"));
        assert_eq!(f13_twin("ctrl-shift-f4").as_deref(), Some("ctrl-f14"));
        assert_eq!(f13_twin("ctrl-x shift-f5").as_deref(), Some("ctrl-x f15"));
        for none in ["f3", "shift-f2", "shift-f11", "shift-f12", "ctrl-f5", "shift-a", "-"] {
            assert_eq!(f13_twin(none), None, "{none}");
        }
    }

    #[test]
    fn неправильний_запис_відкидається() {
        for bad in [
            "ctrl-x", "alt-shift-v", "Ctrl+x", "Alt-Ctl-x", "Ctl-Ctl-x", "Alt-Sht-v", "Alt-Sht-/", "f5", "F13", "F0",
            "F05", "Insert", "PageDown", "ctl+x", "Ctl-",
            // Запис через `+` (до DR-448) — така сама помилка.
            "Ctl+x", "Alt+V", "Ctl+Alt+Del",
        ] {
            assert_eq!(translate(bad), None, "{bad}");
        }
    }

    #[test]
    fn крапка_з_комою_як_клавіша() {
        let keymap = parse("[filemanager]\nA = Alt-;; F5\nB = Alt-#\nC = Num+; Alt-+\nD = Ctl-+; Ctl-x Alt-;\n");
        assert_eq!(keymap.bindings[0].keystrokes, vec!["alt-;", "f5"]);
        assert_eq!(keymap.bindings[1].keystrokes, vec!["alt-#"]);
        assert_eq!(keymap.bindings[2].keystrokes, vec!["add", "alt-+"]);
        assert_eq!(keymap.bindings[3].keystrokes, vec!["ctrl-+", "ctrl-x alt-;"]);
    }

    #[test]
    fn напис_з_інших_записів_gpui() {
        // GPUI на Linux знак пише без Sht, а Win — як `super`.
        assert_eq!(display("alt-shift-/"), "Alt-/");
        assert_eq!(display("ctrl-alt-f1"), "Ctl-Alt-F1");
        assert_eq!(display("cmd-q"), "Win-q");
    }

    #[test]
    fn зіпсований_рядок_не_валить_розбір() {
        let parsed = parse("[filemanager]\nсміття без знака рівності\nCopy = F5\n").bindings;
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].command, "Copy");
    }

    #[test]
    fn старий_запис_пропускається_з_попередженням() {
        let (keymap, warnings) = parse_with_warnings("[filemanager]\nCopy = ctrl-c; F5\n");
        assert_eq!(keymap.bindings[0].keystrokes, vec!["f5"]);
        assert_eq!(warnings, vec!["line 2: bad key \"ctrl-c\""]);
    }
}
