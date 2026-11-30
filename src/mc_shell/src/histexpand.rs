//! Розширення історії bash у Prompt (B-120, DR-269): `!!`, `!n`, `!-n`,
//! `!рядок`, `!?рядок?`, `^старе^нове^`, слова після `:` (`0`, `n`, `^`, `$`,
//! `*`, `x-y`) і `!$`, `!^`, `!*`, модифікатори `h`, `t`, `r`, `e`, `p`, `s`, `gs`.
//! Run іде неінтерактивним bash, де розширення вимкнене, тож рядок розширює
//! Pult над тією самою історією bash валізи, до запуску.

/// Розширений рядок.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Expanded {
    pub line: String,
    /// `:p` — лише показати рядок, не виконувати.
    pub print: bool,
}

/// Розширений рядок; `None` — розширювати не було чого. Помилка — текст, як
/// у bash (`!foo: event not found`).
pub(crate) fn expand(line: &str, history: &[String]) -> Result<Option<Expanded>, String> {
    // `^старе^нове^` на початку рядка — `!!:s/старе/нове/`.
    if let Some(rest) = line.strip_prefix('^') {
        let mut parts = rest.splitn(3, '^');
        let old = parts.next().unwrap_or_default();
        let new = parts.next().unwrap_or_default();
        let tail = parts.next().unwrap_or_default();
        let last = history.last().ok_or_else(|| "!!: event not found".to_string())?;
        if old.is_empty() || !last.contains(old) {
            return Err(format!("^{old}^{new}: substitution failed"));
        }
        return Ok(Some(Expanded { line: format!("{}{tail}", last.replacen(old, new, 1)), print: false }));
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut changed = false;
    let mut print = false;
    let mut single = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if !single => {
                out.push(c);
                if let Some(&next) = chars.get(i + 1) {
                    out.push(next);
                }
                i += 2;
                continue;
            }
            '\'' => single = !single,
            // `$!` і `${!…}` — змінні shell, не історія, як у bash.
            '!' if !single && !after_dollar(&chars[..i]) && starts_event(chars.get(i + 1).copied()) => {
                let (text, used, only_print) = event(&chars[i + 1..], history)?;
                out.push_str(&text);
                print |= only_print;
                i += 1 + used;
                changed = true;
                continue;
            }
            _ => {}
        }
        out.push(c);
        i += 1;
    }
    Ok(changed.then_some(Expanded { line: out, print }))
}

/// Чи починає знак після `!` розширення: пробіл, `=`, `(` і кінець рядка —
/// ні (`history_no_expand_chars` і extglob bash). `;`, `|` і `&` дали б
/// порожній префікс, а порожній префікс — не подія.
fn starts_event(next: Option<char>) -> bool {
    next.is_some_and(|c| !c.is_whitespace() && !matches!(c, '=' | '(' | '"' | ';' | '|' | '&'))
}

/// Чи стоїть `!` одразу після `$` чи `${`.
fn after_dollar(before: &[char]) -> bool {
    matches!(before, [.., '$'] | [.., '$', '{'])
}

