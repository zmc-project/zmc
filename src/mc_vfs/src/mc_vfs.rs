//! Віртуальні файлові системи (§21 специфікації): єдина точка, через яку
//! ZMC торкається будь-якої файлової системи (I-21.4). Шлях — `VfsPath`,
//! операції — `Vfs`, провайдери — local, tar, sftp.
//!
//! Усе асинхронне за сигнатурою (I-21.6): синхронний варіант неминуче
//! просочився б у обробник клавіші й з'їв бюджет у 16 мс.

mod control;
mod error;
mod local;
mod machine;
pub mod markdown;
pub mod name;
mod meta;
mod open;
mod path;
mod pump;
mod source;
mod temp;
mod tilde;
pub mod host;
pub mod ops;
pub mod sftp;
pub mod ssh;
mod tar;
mod target;
mod vfs;
pub mod viewtext;

pub use control::{Control, Progress, Report, Transfer};
pub use error::{Anchor, Found as FoundOr, Step, TargetState, TransferError, VfsError, VfsResult, Written, unix_error_string};
pub use machine::{Machine, comparable, inside, known_machine, local_machine_id, machine, path_on_machine};
pub use open::{Hold, archive_index, cached_archives, free_archives, hold, held, under};
pub use ops::{Executor, executor, from_host, on_host};
pub use pump::{copy_file, local_copy, pump};
pub use source::{Access, ChunkSender, Source, Window, read, read_all, read_all_under};
pub use temp::{TempCopy, TempDir, clean_temp_root};
pub use meta::{AttributeFailure, AttributeStep, Attributes, Caps, DirEntry, FileType, Meta, ModeMasks, Stamp, Times, is_safe_name};
pub use path::{DocPlace, MD_PREFIX, OPS_PREFIX, Server, Space, Stored, TAR_PREFIX, VfsPath};
pub use tilde::{Tilde, home_rest};
pub use tar::*;
pub use target::{ChunkReceiver, Target, TargetFile, set_written_attributes};
pub use vfs::*;

/// Шаблон shell — у регулярний вираз, як `mc_search__glob_translate_to_regex`
/// MC (`lib/search/glob.c:49–112`): `*` — `(.*)`, `?` — `(.)`, `{a,b}` —
/// `(a|b)`, `[…]` — клас знаків як є; `+ . $ ( ) ^` — буквально; знак після
/// `\` — буквально. Групи `*`, `?` і `{…}` — ті, що підставляє маска
/// призначення. Один перекладач для Find, масок копіювання й виділення груп
/// (R-30); вираз — на ім'я цілком.
pub fn glob_to_regex(pattern: &str) -> String {
    let mut out = String::from("^");
    let mut inside_group = false;
    let mut escaped = false;
    for ch in pattern.chars() {
        if escaped {
            escaped = false;
            out.push(ch);
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                out.push(ch);
            }
            '*' => out.push_str(if inside_group { ".*" } else { "(.*)" }),
            '?' => out.push_str(if inside_group { "." } else { "(.)" }),
            ',' => out.push(if inside_group { '|' } else { ',' }),
            '{' => {
                out.push('(');
                inside_group = true;
            }
            '}' => {
                out.push(')');
                inside_group = false;
            }
            '+' | '.' | '$' | '(' | ')' | '^' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('$');
    out
}

/// Скомпільований шаблон shell (`glob_to_regex`); хибний (`[` без пари) —
/// `None`: тоді нічому не відповідає.
pub fn glob_regex(pattern: &str, case_sensitive: bool) -> Option<regex::Regex> {
    // `*` і `?` беруть будь-яку літеру імені, і перевід рядка теж (R-283).
    regex::RegexBuilder::new(&glob_to_regex(pattern)).case_insensitive(!case_sensitive).dot_matches_new_line(true).build().ok()
}

/// Ім'я відповідає шаблону shell (`glob_to_regex`). Скомпільований вираз
/// останнього шаблону лишається в потоці: виділення групи й Find питають
/// той самий шаблон для кожного імені.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    glob_match_case(pattern, name, true)
}

/// `glob_match` з вибором регістру (Find file, «Case sensitive»).
pub fn glob_match_case(pattern: &str, name: &str, case_sensitive: bool) -> bool {
    type Last = Option<(String, bool, Option<regex::Regex>)>;
    thread_local! {
        static LAST: std::cell::RefCell<Last> = const { std::cell::RefCell::new(None) };
    }
    LAST.with(|last| {
        let mut last = last.borrow_mut();
        if last.as_ref().is_none_or(|(known, case, _)| known != pattern || *case != case_sensitive) {
            *last = Some((pattern.to_string(), case_sensitive, glob_regex(pattern, case_sensitive)));
        }
        last.as_ref().and_then(|(_, _, regex)| regex.as_ref()).is_some_and(|regex| regex.is_match(name))
    })
}
