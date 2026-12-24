//! Шлях пошуку програм (`PATH`) для дочірніх процесів ZMC — одне правило
//! для Runs, службових програм, мовних серверів і самого Opsbox (SPEC §43.6):
//! нові каталоги — попереду, каталог, що вже є, лишається на своєму місці,
//! порожні елементи викидаються. Порожній елемент
//! `PATH` — поточний каталог: програма з чужого репозиторію запустилася б
//! замість справжньої (codeReview261006 #5).

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// `old` з каталогами `dirs` попереду, у тому самому порядку; порожні
/// каталоги й порожні елементи `old` пропускаються, а каталог, що вже є в
/// `old`, лишається там, де людина його поставила: `/usr/bin` пакета не
/// випереджає її `~/.local/bin`.
pub fn prepend(dirs: &[PathBuf], old: Option<&OsStr>) -> OsString {
    let rest: Vec<PathBuf> = old.into_iter().flat_map(std::env::split_paths).filter(|dir| !dir.as_os_str().is_empty()).collect();
    let front = dirs.iter().filter(|dir| !dir.as_os_str().is_empty() && !rest.contains(dir)).cloned();
    std::env::join_paths(front.chain(rest.iter().cloned())).unwrap_or_default()
}

/// Те саме правило для shell на хості (POSIX `sh`): `zmc_path КАТАЛОГ…`
/// ставить непорожні каталоги, яких ще нема, перед `PATH`, викидає порожні
/// елементи й експортує `PATH`.
pub const SH_PREPEND: &str = "zmc_path() { \
__zp=; for __zd in \"$@\"; do case \":$PATH:\" in *\":$__zd:\"*) ;; *) [ -n \"$__zd\" ] && __zp=\"$__zp${__zp:+:}$__zd\";; esac; done; \
__zo=; __zi=$IFS; IFS=:; set -f; for __zd in $PATH; do [ -n \"$__zd\" ] && __zo=\"$__zo${__zo:+:}$__zd\"; done; set +f; IFS=$__zi; \
PATH=\"$__zp${__zo:+${__zp:+:}$__zo}\"; export PATH; unset __zp __zo __zd __zi; }; ";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn порожнє_не_потрапляє() {
        let joined = prepend(&[PathBuf::from("/a"), PathBuf::new(), PathBuf::from("/b")], Some(OsStr::new(":/usr/bin::/bin:")));
        assert_eq!(joined, "/a:/b:/usr/bin:/bin");
        assert_eq!(prepend(&[PathBuf::from("/a")], None), "/a");
        assert_eq!(prepend(&[], Some(OsStr::new(""))), "");
        // Каталог, що вже є, лишається на своєму місці (R-181).
        assert_eq!(prepend(&[PathBuf::from("/usr/bin")], Some(OsStr::new("/home/u/.local/bin::/usr/bin"))), "/home/u/.local/bin:/usr/bin");
    }

    #[test]
    fn shell_так_само() {
        let script = format!("{SH_PREPEND}PATH=':/usr/bin::/bin'; zmc_path /a '' /b; printf %s \"$PATH\"");
        let out = std::process::Command::new("sh").arg("-c").arg(script).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/a:/b:/usr/bin:/bin");
        let out = std::process::Command::new("sh").arg("-c").arg(format!("{SH_PREPEND}PATH=; zmc_path /a; printf %s \"$PATH\"")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/a");
        let out = std::process::Command::new("sh").arg("-c").arg(format!("{SH_PREPEND}PATH='/l::/b'; zmc_path /b /a; printf %s \"$PATH\"")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/a:/l:/b");
    }
}
