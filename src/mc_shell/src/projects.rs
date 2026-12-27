//! Вікна Project і Clone та звірка git remotes проєкту (doc/SPEC-zmc.md §31
//! A-7, PJ-3). Проєкт — запис у валізі про місце роботи: каталог може зникнути
//! чи ще не існувати на цій машині, тож проєкт пам'ятає, звідки його
//! клонувати.

use std::path::PathBuf;

use super::*;
use crate::dialog::{Dialog, DialogCx, DialogEnd, DialogKey, DialogView, RenderCx, dialog_any};
use crate::dialog_base::{Widget, WidgetId};
use crate::modals::Ticket;
use crate::valises::Show;
use mc_valise::agents::{Project, ProjectOp, valid_project_field, valid_project_name};

const PROJECT: &str = "Project";
const CLONE: &str = "Clone project";
/// Назва remote, коли її ніхто не задав, — та сама, що в git.
const ORIGIN: &str = "origin";
/// Історія поля `Remote name`.
const REMOTE_HISTORY: &str = "mc.zmc.remote";

const W_DIR: WidgetId = 0;
const W_NAME: WidgetId = 1;
const W_OK: WidgetId = 2;
const W_CLONE: WidgetId = 3;
const W_CANCEL: WidgetId = 4;

const W_URL: WidgetId = 0;
const W_PARENT: WidgetId = 1;
const W_REMOTE: WidgetId = 2;
const W_CLONE_OK: WidgetId = 3;
const W_CLONE_CANCEL: WidgetId = 4;

/// Помилка поверх вікна; введене лишається в ньому.
fn refuse(cx: &mut DialogCx, title: &'static str, text: String) -> DialogKey {
    cx.after(move |shell, _, cx| {
        shell.modals.message(title, text);
        cx.notify();
    });
    DialogKey::Taken
}

/// Назва нового проєкту за його каталогом (PJ-3.3): ім'я останнього
/// компонента; корінь чи порожньо — порожня.
fn name_of_dir(dir: &str) -> String {
    dir.trim().trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string()
}

