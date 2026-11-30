//! Опис проєкту для lscode (SPEC lscode розділ 3): факти каталогу одним
//! скриптом на хості, перелік «Code index» з прапорцями й полями, запис
//! `.lscode.json`, різниця з наявним файлом, доручення агентові.

use std::path::{Path, PathBuf};

use super::*;
use crate::dialog::DialogKey;
use crate::dialog_base::{Widget, WidgetId};

const TITLE: &str = "Code index";

/// Віджети переліку.
const W_RUST: WidgetId = 0;
const W_VENDORED: WidgetId = 1;
const W_CXX: WidgetId = 2;
const W_COMPDB: WidgetId = 3;
const W_TEXT: WidgetId = 4;
const W_TEXT_FILES: WidgetId = 5;
const W_EXCLUDE: WidgetId = 6;
const W_EXCLUDE_FILES: WidgetId = 7;
const W_WRITE: WidgetId = 8;
const W_REINDEX: WidgetId = 9;
const W_AGENT: WidgetId = 10;
const W_CANCEL: WidgetId = 11;

/// Факти каталогу проєкту (LC-3.2): фіксований перелік перевірок.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    pub(crate) cargo: bool,
    pub(crate) crates: usize,
    pub(crate) compdb: Vec<String>,
    /// Ознаки C/C++: `CMakeLists.txt`, `meson.build`, `Makefile`, `configure.ac`.
    pub(crate) build: Vec<String>,
    pub(crate) markdown: usize,
    pub(crate) ignore: Vec<String>,
    /// Наявні з `target/`, `vendor/`, `build/`.
    pub(crate) dirs: Vec<String>,
    /// Текст наявного `.lscode.json`.
    pub(crate) described: Option<String>,
}

/// Скрипт фактів: рядки `ключ<TAB>значення`, далі — текст опису після
/// рядка-позначки. Нічого не пише й не запускає збирання.
fn facts_script(root: &Path) -> String {
    format!(
        r#"cd {} || exit 1
t() {{ printf '%s\t%s\n' "$1" "$2"; }}
[ -f Cargo.toml ] && t cargo Cargo.toml
t crates "$(find . \( -path ./target -o -path ./vendor -o -name .git \) -prune -o -name Cargo.toml -print 2>/dev/null | wc -l)"
for f in compile_commands.json build/compile_commands.json; do [ -f "$f" ] && t compdb "$f"; done
for d in */; do [ "$d" != build/ ] && [ -f "${{d}}CMakeCache.txt" ] && [ -f "${{d}}compile_commands.json" ] && t compdb "${{d}}compile_commands.json"; done
for f in CMakeLists.txt meson.build Makefile configure.ac; do [ -f "$f" ] && t build "$f"; done
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then m=$(git ls-files '*.md' | wc -l); else m=$(find . \( -path ./target -o -path ./vendor -o -name .git \) -prune -o -name '*.md' -print 2>/dev/null | wc -l); fi
t markdown "$m"
[ -f .gitignore ] && while IFS= read -r l; do case "$l" in ''|'#'*|'!'*) ;; *) t ignore "$l";; esac; done < .gitignore
for d in target vendor build; do [ -d "$d" ] && t dir "$d/"; done
if [ -f .lscode.json ]; then echo '---lscode.json---'; cat .lscode.json; fi
exit 0
"#,
        crate::langservers::sh_quote(&root.to_string_lossy())
    )
}

impl Facts {
    /// Вивід скрипта фактів.
    pub(crate) fn parse(out: &str) -> Self {
        let mut facts = Self::default();
        let (lines, json) = match out.split_once("---lscode.json---\n") {
            Some((lines, json)) => (lines, Some(json.to_string())),
            None => (out, None),
        };
        facts.described = json;
        for line in lines.lines() {
            let Some((key, value)) = line.split_once('\t') else { continue };
            let value = value.trim().to_string();
            match key {
                "cargo" => facts.cargo = true,
                "crates" => facts.crates = value.parse().unwrap_or(0),
                "compdb" if !facts.compdb.contains(&value) => facts.compdb.push(value),
                "build" => facts.build.push(value),
                "markdown" => facts.markdown = value.parse().unwrap_or(0),
                "ignore" => facts.ignore.push(value),
                "dir" => facts.dirs.push(value),
                _ => {}
            }
        }
        facts
    }

