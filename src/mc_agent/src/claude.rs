//! Проєкти й chats термінального Claude Code на хості табору: щоб людина,
//! яка вже працювала з Claude Code в каталозі, взяла цей проєкт і його chats
//! у ZMC (DR-129). Claude Code тримає транскрипти в
//! `<конфіг>/projects/<шлях каталогу, де все, крім літер і цифр, — «-»>/<сесія>.jsonl`,
//! кожен рядок — JSON, з `cwd` і повідомленнями. Функції блокуючі.

use std::path::{Path, PathBuf};

/// Каталог конфігу Claude Code: `CLAUDE_CONFIG_DIR`, інакше `~/.claude`.
pub fn config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude"))
}

/// Каталог, як його записує Claude Code: зі розгорнутими симлінками
/// (`/home/x` → `/home/y`). Каталогу нема (проєкт переїхав) — як є.
pub fn real(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// Ім'я каталогу проєкту в `projects/` — за справжнім шляхом каталогу.
pub fn encode(dir: &Path) -> String {
    // Дефіс на одиницю UTF-16 (Claude Code міняє регуляркою JS без `u`):
    // знак за межами BMP — два.
    let mut code = String::new();
    for c in real(dir).to_string_lossy().chars() {
        if c.is_ascii_alphanumeric() {
            code.push(c);
        } else {
            code.extend(std::iter::repeat_n('-', c.len_utf16()));
        }
    }
    code
}

/// Chat Claude Code: сесія, назва як у `/resume` (CS-5.2), коли востаннє
/// змінювався (секунди Unix).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chat {
    pub session: String,
    pub title: String,
    pub updated: u64,
}

/// Chats Claude Code каталогу `dir`, від свіжих до старих.
pub fn chats(config: &Path, dir: &Path) -> Vec<Chat> {
    chats_in(&folder(config, dir))
}

/// Каталог транскриптів chats каталогу `dir` у Claude Code.
pub fn folder(config: &Path, dir: &Path) -> PathBuf {
    config.join("projects").join(encode(dir))
}

/// Chat `session` відкритий у Claude Code на хості (реєстр живих сесій).
pub fn is_live(config: &Path, session: &str) -> bool {
    live(config).iter().any(|live| live.session == session)
}

fn chats_in(folder: &Path) -> Vec<Chat> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut chats: Vec<Chat> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|entry| {
            let path = entry.path();
            let session = path.file_stem()?.to_string_lossy().into_owned();
            let updated = entry
                .metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            // Порожній chat (без відповіді агента) — не chat (CS-5.3).
            let title = describe(&path, &session)?;
            Some(Chat { session, title, updated })
        })
        .collect();
    chats.sort_by(|a, b| b.updated.cmp(&a.updated));
    chats
}

/// Chat `session` каталогу `dir` прибрати з Claude Code: транскрипт і
/// каталог сесії поруч (вкладені агенти), якщо він є.
pub fn delete(config: &Path, dir: &Path, session: &str) -> std::io::Result<()> {
    delete_in(config, &folder(config, dir), session)
}

/// `delete` chat `session`, чий каталог транскриптів `folder` уже знайдено.
pub fn delete_in(config: &Path, folder: &Path, session: &str) -> std::io::Result<()> {
    match std::fs::remove_file(folder.join(format!("{session}.jsonl"))) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    // Каталог сесії й копії файлів для `/rewind` — теж дані chat (CS-3.6).
    for extra in [folder.join(session), config.join("file-history").join(session)] {
        if extra.is_dir() {
            std::fs::remove_dir_all(extra)?;
        }
    }
    Ok(())
}