/// Батько каталогу `dir`; корінь — сам собі.
fn parent_of(dir: &str) -> String {
    match dir.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

/// Назва каталогу, яку `git clone` дав би сам: остання частина URL без
/// `.git`.
fn name_of_url(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix("/.git").unwrap_or(url).trim_end_matches('/');
    let last = url.rsplit(['/', ':']).next().unwrap_or_default();
    last.strip_suffix(".git").unwrap_or(last).to_string()
}

/// URL без пароля: проєкт лежить у валізі, а вона їздить між машинами, як і
/// історія полів (R-168).
fn without_password(url: &str) -> String {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    match authority.rsplit_once('@').and_then(|(user, host)| user.split_once(':').map(|(user, _)| (user, host))) {
        Some((user, host)) => format!("{scheme}://{user}@{host}{path}"),
        None => url.to_string(),
    }
}

/// Чому каталог не годиться проєктові; порожній дозволено (PJ-3.3).
fn bad_dir(dir: &str) -> Option<String> {
    // Каталог — на хості табору, і `~` там ніхто не розгорне (codeReview261002 #28).
    if !dir.is_empty() && !dir.starts_with('/') {
        return Some(format!("The project directory must be an absolute path: \"{dir}\""));
    }
    (!valid_project_field(dir)).then(|| format!("The project directory must not contain \";\": \"{dir}\""))
}

/// Чому назва не годиться: погана чи зайнята іншим проєктом; `old` — назва
/// проєкту, що правиться.
fn bad_name(projects: &[Project], name: &str, old: Option<&str>) -> Option<String> {
    if !valid_project_name(name) {
        return Some(format!("Bad project name \"{name}\""));
    }
    (old != Some(name) && projects.iter().any(|p| p.name == name)).then(|| format!("Project \"{name}\" already exists"))
}

/// Вікно Project: одне для нового проєкту і для правки (PJ-3.3).
pub(crate) struct ProjectDialog {
    /// Проєкт, що правиться; `None` — новий.
    old: Option<Project>,
    dir: Input,
    name: Input,
    /// Каталог, який запропонував ZMC: змінений людиною — уже відомий (A-7.3).
    offered: String,
    /// Назва, яку ZMC поставив за каталогом: поки в полі вона, назва йде за
    /// каталогом. `None` — правка.
    followed: Option<String>,
    /// Каталог і скільки chats Claude Code має в ньому (PJ-3.4).
    chats: Option<(String, usize)>,
    /// Каталог, про який уже питали.
    asked: String,
    /// Новий проєкт — для Alt-F12: після запису його chats (PJ-2.1).
    for_chats: bool,
}

impl ProjectDialog {
    fn new(old: Option<Project>, dir: String) -> Self {
        let name = old.as_ref().map_or_else(|| name_of_dir(&dir), |project| project.name.clone());
        Self {
            followed: old.is_none().then(|| name.clone()),
            old,
            dir: Input::new(dir.clone(), 40),
            name: Input::new(name, 40),
            asked: dir.clone(),
            offered: dir,
            chats: None,
            for_chats: false,
        }
    }

    fn dir_value(&self) -> String {
        self.dir.value().trim().to_string()
    }

    /// Назва за каталогом, якої в полі ще нема; `None` — людина вписала свою
    /// чи поле вже таке.
    fn due_name(&self) -> Option<String> {
        if self.followed.as_deref() != Some(self.name.value()) {
            return None;
        }
        Some(name_of_dir(self.dir.value())).filter(|name| name != self.name.value())
    }

    fn follow(&mut self) {
        if let Some(name) = self.due_name() {
            self.name = Input::new(name.clone(), 40);
            self.followed = Some(name);
        }
    }

    fn old_name(&self) -> Option<&str> {
        self.old.as_ref().map(|project| project.name.as_str())
    }

    /// Назву вписала людина чи її записано: URL її не міняє.
    fn own_name(&self) -> Option<String> {
        (self.followed.as_deref() != Some(self.name.value())).then(|| self.name.value().trim().to_string())
    }

    /// Каталог записано чи змінила людина: клон ляже саме в нього.
    fn known_dir(&self) -> Option<String> {
        let dir = self.dir_value();
        let recorded = self.old.as_ref().is_some_and(|project| !project.dir.is_empty());
        (!dir.is_empty() && (recorded || dir != self.offered.trim())).then_some(dir)
    }

    fn put(&self) -> ProjectOp {
        let project = Project { name: self.name.value().trim().to_string(), dir: self.dir_value(), ..self.old.clone().unwrap_or_default() };
        ProjectOp::Put { old: self.old_name().map(str::to_string), project }
    }

    /// Людина пішла з поля каталогу: chats — уже нового.
    fn ask_chats(&mut self, cx: &mut DialogCx) {
        let dir = self.dir_value();
        if self.old.is_some() || dir == self.asked {
            return;
        }
        self.asked = dir.clone();
        let ticket = cx.ticket;
        cx.after(move |shell, _, cx| shell.project_chats_count(ticket, dir, cx));
    }

    fn chats_line(&self) -> Option<String> {
        let (dir, count) = self.chats.as_ref()?;
        (*count > 0 && *dir == self.dir_value()).then(|| match count {
            1 => "Claude Code has 1 chat in this directory: it becomes the project's chat.".to_string(),
            count => format!("Claude Code has {count} chats in this directory: they become the project's chats."),
        })
    }
}

impl Dialog for ProjectDialog {
    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::field(W_DIR),
            Widget::field(W_NAME),
            Widget::button(W_OK, "&OK").default(),
            Widget::button(W_CLONE, "C&lone...").stays(),
            Widget::button(W_CANCEL, "&Cancel").cancel(),
        ]
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        match id {
            W_DIR => Some(&mut self.dir),
            W_NAME => {
                self.follow();
                Some(&mut self.name)
            }
            _ => None,
        }
    }

    fn key(&mut self, _: &gpui::Keystroke, cx: &mut DialogCx) -> DialogKey {
        self.ask_chats(cx);
        DialogKey::Pass
    }

    fn action(&mut self, _: &dyn gpui::Action, cx: &mut DialogCx) -> DialogKey {
        self.ask_chats(cx);
        DialogKey::Pass
    }

    fn pressed(&mut self, id: WidgetId, cx: &mut DialogCx) -> DialogKey {
        if !matches!(id, W_OK | W_CLONE) {
            return DialogKey::Pass;
        }
        self.follow();
        let clone = id == W_CLONE;
        // Для клону каталог і назва важать, лише коли їх дала людина чи
        // проєкт; решту дасть URL.
        let dir = if clone { self.known_dir().unwrap_or_default() } else { self.dir_value() };
        if let Some(text) = bad_dir(&dir) {
            return refuse(cx, PROJECT, text);
        }
        let name = if clone { self.own_name() } else { Some(self.name.value().trim().to_string()) };
        if let Some(text) = name.as_deref().and_then(|name| bad_name(&cx.shell.projects, name, self.old_name())) {
            return refuse(cx, PROJECT, text);
        }
        if !clone {
            return DialogKey::Pass;
        }
        let from = CloneFrom { old: self.old.clone(), name, dir: self.known_dir(), window: Some(cx.ticket) };
        cx.after(move |shell, window, cx| shell.clone_open(from, window, cx));
        DialogKey::Taken
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let width = window_width(rcx);
        let due = self.due_name().map(|name| Input::new(name, 40));
        let note = self.chats_line().map(|text| crate::input_dialog::wrap_words(&text, width)).unwrap_or_default();
        let lines = note.len();
        let body = div()
            .flex()
            .flex_col()
            .child(label(rcx, "Project directory:", width))
            .child(rcx.field(W_DIR, &self.dir, width, &theme))
            .child(label(rcx, "Project name:", width))
            .child(rcx.field(W_NAME, due.as_ref().unwrap_or(&self.name), width, &theme))
            .children(note.iter().map(|line| label(rcx, line, width)))
            .child(separator(width, theme.dialog, rcx.metrics()))
            .child(rcx.button_row(&[W_OK, W_CLONE, W_CANCEL], width, &theme))
            .into_any_element();
        DialogView::new(PROJECT, width, body).keyed(lines)
    }

    fn finish(self: Box<Self>, end: DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        match end {
            // Проєкт уже записав Clone, і вікно знято ним.
            DialogEnd::Dismissed => {}
            DialogEnd::Cancelled => {
                let back = shell.project_row(self.old_name());
                let show = if self.for_chats { Show::Chats } else { Show::Projects(back) };
                shell.valise_list_at(show, window, cx);
            }
            DialogEnd::Done => {
                let op = self.put();
                let ProjectOp::Put { old, project } = &op else { return };
                let (new, name) = (old.is_none(), project.name.clone());
                shell.save_project_op(op, cx);
                if new {
                    // Новий проєкт — поточний (PJ-3.5).
                    shell.project_chosen(name, self.for_chats, window, cx);
                } else {
                    let at = shell.project_row(Some(&name));
                    shell.valise_list_at(Show::Projects(at), window, cx);
                }
            }
        }
    }

    dialog_any!();
}

