//! Діалог Code index (doc/SPEC-zmc.md §33 LC-3): стан індексу проєкту,
//! індексація й `.lscode.json`. Опису ZMC не складає і правил lscode не знає:
//! пише його агент за промптом lscode чи людина, перевіряє — lscode.

use std::path::{Path, PathBuf};

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, Place, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};

const TITLE: &str = "Code index";
const DESCRIPTION: &str = ".lscode.json";
/// Промпт для агента, який lscode ставить поруч із собою.
const PROMPT: &str = "/usr/share/lscode/prompt.md";
/// Адреса, а не `apt install`: у репозиторіях Debian lscode нема, і хто взяв ZMC
/// з GitHub, того пакета не знайде.
const INSTALL: &str = "https://github.com/zmc-project/lscode/releases";
/// Рядків помилки останньої індексації, що видно в діалозі.
const ERROR_ROWS: usize = 6;

const W_REINDEX: WidgetId = 0;
const W_EDIT: WidgetId = 1;
const W_CANCEL: WidgetId = 2;

/// Що є на хості табору.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Found {
    lscode: bool,
    described: bool,
    prompt: bool,
}

/// Скрипт: слово на кожну річ, яка є.
fn found_script(root: &Path) -> String {
    let file = crate::langservers::sh_quote(&root.join(DESCRIPTION).to_string_lossy());
    format!("command -v lscode >/dev/null 2>&1 && echo lscode; [ -f {file} ] && echo described; [ -f {PROMPT} ] && echo prompt; exit 0")
}

impl Found {
    fn parse(out: &str) -> Self {
        let has = |word: &str| out.lines().any(|line| line == word);
        Self { lscode: has("lscode"), described: has("described"), prompt: has("prompt") }
    }

    /// Підказка під статистикою; порожній рядок — межа абзаців.
    fn hint(self, host: &str) -> Vec<String> {
        if !self.lscode {
            return vec![format!("lscode is not installed on {host}:"), INSTALL.into()];
        }
        let mut hint = Vec::new();
        if !self.described {
            hint.push(format!("The project has no {DESCRIPTION}."));
        }
        if self.prompt {
            hint.push(format!("To create or update {DESCRIPTION} with an AI agent, give it this prompt: {PROMPT}"));
        }
        hint
    }
}

pub(crate) struct CodeIndexDialog {
    root: PathBuf,
    name: String,
    host: String,
    found: Found,
    pressed: Option<WidgetId>,
}

impl CodeIndexDialog {
    /// Стан, поки він міняється, — наживо: діалог малюється з подій lscode.
    fn stats(&self, rcx: &RenderCx) -> Vec<(&'static str, String)> {
        if !self.found.lscode || !self.found.described {
            return Vec::new();
        }
        let (at, result) = match rcx.shell.lscode_index(&self.root) {
            Some(index) => (index.when(), index.result()),
            // Процес ще стартує чи не зміг.
            None => ("…".into(), rcx.shell.lscode_state_text(&self.root)),
        };
        vec![("Last indexed:", at), ("Last result:", result)]
    }
}

impl Dialog for CodeIndexDialog {
    /// Курсор — на Reindex: індексація нічого не нищить, після невдалої
    /// лишається попередній індекс.
    fn widgets(&self) -> Vec<Widget> {
        let mut widgets = Vec::new();
        if self.found.lscode && self.found.described {
            widgets.push(Widget::button(W_REINDEX, "&Reindex").default());
            widgets.push(Widget::button(W_EDIT, "&Edit .lscode.json"));
        }
        widgets.push(Widget::button(W_CANCEL, "&Cancel").cancel());
        widgets
    }