/// Рядки транскрипту по одному: шукане зазвичай на початку, а транскрипт
/// буває на сотні мегабайт (codeReview261002 #29). Рядок не в UTF-8 —
/// пропускається, а не губить увесь chat.
fn lines(path: &Path) -> Option<impl Iterator<Item = String>> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    Some(std::io::BufReader::new(file).split(b'\n').map_while(Result::ok).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

/// Скільки байтів голови й хвоста транскрипту читається для списку chats
/// (CS-5.2): великий chat не читається цілком, як і в самому Claude Code.
const PEEK: u64 = 256 * 1024;

/// Назва chat, як у `/resume` (CS-3.7, CS-5.2): `/rename`, інакше назва від
/// агента, інакше підсумок, інакше перше повідомлення людини, інакше перші 8
/// знаків сесії. `None` — chat порожній: жодної відповіді агента (CS-5.3).
fn describe(path: &Path, session: &str) -> Option<String> {
    use std::io::{Read as _, Seek as _};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut head = Vec::new();
    (&mut file).take(PEEK).read_to_end(&mut head).ok()?;
    let tail = if len > PEEK {
        let mut tail = Vec::new();
        file.seek(std::io::SeekFrom::Start(len - PEEK)).ok()?;
        file.read_to_end(&mut tail).ok()?;
        tail
    } else {
        head.clone()
    };
    // Обрізані рядки на межах голови й хвоста — не записи.
    let head = String::from_utf8_lossy(&head);
    let head_lines: Vec<&str> = if len > PEEK { head.lines().collect::<Vec<_>>().split_last().map(|(_, rest)| rest.to_vec()).unwrap_or_default() } else { head.lines().collect() };
    let tail = String::from_utf8_lossy(&tail);
    let tail_lines: Vec<&str> = if len > PEEK { tail.lines().skip(1).collect() } else { tail.lines().collect() };
    let talk = len > PEEK || head_lines.iter().any(|line| line.contains("\"type\":\"assistant\""));
    if !talk {
        return None;
    }
    let last = |kind: &str, field: &str| {
        let marker = format!("\"type\":\"{kind}\"");
        tail_lines.iter().rev().filter(|line| line.contains(&marker)).find_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            (value.get("type")?.as_str()? == kind).then_some(())?;
            let text = value.get(field)?.as_str()?.trim();
            (!text.is_empty()).then(|| text.to_string())
        })
    };
    let custom = std::fs::read_to_string(path.with_extension("").join("custom-title.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| Some(value.get("customTitle")?.as_str()?.trim().to_string()))
        .filter(|title| !title.is_empty());
    let title = last("custom-title", "customTitle")
        .or(custom)
        .or_else(|| last("ai-title", "aiTitle"))
        .or_else(|| last("summary", "summary"))
        .or_else(|| head_lines.iter().find_map(|line| user_prompt(line)))
        .unwrap_or_else(|| session.chars().take(8).collect());
    Some(title)
}

/// Сесії chats каталогу `dir`, у назві чи транскрипті яких є `text`, без
/// урахування регістру (CS-5.5). Транскрипт читається рядок за рядком.
pub fn search(config: &Path, dir: &Path, text: &str) -> Vec<String> {
    let needle = text.to_lowercase();
    chats(config, dir)
        .into_iter()
        .filter(|chat| {
            chat.title.to_lowercase().contains(&needle)
                || lines(&transcript_file(config, dir, &chat.session)).is_some_and(|mut lines| lines.any(|line| line.to_lowercase().contains(&needle)))
        })
        .map(|chat| chat.session)
        .collect()
}

/// Скрипт переносу chats (CS-7.2): поруч із бінарником (Opsbox на
/// віддаленому хості, P-9.3), у пакеті — `../share/zmc/claude-move`, без
/// пакета — у сирцях.
pub fn move_script() -> PathBuf {
    let exe = std::env::current_exe().ok();
    let beside = exe.as_deref().and_then(|exe| Some(exe.parent()?.join("claude-move")));
    let packaged = exe.as_deref().and_then(|exe| Some(exe.parent()?.parent()?.join("share/zmc/claude-move")));
    [beside, packaged]
        .into_iter()
        .flatten()
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/claude-move")))
}

/// Chats директорії `from` — до `to` скриптом `claude-move` (CS-7.1). Його
/// вивід — рядок на chat; код 1 (щось пропущено) — не помилка.
pub fn move_chats(config: &Path, from: &Path, to: &Path) -> std::io::Result<String> {
    let output = std::process::Command::new("bash")
        .arg(move_script())
        .arg(from)
        .arg(to)
        .env("CLAUDE_CONFIG_DIR", config)
        .output()?;
    match output.status.code() {
        Some(0 | 1) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        _ => Err(std::io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_string())),
    }
}