    /// Як отримати compdb для знайденої ознаки збирання (LC-3.3).
    fn compdb_hint(&self) -> Option<&'static str> {
        let has = |name: &str| self.build.iter().any(|b| b == name);
        if has("CMakeLists.txt") {
            Some("cmake -B build -DCMAKE_EXPORT_COMPILE_COMMANDS=ON")
        } else if has("meson.build") {
            Some("meson setup build")
        } else if has("Makefile") || has("configure.ac") {
            Some("bear -- make")
        } else {
            None
        }
    }

    /// Виключення за фактами: каталоги збирання й залежностей, крім того,
    /// де лежить compdb, і рядки `.gitignore`. Той самий каталог іншим
    /// написанням (`target/` і `/target`) двічі не пишеться (B-173).
    fn exclude(&self) -> Vec<String> {
        let bare = |pattern: &str| pattern.trim_matches('/').to_string();
        let mut out: Vec<String> = self.dirs.iter().filter(|dir| !self.compdb.iter().any(|c| c.starts_with(dir.as_str()))).cloned().collect();
        for line in &self.ignore {
            if !out.iter().any(|known| bare(known) == bare(line)) {
                out.push(line.clone());
            }
        }
        out
    }
}

/// Опис проєкту (контракт §2).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Description {
    /// `rust.cargo` і `rust.vendored`.
    pub(crate) rust: Option<(String, bool)>,
    pub(crate) cxx: Option<String>,
    pub(crate) text: Option<Vec<String>>,
    pub(crate) exclude: Vec<String>,
    /// Ключі, яких ZMC не знає: пишуться назад як є (LC-3.6).
    pub(crate) other: Vec<(String, mc_lsp::serde_json::Value)>,
}

impl Description {
    /// Пропозиція з фактів (LC-3.3).
    pub(crate) fn proposed(facts: &Facts) -> Self {
        Self {
            rust: facts.cargo.then(|| ("Cargo.toml".to_string(), false)),
            cxx: facts.compdb.first().cloned(),
            text: (facts.markdown > 0).then(|| vec!["**/*.md".to_string()]),
            exclude: facts.exclude(),
            other: Vec::new(),
        }
    }

    /// Наявний файл; не JSON — `None`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mc_lsp::serde_json::Value::Object(map) = mc_lsp::serde_json::from_str(text).ok()? else { return None };
        let mut out = Self::default();
        for (key, value) in map {
            match key.as_str() {
                "version" => {}
                "rust" => {
                    let cargo = value.get("cargo").and_then(|v| v.as_str()).unwrap_or("Cargo.toml").to_string();
                    out.rust = Some((cargo, value.get("vendored").and_then(|v| v.as_bool()).unwrap_or(false)));
                }
                "cxx" => out.cxx = value.get("compdb").and_then(|v| v.as_str()).map(str::to_string),
                "text" => out.text = Some(strings(value.get("files"))),
                "exclude" => out.exclude = strings(Some(&value)),
                _ => out.other.push((key, value)),
            }
        }
        Some(out)
    }

    /// JSON у порядку контракту, два пробіли відступу (LC-3.5).
    pub(crate) fn to_json(&self) -> String {
        let q = |s: &str| mc_lsp::serde_json::to_string(s).unwrap_or_default();
        let list = |items: &[String]| format!("[{}]", items.iter().map(|s| q(s)).collect::<Vec<_>>().join(", "));
        let mut fields = vec!["  \"version\": 1".to_string()];
        if let Some((cargo, vendored)) = &self.rust {
            fields.push(format!("  \"rust\": {{ \"cargo\": {}, \"vendored\": {vendored} }}", q(cargo)));
        }
        if let Some(compdb) = &self.cxx {
            fields.push(format!("  \"cxx\": {{ \"compdb\": {} }}", q(compdb)));
        }
        if let Some(files) = &self.text {
            fields.push(format!("  \"text\": {{ \"files\": {} }}", list(files)));
        }
        if !self.exclude.is_empty() {
            fields.push(format!("  \"exclude\": {}", list(&self.exclude)));
        }
        for (key, value) in &self.other {
            fields.push(format!("  {}: {}", q(key), mc_lsp::serde_json::to_string(value).unwrap_or_default()));
        }
        format!("{{\n{}\n}}\n", fields.join(",\n"))
    }

    /// Чим факти розходяться з описом (LC-3.6): рядок на мову.
    pub(crate) fn changes(&self, facts: &Facts) -> [Option<String>; 3] {
        let rust = match (&self.rust, facts.cargo) {
            (Some(_), false) => Some("Cargo.toml not found".to_string()),
            (None, true) => Some(format!("new: Cargo.toml, {} crates", facts.crates)),
            _ => None,
        };
        let cxx = match (&self.cxx, facts.compdb.first()) {
            (Some(path), _) if !Path::new(path).is_absolute() && !facts.compdb.contains(path) => Some(format!("compdb not found at {path}")),
            (None, Some(found)) => Some(format!("new: {found}")),
            _ => None,
        };
        let text = match (&self.text, facts.markdown) {
            (None, n) if n > 0 => Some(format!("new: {n} Markdown files")),
            _ => None,
        };
        [rust, cxx, text]
    }
}

