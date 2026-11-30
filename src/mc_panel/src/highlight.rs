//! Підсвітка імен за групами — `lib/filehighlight` MC.
//!
//! Файл `filehighlight.ini`: секція — група, у ній `type=`, `regexp=`,
//! `extensions=` (і `extensions_case=`). Фільтри перевіряються в порядку
//! файлу, перший збіг дає групу (`mc_fhl_get_color`).

use std::path::Path;

use mc_theme::FileGroup;
use regex::{Regex, RegexBuilder};

use crate::{EntryKind, FileEntry};

/// Вбудований `filehighlight.ini` MC — коли ні свого, ні системного нема.
const BUILTIN: &str = include_str!("../assets/filehighlight.ini");

/// Ім'я файлу (`MC_FHL_INI_FILE`).
pub const FILE_NAME: &str = "filehighlight.ini";

/// `mc_flhgh_ftype_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileType {
    File,
    FileExe,
    Dir,
    LinkDir,
    Link,
    Hardlink,
    Symlink,
    StaleLink,
    Device,
    DeviceBlock,
    DeviceChar,
    Special,
    SpecialSocket,
    SpecialFifo,
    SpecialDoor,
}

impl FileType {
    fn parse(name: &str) -> Option<Self> {
        use FileType::*;
        Some(match name {
            "FILE" => File,
            "FILE_EXE" => FileExe,
            "DIR" => Dir,
            "LINK_DIR" => LinkDir,
            "LINK" => Link,
            "HARDLINK" => Hardlink,
            "SYMLINK" => Symlink,
            "STALE_LINK" => StaleLink,
            "DEVICE" => Device,
            "DEVICE_BLOCK" => DeviceBlock,
            "DEVICE_CHAR" => DeviceChar,
            "SPECIAL" => Special,
            "SPECIAL_SOCKET" => SpecialSocket,
            "SPECIAL_FIFO" => SpecialFifo,
            "SPECIAL_DOOR" => SpecialDoor,
            _ => return None,
        })
    }

    /// `mc_fhl_get_color_filetype`.
    fn matches(self, e: &FileEntry) -> bool {
        use FileType::*;
        let is_file = e.kind == EntryKind::File;
        let is_link = e.kind == EntryKind::Symlink;
        let is_hlink = e.nlink > 1;
        let link_to_dir = is_link && e.link_is_dir;
        let socket = e.kind == EntryKind::Socket;
        let fifo = e.kind == EntryKind::Fifo;
        match self {
            File => is_file,
            FileExe => is_file && e.mode & 0o111 != 0,
            Dir => e.kind == EntryKind::Dir || link_to_dir,
            LinkDir => link_to_dir,
            Link => is_link || is_hlink,
            Hardlink => is_hlink,
            Symlink => is_link,
            // Для не-посилань MC вважає «битим» усе, що не звичайний файл.
            StaleLink => {
                if is_link {
                    e.stale_link
                } else {
                    !is_file
                }
            }
            Device => matches!(e.kind, EntryKind::CharDev | EntryKind::BlockDev),
            DeviceBlock => e.kind == EntryKind::BlockDev,
            DeviceChar => e.kind == EntryKind::CharDev,
            Special => socket || fifo,
            SpecialSocket => socket,
            SpecialFifo => fifo,
            SpecialDoor => false,
        }
    }
}

#[derive(Clone, Debug)]
enum Test {
    Type(FileType),
    Name(Regex),
}

#[derive(Clone, Debug)]
struct Filter {
    group: FileGroup,
    test: Test,
}

/// Розібрані правила підсвітки (`mc_fhl_t`).
#[derive(Clone, Debug)]
pub struct Highlight {
    filters: Vec<Filter>,
}

impl Default for Highlight {
    fn default() -> Self {
        Self::parse(BUILTIN)
    }
}