    fn pressed(&mut self, id: WidgetId, _: &mut DialogCx) -> DialogKey {
        self.pressed = Some(id);
        DialogKey::Pass
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        const LABEL: usize = 15;
        let theme = rcx.theme(false);
        let ids: Vec<WidgetId> = self.widgets().iter().map(|widget| widget.id).collect();
        let width = 54.max(rcx.buttons_width(&ids)).min(rcx.columns.saturating_sub(6)).max(20);
        let mut lines: Vec<String> = Vec::new();
        for (label, value) in self.stats(rcx) {
            let wrapped = crate::input_dialog::wrap_words(&value, width.saturating_sub(LABEL));
            for (index, line) in wrapped.into_iter().take(ERROR_ROWS).enumerate() {
                lines.push(format!("{}{line}", pad_right(if index == 0 { label } else { "" }, LABEL)));
            }
        }
        let hint = self.found.hint(&self.host);
        if !lines.is_empty() && !hint.is_empty() {
            lines.push(String::new());
        }
        lines.extend(hint.iter().flat_map(|text| crate::input_dialog::wrap_words(text, width)));
        let count = lines.len();
        let body = div()
            .flex()
            .flex_col()
            .children(lines.into_iter().map(|line| rcx.text(pad_right(&line, width), theme.dialog, Some(width))))
            .child(separator(width, theme.dialog, rcx.metrics()))
            .child(rcx.button_row(&ids, width, &theme))
            .into_any_element();
        DialogView::new(format!("{TITLE}: {}", self.name), width, body).at(Place::Center).keyed(count)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end != DialogEnd::Done {
            return;
        }
        match self.pressed {
            Some(W_REINDEX) => shell.lscode_reindex(self.root, None, window, cx),
            Some(W_EDIT) => {
                let file = mc_vfs::VfsPath::Local(self.root.join(DESCRIPTION));
                shell.open_file(crate::open::OpenRequest::edit(file), window, cx);
            }
            _ => {}
        }
    }

    dialog_any!();
}

impl McShell {
    /// Діалог Code index проєкту з коренем `root` (LC-3.1).
    pub(crate) fn code_index_open(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(script) = self.host_shell(found_script(&root), cx) else { return };
        let link = self.link_target();
        let call = crate::call::Call::action().context("Cannot check the code index");
        self.call_in(link, call, move |_| script, move |this, (out, _, _), window, cx| {
            let found = Found::parse(&out);
            this.lscode_mark_described(&root, found.described);
            // Стан індексу дає сам lscode (LC-2.2): проєкт з описом — процес
            // стартує, і діалог показує стан, коли той прийде.
            if found.lscode && found.described {
                this.lscode_quiet(root.clone(), Box::new(|_, _, _, cx| cx.notify()), window, cx);
            }
            let (name, host) = (this.lscode_project_name(&root), this.camp.machine_name());
            this.show_dialog(CodeIndexDialog { root, name, host, found, pressed: None });
            cx.notify();
        }, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn скрипт_каже_що_є() {
        let root = std::env::temp_dir().join(format!("zmc-codeindex-{}", std::process::id())).join("a b");
        std::fs::create_dir_all(&root).unwrap();
        let run = || {
            let out = std::process::Command::new("sh").args(["-c", &found_script(&root)]).output().unwrap();
            assert!(out.status.success());
            Found::parse(&String::from_utf8_lossy(&out.stdout))
        };
        assert!(!run().described);
        assert!(std::process::Command::new("touch").arg(root.join(DESCRIPTION)).status().unwrap().success());
        assert!(run().described);
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn підказка_за_тим_що_є() {
        let all = Found { lscode: true, described: true, prompt: true };
        assert_eq!(Found { lscode: false, ..all }.hint("box"), ["lscode is not installed on box:", INSTALL]);
        assert_eq!(all.hint("box").len(), 1);
        assert!(all.hint("box")[0].contains(PROMPT));
        assert!(Found { prompt: false, ..all }.hint("box").is_empty());
        assert_eq!(Found { prompt: false, described: false, ..all }.hint("box"), ["The project has no .lscode.json."]);
    }
}