fn strings(value: Option<&mc_lsp::serde_json::Value>) -> Vec<String> {
    value.and_then(|v| v.as_array()).map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// Шаблони поля — через пробіл.
fn words(input: &Input) -> Vec<String> {
    input.value().split_whitespace().map(str::to_string).collect()
}

/// Перелік «Code index» (LC-3.3).
pub(crate) struct CodeIndexDialog {
    root: PathBuf,
    name: String,
    facts: Facts,
    rust: bool,
    vendored: bool,
    cxx: bool,
    compdb: Input,
    text: bool,
    text_files: Input,
    exclude: bool,
    exclude_files: Input,
    /// Звідки рядок (сірим) і чим розходиться з файлом (`*`).
    notes: [String; 4],
    state: String,
    other: Vec<(String, mc_lsp::serde_json::Value)>,
    pressed: Option<WidgetId>,
}

impl CodeIndexDialog {
    fn new(root: PathBuf, name: String, facts: Facts, state: String, shell: &McShell) -> Self {
        let file = facts.described.as_deref().and_then(Description::parse);
        let shown = file.clone().unwrap_or_else(|| Description::proposed(&facts));
        let changes = file.as_ref().map(|file| file.changes(&facts)).unwrap_or_default();
        let mark = |change: &Option<String>, note: String| match change {
            Some(change) => format!("* {change}"),
            None => note,
        };
        let rust_note = if facts.cargo { format!("Cargo.toml, {} crates", facts.crates) } else { "no Cargo.toml".into() };
        let cxx_note = match (facts.compdb.first(), facts.compdb_hint()) {
            (Some(_), _) => facts.compdb.join(", "),
            (None, Some(hint)) => format!("no compile_commands.json; get one: {hint}"),
            (None, None) => "no compile_commands.json".into(),
        };
        let text_note = match facts.markdown {
            1 => "1 Markdown file".to_string(),
            n => format!("{n} Markdown files"),
        };
        let exclude_note = format!("{} from .gitignore", facts.ignore.len());
        let compdb = shell.history_input(shown.cxx.clone().unwrap_or_default(), 60, "mc.zmc.compdb");
        Self {
            rust: shown.rust.is_some(),
            vendored: shown.rust.as_ref().is_some_and(|r| r.1),
            cxx: shown.cxx.is_some(),
            compdb,
            text: shown.text.is_some(),
            text_files: shell.history_input(shown.text.clone().unwrap_or_else(|| vec!["**/*.md".into()]).join(" "), 60, "mc.zmc.textfiles"),
            exclude: !shown.exclude.is_empty(),
            exclude_files: shell.history_input(shown.exclude.join(" "), 60, "mc.zmc.exclude"),
            notes: [mark(&changes[0], rust_note), mark(&changes[1], cxx_note), mark(&changes[2], text_note), exclude_note],
            state,
            other: shown.other,
            root,
            name,
            facts,
            pressed: None,
        }
    }

    /// Опис з переліку.
    fn description(&self) -> Description {
        let compdb = self.compdb.value().trim().to_string();
        Description {
            rust: self.rust.then(|| ("Cargo.toml".to_string(), self.vendored)),
            cxx: (self.cxx && !compdb.is_empty()).then_some(compdb),
            text: self.text.then(|| words(&self.text_files)).filter(|files| !files.is_empty()),
            exclude: if self.exclude { words(&self.exclude_files) } else { Vec::new() },
            other: self.other.clone(),
        }
    }
}

impl crate::dialog::Dialog for CodeIndexDialog {
    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::check(W_RUST, "&Rust"),
            Widget::check(W_VENDORED, "&vendored libraries").enabled(self.rust),
            Widget::check(W_CXX, "&C/C++"),
            Widget::labeled_field(W_COMPDB, "com&pdb"),
            Widget::check(W_TEXT, "&Text"),
            Widget::field(W_TEXT_FILES),
            Widget::check(W_EXCLUDE, "E&xclude"),
            Widget::field(W_EXCLUDE_FILES),
            Widget::button(W_WRITE, "&Write").default(),
            Widget::button(W_REINDEX, "Re&index"),
            Widget::button(W_AGENT, "&Agent"),
            Widget::button(W_CANCEL, "Ca&ncel").cancel(),
        ]
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        match id {
            W_COMPDB => Some(&mut self.compdb),
            W_TEXT_FILES => Some(&mut self.text_files),
            W_EXCLUDE_FILES => Some(&mut self.exclude_files),
            _ => None,
        }
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.compdb, &self.text_files, &self.exclude_files]
    }

    fn toggled(&mut self, id: WidgetId, _: &mut crate::dialog::DialogCx) {
        match id {
            W_RUST => self.rust = !self.rust,
            W_VENDORED => self.vendored = !self.vendored,
            W_CXX => self.cxx = !self.cxx,
            W_TEXT => self.text = !self.text,
            W_EXCLUDE => self.exclude = !self.exclude,
            _ => {}
        }
    }

    /// Write і Reindex без жодної мови — повідомлення, діалог лишається
    /// (LC-3.4); вписаний шлях compdb позначає C/C++.
    fn pressed(&mut self, id: WidgetId, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        if !self.compdb.value().trim().is_empty() {
            self.cxx = true;
        }
        if matches!(id, W_WRITE | W_REINDEX) {
            let description = self.description();
            if description.rust.is_none() && description.cxx.is_none() && description.text.is_none() {
                cx.after(|shell, _, cx| {
                    shell.modals.message(TITLE, "Choose at least one language");
                    cx.notify();
                });
                return DialogKey::Taken;
            }
        }
        self.pressed = Some(id);
        DialogKey::Pass
    }

    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let width = rcx.columns.saturating_sub(10).clamp(40, 76);
        let note_style = theme.disabled;
        let check_row = |id: WidgetId, checked: bool, note: &str| {
            div()
                .flex()
                .child(rcx.checkbox(id, checked, &theme))
                .child(rcx.text(format!("  {note}"), note_style, Some(width.saturating_sub(16))))
                .into_any_element()
        };
        let field_row = |label: &str, id: WidgetId, input: &Input| {
            div()
                .flex()
                .child(rcx.text(pad_right(label, 10), theme.dialog, Some(10)))
                .child(rcx.field(id, input, width.saturating_sub(10), &theme))
                .into_any_element()
        };
        let buttons = [W_WRITE, W_REINDEX, W_AGENT, W_CANCEL];
        let body = div()
            .flex()
            .flex_col()
            .child(check_row(W_RUST, self.rust, &self.notes[0]))
            .child(div().flex().child(rcx.text("    ".into(), theme.dialog, Some(4))).child(rcx.checkbox(W_VENDORED, self.vendored, &theme)))
            .child(check_row(W_CXX, self.cxx, &self.notes[1]))
            .child(field_row("  compdb:", W_COMPDB, &self.compdb))
            .child(check_row(W_TEXT, self.text, &self.notes[2]))
            .child(field_row("  files:", W_TEXT_FILES, &self.text_files))
            .child(check_row(W_EXCLUDE, self.exclude, &self.notes[3]))
            .child(field_row("  files:", W_EXCLUDE_FILES, &self.exclude_files))
            .child(rcx.text(String::new(), theme.dialog, Some(width)))
            .child(rcx.text(format!("State: {}", self.state), theme.dialog, Some(width)))
            .child(mc_widget::separator(width, theme.dialog, rcx.metrics()))
            .child(rcx.button_row(&buttons, width, &theme))
            .into_any_element();
        crate::dialog::DialogView::new(format!("{TITLE}: {}", self.name), width, body).at(crate::dialog::Place::Center)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end != crate::dialog::DialogEnd::Done {
            return;
        }
        match self.pressed {
            Some(W_WRITE) => shell.code_index_write(self.root.clone(), self.description(), false, window, cx),
            Some(W_REINDEX) => shell.code_index_write(self.root.clone(), self.description(), true, window, cx),
            Some(W_AGENT) => shell.code_index_agent(&self.root, &self.name, &self.facts, window, cx),
            _ => {}
        }
    }

    crate::dialog::dialog_any!();
}

