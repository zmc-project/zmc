//! Які програми запустить рядок команди (SPEC §37 SH-5.4, SH-9.4): винятки
//! Runs — програми, вивід яких не зберігається. Аліаси, функції й змінні
//! розкриває сам Parent shell; тут — розбір нормалізованого тексту, обгортки
//! й рекурсія. Перенесено з `argy/research/runner/a/progs.py`.

use std::collections::HashSet;
use std::rc::Rc;

use crate::parent::Parent;

/// Слово або вкладений рядок `$(…)`, `` `…` ``, `<(…)`.
#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    Op(String),
    Sub(String),
    Redirect,
}

/// Обгортки: ключі з аргументом і скільки вільних слів перед командою
/// (`timeout ТРИВАЛІСТЬ`).
fn wrapper(name: &str) -> Option<(&'static [&'static str], usize)> {
    Some(match name {
        "sudo" => (&["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-U", "-T", "-R"], 0),
        "doas" => (&["-u", "-C"], 0),
        "env" => (&["-u", "-C", "-S"], 0),
        "nice" => (&["-n"], 0),
        "nohup" | "command" | "builtin" | "unbuffer" => (&[], 0),
        "time" => (&["-f", "-o"], 0),
        "timeout" => (&["-s", "-k", "--signal", "--kill-after"], 1),
        "stdbuf" => (&["-i", "-o", "-e"], 0),
        "ionice" => (&["-c", "-n", "-p"], 0),
        "chrt" | "taskset" => (&[], 1),
        "xargs" => (&["-a", "-d", "-E", "-I", "-L", "-n", "-P", "-s"], 0),
        "exec" => (&["-a"], 0),
        "strace" => (&["-o", "-e", "-p", "-s"], 0),
        _ => return None,
    })
}

const SEPARATORS: &[&str] = &["|", "||", "&&", "|&", ";;", ";", "&", "\n", "(", ")", "{", "}"];
const KEYWORDS: &[&str] = &["if", "then", "else", "elif", "do", "while", "until", "!", "{", "(", "time"];
const SKIP: &[&str] = &["fi", "done", "esac", "}", ")", "in"];

fn tokenize(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let slice = |a: usize, b: usize| chars[a..b.min(n)].iter().collect::<String>();
    // Вміст дужок від `(` на позиції j: (вміст, індекс після `)`).
    let paren = |j: usize| -> (String, usize) {
        let (mut depth, mut k, mut quote) = (0i32, j, None::<char>);
        while k < n {
            let c = chars[k];
            if let Some(q) = quote {
                if c == '\\' && q == '"' {
                    k += 2;
                    continue;
                }
                if c == q {
                    quote = None;
                }
            } else if c == '\'' || c == '"' {
                quote = Some(c);
            } else if c == '(' {
                depth += 1;
            } else if c == ')' {
                depth -= 1;
                if depth == 0 {
                    return (slice(j + 1, k), k + 1);
                }
            }
            k += 1;
        }
        (slice(j + 1, n), n)
    };
    let starts = |i: usize, s: &str| s.chars().enumerate().all(|(k, c)| chars.get(i + k) == Some(&c));
    let find = |from: usize, c: char| (from..n).find(|&k| chars[k] == c);
    let mut i = 0;
    macro_rules! flush {
        () => {
            if started {
                tokens.push(Token::Word(std::mem::take(&mut word)));
                started = false;
            }
        };
    }
    while i < n {
        let c = chars[i];
        if c == ' ' || c == '\t' {
            flush!();
            i += 1;
        } else if c == '\\' && i + 1 < n {
            word.push_str(&slice(i, i + 2));
            started = true;
            i += 2;
        } else if c == '\'' {
            let j = find(i + 1, '\'').unwrap_or(n);
            word.push_str(&slice(i, j + 1));
            started = true;
            i = j + 1;
        } else if c == '"' {
            let mut j = i + 1;
            while j < n && chars[j] != '"' {
                if chars[j] == '\\' {
                    j += 2;
                    continue;
                }
                if starts(j, "$(") && !starts(j, "$((") {
                    let (inner, k) = paren(j + 1);
                    tokens.push(Token::Sub(inner));
                    j = k;
                    continue;
                }
                if chars[j] == '`' {
                    let k = find(j + 1, '`').unwrap_or(n);
                    tokens.push(Token::Sub(slice(j + 1, k)));
                    j = k + 1;
                    continue;
                }
                j += 1;
            }
            word.push_str(&slice(i, j + 1));
            started = true;
            i = j + 1;
        } else if starts(i, "${") {
            let j = find(i, '}').unwrap_or(n - 1);
            word.push_str(&slice(i, j + 1));
            started = true;
            i = j + 1;
        } else if starts(i, "$((") {
            let (_, k) = paren(i + 1);
            word.push_str(&slice(i, k));
            started = true;
            i = k;
        } else if starts(i, "$(") || starts(i, "<(") || starts(i, ">(") {
            let (inner, k) = paren(i + 1);
            tokens.push(Token::Sub(inner));
            word.push_str("$SUB");
            started = true;
            i = k;
        } else if c == '`' {
            let k = find(i + 1, '`').unwrap_or(n);
            tokens.push(Token::Sub(slice(i + 1, k)));
            word.push_str("$SUB");
            started = true;
            i = k + 1;
        } else if c == '#' && !started {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
        } else if "|&;()\n{}".contains(c) {
            flush!();
            let two = slice(i, i + 2);
            if ["||", "&&", "|&", ";;"].contains(&two.as_str()) {
                tokens.push(Token::Op(two));
                i += 2;
            } else if c == '&' && chars.get(i + 1) == Some(&'>') {
                // `&>файл`: перенаправлення.
                i = skip_redirect(&chars, i);
                tokens.push(Token::Redirect);
            } else {
                tokens.push(Token::Op(c.to_string()));
                i += 1;
            }
        } else if c == '<' || c == '>' {
            // Номер дескриптора перед перенаправленням (`2>&1`) — не слово.
            if started && word.chars().all(|c| c.is_ascii_digit()) {
                word.clear();
                started = false;
            }
            flush!();
            i = skip_redirect(&chars, i);
            tokens.push(Token::Redirect);
        } else {
            word.push(c);
            started = true;
            i += 1;
        }
    }
    if started {
        tokens.push(Token::Word(word));
    }
    tokens
}

