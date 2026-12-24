//! bash ZMC без графіки (SPEC §37.2): rcfile Parent shell і
//! вкладеного bash, історія валізи (P-11.3, P-11.4). Parent shell живе в Opsbox
//! поряд із bash, тож і ці файли — там.

/// Parent shell сесії (SPEC §37 SH-3.2): `~/.bashrc`, `shellrc` валізи,
/// історія валізи; далі знімок стану в `state` — до драйвера, щоб службові функції
/// в Runs не потрапили, — драйвер доповнення `driver` і цикл запитів, з якого bash
/// уже не виходить.
pub fn parent_rcfile(valise: &ValiseShell, state: &std::path::Path, driver: &[&std::path::Path], tmp: &std::path::Path) -> String {
    let quote = |p: &std::path::Path| mc_paths::shell::quote(&p.display().to_string());
    let shellrc = match valise.shellrc {
        Some(path) => format!("[ -f {0} ] && . {0}\n", quote(path)),
        None => String::new(),
    };
    let mut rc = format!(
        "[ -f ~/.bashrc ] && . ~/.bashrc\n{shellrc}\
         HISTFILE={history}; shopt -s histappend\n\
         {{ declare -p; declare -f; alias -p; shopt -p; set +o; }} > {state} 2>/dev/null\n\
         [ -f ~/.inputrc ] && bind -f ~/.inputrc 2>/dev/null\n\
         __zmc_tmpdir={tmp}\n",
        history = quote(valise.histfile),
        state = quote(state),
        tmp = quote(tmp),
    );
    for file in driver {
        rc.push_str(&format!(". {}\n", quote(file)));
    }
    rc.push_str("__zmc_loop\nbuiltin exit 0\n");
    rc
}

/// Вкладений bash у Run (SH-6.6): те саме, що в Parent, — `~/.bashrc`, `shellrc`
/// і історія валізи з хуком своїх рядків (P-11.4).
pub fn nested_rcfile(valise: &ValiseShell) -> String {
    let quote = |p: &std::path::Path| mc_paths::shell::quote(&p.display().to_string());
    let shellrc = match valise.shellrc {
        Some(path) => format!("[ -f {0} ] && . {0}\n", quote(path)),
        None => String::new(),
    };
    format!(
        "[ -f ~/.bashrc ] && . ~/.bashrc\n{shellrc}{history}\
         if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == 'declare -a'* ]]; then PROMPT_COMMAND+=( '__zmc_sub_hist' ); \
         else PROMPT_COMMAND=${{PROMPT_COMMAND:+$PROMPT_COMMAND$'\\n'}}'__zmc_sub_hist'; fi\n",
        history = history_hook(valise.histfile, valise.own),
    )
}

/// Rcfile Shell (shell-layer SL-3.2): дефолти ZMC, які людина може
/// перевизначити, — історія сесії (SL-3.6) і `GPG_TTY`; далі її файли —
/// `~/.bashrc` і `shellrc` валізи, без рядків історії валізи; далі частина
/// ZMC, яку вони не перекриють, — мітки й міст (`zmc-shell.bash`), зі
/// службовим каталогом Shell і шляхом драйвера доповнення.
/// `mark_key` — ключ міток OSC 133 цього Shell (R-10): змінна bash без
/// `export`, тож програми в Shell її не бачать.
///
/// `cmd_dir` — каталог `zmc-cmd` версії: після `.bashrc` і `shellrc` (вони
/// можуть поставити `PATH` цілком) — попереду тим самим правилом `PATH`, що
/// й у Run і lscode (`SH_PREPEND`, RE-6.1, host-rule HR-1.1, R-55).
pub fn shell_rcfile(shellrc: Option<&std::path::Path>, histfile: &std::path::Path, dir: &std::path::Path, complete: &std::path::Path, shell: &std::path::Path, mark_key: &str, cmd_dir: Option<&std::path::Path>) -> String {
    let quote = |p: &std::path::Path| mc_paths::shell::quote(&p.display().to_string());
    let shellrc = match shellrc {
        Some(path) => format!("[ -f {0} ] && . {0}\n", quote(path)),
        None => String::new(),
    };
    let path_rule = format!("{}zmc_path {}; unset -f zmc_path\n", mc_paths::searchpath::SH_PREPEND, cmd_dir.map(quote).unwrap_or_default());
    format!(
        "HISTFILE={history}\nexport GPG_TTY=$(tty)\n\
         [ -f ~/.bashrc ] && . ~/.bashrc\n{shellrc}{path_rule}\
         __zmc_dir={dir}\n__zmc_complete_bash={complete}\n__zmc_mark={mark_key}\n. {shell}\n",
        history = quote(histfile),
        dir = quote(dir),
        complete = quote(complete),
        shell = quote(shell),
    )
}