impl McShell {
    /// «Code index…» (LC-3.1): перелік опису проєкту з коренем `root`.
    pub(crate) fn code_index_open(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(script) = self.host_shell(facts_script(&root), cx) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let reply = script.await;
            this.update_in(cx, |this, window, cx| match reply {
                Ok((out, _, true)) => {
                    let facts = Facts::parse(&out);
                    this.lscode_mark_described(&root, facts.described.is_some());
                    // Стан індексу дає сам lscode (LC-2.2): проєкт з описом —
                    // процес стартує, і перелік показує стан, коли прийде.
                    if facts.described.is_some() {
                        this.lscode_with(root.clone(), Box::new(|_, _, _, cx| cx.notify()), window, cx);
                    }
                    let state = match (facts.described.is_some(), this.lscode_index(&root)) {
                        (false, _) => "no description".to_string(),
                        (true, Some(index)) => index.shown(),
                        (true, None) => "starting lscode…".to_string(),
                    };
                    let name = this.lscode_project_name(&root);
                    let dialog = CodeIndexDialog::new(root, name, facts, state, this);
                    this.show_dialog(dialog);
                    cx.notify();
                }
                Ok((_, err, false)) => {
                    this.modals.message(TITLE, format!("Cannot read the project directory\n{}", err.trim()));
                    cx.notify();
                }
                Err(err) => {
                    this.modals.message(TITLE, err);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Команда «Code index» (LC-3.1): проєкт файла на екрані чи поточний;
    /// поточного нема — діалог Projects.
    pub(crate) fn code_index(&mut self, _: &CodeIndex, window: &mut Window, cx: &mut Context<Self>) {
        match self.lscode_root() {
            Ok(root) => self.code_index_open(root, window, cx),
            Err(_) if self.valise.is_some() => self.project_list(&ProjectList, window, cx),
            Err(text) => {
                self.modals.message(TITLE, text);
                cx.notify();
            }
        }
    }

    /// Write (LC-3.5): `.lscode.json` записом на місці; з Reindex — ще й
    /// індексація (LC-4.1).
    fn code_index_write(&mut self, root: PathBuf, description: Description, reindex: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.quiet() else { return };
        let path = mc_vfs::VfsPath::Local(root.join(".lscode.json"));
        let text = description.to_json();
        cx.spawn_in(window, async move |this, cx| {
            let written = host.files().write_all(&path, text.as_bytes()).await;
            this.update_in(cx, |this, window, cx| match written {
                Ok(()) => {
                    this.lscode_mark_described(&root, true);
                    if reindex {
                        this.lscode_reindex(root, None, window, cx);
                    }
                    cx.notify();
                }
                Err(err) => {
                    this.modals.error(format!("Cannot write {}\n{err}", path.display()));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Agent (LC-3.7): новий chat Claude Code проєкту з дорученням описати
    /// проєкт.
    fn code_index_agent(&mut self, root: &Path, name: &str, facts: &Facts, window: &mut Window, cx: &mut Context<Self>) {
        let mut found = Vec::new();
        if facts.cargo {
            found.push(format!("- Rust: Cargo.toml in the root, {} crates", facts.crates));
        }
        match (facts.compdb.is_empty(), facts.compdb_hint()) {
            (false, _) => found.push(format!("- C/C++: compile_commands.json at {}", facts.compdb.join(", "))),
            (true, Some(_)) => found.push(format!("- C/C++: build files {} but no compile_commands.json", facts.build.join(", "))),
            (true, None) => {}
        }
        if facts.markdown > 0 {
            found.push(format!("- {} Markdown files", facts.markdown));
        }
        let prompt = format!(
            "Write the lscode project description `.lscode.json` in the root of this project ({}). \
Change nothing else, except what is needed to get compile_commands.json for C/C++ (a build directory, `bear -- make`).\n\n\
The format:\n\n{}\n\nWhat ZMC found:\n{}\n",
            root.display(),
            LSCODE_DESCRIPTION,
            if found.is_empty() { "- nothing it knows".to_string() } else { found.join("\n") }
        );
        let project = self.projects.iter().find(|p| Path::new(&p.dir) == root).map(|p| p.name.clone()).unwrap_or_else(|| name.to_string());
        self.start_chat(project, None, "Code index".into(), false, Some(prompt), window, cx);
    }
}

/// Формат опису для агента — розділ 2 контракту lscode, вшитий у ZMC
/// (Дилема D4).
const LSCODE_DESCRIPTION: &str = include_str!("../../zmc/assets/lscode-description.md");

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "cargo\tCargo.toml\ncrates\t33\ncompdb\tbuild/compile_commands.json\nbuild\tMakefile\nmarkdown\t412\nignore\t/target\nignore\t*.log\nignore\t/build\nignore\t/vendor\ndir\ttarget/\ndir\tbuild/\n";

    #[test]
    fn факти_з_виводу_скрипта() {
        let facts = Facts::parse(OUT);
        assert!(facts.cargo);
        assert_eq!(facts.crates, 33);
        assert_eq!(facts.compdb, vec!["build/compile_commands.json"]);
        assert_eq!(facts.markdown, 412);
        assert_eq!(facts.described, None);
        // build/ з compdb не виключається, а рядок .gitignore для нього лишається;
        // /target — той самий каталог, що target/ (B-173).
        assert_eq!(facts.exclude(), vec!["target/", "*.log", "/build", "/vendor"]);
        let with_file = Facts::parse(&format!("{OUT}---lscode.json---\n{{\"version\": 1}}\n"));
        assert_eq!(with_file.described.as_deref(), Some("{\"version\": 1}\n"));
    }

    #[test]
    fn json_опису_в_порядку_контракту_й_невідомий_ключ_зберігається() {
        let facts = Facts::parse(OUT);
        let proposed = Description::proposed(&facts);
        let json = proposed.to_json();
        assert_eq!(
            json,
            "{\n  \"version\": 1,\n  \"rust\": { \"cargo\": \"Cargo.toml\", \"vendored\": false },\n  \"cxx\": { \"compdb\": \"build/compile_commands.json\" },\n  \"text\": { \"files\": [\"**/*.md\"] },\n  \"exclude\": [\"target/\", \"*.log\", \"/build\", \"/vendor\"]\n}\n"
        );
        let parsed = Description::parse("{\"version\": 1, \"python\": {\"x\": 1}, \"rust\": {\"cargo\": \"Cargo.toml\"}}").unwrap();
        assert_eq!(parsed.other, vec![("python".to_string(), mc_lsp::serde_json::json!({"x": 1}))]);
        assert!(parsed.to_json().contains("\"python\": {\"x\":1}"));
        assert_eq!(Description::parse(&json), Some(proposed));
    }

    #[test]
    fn різниця_фактів_з_описом() {
        let facts = Facts::parse("crates\t0\nmarkdown\t3\ncompdb\tcompile_commands.json\n");
        let file = Description { rust: Some(("Cargo.toml".into(), false)), cxx: Some("build/compile_commands.json".into()), ..Default::default() };
        let [rust, cxx, text] = file.changes(&facts);
        assert_eq!(rust.as_deref(), Some("Cargo.toml not found"));
        assert_eq!(cxx.as_deref(), Some("compdb not found at build/compile_commands.json"));
        assert_eq!(text.as_deref(), Some("new: 3 Markdown files"));
    }

    #[test]
    fn скрипт_фактів_синтаксис_sh() {
        let status = std::process::Command::new("sh").args(["-n", "-c", &facts_script(Path::new("/tmp/a b"))]).status().unwrap();
        assert!(status.success());
    }
}