fn window_width(rcx: &RenderCx) -> usize {
    (rcx.columns / 2).max(48).min(rcx.columns.saturating_sub(6)).max(20)
}

fn label(rcx: &RenderCx, text: &str, width: usize) -> AnyElement {
    rcx.text(pad_right(text, width), rcx.shell.theme.dialog, Some(width))
}

/// Звідки відкрито Clone (A-7.3).
#[derive(Clone, Debug, Default)]
pub(crate) struct CloneFrom {
    /// Проєкт, що вже є у валізі.
    pub(crate) old: Option<Project>,
    /// Назва від людини чи записана: URL її не міняє.
    pub(crate) name: Option<String>,
    /// Каталог, уже відомий: записаний чи змінений людиною.
    pub(crate) dir: Option<String>,
    /// Вікно Project під ним.
    pub(crate) window: Option<Ticket>,
}

/// Вікно Clone (A-7.3).
pub(crate) struct CloneDialog {
    from: CloneFrom,
    url: Input,
    parent: Input,
    remote: Input,
    /// Назва remote, яку поставив ZMC: `clone.defaultRemoteName` заміняє лише
    /// її.
    offered_remote: Option<String>,
}

impl CloneDialog {
    /// Остання частина шляху: з відомого каталогу, інакше з URL.
    fn leaf(&self) -> String {
        self.from.dir.as_deref().map(name_of_dir).unwrap_or_else(|| name_of_url(self.url.value()))
    }

    fn target(&self) -> String {
        format!("{}/{}", self.parent.value().trim().trim_end_matches('/'), self.leaf())
    }

    /// Проєкт, який запише Clone; `Err` — текст людині.
    fn project(&self, projects: &[Project]) -> Result<Project, String> {
        let (url, remote) = (self.url.value().trim(), self.remote.value().trim());
        if url.is_empty() {
            return Err("Enter the Git URL".into());
        }
        if !valid_project_field(url) {
            return Err(format!("The Git URL must not contain \";\": \"{url}\""));
        }
        let leaf = self.leaf();
        if leaf.is_empty() {
            return Err(format!("There is no directory name in the Git URL: \"{url}\""));
        }
        if !self.parent.value().trim().starts_with('/') {
            return Err(format!("The parent directory must be an absolute path: \"{}\"", self.parent.value().trim()));
        }
        if let Some(text) = bad_dir(&self.target()) {
            return Err(text);
        }
        if remote.is_empty() || !valid_project_field(remote) || remote.contains(char::is_whitespace) || remote.starts_with('-') {
            return Err(format!("Bad remote name \"{remote}\""));
        }
        let name = self.from.name.clone().unwrap_or(leaf);
        if let Some(text) = bad_name(projects, &name, self.from.old.as_ref().map(|old| old.name.as_str())) {
            return Err(text);
        }
        Ok(Project { name, dir: self.target(), git: without_password(url), remote: remote.to_string() })
    }
}