impl Highlight {
    /// `mc_fhl_parse_ini_file`: у кожній секції — фільтр типу, регулярний
    /// вираз, розширення, саме в такому порядку.
    pub fn parse(text: &str) -> Self {
        let mut filters = Vec::new();
        for (name, keys) in ini_groups(text) {
            let group = FileGroup::from_name(&name);
            let get = |key: &str| keys.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
            if let Some(kind) = get("type").and_then(FileType::parse) {
                filters.push(Filter {
                    group,
                    test: Test::Type(kind),
                });
            }
            if let Some(regexp) = get("regexp").filter(|r| !r.is_empty())
                && let Ok(regex) = Regex::new(regexp)
            {
                filters.push(Filter {
                    group,
                    test: Test::Name(regex),
                });
            }
            if let Some(exts) = get("extensions") {
                let alternatives: Vec<String> = exts
                    .split(';')
                    .filter(|e| !e.is_empty())
                    .map(regex::escape)
                    .collect();
                let case = get("extensions_case").is_some_and(|v| v == "true" || v == "1");
                if !alternatives.is_empty()
                    && let Ok(regex) = RegexBuilder::new(&format!(".*\\.({})$", alternatives.join("|")))
                        .case_insensitive(!case)
                        .build()
                {
                    filters.push(Filter {
                        group,
                        test: Test::Name(regex),
                    });
                }
            }
        }
        Self { filters }
    }

    /// `mc_fhl_init_from_standard_files`: свій файл у каталозі конфігу,
    /// інакше вшитий (перенесений з MC `script/vendor-mc-rules.sh`). Файли MC
    /// у системі не читаються (PRD §1.4).
    pub fn load(config_dir: &Path) -> Self {
        std::fs::read_to_string(config_dir.join(FILE_NAME))
            .map_or_else(|_| Self::default(), |text| Self::parse(&text))
    }

    /// Текст вбудованого файлу — для `check_for_default`.
    pub fn builtin_text() -> &'static str {
        BUILTIN
    }

    /// `mc_fhl_get_color`: група першого фільтра, що підійшов.
    pub fn group(&self, entry: &FileEntry) -> FileGroup {
        let name = entry.display_name();
        self.filters
            .iter()
            .find(|f| match &f.test {
                Test::Type(kind) => kind.matches(entry),
                Test::Name(regex) => regex.is_match(&name),
            })
            .map_or(FileGroup::Normal, |f| f.group)
    }
}

/// Розбір ini в дусі `GKeyFile`: секції в порядку файлу, ключі з
/// розекрануванням `\\`, `\s`, `\t`, `\n`, `\r`.
fn ini_groups(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut groups: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        // Коментар `GKeyFile` — лише `#`.
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            groups.push((name.to_string(), Vec::new()));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if let Some((_, keys)) = groups.last_mut() {
            keys.push((key.trim().to_string(), unescape(value.trim())));
        }
    }
    groups
}

/// Як `mc.ext.ini` (`mc_ext`, DR-071): відоме екранування GLib —
/// розкривається, невідоме лишається як написане — `\.` у регулярці так і
/// лишається крапкою-літерою, а не будь-яким знаком.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn екранування_як_у_mc_ext_ini() {
        assert_eq!(unescape(r"\.bak$ a\sb c\\d"), r"\.bak$ a b c\d");
    }

    fn entry(name: &str, kind: EntryKind, mode: u32) -> FileEntry {
        let mut e = FileEntry::for_test(name, kind);
        e.mode = mode;
        e.nlink = 1;
        e
    }

    #[test]
    fn групи_вбудованого_файлу() {
        let fhl = Highlight::default();
        assert_eq!(fhl.group(&entry("a.tar.gz", EntryKind::File, 0o644)), FileGroup::Archive);
        assert_eq!(fhl.group(&entry("A.ZIP", EntryKind::File, 0o644)), FileGroup::Archive);
        assert_eq!(fhl.group(&entry("run", EntryKind::File, 0o755)), FileGroup::Executable);
        assert_eq!(fhl.group(&entry("x.png", EntryKind::Dir, 0o755)), FileGroup::Directory);
        assert_eq!(fhl.group(&entry("core", EntryKind::File, 0o644)), FileGroup::Core);
        assert_eq!(fhl.group(&entry("f~", EntryKind::File, 0o644)), FileGroup::Temp);
        assert_eq!(fhl.group(&entry("#x", EntryKind::File, 0o644)), FileGroup::Temp);
        assert_eq!(fhl.group(&entry("main.rs", EntryKind::File, 0o644)), FileGroup::Normal);
        assert_eq!(fhl.group(&entry("fifo", EntryKind::Fifo, 0o644)), FileGroup::Special);
    }
}
