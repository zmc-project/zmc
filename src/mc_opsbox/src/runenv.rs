//! Середовище процесів Opsbox (SPEC §43): з чим Opsbox запускає Parent,
//! Runs, Shells, Launch і мовні сервери.
//!
//! Opsbox запускає перше вікно табору, і він бере його середовище. Змінні
//! самого вікна (`ZMC_SOCKET`, `TERM` його термінала) і службові змінні
//! Run чи Shell, з якого вікно запущено (`RUN`, `ZMC_RUN`, `ZMC_SHELL`),
//! — не середовище хоста. Opsbox прибирає їх із себе на старті, і все, що
//! він запускає, бере вже чисте середовище: знімок Parent їх не несе, і в
//! Runs вони не потрапляють.

/// Змінні вікна: їх ставить ZMC для свого процесу, хосту вони не належать.
const WINDOW: &[&str] = &["ZMC_SOCKET", "ZMC_RUN", "ZMC_SHELL", "TERM", "COLORTERM", "TERM_PROGRAM"];

/// Службові змінні Run: вхід `zmc-run.bash`, rcfile вкладеного bash і
/// каталог помічників `ext.d`, який Opsbox ставить собі сам. Переліком, а не
/// префіксом `ZMC_`: той самий префікс мають змінні вікна, ізоляції й
/// контексту команд (DR-391).
const RUN: &[&str] = &["ZMC_STATE", "ZMC_RUN_DIR", "ZMC_CMD", "ZMC_KEEP", "ZMC_NESTED_RC", "ZMC_EXT_D"];

/// Середовище без змінних вікна і без слідів Run, з якого його успадковано.
pub fn clean(vars: Vec<(String, String)>) -> Vec<(String, String)> {
    vars.into_iter().filter(|(name, _)| !RUN.contains(&name.as_str()) && !WINDOW.contains(&name.as_str())).collect()
}

/// Прибирає зі свого процесу те, що `clean` викидає (початок Opsbox, до
/// запуску потоків).
pub fn scrub_process() {
    let vars: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let cleaned = clean(vars.clone());
    for (name, _) in &vars {
        if !cleaned.iter().any(|(n, _)| n == name) {
            // SAFETY: початок Opsbox — інших потоків, що читають оточення, ще нема.
            unsafe { std::env::remove_var(name) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    fn get<'a>(vars: &'a [(String, String)], name: &str) -> Option<&'a str> {
        vars.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    #[test]
    fn змінні_вікна_геть() {
        let out = clean(env(&[("ZMC_SOCKET", "/s"), ("TERM", "xterm"), ("HOME", "/h"), ("ZMC_TMPDIR", "/t"), ("FORCE_COLOR", "1"), ("ZMC_NESTED_RC", "/o/rc"), ("ZMC_SHELL", "2"), ("ZMC_RUN_DIR", "/r"), ("ZMC_DIR", "/p")]));
        assert_eq!(get(&out, "ZMC_SOCKET"), None);
        assert_eq!(get(&out, "TERM"), None);
        assert_eq!(get(&out, "ZMC_NESTED_RC"), None);
        assert_eq!(get(&out, "ZMC_SHELL"), None);
        assert_eq!(get(&out, "ZMC_RUN_DIR"), None);
        // Каталог панелі для команди — не службова змінна Run, хоч і з тим самим префіксом.
        assert_eq!(get(&out, "ZMC_DIR"), Some("/p"));
        assert_eq!(get(&out, "HOME"), Some("/h"));
        // Ізоляція тестового запуску — не змінна вікна.
        assert_eq!(get(&out, "ZMC_TMPDIR"), Some("/t"));
        // Це вибір людини.
        assert_eq!(get(&out, "FORCE_COLOR"), Some("1"));
    }
}