/// Подія після `!` і її слова; повертає текст, скільки знаків з'їдено і чи
/// стояв `:p`.
fn event(chars: &[char], history: &[String]) -> Result<(String, usize, bool), String> {
    let at = |n: usize| chars.get(n).copied();
    let not_found = |spec: &str| format!("!{spec}: event not found");
    let mut used;
    let entry: &String;
    // `!$`, `!^`, `!*`, `!:` — слова попередньої команди.
    let mut words_spec: Option<String> = None;
    match at(0) {
        Some('!') => {
            used = 1;
            entry = history.last().ok_or_else(|| not_found("!"))?;
        }
        Some('$' | '^' | '*') => {
            used = 0;
            entry = history.last().ok_or_else(|| not_found(&chars[..1].iter().collect::<String>()))?;
            words_spec = Some(chars[..1].iter().collect());
            used += 1;
        }
        Some(':') => {
            used = 0;
            entry = history.last().ok_or_else(|| not_found(":"))?;
        }
        Some('?') => {
            let end = chars[1..].iter().position(|c| *c == '?' || *c == '\n').map_or(chars.len(), |p| p + 1);
            let needle: String = chars[1..end].iter().collect();
            used = if at(end) == Some('?') { end + 1 } else { end };
            entry = history.iter().rev().find(|line| line.contains(&needle)).ok_or_else(|| not_found(&format!("?{needle}")))?;
        }
        Some(c) if c.is_ascii_digit() || c == '-' => {
            let digits = chars[usize::from(c == '-')..].iter().take_while(|c| c.is_ascii_digit()).count();
            if digits == 0 {
                return Err(not_found("-"));
            }
            used = usize::from(c == '-') + digits;
            let spec: String = chars[..used].iter().collect();
            let n: usize = spec.trim_start_matches('-').parse().map_err(|_| not_found(&spec))?;
            let index = if c == '-' { history.len().checked_sub(n) } else { n.checked_sub(1) };
            entry = index.and_then(|index| history.get(index)).ok_or_else(|| not_found(&spec))?;
        }
        _ => {
            let len = chars.iter().take_while(|c| !c.is_whitespace() && **c != ':' && **c != ';' && **c != '|' && **c != '&').count();
            let prefix: String = chars[..len].iter().collect();
            used = len;
            entry = history.iter().rev().find(|line| line.starts_with(&prefix)).ok_or_else(|| not_found(&prefix))?;
        }
    }
    let mut text = entry.clone();
    if words_spec.is_none() && at(used) == Some(':') && at(used + 1).is_some_and(|c| c.is_ascii_digit() || matches!(c, '^' | '$' | '*' | '-')) {
        let len = chars[used + 1..].iter().take_while(|c| c.is_ascii_digit() || matches!(c, '^' | '$' | '*' | '-')).count();
        words_spec = Some(chars[used + 1..used + 1 + len].iter().collect());
        used += 1 + len;
    }
    if let Some(spec) = words_spec {
        text = select_words(&words(entry), &spec).ok_or_else(|| format!("{spec}: bad word specifier"))?;
    }
    // Модифікатори: `:h`, `:t`, `:r`, `:e`, `:p`, `:s/старе/нове/`, `:gs/…/…/`.
    // Невідомий — помилка, як у bash, а не текст у рядку: `!rm:x` не має
    // виконатись як `rm …:x`.
    let mut print = false;
    while at(used) == Some(':') {
        match (at(used + 1), at(used + 2)) {
            (Some('h'), _) => {
                text = text.rsplit_once('/').map_or(text.clone(), |(head, _)| head.to_string());
                used += 2;
            }
            (Some('t'), _) => {
                text = text.rsplit_once('/').map_or(text.clone(), |(_, tail)| tail.to_string());
                used += 2;
            }
            (Some('r'), _) => {
                text = split_ext(&text).0;
                used += 2;
            }
            (Some('e'), _) => {
                text = split_ext(&text).1;
                used += 2;
            }
            (Some('p'), _) => {
                print = true;
                used += 2;
            }
            (Some('s'), Some(_)) | (Some('g'), Some('s')) => {
                let global = at(used + 1) == Some('g');
                let start = used + if global { 3 } else { 2 };
                let Some(sep) = at(start) else { break };
                let rest: String = chars[start + 1..].iter().collect();
                let mut parts = rest.splitn(3, sep);
                let old = parts.next().unwrap_or_default().to_string();
                let new = parts.next().unwrap_or_default().to_string();
                let consumed = 1 + old.chars().count() + 1 + new.chars().count() + usize::from(parts.next().is_some());
                if old.is_empty() || !text.contains(&old) {
                    return Err(format!(":s{sep}{old}{sep}{new}{sep}: substitution failed"));
                }
                text = if global { text.replace(&old, &new) } else { text.replacen(&old, &new, 1) };
                used = start + consumed;
            }
            (Some(c), _) if !c.is_whitespace() => return Err(format!("{c}: unrecognized history modifier")),
            _ => break,
        }
    }
    Ok((text, used, print))
}

/// Ім'я і розширення для `:r` і `:e`: розширення — від останньої крапки в
/// останній частині шляху.
fn split_ext(text: &str) -> (String, String) {
    let (dir, base) = match text.rsplit_once('/') {
        Some((dir, base)) => (Some(dir), base),
        None => (None, text),
    };
    match base.rsplit_once('.') {
        Some((name, ext)) if !name.is_empty() => (dir.map_or_else(|| name.to_string(), |dir| format!("{dir}/{name}")), format!(".{ext}")),
        _ => (text.to_string(), String::new()),
    }
}

/// Останнє слово команди — для Alt+. (`yank-last-arg`).
pub(crate) fn last_word(line: &str) -> Option<String> {
    words(line).pop()
}

