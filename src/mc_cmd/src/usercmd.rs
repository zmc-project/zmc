//! Користувацькі команди (CMD-SPEC §6, `user-menu-commands.md`): виконувані
//! файли будь-якою мовою в каталогах команд. Про себе команда каже
//! директивами в коментарях перших рядків.

use std::path::{Path, PathBuf};

/// Як запускати (CI-6.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// У терміналі, як команда з командного рядка.
    #[default]
    Terminal,
    /// Тихо у фоні; вивід — лише при помилці (CM-5.5).
    Background,
}

/// Екран, з якого відкрито меню (директива `screens`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    FileManager,
    Editor,
    Viewer,
    Diff,
}

impl Screen {
    pub fn name(self) -> &'static str {
        match self {
            Screen::FileManager => "filemanager",
            Screen::Editor => "editor",
            Screen::Viewer => "viewer",
            Screen::Diff => "diff",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Screen::FileManager, Screen::Editor, Screen::Viewer, Screen::Diff]
            .into_iter()
            .find(|s| s.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserCommand {
    pub name: String,
    pub path: PathBuf,
    pub description: String,
    pub mode: Mode,
    /// `None` — усі екрани.
    pub screens: Option<Vec<Screen>>,
    /// Маски імені поточного файлу (shell-патерни); порожньо — будь-який.
    pub masks: Vec<String>,
    /// Лише коли є позначені файли.
    pub requires_tagged: bool,
}

impl UserCommand {
    /// Чи показувати пункт на екрані `screen`; `matches` — збіг маски з ім'ям.
    pub fn applies(
        &self,
        screen: Screen,
        file_name: Option<&str>,
        has_tagged: bool,
        matches: impl Fn(&str, &str) -> bool,
    ) -> bool {
        if self.screens.as_ref().is_some_and(|s| !s.contains(&screen)) {
            return false;
        }
        if self.requires_tagged && !has_tagged {
            return false;
        }
        if self.masks.is_empty() {
            return true;
        }
        file_name.is_some_and(|name| self.masks.iter().any(|mask| matches(mask, name)))
    }
}

/// Ім'я команди: `a–z 0–9 -`, з літери. Заміна `-` на `_` у клієнтах
/// (Python) однозначна, бо `_` в іменах нема.
pub fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Директиви з перших п'яти рядків: `<коментар> zmc: ключ = значення`.
fn directives(text: &str) -> Vec<(String, String)> {
    text.lines()
        .take(5)
        .filter_map(|line| {
            let line = line.trim_start();
            let rest = ["#", "//", "--"].iter().find_map(|c| line.strip_prefix(c))?;
            let rest = rest.trim_start().strip_prefix("zmc:")?;
            let (key, value) = rest.split_once('=')?;
            Some((key.trim().to_string(), value.trim().to_string()))
        })
        .collect()
}

/// Команда з файлу. Попередження — про невідомі директиви й значення.
pub fn load(path: &Path, warnings: &mut Vec<String>) -> Option<UserCommand> {
    let name = path.file_name()?.to_str()?.to_string();
    // Директиви — у перших рядках: читається лише початок файла (команда
    // може бути великим двійковим файлом).
    let head = std::fs::File::open(path)
        .and_then(|file| {
            use std::io::Read as _;
            let mut bytes = Vec::with_capacity(4096);
            file.take(4096).read_to_end(&mut bytes)?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        })
        .unwrap_or_default();
    let mut command = UserCommand {
        description: name.clone(),
        name,
        path: path.to_path_buf(),
        mode: Mode::default(),
        screens: None,
        masks: Vec::new(),
        requires_tagged: false,
    };
    let mut warn = |text: String| warnings.push(format!("{}: {text}", path.display()));
    for (key, value) in directives(&head) {
        match key.as_str() {
            "description" => command.description = value,
            "mode" => match value.as_str() {
                "terminal" => command.mode = Mode::Terminal,
                "background" => command.mode = Mode::Background,
                _ => warn(format!("unknown mode \"{value}\"")),
            },
            "screens" => {
                let mut screens = Vec::new();
                for name in value.split([' ', ',']).filter(|s| !s.is_empty()) {
                    match Screen::parse(name) {
                        Some(screen) => screens.push(screen),
                        None => warn(format!("unknown screen \"{name}\"")),
                    }
                }
                command.screens = Some(screens);
            }
            "match" => command.masks = value.split_whitespace().map(str::to_string).collect(),
            "requires" => match value.as_str() {
                "tagged" => command.requires_tagged = true,
                _ => warn(format!("unknown requirement \"{value}\"")),
            },
            _ => warn(format!("unknown directive \"{key}\"")),
        }
    }
    Some(command)
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    // `metadata` іде за симлінком: симлінк на виконуваний файл — теж команда.
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Команди з каталогів — від загальнішого до конкретнішого: команда
/// пізнішого каталогу перекриває однойменну з ранішого. Результат — за ім'ям.
pub fn scan(dirs: &[PathBuf], warnings: &mut Vec<String>) -> Vec<UserCommand> {
    let mut commands: Vec<UserCommand> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if !is_executable(&path) {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if !valid_name(name) {
                warnings.push(format!(
                    "{}: command names may contain only a-z, 0-9 and -",
                    path.display()
                ));
                continue;
            }
            if let Some(command) = load(&path, warnings) {
                commands.retain(|c| c.name != command.name);
                commands.push(command);
            }
        }
    }
    commands.sort_by(|a, b| a.name.cmp(&b.name));
    commands
}

/// Меню, вшите в бінарник; меню валізи зливається з ним (P-10.2).
pub const BUILTIN_MENU: &str = include_str!("../assets/menu");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn імена() {
        assert!(valid_name("pack-tagged"));
        assert!(valid_name("x2"));
        assert!(!valid_name("Pack"));
        assert!(!valid_name("pack_tagged"));
        assert!(!valid_name("-x"));
        assert!(!valid_name("2x"));
    }

    #[test]
    fn директиви() {
        let text = "#!/bin/sh\n# zmc: description = Pack\n// zmc: mode = background\n\
                    -- zmc: screens = filemanager, editor\n# zmc: match = *.c *.h\n\
                    # zmc: requires = tagged\n";
        let d = directives(text);
        assert_eq!(d.len(), 4, "лише перші п'ять рядків: {d:?}");
        assert_eq!(d[0], ("description".into(), "Pack".into()));
        assert_eq!(d[3], ("match".into(), "*.c *.h".into()));
    }

    #[test]
    fn умови_показу() {
        let command = UserCommand {
            name: "x".into(),
            path: PathBuf::new(),
            description: String::new(),
            mode: Mode::Terminal,
            screens: Some(vec![Screen::FileManager]),
            masks: vec!["*.c".into()],
            requires_tagged: false,
        };
        let glob = |mask: &str, name: &str| name.ends_with(mask.trim_start_matches('*'));
        assert!(command.applies(Screen::FileManager, Some("a.c"), false, glob));
        assert!(!command.applies(Screen::Editor, Some("a.c"), false, glob));
        assert!(!command.applies(Screen::FileManager, Some("a.h"), false, glob));
    }

    #[test]
    fn команди_пакета_мають_директиви() {
        let dir = Path::new(crate::SOURCE_COMMANDS);
        let mut warnings = Vec::new();
        let commands = scan(&[dir.to_path_buf()], &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!commands.is_empty());
        for command in &commands {
            let text = std::fs::read_to_string(&command.path).unwrap();
            assert!(directives(&text).iter().any(|(k, _)| k == "description"), "{}: нема опису", command.name);
        }
        let (lines, warnings) = crate::menu::parse(BUILTIN_MENU);
        assert!(warnings.is_empty(), "{warnings:?}");
        for line in lines {
            assert!(commands.iter().any(|c| c.name == line.command), "{}", line.command);
        }
    }
}