/// Перенаправлення разом із ціллю: індекс після нього.
fn skip_redirect(chars: &[char], i: usize) -> usize {
    let n = chars.len();
    let mut j = i;
    while j < n && "<>&|-0123456789".contains(chars[j]) {
        j += 1;
    }
    while j < n && (chars[j] == ' ' || chars[j] == '\t') {
        j += 1;
    }
    while j < n && !" \t\n;|&)".contains(chars[j]) {
        j += 1;
    }
    j
}

fn is_assignment(word: &str) -> bool {
    let mut chars = word.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') {
        return false;
    }
    let name: String = word.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    let rest = word.strip_prefix(name.as_str()).unwrap_or(word);
    let rest = match rest.strip_prefix('[') {
        Some(index) => index.split_once(']').map_or("", |(_, after)| after),
        None => rest,
    };
    rest.starts_with('=') || rest.starts_with("+=")
}

/// Прості команди (слова кожної) і вкладені рядки.
fn simple_commands(tokens: Vec<Token>) -> (Vec<Vec<String>>, Vec<String>) {
    let (mut commands, mut subs, mut current) = (Vec::new(), Vec::new(), Vec::new());
    for token in tokens {
        match token {
            Token::Sub(text) => subs.push(text),
            Token::Redirect => {}
            Token::Op(op) if SEPARATORS.contains(&op.as_str()) => {
                if !current.is_empty() {
                    commands.push(std::mem::take(&mut current));
                }
            }
            Token::Op(_) => {}
            Token::Word(word) => current.push(word),
        }
    }
    if !current.is_empty() {
        commands.push(current);
    }
    let mut out = Vec::new();
    for mut words in commands {
        while words.first().is_some_and(|w| KEYWORDS.contains(&w.as_str())) {
            let skip = if words[0] == "time" && words.get(1).is_some_and(|w| w == "-p") { 2 } else { 1 };
            words.drain(..skip.min(words.len()));
        }
        let Some(first) = words.first() else { continue };
        if SKIP.contains(&first.as_str()) || ["for", "select", "case", "function"].contains(&first.as_str()) || first.ends_with("()") {
            continue;
        }
        while words.first().is_some_and(|w| is_assignment(w)) {
            words.remove(0);
        }
        if !words.is_empty() {
            out.push(words);
        }
    }
    (out, subs)
}