impl Dialog for CloneDialog {
    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::field(W_URL),
            Widget::field(W_PARENT),
            Widget::field(W_REMOTE),
            Widget::button(W_CLONE_OK, "C&lone").default().stays(),
            Widget::button(W_CLONE_CANCEL, "&Cancel").cancel(),
        ]
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        match id {
            W_URL => Some(&mut self.url),
            W_PARENT => Some(&mut self.parent),
            W_REMOTE => Some(&mut self.remote),
            _ => None,
        }
    }

    /// Вікно лишається, поки хост не скаже, що каталог вільний: помилка — над
    /// ним, а введене на місці.
    fn pressed(&mut self, id: WidgetId, cx: &mut DialogCx) -> DialogKey {
        if id != W_CLONE_OK {
            return DialogKey::Pass;
        }
        match self.project(&cx.shell.projects) {
            Ok(project) => {
                let (from, url, ticket) = (self.from.clone(), self.url.value().trim().to_string(), cx.ticket);
                cx.after(move |shell, _, cx| shell.clone_check(ticket, from, project, url, cx));
                DialogKey::Taken
            }
            Err(text) => refuse(cx, CLONE, text),
        }
    }

    fn render(&self, rcx: &RenderCx) -> DialogView {
        let theme = rcx.theme(false);
        let width = window_width(rcx);
        let target = if self.leaf().is_empty() { String::new() } else { self.target() };
        // Підказка без підпису: з порожнім URL підпис стояв би сам і скидався б
        // на незаповнене поле.
        let target = mc_text::truncate_middle(&target, width);
        let body = div()
            .flex()
            .flex_col()
            .child(label(rcx, "Git URL:", width))
            .child(rcx.field(W_URL, &self.url, width, &theme))
            .child(label(rcx, "Parent directory:", width))
            .child(rcx.field(W_PARENT, &self.parent, width, &theme))
            .child(label(rcx, "Remote name:", width))
            .child(rcx.field(W_REMOTE, &self.remote, width, &theme))
            .child(label(rcx, &target, width))
            .child(separator(width, theme.dialog, rcx.metrics()))
            .child(rcx.button_row(&[W_CLONE_OK, W_CLONE_CANCEL], width, &theme))
            .into_any_element();
        DialogView::new(CLONE, width, body)
    }

    /// Скасовано — під ним вікно Project, якщо Clone відкрито з нього.
    fn finish(self: Box<Self>, _: DialogEnd, _: &mut McShell, _: &mut Window, _: &mut Context<McShell>) {}

    dialog_any!();
}

/// Один git remote репозиторію проєкту.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Remote {
    name: String,
    url: String,
}

impl std::fmt::Display for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.name.is_empty() { f.write_str(&self.url) } else { write!(f, "{} {}", self.name, self.url) }
    }
}

/// Що робити з remotes репозиторію (A-7.4).
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Nothing,
    /// Записати й сказати рядком повідомлення.
    Record(Remote),
    /// Записане розійшлося з репозиторієм: `Was` / `Now`.
    Changed(Remote),
    /// Кілька — вибирає людина.
    Choose(Vec<Remote>),
}

/// Записане проти remotes репозиторію: ZMC не вибирає серед рівних і не
/// переписує записаного без людини.
fn judge(project: &Project, remotes: &[Remote]) -> Verdict {
    let one_of = |found: Vec<Remote>, one: fn(Remote) -> Verdict| match found.as_slice() {
        [] => Verdict::Nothing,
        [only] => one(only.clone()),
        _ => Verdict::Choose(found),
    };
    if project.git.is_empty() {
        return one_of(remotes.to_vec(), Verdict::Record);
    }
    let same_url = |remote: &&Remote| remote.url == project.git;
    if project.remote.is_empty() {
        if let Some(remote) = remotes.iter().find(same_url) {
            return Verdict::Record(remote.clone());
        }
    } else if remotes.iter().any(|remote| remote.name == project.remote && remote.url == project.git) {
        return Verdict::Nothing;
    }
    // Той самий remote з іншим URL чи той самий URL під іншою назвою; нема ні
    // того, ні того — будь-який з тих, що є.
    let kin: Vec<Remote> = remotes.iter().filter(|remote| same_url(remote) || remote.name == project.remote).cloned().collect();
    one_of(if kin.is_empty() { remotes.to_vec() } else { kin }, Verdict::Changed)
}