/// Повідомлення людини з рядка транскрипту — так, як його показує Claude
/// Code: команда (`<command-name>`) — `/команда аргументи`, команда shell
/// (`<bash-input>`) — `! команда`. Службове (нагадування, вивід команд) —
/// `None`.
fn user_prompt(line: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    if value.get("type")?.as_str()? != "user" || value.get("isMeta").and_then(|m| m.as_bool()) == Some(true) {
        return None;
    }
    let content = value.get("message")?.get("content")?;
    let text = match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .find(|item| item.get("type").and_then(|t| t.as_str()) == Some("text"))?
            .get("text")?
            .as_str()?
            .to_string(),
        _ => return None,
    };
    // Вивід команди назвою chat не буває.
    if ["<bash-stdout>", "<bash-stderr>", "<local-command-stdout>"].iter().any(|t| text.trim_start().starts_with(t)) {
        return None;
    }
    let shown = shown_text(&text)?;
    let shown = shown.lines().next().unwrap_or_default().trim().to_string();
    (!shown.is_empty()).then_some(shown)
}

/// Текст повідомлення людини з розміткою Claude Code — так, як його показує
/// `claude` у терміналі (SPEC agent-screen AS-5.1): команда — `/команда
/// аргументи`, команда shell — `! команда`, її вивід — сам вивід, без тегів.
/// `None` — службове, що людині не показується (нагадування, порожній вивід).
pub fn shown_text(text: &str) -> Option<String> {
    let text = text.trim();
    let tag = |name: &str| {
        let open = format!("<{name}>");
        let (_, after) = text.split_once(&open)?;
        let (inner, _) = after.split_once(&format!("</{name}>"))?;
        Some(inner.trim_end().to_string())
    };
    let shown = if text.starts_with("<command-name>") {
        let name = tag("command-name")?;
        match tag("command-args").filter(|args| !args.trim().is_empty()) {
            Some(args) => format!("{name} {}", args.trim()),
            None => name.trim().to_string(),
        }
    } else if text.starts_with("<bash-input>") {
        format!("! {}", tag("bash-input")?.trim())
    } else if text.starts_with("<bash-stdout>") || text.starts_with("<bash-stderr>") {
        let out = [tag("bash-stdout"), tag("bash-stderr")].into_iter().flatten().filter(|t| !t.is_empty()).collect::<Vec<_>>();
        out.join("\n")
    } else if text.starts_with("<local-command-stdout>") {
        tag("local-command-stdout")?
    } else if text.starts_with('<') {
        return None;
    } else {
        text.to_string()
    };
    (!shown.trim().is_empty()).then_some(shown)
}

/// Транскрипт chat `session` каталогу `dir` у Claude Code.
pub fn transcript_file(config: &Path, dir: &Path, session: &str) -> PathBuf {
    config.join("projects").join(encode(dir)).join(format!("{session}.jsonl"))
}

/// `claude` на хості (CS-4.4): у `PATH`, інакше там, куди його кладе
/// офіційний встановлювач (`~/.local/bin`).
pub fn available() -> Option<PathBuf> {
    let output = std::process::Command::new("sh").args(["-c", "command -v claude"]).output().ok()?;
    let found = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if found.is_absolute() && found.is_file() {
        return Some(found);
    }
    let local = PathBuf::from(std::env::var_os("HOME")?).join(".local/bin/claude");
    local.is_file().then_some(local)
}

/// Логін Claude Code з машини людини (A-6.2): `<конфіг>/.credentials.json`,
/// права 0600; наявний не чіпається.
pub fn place_credentials(config: &Path, credentials: &[u8]) -> std::io::Result<()> {
    let path = config.join(".credentials.json");
    if credentials.is_empty() || path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(config)?;
    mc_paths::atomic::write_private(&path, credentials)
}

/// Жива сесія Claude Code на хості (CS-3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Live {
    pub session: String,
    pub cwd: PathBuf,
    pub pid: u32,
}

/// Живі сесії з реєстру `<конфіг>/sessions/<pid>.json`: процес є і його час
/// старту збігається з `procStart` (інакше pid уже чужий).
pub fn live(config: &Path) -> Vec<Live> {
    let Ok(entries) = std::fs::read_dir(config.join("sessions")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            let value: serde_json::Value = serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
            let pid = value.get("pid")?.as_u64()? as u32;
            let session = value.get("sessionId")?.as_str()?.to_string();
            let started = value.get("procStart")?.as_str()?.to_string();
            (proc_start(pid)? == started).then(|| Live {
                session,
                cwd: PathBuf::from(value.get("cwd").and_then(|v| v.as_str()).unwrap_or_default()),
                pid,
            })
        })
        .collect()
}