/// Історія валізи для shell (P-11.3, P-11.4): спільний `HISTFILE` сесій
/// валізи, свій файл нових рядків цього shell і `shellrc` валізи.
pub struct ValiseShell<'a> {
    pub histfile: &'a std::path::Path,
    pub own: &'a std::path::Path,
    pub shellrc: Option<&'a std::path::Path>,
}

/// `HISTFILE`, `histappend` і функція `__zmc_sub_hist` для хука запрошення
/// (P-11.4): нова команда цього shell — у `own`; далі `history -a; history
/// -c; history -r` — дописати своє й перечитати дописане іншими; номер і
/// текст останнього запису — лише після перечитування, інакше чужі рядки
/// зійшли б за свої. Номер і текст запису дає один `history 1`: `fc -ln -1`
/// у функції хука бере запис перед останнім. Команда нова, якщо між
/// запрошеннями щось виконувалось (`PS0` ставить `__zmc_sub_ran`, bash 4.4+) і
/// останній запис інший — номером чи текстом: з `HISTCONTROL=erasedups`
/// номер нової команди буває не більшим за збережений.
fn history_hook(histfile: &std::path::Path, own: &std::path::Path) -> String {
    let quote = |p: &std::path::Path| mc_paths::shell::quote(&p.display().to_string());
    format!("HISTFILE={}; shopt -s histappend\n{}", quote(histfile), history_function(own))
}

fn history_function(own: &std::path::Path) -> String {
    let quote = |p: &std::path::Path| mc_paths::shell::quote(&p.display().to_string());
    format!(
        "__zmc_sub_own={own}; __zmc_sub_hist_seen= __zmc_sub_hist_text= __zmc_sub_ran=\n\
         __zmc_sub_hist() {{\n\
         \x20 local e n= c=; e=$(HISTTIMEFORMAT= builtin history 1)\n\
         \x20 [[ $e =~ ^[[:space:]]*([0-9]+)\\*?[[:space:]]+(.*)$ ]] && n=${{BASH_REMATCH[1]}} c=${{BASH_REMATCH[2]}}\n\
         \x20 ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] < 404)) && __zmc_sub_ran=1\n\
         \x20 if [[ -n $__zmc_sub_hist_seen && -n $n && -n $__zmc_sub_ran ]] && {{ ((n != __zmc_sub_hist_seen)) || [[ $c != \"$__zmc_sub_hist_text\" ]]; }}; then printf '%s\\n' \"$c\" >> \"$__zmc_sub_own\"; fi\n\
         \x20 __zmc_sub_ran=\n\
         \x20 builtin history -a; builtin history -c; builtin history -r\n\
         \x20 e=$(HISTTIMEFORMAT= builtin history 1); n= c=; [[ $e =~ ^[[:space:]]*([0-9]+)\\*?[[:space:]]+(.*)$ ]] && n=${{BASH_REMATCH[1]}} c=${{BASH_REMATCH[2]}}\n\
         \x20 __zmc_sub_hist_seen=${{n:-0}} __zmc_sub_hist_text=$c\n\
         \x20 [[ $PS0 == *__zmc_sub_ran* ]] || PS0+='${{__zmc_sub_ps0[__zmc_sub_ran=1]}}'\n\
         }}\n",
        own = quote(own),
    )
}