/// Скрипт remotes каталогу `dir`: лише коли корінь репозиторію — сам каталог.
/// Вивід — записи `git config -z`: ключ, перенесення рядка, значення.
fn remotes_script(dir: &str) -> String {
    format!(
        "cd {} 2>/dev/null || exit 0; top=$(git rev-parse --show-toplevel 2>/dev/null) || exit 0; \
         [ \"$top\" = \"$(pwd -P)\" ] || exit 0; git config --local -z --get-regexp '^remote\\..*\\.url$'; exit 0",
        crate::langservers::sh_quote(dir)
    )
}

fn parse_remotes(out: &str) -> Vec<Remote> {
    let mut remotes: Vec<Remote> = Vec::new();
    for entry in out.split('\0') {
        let Some((key, url)) = entry.split_once('\n') else { continue };
        let Some(name) = key.strip_prefix("remote.").and_then(|key| key.strip_suffix(".url")) else { continue };
        // Другий URL того самого remote — ще одне місце push, а не звідки
        // клонувати; того, що не влізе в рядок валізи, не записати.
        if remotes.iter().any(|known| known.name == name) || !valid_project_field(name) || !valid_project_field(url) {
            continue;
        }
        remotes.push(Remote { name: name.to_string(), url: without_password(url) });
    }
    remotes
}

/// Скрипт: каталогу `dir` нема або він порожній — код 0.
fn vacant_script(dir: &str) -> String {
    let dir = crate::langservers::sh_quote(dir);
    format!("[ -e {dir} ] || [ -L {dir} ] || exit 0; [ -d {dir} ] && [ -z \"$(ls -A {dir})\" ]")
}

impl McShell {
    /// Вікно Project: новий проєкт (`None`) — каталог активної панелі, правка —
    /// записане (PJ-3.3). `for_chats` — людина прийшла по chats (PJ-2.1).
    pub(crate) fn project_edit(&mut self, project: Option<Project>, for_chats: bool, cx: &mut Context<Self>) {
        let dir = match &project {
            Some(project) => project.dir.clone(),
            None => self.panel_dir(),
        };
        let new = project.is_none();
        let ticket = self.show_dialog(ProjectDialog { for_chats, ..ProjectDialog::new(project, dir.clone()) });
        if new {
            self.project_chats_count(ticket, dir, cx);
        }
        cx.notify();
    }

    /// Каталог активної панелі на хості табору (A-7.2); сервер чи архів —
    /// порожньо (R-337).
    fn panel_dir(&self) -> String {
        self.list(self.active).local_cwd().map(|dir| dir.display().to_string()).unwrap_or_default()
    }