fn unquote(word: &str) -> String {
    let bytes = word.as_bytes();
    if bytes.len() >= 2 && bytes[0] == bytes[bytes.len() - 1] && (bytes[0] == b'\'' || bytes[0] == b'"') {
        return word.get(1..word.len() - 1).unwrap_or_default().to_string();
    }
    word.replace('\\', "")
}

fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Обгортки геть: (обгортки, команда, рядки для рекурсії).
fn unwrap(mut words: &[String]) -> (Vec<String>, Option<String>, Vec<String>) {
    let (mut chain, mut strings) = (Vec::new(), Vec::new());
    while let Some(first) = words.first() {
        let word = unquote(first);
        let name = base(&word).to_string();
        if let Some((with_arg, free)) = wrapper(&name) {
            chain.push(name.clone());
            let mut i = 1;
            while i < words.len() {
                let arg = &words[i];
                if arg == "--" {
                    i += 1;
                    break;
                }
                if name == "env" && is_assignment(arg) {
                    i += 1;
                    continue;
                }
                if arg.starts_with('-') && arg != "-" {
                    i += if with_arg.contains(&arg.as_str()) { 2 } else { 1 };
                    continue;
                }
                break;
            }
            words = &words[(i + free).min(words.len())..];
            continue;
        }
        if name == "watch" {
            chain.push(name);
            let rest = &words[1..];
            let mut i = 0;
            while i < rest.len() && rest[i].starts_with('-') {
                i += if ["-n", "-d", "-g", "-x", "-q"].contains(&rest[i].as_str()) { 2 } else { 1 };
            }
            if i < rest.len() {
                strings.push(rest[i..].iter().map(|w| unquote(w)).collect::<Vec<_>>().join(" "));
            }
            return (chain, Some("watch".to_string()), strings);
        }
        if ["sh", "bash", "dash", "zsh"].contains(&name.as_str())
            && let Some(k) = words.iter().position(|w| w == "-c")
            && let Some(text) = words.get(k + 1)
        {
            strings.push(unquote(text));
        }
        return (chain, Some(word), strings);
    }
    (chain, None, strings)
}

/// Програма, яку запустить рядок: як набрано і справжнє ім'я файла.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub word: String,
    pub real: String,
}

/// Програми рядка `line` за допомогою Parent shell.
pub async fn programs(parent: &Rc<Parent>, line: &str) -> Option<Vec<Program>> {
    if !syntax_ok(line).await {
        return None;
    }
    let mut seen = HashSet::new();
    Some(analyze(parent, line.to_string(), 0, &mut seen).await)
}

/// Рядок синтаксично цілий: `bash -n` окремим процесом, рядок — через stdin.
async fn syntax_ok(line: &str) -> bool {
    let line = format!("{line}\n");
    crate::vfs_calls::blocking(move || {
        use std::io::Write as _;
        let mut child = std::process::Command::new("bash")
            .arg("-n")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(mc_vfs::VfsError::from)?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(line.as_bytes());
        }
        Ok(child.wait().is_ok_and(|status| status.success()))
    })
    .await
    .unwrap_or(false)
}

fn analyze<'a>(parent: &'a Rc<Parent>, line: String, depth: usize, seen: &'a mut HashSet<String>) -> futures::future::LocalBoxFuture<'a, Vec<Program>> {
    Box::pin(async move {
        let mut found = Vec::new();
        if depth > 6 {
            return found;
        }
        let Some(normalized) = parent.normalize(&line).await else {
            return found;
        };
        let (commands, subs) = simple_commands(tokenize(&normalized));
        let mut pending = Vec::new();
        let mut strings = Vec::new();
        for words in &commands {
            let (chain, command, more) = unwrap(words);
            pending.extend(chain.iter().cloned());
            strings.extend(more);
            if let Some(command) = command
                && chain.last() != Some(&command)
            {
                pending.push(command);
            }
        }
        strings.extend(subs);
        for text in strings {
            found.extend(analyze(parent, text, depth + 1, seen).await);
        }
        let names: Vec<String> = {
            let mut names: Vec<String> = pending.iter().map(|w| unquote(w)).filter(|w| !w.starts_with('$')).collect();
            names.sort();
            names.dedup();
            names
        };
        let info = parent.resolve(&names).await;
        for word in pending {
            let word = unquote(&word);
            if let Some(name) = variable_name(&word) {
                let value = parent.variable(&name.0).await.map(|v| String::from_utf8_lossy(&v).into_owned()).filter(|v| !v.is_empty()).or(name.1);
                if let Some(value) = value {
                    found.extend(analyze(parent, value, depth + 1, seen).await);
                }
                continue;
            }
            let Some(resolved) = info.iter().find(|r| r.name == word) else { continue };
            match resolved.kind.as_str() {
                "function" => {
                    if seen.insert(word.clone()) {
                        found.extend(analyze(parent, resolved.body.clone(), depth + 1, seen).await);
                    }
                }
                // Аліас уже розкрито в тексті; ім'я, що лишилось, — файл з `PATH`
                // (`alias ls='ls --color'`).
                "builtin" | "keyword" => {}
                _ if !resolved.path.is_empty() => {
                    let real = if resolved.real.is_empty() { &resolved.path } else { &resolved.real };
                    found.push(Program { word: base(&word).to_string(), real: base(real).to_string() });
                }
                _ => {}
            }
        }
        found
    })
}