/// Слова рядка історії, як їх ділить bash: пробіли поза лапками.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            word.push(c);
            escaped = false;
            continue;
        }
        match (quote, c) {
            (_, '\\') if quote != Some('\'') => {
                escaped = true;
                word.push(c);
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                word.push(c);
            }
            (Some(q), c) if c == q => {
                quote = None;
                word.push(c);
            }
            (None, c) if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Слова за специфікатором: `0`, `n`, `^`, `$`, `*`, `x-y`, `x-`, `x*`.
fn select_words(words: &[String], spec: &str) -> Option<String> {
    let last = words.len().checked_sub(1)?;
    let index = |s: &str| -> Option<usize> {
        match s {
            "^" => Some(1),
            "$" => Some(last),
            _ => s.parse().ok(),
        }
    };
    let (from, to) = match spec {
        "*" => {
            return Some(words.get(1..).map(|w| w.join(" ")).unwrap_or_default());
        }
        _ if spec.ends_with('*') => (index(spec.strip_suffix('*')?)?, last),
        _ => match spec.split_once('-') {
            Some((a, "")) => (if a.is_empty() { 0 } else { index(a)? }, last.checked_sub(1)?),
            Some((a, b)) => (if a.is_empty() { 0 } else { index(a)? }, index(b)?),
            None => {
                let n = index(spec)?;
                (n, n)
            }
        },
    };
    (from <= to && to <= last).then(|| words[from..=to].join(" "))
}

#[cfg(test)]
mod tests {
    use super::{Expanded, expand};

    fn line_of(result: Result<Option<Expanded>, String>) -> Result<Option<String>, String> {
        result.map(|expanded| expanded.map(|expanded| expanded.line))
    }

    fn history() -> Vec<String> {
        vec!["make test".into(), "cp src/a.rs /tmp/b.txt".into(), "git commit -m 'one two'".into()]
    }

    #[test]
    fn події() {
        let h = history();
        let e = |line: &str| line_of(expand(line, &h));
        assert_eq!(e("sudo !!"), Ok(Some("sudo git commit -m 'one two'".into())));
        assert_eq!(e("!1"), Ok(Some("make test".into())));
        assert_eq!(e("!-2"), Ok(Some("cp src/a.rs /tmp/b.txt".into())));
        assert_eq!(e("!ma"), Ok(Some("make test".into())));
        assert_eq!(e("!?a.rs?"), Ok(Some("cp src/a.rs /tmp/b.txt".into())));
        assert_eq!(e("!nope"), Err("!nope: event not found".into()));
        assert_eq!(e("^test^check"), Err("^test^check: substitution failed".into()));
        assert_eq!(line_of(expand("^make^cargo", &["make test".to_string()])), Ok(Some("cargo test".into())));
    }

    #[test]
    fn слова_й_модифікатори() {
        let h = history();
        let e = |line: &str| line_of(expand(line, &h));
        assert_eq!(e("echo !$"), Ok(Some("echo 'one two'".into())));
        assert_eq!(e("echo !^"), Ok(Some("echo commit".into())));
        assert_eq!(e("echo !*"), Ok(Some("echo commit -m 'one two'".into())));
        assert_eq!(e("ls !-2:2"), Ok(Some("ls /tmp/b.txt".into())));
        assert_eq!(e("cd !-2:$:h"), Ok(Some("cd /tmp".into())));
        assert_eq!(e("echo !-2:1:t:r"), Ok(Some("echo a".into())));
        assert_eq!(e("!-2:s/a.rs/c.rs/"), Ok(Some("cp src/c.rs /tmp/b.txt".into())));
        assert_eq!(e("echo !-2:7"), Err("7: bad word specifier".into()));
        assert_eq!(e("!ma:x"), Err("x: unrecognized history modifier".into()));
        assert_eq!(expand("!ma:p", &h), Ok(Some(Expanded { line: "make test".into(), print: true })));
    }

    #[test]
    fn без_розширення() {
        let h = history();
        let e = |line: &str| line_of(expand(line, &h));
        assert_eq!(e("echo 'a!!b'"), Ok(None), "в одинарних лапках");
        assert_eq!(e("echo a\\!!"), Ok(None), "екранований знак");
        assert_eq!(e("[ ! -f x ]"), Ok(None), "після ! пробіл");
        assert_eq!(e("echo hi!"), Ok(None), "у кінці рядка");
        assert_eq!(e("x!=y"), Ok(None));
        assert_eq!(e("cmd & pid=$!; wait $pid"), Ok(None), "змінна $!");
        assert_eq!(e("echo ${!arr[@]} /proc/$!/status"), Ok(None), "${{!…}}");
        assert_eq!(e("true !; false"), Ok(None), "порожній префікс");
    }
}