/// Історія з файлу, який пише хук: рядки `#<час>` (`HISTTIMEFORMAT`)
/// пропускаються. Текст людини читається з утратою: байт не в UTF-8 (ім'я
/// файла в старому кодуванні) псує лише свій знак, а не всю історію
/// (bigjob user-text, R-103).
pub fn read_history(history: &std::path::Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(history) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    text.lines()
        .filter(|line| {
            !line.is_empty()
                && !line.strip_prefix('#').is_some_and(|stamp| stamp.chars().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    #[test]
    fn історія_без_міток_часу() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        std::fs::write(&path, "#1700000000\nls -la\n#1700000001\ngit status\n").unwrap();
        assert_eq!(read_history(&path), vec!["ls -la", "git status"]);
    }

    /// rcfile вкладеного bash з історією в тому самому каталозі: `HISTFILE` —
    /// `history`, свої рядки — `own`.
    fn rcfile(history: &std::path::Path) -> String {
        let own = history.with_file_name("own");
        nested_rcfile(&ValiseShell { histfile: history, own: &own, shellrc: None })
    }

    /// Хук пише у свій файл лише команди свого shell: рядки, дописані в
    /// `HISTFILE` іншими сесіями, після перечитування своїми не стають
    /// (P-11.4).
    #[test]
    fn свої_рядки_історії() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history");
        let rc = dir.path().join("rc");
        std::fs::write(&rc, rcfile(&history)).unwrap();
        let out = std::process::Command::new("bash")
            .args(["--norc", "-c"])
            .arg(format!(
                "HOME=/nonexistent; set -o history; . {rc}; p() {{ eval \"${{PROMPT_COMMAND[*]}}\"; }}; p; \
                 r() {{ history -s \"$1\"; : \"${{PS0@P}}\"; }}; \
                 r 'echo one'; p; p; printf 'other\\n' >> {h}; p; r 'echo two'; p",
                rc = rc.display(),
                h = history.display()
            ))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read_to_string(dir.path().join("own")).unwrap(), "echo one\necho two\n");
        assert_eq!(read_history(&history), ["echo one", "other", "echo two"]);
    }

    /// З `erasedups` повторена команда стирає свою старішу копію, і номер
    /// останнього запису не росте, — вона все одно своя. `r` — команда, як
    /// її бачить bash: запис в історії й показ `PS0`.
    #[test]
    fn повтор_з_erasedups() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history");
        let rc = dir.path().join("rc");
        std::fs::write(&rc, rcfile(&history)).unwrap();
        let out = std::process::Command::new("bash")
            .args(["--norc", "-c"])
            .arg(format!(
                "HOME=/nonexistent; set -o history; HISTCONTROL=ignoreboth:erasedups; . {rc}; \
                 p() {{ eval \"${{PROMPT_COMMAND[*]}}\"; }}; r() {{ history -s \"$1\"; : \"${{PS0@P}}\"; }}; p; \
                 r make; p; r ls; p; r make; p; r ls; p",
                rc = rc.display(),
            ))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read_to_string(dir.path().join("own")).unwrap(), "make\nls\nmake\nls\n");
    }

    #[test]
    fn хук_дописується_до_чужого_prompt_command() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history");
        let rc = dir.path().join("rc");
        std::fs::write(&rc, rcfile(&history)).unwrap();
        // Чужий PROMPT_COMMAND, що закінчується `;`, не має зламатися.
        let out = std::process::Command::new("bash")
            .args(["--norc", "-c"])
            .arg(format!(
                "PROMPT_COMMAND='true;'; HOME=/nonexistent; . {}; eval \"$PROMPT_COMMAND\"; history -s probe; eval \"${{PROMPT_COMMAND[*]}}\"",
                rc.display()
            ))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(history.exists());
    }
}