    /// Рядок вікна Project про chats, які Claude Code уже має в каталозі
    /// (PJ-3.4): з'являється, коли відповість Opsbox; поля на нього не чекають.
    fn project_chats_count(&mut self, window: Ticket, dir: String, cx: &mut Context<Self>) {
        let chats = match (mc_vfs::VfsPath::parse(&dir), self.quiet()) {
            (Some(mc_vfs::VfsPath::Local(path)), Some(host)) if dir.starts_with('/') => host.claude().chats(&path),
            _ => return,
        };
        cx.spawn(async move |this, cx| {
            let count = chats.await.map(|chats| chats.len()).unwrap_or(0);
            this.update(cx, |this, cx| {
                this.modals.with::<ProjectDialog, _>(window, |dialog| dialog.chats = Some((dir, count)));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Вікно Clone (A-7.3): записане в проєкті — у полях, решта — як для
    /// нового клону.
    pub(crate) fn clone_open(&mut self, from: CloneFrom, _: &mut Window, cx: &mut Context<Self>) {
        let (url, recorded) = from.old.as_ref().map(|old| (old.git.clone(), old.remote.clone())).unwrap_or_default();
        let parent = from.dir.as_deref().map_or_else(|| self.panel_dir(), parent_of);
        let last = self.field_history(REMOTE_HISTORY).last().cloned();
        let known = Some(recorded).filter(|remote| !remote.is_empty()).or(last);
        let offered_remote = known.is_none().then(|| ORIGIN.to_string());
        let remote = self.history_input(known.unwrap_or_else(|| ORIGIN.to_string()), 40, REMOTE_HISTORY);
        let ask = offered_remote.is_some();
        let ticket = self.show_dialog(CloneDialog { from, url: Input::new(url, 40), parent: Input::new(parent, 40), remote, offered_remote });
        cx.notify();
        if !ask {
            return;
        }
        // Назва з налаштувань git; не задано — лишається `origin`.
        let Some(script) = self.host_shell("git config --get clone.defaultRemoteName; exit 0".into(), cx) else { return };
        cx.spawn(async move |this, cx| {
            let Ok((out, _, _)) = script.await else { return };
            let name = out.trim().to_string();
            if name.is_empty() {
                return;
            }
            this.update(cx, |this, cx| {
                let input = this.history_input(name, 40, REMOTE_HISTORY);
                this.modals.with::<CloneDialog, _>(ticket, |dialog| {
                    if dialog.offered_remote.take().as_deref() == Some(dialog.remote.value()) {
                        dialog.remote = input;
                    }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Кнопка Clone: каталог мусить бути вільний — тоді проєкт записано, він
    /// поточний, а клон іде як Run (A-7.3). Зайнятий — помилка над вікном, у
    /// валізу не записано нічого.
    fn clone_check(&mut self, dialog: Ticket, from: CloneFrom, project: Project, url: String, cx: &mut Context<Self>) {
        let Some(check) = self.host_shell(vacant_script(&project.dir), cx) else { return };
        let call = crate::call::Call::action().wait().context("Cannot check the directory");
        self.call(crate::targets::Target::Modal(dialog), call, move |_| check, move |this, (_, _, vacant), cx| {
            if !vacant {
                this.modals.message(CLONE, format!("The directory is not empty:\n{}", project.dir));
                cx.notify();
                return;
            }
            this.remember_field(REMOTE_HISTORY, project.remote.clone(), cx);
            this.dismiss(dialog, cx);
            if let Some(window) = from.window {
                this.dismiss(window, cx);
            }
            let old = from.old.map(|old| old.name);
            this.save_project_op(ProjectOp::Put { old, project: project.clone() }, cx);
            this.set_current_project(&project.name);
            this.clone_run(&project, &url, cx);
        }, cx);
    }

    /// `git clone` у каталог проєкту — окремим Run: вивід — у Main log, паролі
    /// й питання git — діалогами ZMC.
    fn clone_run(&mut self, project: &Project, url: &str, cx: &mut Context<Self>) {
        let quote = mc_ext::macros::name_quote;
        let command = format!("git clone -o {} {} {}", quote(&project.remote), quote(url), quote(&project.dir));
        // Run не з Prompt (SL-10.3): своє походження, щоб не потрапляти в
        // правила Prompt. З Code layer, як user menu (ST-4.1): видно в strip,
        // якщо людина досі там.
        let back = self.here();
        // Каталог запуску — домівка на хості табору, а не каталог панелі:
        // директорія проєкту абсолютна, а панель в архіві чи на сервері
        // відмовила б (R-106).
        let dir = self.host_facts().home().unwrap_or_else(|| PathBuf::from("/"));
        self.launch(crate::runs::Launch { cmd: command, name: None, started: None, dir, origin: mc_session::run::Origin::Clone, back, chat: None, script: None, copies: Vec::new(), quiet: false, block: None }, cx);
    }

    /// Звірка git remotes проєкту (A-7.4) — щоразу, коли він став
    /// поточним і коли відкрито його chats.
    pub(crate) fn check_remotes(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(dir) = self.project_camp_dir(name) else { return };
        let Some(script) = self.host_shell(remotes_script(&dir.to_string_lossy()), cx) else { return };
        let name = name.to_string();
        cx.spawn_in(window, async move |this, cx| {
            // Репозиторій не прочитався — записане лишається, як і без нього.
            let Ok((out, _, _)) = script.await else { return };
            let remotes = parse_remotes(&out);
            this.update_in(cx, |this, window, cx| this.remotes_found(name, remotes, window, cx)).ok();
        })
        .detach();
    }

    fn remotes_found(&mut self, name: String, remotes: Vec<Remote>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.projects.iter().find(|p| p.name == name).cloned() else { return };
        let verdict = judge(&project, &remotes);
        if verdict == Verdict::Nothing {
            return;
        }
        if let Verdict::Record(remote) = verdict {
            self.notice(format!("Project \"{name}\": Git remote {remote} is recorded"), cx);
            self.record_remote(&name, remote, cx);
            return;
        }
        // Уже питали: до наступного запуску ZMC — так, як людина відповіла.
        if !self.remotes_asked.insert(project.dir.clone()) {
            return;
        }
        let was = Remote { name: project.remote.clone(), url: project.git.clone() };
        match verdict {
            Verdict::Changed(now) => {
                let text = format!("The Git remote of project \"{name}\" has changed\nWas: {was}\nNow: {now}");
                self.modals.show(
                    crate::query::QueryDialog::new(PROJECT, text, &["&Update", "&Keep"], 1, false, move |this, answer, _, cx| {
                        if answer == Some(0) {
                            this.answer_remote(&name, now, cx);
                        }
                    })
                    .boxed(),
                );
            }
            Verdict::Choose(remotes) => {
                let mut items = vec!["<Not now>".to_string()];
                items.extend(remotes.iter().map(Remote::to_string));
                let title = format!("Git remote of project \"{name}\"");
                let limit = self.window_columns(window).saturating_sub(6);
                let width = items.iter().chain([&title]).map(|item| mc_text::display_width(item) + 4).max().unwrap_or(0).min(limit);
                let rows = items.len().min(self.screen_rows(window).saturating_sub(6)).max(1);
                let items = items.iter().map(|item| mc_text::truncate_right(item, width.saturating_sub(4))).collect();
                self.modals.show(
                    crate::chooser::ChooserDialog::new(title, items, move |this, end, _, cx| {
                        if let crate::chooser::ChooserEnd::Chosen(index) = end
                            && let Some(remote) = index.checked_sub(1).and_then(|index| remotes.get(index))
                        {
                            this.answer_remote(&name, remote.clone(), cx);
                        }
                    })
                    .window(rows, width)
                    .boxed(),
                );
            }
            Verdict::Nothing | Verdict::Record(_) => {}
        }
        cx.notify();
    }

    /// Людина назвала remote: записати, а нову зміну знов показати.
    fn answer_remote(&mut self, name: &str, remote: Remote, cx: &mut Context<Self>) {
        if let Some(project) = self.projects.iter().find(|p| p.name == name) {
            self.remotes_asked.remove(&project.dir);
        }
        self.record_remote(name, remote, cx);
    }

    fn record_remote(&mut self, name: &str, remote: Remote, cx: &mut Context<Self>) {
        let Some(project) = self.projects.iter().find(|p| p.name == name) else { return };
        let project = Project { git: remote.url, remote: remote.name, ..project.clone() };
        self.save_project_op(ProjectOp::Put { old: Some(name.to_string()), project }, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn project(git: &str, remote: &str) -> Project {
        Project { name: "p".into(), dir: "/p".into(), git: git.into(), remote: remote.into() }
    }

    fn remote(name: &str, url: &str) -> Remote {
        Remote { name: name.into(), url: url.into() }
    }

    #[test]
    fn назви_з_каталогу_й_url() {
        assert_eq!(name_of_dir("/home/u/proj/"), "proj");
        assert_eq!(name_of_dir("/"), "");
        assert_eq!(name_of_dir(""), "");
        assert_eq!(parent_of("/home/u/proj"), "/home/u");
        assert_eq!(parent_of("/proj"), "/");
        for url in ["git@github.com:me/foo.git", "https://x.org/me/foo/", "ssh://h/srv/foo.git", "host:foo", "/srv/git/foo/.git"] {
            assert_eq!(name_of_url(url), "foo", "{url}");
        }
        assert_eq!(name_of_url(""), "");
    }

    #[test]
    fn пароль_у_валізу_не_йде() {
        assert_eq!(without_password("https://me:secret@x.org/a.git"), "https://me@x.org/a.git");
        assert_eq!(without_password(" https://me@x.org/a.git "), "https://me@x.org/a.git");
        assert_eq!(without_password("git@x.org:a.git"), "git@x.org:a.git");
        assert_eq!(without_password("https://x.org/a:b@c"), "https://x.org/a:b@c");
    }

    #[test]
    fn назва_йде_за_каталогом_поки_її_не_змінили() {
        let mut dialog = ProjectDialog::new(None, "/a/b".into());
        assert_eq!(dialog.name.value(), "b");
        assert_eq!(dialog.known_dir(), None, "запропонований каталог — ще не відомий");
        dialog.dir.set_value("/a/c");
        assert_eq!(dialog.field(W_NAME).map(|input| input.value().to_string()).as_deref(), Some("c"));
        assert_eq!(dialog.known_dir().as_deref(), Some("/a/c"));
        assert_eq!(dialog.own_name(), None);
        dialog.name.set_value("mine");
        dialog.dir.set_value("/a/d");
        assert_eq!(dialog.field(W_NAME).map(|input| input.value().to_string()).as_deref(), Some("mine"));
        assert_eq!(dialog.own_name().as_deref(), Some("mine"));
        // Правка: каталог назви не міняє.
        let mut dialog = ProjectDialog::new(Some(project("", "")), "/p".into());
        dialog.dir.set_value("/q");
        assert_eq!(dialog.field(W_NAME).map(|input| input.value().to_string()).as_deref(), Some("p"));
        assert_eq!(dialog.known_dir().as_deref(), Some("/q"));
    }

    fn clone_dialog(from: CloneFrom, url: &str, parent: &str) -> CloneDialog {
        CloneDialog { from, url: Input::new(url, 40), parent: Input::new(parent, 40), remote: Input::new(ORIGIN, 40), offered_remote: None }
    }

    #[test]
    fn куди_ляже_клон() {
        let new = clone_dialog(CloneFrom::default(), "git@x:me/foo.git", "/src/");
        assert_eq!(new.project(&[]), Ok(Project { name: "foo".into(), dir: "/src/foo".into(), git: "git@x:me/foo.git".into(), remote: "origin".into() }));
        let known = CloneFrom { name: Some("mine".into()), dir: Some("/src/dir".into()), ..Default::default() };
        let project = clone_dialog(known, "git@x:me/foo.git", "/other").project(&[]).unwrap();
        assert_eq!((project.name.as_str(), project.dir.as_str()), ("mine", "/other/dir"));
    }

    #[test]
    fn clone_відмовляє_до_запису() {
        let refused = |url: &str, parent: &str, projects: &[Project]| clone_dialog(CloneFrom::default(), url, parent).project(projects).is_err();
        assert!(refused("", "/src", &[]));
        assert!(refused("git@x:p.git", "src", &[]));
        assert!(refused("git@x:p.git", "", &[]));
        assert!(refused("git@x:p.git", "/src", &[project("", "")]), "назву зайнято");
        assert!(!refused("git@x:p.git", "/src", &[]));
    }

    #[test]
    fn звірка_remotes() {
        let (a, b) = (remote("origin", "A"), remote("fork", "B"));
        assert_eq!(judge(&project("A", "origin"), &[]), Verdict::Nothing);
        assert_eq!(judge(&project("A", "origin"), &[b.clone(), a.clone()]), Verdict::Nothing);
        assert_eq!(judge(&project("", ""), std::slice::from_ref(&a)), Verdict::Record(a.clone()));
        assert_eq!(judge(&project("", ""), &[a.clone(), b.clone()]), Verdict::Choose(vec![a.clone(), b.clone()]));
        assert_eq!(judge(&project("B", ""), &[a.clone(), b.clone()]), Verdict::Record(b.clone()), "назву дописано за URL");
        assert_eq!(judge(&project("C", ""), std::slice::from_ref(&a)), Verdict::Changed(a.clone()));
        assert_eq!(judge(&project("Z", "origin"), &[a.clone(), b.clone()]), Verdict::Changed(a.clone()), "URL змінено");
        assert_eq!(judge(&project("B", "old"), &[a.clone(), b.clone()]), Verdict::Changed(b.clone()), "перейменовано");
        assert_eq!(judge(&project("Z", "gone"), std::slice::from_ref(&a)), Verdict::Changed(a.clone()), "видалено, лишився один");
        assert_eq!(judge(&project("Z", "gone"), &[a.clone(), b.clone()]), Verdict::Choose(vec![a, b]));
    }

    #[test]
    fn вивід_git_config() {
        let out = "remote.origin.url\nhttps://u:p@x/a.git\0remote.origin.url\nother\0remote.my.fork.url\ngit@x:b.git\0";
        assert_eq!(parse_remotes(out), [remote("origin", "https://u@x/a.git"), remote("my.fork", "git@x:b.git")]);
        assert!(parse_remotes("").is_empty());
    }

    #[test]
    fn скрипти() {
        let root = std::env::temp_dir().join(format!("zmc-remotes-{}", std::process::id()));
        let repo = root.join("a b");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        let sh = |script: &str| std::process::Command::new("sh").args(["-c", script]).output().unwrap();
        let quoted = crate::langservers::sh_quote(&repo.to_string_lossy());
        assert!(sh(&format!("cd {quoted} && git init -q && git remote add origin git@x:a.git")).status.success());
        let remotes = |dir: &Path| parse_remotes(&String::from_utf8_lossy(&sh(&remotes_script(&dir.to_string_lossy())).stdout));
        assert_eq!(remotes(&repo), [remote("origin", "git@x:a.git")]);
        assert!(remotes(&repo.join("sub")).is_empty(), "репозиторій вище — чужий");
        assert!(remotes(&root.join("none")).is_empty());
        let vacant = |dir: &Path| sh(&vacant_script(&dir.to_string_lossy())).status.success();
        assert!(vacant(&root.join("none")));
        assert!(vacant(&repo.join("sub")));
        assert!(!vacant(&repo));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