/// Час старту процесу (поле 22 `/proc/<pid>/stat`), як його пише Claude Code.
fn proc_start(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Назва процесу в дужках може мати пробіли: поля — після останньої `)`.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(19).map(str::to_string)
}

/// Старі знімки з транскрипту chat на хості (CS-5.7): скільки прибрано,
/// довжини до й після. `dry_run` — лише порахувати.
pub fn strip(config: &Path, dir: &Path, session: &str, dry_run: bool) -> std::io::Result<(usize, u64, u64)> {
    strip_in(config, &folder(config, dir), session, dry_run)
}

/// `strip` chat `session`, чий каталог транскриптів `folder` уже знайдено.
pub fn strip_in(config: &Path, folder: &Path, session: &str, dry_run: bool) -> std::io::Result<(usize, u64, u64)> {
    let path = folder.join(format!("{session}.jsonl"));
    let bytes = std::fs::read(&path)?;
    let (stripped, removed) = crate::transcript::strip_images(&bytes);
    if removed > 0 && !dry_run {
        // Між пробним проходом і цим chat могли відкрити: дописане ним
        // загубилось би при заміні файла.
        if live(config).iter().any(|live| live.session == session) {
            return Err(std::io::Error::other("the chat is open"));
        }
        // Права — від оригіналу (транскрипт 0600), тимчасовий файл — 0600 від
        // створення й прибирається при помилці (codeReview261006 WGF #60).
        mc_paths::atomic::write_atomic(&path, &stripped)?;
    }
    Ok((removed, bytes.len() as u64, stripped.len() as u64))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    #[test]
    fn живі_сесії_за_часом_старту() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let me = std::process::id();
        let started = proc_start(me).unwrap();
        std::fs::write(sessions.join(format!("{me}.json")), format!(r#"{{"pid":{me},"sessionId":"s1","cwd":"/x","procStart":"{started}"}}"#)).unwrap();
        std::fs::write(sessions.join("1.json"), r#"{"pid":1,"sessionId":"s2","cwd":"/y","procStart":"0"}"#).unwrap();
        let live = live(dir.path());
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].session, "s1");
    }

    fn transcript(config: &Path, dir: &Path, session: &str, message: &str) {
        let folder = config.join("projects").join(encode(dir));
        std::fs::create_dir_all(&folder).unwrap();
        let lines = [
            serde_json::json!({"type": "user", "isMeta": true, "cwd": dir, "message": {"role": "user", "content": "<local-command>"}}),
            serde_json::json!({"type": "user", "cwd": dir, "message": {"role": "user", "content": [{"type": "text", "text": message}]}}),
            serde_json::json!({"type": "assistant", "cwd": dir, "message": {"content": [{"type": "text", "text": format!("edited {}/a.rs", dir.display())}]}}),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(folder.join(format!("{session}.jsonl")), text).unwrap();
    }

    #[test]
    fn chats_каталогу_й_переїзд() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("claude");
        let old = root.path().join("old/proj");
        // Кирилиця й емодзі: код каталогу — дефіс на одиницю UTF-16.
        let new = root.path().join("нові😀/proj");
        std::fs::create_dir_all(&new).unwrap();
        transcript(&config, &old, "s1", "fix the build");
        let folder = config.join("projects").join(encode(&old));
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(folder.join("s1.jsonl"), std::fs::Permissions::from_mode(0o600)).unwrap();
        transcript(&config, &root.path().join("gone/other"), "s2", "other");
        assert!(chats(&config, &new).is_empty());
        assert_eq!(chats(&config, &old)[0].title, "fix the build");
        let out = move_chats(&config, &old, &new).unwrap();
        assert!(out.contains("moved s1"), "{out}");
        let chats = chats(&config, &new);
        assert_eq!(chats[0].session, "s1");
        let moved = std::fs::read_to_string(config.join("projects").join(encode(&new)).join("s1.jsonl")).unwrap();
        let new_real = real(&new).display().to_string();
        assert!(moved.contains(&format!("edited {new_real}/a.rs")), "{moved}");
        assert!(!moved.contains(&old.display().to_string()));
        let mode = std::fs::metadata(config.join("projects").join(encode(&new)).join("s1.jsonl")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "права транскрипту — від оригіналу");
        assert!(!config.join("projects").join(encode(&old)).exists(), "старий каталог chats — геть");
    }

    #[test]
    fn видалення_chat_разом_із_копіями_файлів() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("claude");
        let dir = root.path().join("proj");
        transcript(&config, &dir, "s1", "hello");
        transcript(&config, &dir, "s2", "other");
        let history = config.join("file-history");
        std::fs::create_dir_all(history.join("s1")).unwrap();
        std::fs::create_dir_all(history.join("s2")).unwrap();
        delete(&config, &dir, "s1").unwrap();
        assert!(!config.join("projects").join(encode(&dir)).join("s1.jsonl").exists());
        assert!(!history.join("s1").exists(), "копії для /rewind — теж дані chat");
        assert!(history.join("s2").exists(), "чужий chat не чіпається");
    }

    #[test]
    fn код_каталогу_як_у_claude_code() {
        // `path.replace(/[^a-zA-Z0-9]/g, "-")` над рядком UTF-16.
        assert_eq!(encode(Path::new("/неіснуючий/x😀y")), "------------x--y");
    }

    #[test]
    fn назви_як_у_resume() {
        let line = |content: &str| serde_json::json!({"type": "user", "message": {"content": content}}).to_string();
        assert_eq!(user_prompt(&line("<command-name>/exit</command-name>\n <command-message>exit</command-message>\n <command-args></command-args>")).as_deref(), Some("/exit"));
        assert_eq!(user_prompt(&line("<command-name>/changelog</command-name><command-args>0.6.2</command-args>")).as_deref(), Some("/changelog 0.6.2"));
        assert_eq!(user_prompt(&line("<bash-input>ls</bash-input>")).as_deref(), Some("! ls"));
        assert_eq!(user_prompt(&line("<bash-stdout>x</bash-stdout>")), None);
        assert_eq!(shown_text("<bash-stdout>a\nb</bash-stdout><bash-stderr></bash-stderr>").as_deref(), Some("a\nb"));
        assert_eq!(shown_text("<local-command-caveat>Caveat</local-command-caveat>"), None);
        assert_eq!(shown_text("<local-command-stdout></local-command-stdout>"), None);
        assert_eq!(user_prompt(&line("@SPEC.md\nmore")).as_deref(), Some("@SPEC.md"));
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("abcdef0123.jsonl");
        let answer = serde_json::json!({"type": "assistant", "message": {"content": "ok"}}).to_string();
        let write = |lines: &[String]| std::fs::write(&path, lines.join("\n")).unwrap();
        write(&[line("first prompt")]);
        assert_eq!(describe(&path, "abcdef0123"), None, "без відповіді агента — порожній");
        write(&[line("first prompt"), answer.clone()]);
        assert_eq!(describe(&path, "abcdef0123").as_deref(), Some("first prompt"));
        let record = |kind: &str, field: &str, text: &str| serde_json::json!({"type": kind, field: text}).to_string();
        write(&[line("first prompt"), answer.clone(), record("summary", "summary", "sum")]);
        assert_eq!(describe(&path, "abcdef0123").as_deref(), Some("sum"));
        write(&[line("first prompt"), answer.clone(), record("ai-title", "aiTitle", "ai"), record("summary", "summary", "sum")]);
        assert_eq!(describe(&path, "abcdef0123").as_deref(), Some("ai"));
        write(&[line("first prompt"), answer.clone(), record("custom-title", "customTitle", "old"), record("ai-title", "aiTitle", "ai"), record("custom-title", "customTitle", "main chat")]);
        assert_eq!(describe(&path, "abcdef0123").as_deref(), Some("main chat"));
        write(&[line("<bash-stdout>x</bash-stdout>"), answer.clone()]);
        assert_eq!(describe(&path, "abcdef0123").as_deref(), Some("abcdef01"));
    }

    #[test]
    fn каталог_через_симлінк() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("claude");
        let real_dir = root.path().join("home12/proj");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::os::unix::fs::symlink(root.path().join("home12"), root.path().join("home")).unwrap();
        let link = root.path().join("home/proj");
        // Claude Code пише транскрипт за справжнім шляхом.
        transcript(&config, &std::fs::canonicalize(&real_dir).unwrap(), "s1", "hello");
        assert_eq!(chats(&config, &link)[0].session, "s1", "той самий проєкт через симлінк");
    }
}