/// `$X`, `${X}`, `${X:-за замовчуванням}`: ім'я і запасне значення.
fn variable_name(word: &str) -> Option<(String, Option<String>)> {
    let rest = word.strip_prefix('$')?;
    let (inner, braced) = match rest.strip_prefix('{') {
        Some(inner) => (inner.strip_suffix('}')?, true),
        None => (rest, false),
    };
    let name: String = inner.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    if name.is_empty() || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let tail = inner.strip_prefix(name.as_str()).unwrap_or_default();
    if tail.is_empty() {
        return Some((name, None));
    }
    if braced && let Some(default) = tail.strip_prefix(":-").or_else(|| tail.strip_prefix('-')) {
        return Some((name, Some(default.to_string())));
    }
    None
}

/// Якась програма рядка — зі списку, як набрано чи справжнім іменем
/// (SH-5.3, SH-9.4).
pub fn listed(found: &[Program], list: &[String]) -> bool {
    found.iter().any(|program| list.iter().any(|name| *name == program.word || *name == program.real))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(text: &str) -> Vec<Vec<String>> {
        simple_commands(tokenize(text)).0
    }

    #[test]
    fn прості_команди() {
        assert_eq!(commands("make && ./run; htop"), vec![vec!["make"], vec!["./run"], vec!["htop"]]);
        assert_eq!(commands("FOO=1 git diff | less"), vec![vec!["git", "diff"], vec!["less"]]);
        assert_eq!(commands("ls | grep x 2>&1 >/dev/null"), vec![vec!["ls"], vec!["grep", "x"]]);
        assert_eq!(commands("if true; then\n    less x;\nfi"), vec![vec!["true"], vec!["less", "x"]]);
    }

    #[test]
    fn вкладені_рядки() {
        let (_, subs) = simple_commands(tokenize("vi $(git ls-files | head -1)"));
        assert_eq!(subs, vec!["git ls-files | head -1"]);
        let (_, subs) = simple_commands(tokenize("cat <(top -b -n1) | grep x"));
        assert_eq!(subs, vec!["top -b -n1"]);
    }

    #[test]
    fn обгортки() {
        let words = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert_eq!(unwrap(&words("sudo -u root -E vi /etc/hosts")).1.as_deref(), Some("vi"));
        assert_eq!(unwrap(&words("env FOO=1 nice -n5 top")).1.as_deref(), Some("top"));
        assert_eq!(unwrap(&words("timeout 5 less f")).1.as_deref(), Some("less"));
        let (_, command, strings) = unwrap(&words("watch -n1 df -h"));
        assert_eq!((command.as_deref(), strings), (Some("watch"), vec!["df -h".to_string()]));
        let (_, _, strings) = unwrap(&["bash".into(), "-c".into(), "'vi x'".into()]);
        assert_eq!(strings, vec!["vi x"]);
    }

    #[test]
    fn змінні() {
        assert_eq!(variable_name("$EDITOR"), Some(("EDITOR".into(), None)));
        assert_eq!(variable_name("${PAGER:-more}"), Some(("PAGER".into(), Some("more".into()))));
        assert_eq!(variable_name("$1"), None);
    }

    #[test]
    fn список() {
        let found = [Program { word: "vi".into(), real: "vim.tiny".into() }];
        assert!(listed(&found, &["vim.tiny".into()]));
        assert!(!listed(&found, &["htop".into()]));
    }
}
