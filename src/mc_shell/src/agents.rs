//! Проєкти й chats Claude Code (doc/SPEC-zmc.md §31): діалоги проєктів і
//! chats, chat screen — Run з терміналом, у якому `claude` (SH-14.4). Chats — ті, що
//! Claude Code тримає на хості табору (CS-5, CS-6); сам агент — термінальний
//! Claude Code: ZMC не відтворює роботи з ним.

use std::path::{Path, PathBuf};

use gpui::{Context, Window};
use mc_widget::Input;

use crate::{AgentNew, McShell};
use crate::valises::Show;
use mc_session::agent::ClaudeChat as Chat;
use mc_valise::agents::{Project, ProjectOp};

/// Назва діалогу chats (Chooser).
pub(crate) const CHATS_TITLE: &str = "Chats";
const NEW_CHAT: &str = "<New chat>";

/// Проєкт, що його створюють чи правлять, — поле за полем.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectDraft {
    /// Назва проєкту, що правиться; `None` — новий.
    old: Option<String>,
    project: Project,
    field: ProjectField,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProjectField {
    /// Першим — каталог: назву пропонують за ним (PJ-3.3).
    #[default]
    Dir,
    Name,
    Git,
}

/// Chat screen: Run, у якому ZMC запустив `claude` chat (CS-4).
#[derive(Clone, Debug)]
pub(crate) struct ChatShell {
    pub project: String,
    pub session: String,
    pub title: String,
}

impl ChatShell {
    /// Мітка chat для Opsbox (`RunSpec::chat`): вікно, що підхопить сесію,
    /// знову знатиме chat Run (archReview261011 §9.7).
    pub(crate) fn tag(&self) -> String {
        [self.project.as_str(), self.session.as_str(), self.title.as_str()].join("\0")
    }

    /// Chat з мітки `RunInfo.chat`; порожня чи чужа — `None`.
    pub(crate) fn from_tag(tag: &str) -> Option<Self> {
        let mut parts = tag.splitn(3, '\0');
        let (project, session, title) = (parts.next()?, parts.next()?, parts.next()?);
        (!project.is_empty()).then(|| Self { project: project.into(), session: session.into(), title: title.into() })
    }
}

/// Налаштування запуску `claude` (CS-4.3).
const CLAUDE_SETTINGS: &str = r#"{"preferredNotifChannel":"terminal_bell"}"#;

/// Що показали перевірки хоста перед chat (`start_chat`).
enum ChatCheck {
    /// Директорії проєкту на хості нема.
    NoDir,
    /// `claude` на хості нема.
    NotInstalled,
    /// Можна відкривати; помилка логіну, якщо логін був і не вдався.
    Ready(Option<String>),
}

impl McShell {
    /// Alt-F12 (PJ-2.1): chats поточного проєкту; поточного нема — вікно
    /// валіз і проєктів, і вибраний там стає поточним.
    pub(crate) fn agent_new(&mut self, _: &AgentNew, window: &mut Window, cx: &mut Context<Self>) {
        if self.no_valise_for_projects(cx) {
            return;
        }
        match self.current_project().map(|p| p.name.clone()) {
            Some(project) => self.chat_list(project, window, cx),
            None => self.valise_list_at(Show::Projects(None), window, cx),
        }
    }

    /// Поточний проєкт вікна (PJ-1.1): лише поки він є серед проєктів валізи.
    pub(crate) fn current_project(&self) -> Option<&Project> {
        current_of(&self.projects, self.project.as_deref())
    }

    /// Проєкти валізи — наново (розпакування, подія валізи від іншого вікна):
    /// lscode коренів, яких серед них не стало, зупиняється, хоч би де
    /// проєкт прибрали чи перенесли (LC-2.2, R-112).
    pub(crate) fn set_projects(&mut self, projects: Vec<Project>, cx: &mut Context<Self>) {
        self.projects = projects;
        self.lsp_projects_changed(cx);
    }

    /// Проєкт `name` стає поточним (PJ-1.3).
    pub(crate) fn set_current_project(&mut self, name: &str) {
        self.project = Some(name.to_string());
    }

    /// Стан lscode проєкту для рядка списку (LC-4.4): проєкт без каталогу —
    /// `—`, решта — спільним правилом.
    pub(crate) fn project_lscode_state(&self, dir: &str) -> String {
        if dir.is_empty() {
            return "—".into();
        }
        self.lscode_state_text(Path::new(dir))
    }

    /// Вікно проєктів відкрито (LC-4.4): опис — одним скриптом `test -f`
    /// на хості табору; lscode проєктів з описом стартує, бо стан індексу
    /// дає лише він (LC-2.2). Рядок під списками малюється наново, коли
    /// прийде відповідь.
    pub(crate) fn projects_lscode_states(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dirs: Vec<String> = self.projects.iter().map(|p| p.dir.clone()).filter(|d| !d.is_empty()).collect();
        if dirs.is_empty() {
            return;
        }
        let script = dirs.iter().map(|d| format!("[ -f {} ] && printf '%s\n' {};", crate::langservers::sh_quote(&format!("{d}/.lscode.json")), crate::langservers::sh_quote(d))).collect::<Vec<_>>().join(" ");
        let Some(check) = self.host_shell(format!("{script} exit 0"), cx) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let Ok((out, _, _)) = check.await else { return };
            this.update_in(cx, |this, window, cx| {
                let found: Vec<PathBuf> = out.lines().map(PathBuf::from).collect();
                for dir in &dirs {
                    let dir = PathBuf::from(dir);
                    let described = found.contains(&dir);
                    this.lscode_mark_described(&dir, described);
                    if described {
                        this.lscode_quiet(dir, Box::new(|_, _, _, cx| cx.notify()), window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Рядок проєкту `name` у колонці проєктів; нема — поточний.
    fn project_row(&self, name: Option<&str>) -> Option<usize> {
        name.and_then(|name| self.projects.iter().position(|p| p.name == name))
    }

    /// Вибір у колонці проєктів: вибраний стає поточним, далі його chats
    /// (PJ-1.3); `None` — новий проєкт.
    pub(crate) fn project_chosen(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        match name {
            Some(name) if self.project_gone(&name) => {}
            Some(name) => {
                self.set_current_project(&name);
                self.chat_list(name, window, cx)
            }
            None => self.project_edit(None, window, cx),
        }
    }

    /// Проєкту, який людина бачила в списку, уже нема (прибрали в іншому
    /// вікні): сказати, а не діяти на інший (R-40).
    fn project_gone(&mut self, name: &str) -> bool {
        let gone = !self.projects.iter().any(|p| p.name == name);
        if gone {
            self.modals.message("Projects", format!("Project \"{name}\" is not in the valise any more"));
        }
        gone
    }

    /// Edit (F4) у колонці проєктів; проєкту вже нема — сказати (R-40).
    pub(crate) fn project_edit_named(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_gone(name) {
            cx.notify();
            return;
        }
        let project = self.projects.iter().find(|p| p.name == name).cloned();
        self.project_edit(project, window, cx);
    }

    /// Code index (F5) і Reindex (F6) у колонці проєктів — поверх вікна
    /// (SPEC lscode LC-3.1, LC-4.1).
    pub(crate) fn project_index(&mut self, name: &str, reindex: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_gone(name) {
            cx.notify();
            return;
        }
        match self.project_camp_dir(name) {
            Ok(root) if !reindex => self.code_index_open(root, window, cx),
            Ok(root) => self.lscode_reindex(root, None, window, cx),
            Err(text) => {
                self.modals.message("Projects", text);
                cx.notify();
            }
        }
    }

    /// Remove (F8): питання, далі назад до вікна з курсором на рядку, що став
    /// на місце прибраного (PJ-3.2); No — теж назад.
    pub(crate) fn project_remove_ask(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_gone(name) {
            self.valise_list_at(Show::Projects(None), window, cx);
            return;
        }
        let back = self.project_row(Some(name));
        self.modals.show(crate::query::QueryDialog::new("Projects", format!("Remove project \"{name}\"?"), &["&Yes", "&No"], 1, false, {
            let name = name.to_string();
            move |this, answer, window, cx| {
                // Проєкт прибрали в іншому вікні — питання нічиє (R-195).
                let Some(index) = this.projects.iter().position(|p| p.name == name) else {
                    this.valise_list_at(Show::Projects(None), window, cx);
                    return;
                };
                if answer != Some(0) {
                    this.valise_list_at(Show::Projects(back), window, cx);
                    return;
                }
                this.save_project_op(mc_valise::agents::ProjectOp::Remove(name), cx);
                let at = if index < this.projects.len() || this.projects.is_empty() { index } else { this.projects.len() - 1 };
                this.valise_list_at(Show::Projects(Some(at)), window, cx);
            }
        }).boxed());
        cx.notify();
    }

    /// Новий проєкт (`None`) чи правка наявного: каталог, назва, git — по
    /// черзі (PJ-3.3); назву пропонують за каталогом.
    pub(crate) fn project_edit(&mut self, project: Option<Project>, window: &mut Window, cx: &mut Context<Self>) {
        let draft = match project {
            Some(project) => ProjectDraft { old: Some(project.name.clone()), project, field: ProjectField::Dir },
            None => ProjectDraft {
                // Каталог проєкту — абсолютний шлях на хості табору (A-7.2):
                // панель із протоколом пропозиції не дає (R-337).
                project: Project { dir: self.list(self.active).local_cwd().map(|dir| dir.display().to_string()).unwrap_or_default(), ..Default::default() },
                ..Default::default()
            },
        };
        self.project_ask(draft, window, cx);
    }

    fn project_ask(&mut self, draft: ProjectDraft, window: &mut Window, cx: &mut Context<Self>) {
        let (label, value) = match draft.field {
            ProjectField::Name => ("Project name:", draft.project.name.clone()),
            ProjectField::Dir => ("Project directory:", draft.project.dir.clone()),
            ProjectField::Git => ("Git repository (may be empty):", draft.project.git.clone()),
        };
        let width = (self.window_columns(window) / 2).max(40);
        // Esc на будь-якому полі — назад до вікна, нічого не змінено.
        let back = self.project_row(draft.old.as_deref());
        let mut dialog = crate::input_dialog::InputDialog::new("Project", label.into(), Input::new(value, width), {
            let draft = Box::new(draft.clone());
            move |this, value, window, cx| {
                this.project_field(*draft, value, window, cx);
            }
        })
        .on_cancel(move |this, window, cx| this.valise_list_at(Show::Projects(back), window, cx));
        if draft.field == ProjectField::Name && draft.old.is_none() {
            dialog = dialog.note(self.chats_note(&draft.project.dir, cx));
        }
        self.modals.show(dialog.boxed());
        cx.notify();
    }

    /// Рядок про chats, які Claude Code уже має в каталозі нового проєкту
    /// (PJ-3.4): з'являється, коли відповість Opsbox; поле на нього не чекає.
    fn chats_note(&mut self, dir: &str, cx: &mut Context<Self>) -> std::rc::Rc<std::cell::RefCell<String>> {
        let note = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let chats = match (mc_vfs::VfsPath::parse(dir), self.quiet()) {
            (Some(mc_vfs::VfsPath::Local(dir)), Some(host)) => host.claude().chats(&dir),
            _ => return note,
        };
        let fill = note.clone();
        cx.spawn(async move |this, cx| {
            let count = chats.await.map(|chats| chats.len()).unwrap_or(0);
            if count > 0 {
                *fill.borrow_mut() = format!("Claude Code has {count} chats in this directory: they become the project's chats.");
                this.update(cx, |_, cx| cx.notify()).ok();
            }
        })
        .detach();
        note
    }

    /// Поле з помилкою — повідомлення над тим самим полем з набраним
    /// значенням (PJ-3.2).
    fn project_retry(&mut self, mut draft: ProjectDraft, value: String, text: String, window: &mut Window, cx: &mut Context<Self>) {
        match draft.field {
            ProjectField::Name => draft.project.name = value,
            ProjectField::Dir => draft.project.dir = value,
            ProjectField::Git => draft.project.git = value,
        }
        self.project_ask(draft, window, cx);
        self.modals.message("Project", text);
        cx.notify();
    }

    /// Відповідь на поле проєкту: далі наступне поле чи запис.
    pub(crate) fn project_field(&mut self, mut draft: ProjectDraft, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let value = value.trim().to_string();
        match draft.field {
            ProjectField::Dir => {
                // Каталог — на хості табору, і `~` там ніхто не розгорне: інакше
                // старт chat шукав би буквальний `~/proj`, а клон створив би
                // `./~/proj` (codeReview261002 #28).
                if !value.is_empty() && !value.starts_with('/') {
                    let text = format!("The project directory must be an absolute path: \"{value}\"");
                    self.project_retry(draft, value, text, window, cx);
                    return;
                }
                if draft.old.is_none() && draft.project.name.is_empty() {
                    draft.project.name = name_of_dir(&value);
                }
                draft.project.dir = value;
                draft.field = ProjectField::Name;
                self.project_ask(draft, window, cx);
            }
            ProjectField::Name => {
                if !mc_valise::agents::valid_project_name(&value) {
                    let text = format!("Bad project name \"{value}\"");
                    self.project_retry(draft, value, text, window, cx);
                    return;
                }
                let taken = self.projects.iter().any(|p| p.name == value) && draft.old.as_deref() != Some(value.as_str());
                if taken {
                    let text = format!("Project \"{value}\" already exists");
                    self.project_retry(draft, value, text, window, cx);
                    return;
                }
                draft.project.name = value;
                draft.field = ProjectField::Git;
                self.project_ask(draft, window, cx);
            }
            ProjectField::Git => {
                draft.project.git = value;
                let name = draft.project.name.clone();
                let new = draft.old.is_none();
                let op = ProjectOp::Put { old: draft.old, project: draft.project };
                self.save_project_op(op, cx);
                if new {
                    // Новий проєкт — поточний, далі його chats (PJ-3.5).
                    self.set_current_project(&name);
                    self.chat_list(name, window, cx);
                } else {
                    let at = self.project_row(Some(&name));
                    self.valise_list_at(Show::Projects(at), window, cx);
                }
            }
        }
    }

    /// Проєкти — у валізі (A-7.1): без неї їх нема, як і всього, що від них
    /// залежить (chats агента, мовні сервери). `true` — валізи нема, людині
    /// сказано.
    pub(crate) fn no_valise_for_projects(&mut self, cx: &mut Context<Self>) -> bool {
        self.no_valise("Projects", "projects live", cx)
    }

    /// Без валізи — гола MC (P-12.5): налаштувань, яких нема де зберегти, нема.
    /// `true` — валізи нема, і людині сказано, що `what` живе у валізі.
    pub(crate) fn no_valise(&mut self, title: &str, what: &str, cx: &mut Context<Self>) -> bool {
        if self.binding.valise().is_some() {
            return false;
        }
        self.modals.message(title.to_string(), format!("There is no valise in this window: {what} in a valise"));
        cx.notify();
        true
    }

    /// Зміна проєктів — поверх свіжого вмісту валізи (як hotlist, P-12.2);
    /// без валізи — лише в пам'яті.
    pub(crate) fn save_project_op(&mut self, op: ProjectOp, cx: &mut Context<Self>) {
        if self.binding.valise().is_none() {
            return;
        }
        // Директорію змінено: chats Claude Code — за нею (CS-7.3).
        let moved_dir = match &op {
            ProjectOp::Put { old: Some(old), project } => self
                .projects
                .iter()
                .find(|p| p.name == *old)
                .filter(|before| !before.dir.is_empty() && !project.dir.is_empty() && before.dir.trim_end_matches('/') != project.dir.trim_end_matches('/'))
                .map(|before| (PathBuf::from(&before.dir), PathBuf::from(&project.dir))),
            _ => None,
        };
        if let Some((from, to)) = moved_dir {
            self.ask_move_chats(from, to, cx);
        }
        mc_valise::agents::apply_project_op(&mut self.projects, &op);
        // Прибраний проєкт чи новий каталог — lscode старого кореня геть (LC-2.2).
        self.lsp_projects_changed(cx);
        // Перейменування: відкриті chats — під нову назву (codeReview261002 #27).
        let renamed = match &op {
            ProjectOp::Put { old: Some(old), project } if *old != project.name => Some((old.clone(), project.name.clone())),
            _ => None,
        };
        if let Some((old, new)) = renamed {
            self.project_renamed(&old, &new);
        }
        cx.notify();
        let Some((store, queue)) = self.binding.valise().map(|valise| (valise.store.clone(), valise.queue())) else {
            return;
        };
        let host = self.quiet();
        cx.spawn(async move |this, cx| {
            let _turn = queue.lock().await;
            let fresh = match store.read(mc_valise::agents::PROJECTS) {
                Ok(bytes) => bytes.unwrap_or_default(),
                Err(err) => {
                    this.update(cx, |this, cx| this.notice(format!("valise projects: {err}"), cx)).ok();
                    return;
                }
            };
            let mut projects = mc_valise::agents::parse_projects(&String::from_utf8_lossy(&fresh));
            mc_valise::agents::apply_project_op(&mut projects, &op);
            let text = mc_valise::agents::render_projects(&projects).into_bytes();
            if let Err(err) = store.write(mc_valise::agents::PROJECTS, text.clone()) {
                this.update(cx, |this, cx| this.notice(format!("valise projects: {err}"), cx)).ok();
                return;
            }
            if let Some(host) = host {
                host.valise().changed(mc_valise::agents::PROJECTS, &text).await;
            }
            this.update(cx, |this, cx| {
                this.projects = projects;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Проєкт `old` перейменовано на `new` (PJ-1.4) — тут чи в іншому вікні
    /// валізи: поточний лишається поточним, відкриті chats — під новою
    /// назвою і в пам'яті, і в мітці Opsbox (вікно, що підхопить сесію, їх
    /// знайде), останній показаний chat — під новим ключем (R-194).
    pub(crate) fn project_renamed(&mut self, old: &str, new: &str) {
        if self.project.as_deref() == Some(old) {
            self.project = Some(new.to_string());
        }
        if let Some(id) = self.session.last_chat.remove(old) {
            self.session.last_chat.insert(new.to_string(), id);
        }
        for run in self.session.shell.runs.list.iter_mut() {
            let Some(chat) = run.chat_mut().filter(|chat| chat.project == old) else { continue };
            chat.project = new.to_string();
            let tag = chat.tag();
            run.handle().relabel(&tag);
        }
    }

    /// Директорію проєкту `from` змінено на `to`: якщо там є chats Claude Code,
    /// питання, чи перенести їх (CS-7.3).
    fn ask_move_chats(&mut self, from: PathBuf, to: PathBuf, cx: &mut Context<Self>) {
        // Питання — услід за зміною проєкту: не прочитались chats —
        // сповіщенням, а не модаллю поверх.
        let link = self.link_target();
        let dir = from.clone();
        // Рахує тим самим правилом, що переносить скрипт: за `cwd`, разом із
        // підкаталогами (CS-7.1 п. 1, R-88).
        self.call(link, crate::call::Call::background().context("Cannot read Claude Code chats"), move |host| host.claude().chats_under(&dir), move |this, (count, memory), _| {
            // Пам'ять проєкту переїжджає й без chats: Claude Code вичищає
            // старі транскрипти, а `memory/` лишає (R-113).
            let question = match (count, memory) {
                (0, false) => return,
                (0, true) => "Move the Claude Code project memory to the new directory?".to_string(),
                (count, false) => format!("Move {count} Claude Code chats to the new directory?"),
                (count, true) => format!("Move {count} Claude Code chats and the project memory to the new directory?"),
            };
            this.modals.show(crate::query::QueryDialog::new("Project", question, &["&Yes", "&No"], 0, false, move |this, answer, _, cx| {
                if answer == Some(0) { this.move_chats(from, to, cx); }
            }).boxed());
        }, cx);
    }

    /// Chats Claude Code директорії `from` — до `to` (CS-7.1); пропущене —
    /// повідомленням.
    pub(crate) fn move_chats(&mut self, from: PathBuf, to: PathBuf, cx: &mut Context<Self>) {
        let source = from.clone();
        self.call_result(self.link_target(), crate::call::Call::action(),
            move |host| host.claude().move_chats(&source, &to),
            move |this, moved, cx| {
                let moved = moved.or(|err| {
                    this.modals.message("Claude Code", format!("Cannot move the chats of {}\n{err}", from.display()));
                    crate::call::Handled::Shown
                });
                if let Some(out) = moved {
                    this.notice_skipped_chats(&out, cx);
                }
            },
            cx,
        );
    }

    /// Рядки `skipped …` виводу `claude-move` — людині.
    fn notice_skipped_chats(&mut self, out: &str, cx: &mut Context<Self>) {
        let skipped: Vec<&str> = out.lines().filter(|line| line.starts_with("skipped ")).collect();
        if !skipped.is_empty() {
            self.modals.message("Claude Code", format!("Some chats were not moved:\n{}", skipped.join("\n")));
            cx.notify();
        }
    }

    /// Директорія проєкту на хості табору; `None` — її нема чи вона не на
    /// хості табору.
    pub(crate) fn project_local_dir(&self, project: &str) -> Option<PathBuf> {
        self.project_camp_dir(project).ok()
    }

    /// Директорія проєкту на хості табору — для всього, що працює з нею там:
    /// chat (DR-127), корінь lscode (LC-2.1), Code index і Reindex (R-40).
    /// Нема директорії чи вона не на хості табору — текст людині.
    pub(crate) fn project_camp_dir(&self, project: &str) -> Result<PathBuf, String> {
        let dir = self.projects.iter().find(|p| p.name == project).map(|p| p.dir.as_str()).unwrap_or_default();
        match mc_vfs::VfsPath::parse(dir) {
            Some(mc_vfs::VfsPath::Local(path)) if !dir.is_empty() => Ok(path),
            // Інший хост — змонтувати (sshfs) чи тримати сирці в таборі.
            Some(_) if !dir.is_empty() => Err("The project directory must be a path on the camp host:\nmount the other host there (sshfs) or keep the sources in the camp.".into()),
            _ => Err(format!("Project \"{project}\" has no directory")),
        }
    }

    /// Діалог chats проєкту (CS-5.1): новий chat першим, далі chats Claude
    /// Code директорії проєкту на хості табору, від свіжих.
    fn chat_list(&mut self, project: String, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_list_at(project, None, window, cx);
    }

    /// Chats проєкту, перечитані з хоста, з курсором на рядку `at` (PJ-4.1).
    /// Список chats проєкту з курсором на chat `keep` (PJ-4.1, R-49): за
    /// сесією, а не за номером рядка — порядок і звуження F7 номер міняють.
    /// `None` чи такого chat нема — перший рядок.
    fn chat_list_at(&mut self, project: String, keep: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.project_local_dir(&project) else {
            self.show_chats(project, Vec::new(), 0, window, cx);
            return;
        };
        // Chats — з хоста цього зв'язку: після перепідключення список застарів.
        let link = self.link_target();
        self.call_in(link, crate::call::Call::action().context("Cannot read Claude Code chats"), move |host| host.claude().chats(&dir), move |this, chats, window, cx| {
            let at = keep.and_then(|session| chats.iter().position(|chat| chat.session == session)).map_or(0, |index| index + 1);
            this.show_chats(project, chats, at, window, cx);
        }, window, cx);
    }

    fn show_chats(&mut self, project: String, chats: Vec<Chat>, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let columns = self.window_columns(window);
        let width = (columns * 2 / 3).max(30).min(columns.saturating_sub(6));
        let mut items = vec![NEW_CHAT.to_string()];
        items.extend(chats.iter().map(|chat| {
            mc_text::truncate_right(&chat.title.replace('\n', " "), width.saturating_sub(4))
        }));
        let rows = items.len().min(self.screen_rows(window).saturating_sub(6)).max(1);
        let at = at.min(items.len() - 1);
        let open = std::rc::Rc::new((project, chats));
        let keys = open.clone();
        self.modals.show(
            crate::chooser::ChooserDialog::new(CHATS_TITLE, items, move |this, end, window, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end {
                    let (project, chats) = (*open).clone();
                    this.chat_chosen(project, chats, index, window, cx);
                }
            })
            .selected(at)
            .keys(crate::chooser::ChooserKeys::Rows)
            .on_key(move |this, key, index, list, _, cx| {
                this.chat_key(key, index, &keys.0, &keys.1, list, cx);
            })
            .window(rows, width)
            .boxed(),
        );
        cx.notify();
    }

    /// Вибір у діалозі chats: новий chat чи продовження.
    pub(crate) fn chat_chosen(&mut self, project: String, chats: Vec<mc_session::agent::ClaudeChat>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match index.checked_sub(1).and_then(|i| chats.get(i).cloned()) {
            Some(chat) => self.chat_open_check(project, chat.session, chat.title, window, cx),
            None => self.start_chat(project, None, "New chat".into(), false, None, window, cx),
        }
    }

    /// Chat уже живий на хості табору (CS-8.1)? Так — питання (CS-8.2), ні —
    /// chat відкривається.
    fn chat_open_check(&mut self, project: String, session: String, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let link = self.link_target();
        self.call_in(link, crate::call::Call::action().context("Cannot read Claude Code chats"), |host| host.claude().live(), move |this, live, window, cx| {
                let live = live.into_iter().any(|l| l.session == session);
                let shell = this.session.shell.runs.list.iter().find(|run| run.running() && run.chat().is_some_and(|chat| chat.session == session)).map(|run| run.id());
                if !live && shell.is_none() {
                    this.start_chat(project, Some(session), title, false, None, window, cx);
                    return;
                }
                let buttons: &'static [&'static str] =
                    if shell.is_some() { &["&Switch to it", "Continue as a &new chat", "&Cancel"] } else { &["Continue as a &new chat", "&Cancel"] };
                this.modals.show(crate::query::QueryDialog::new("Claude Code", format!("Chat \"{}\" is already open on this host.", mc_text::truncate_right(&title, 40)), buttons, buttons.len() - 1, false, move |this, answer, window, cx| {
                    this.chat_open_answer(answer, (project, session, title), shell, window, cx);
                }).boxed());
            }, window, cx);
    }

    /// Відповідь на «chat уже відкритий» (CS-8.2).
    pub(crate) fn chat_open_answer(
        &mut self,
        answer: Option<usize>,
        (project, session, title): (String, String, String),
        shell: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (answer, shell) {
            (Some(0), Some(id)) => {
                self.show_shell_screen(crate::runs::ShellScreen::Run(id));
                cx.notify();
            }
            (Some(1), Some(_)) | (Some(0), None) => self.start_chat(project, Some(session), title, true, None, window, cx),
            _ => {}
        }
    }

    /// F7, F8, F9 у діалозі chats (CS-5.5 — CS-5.7); після F8 і F9 людина
    /// повертається до списку (PJ-4.1).
    pub(crate) fn chat_key(&mut self, key: &str, index: usize, project: &str, chats: &[mc_session::agent::ClaudeChat], list: crate::modals::Ticket, cx: &mut Context<Self>) -> bool {
        let (project, chats) = (project.to_string(), chats.to_vec());
        // F7 — пошук у транскриптах chats проєкту.
        if key == "f7" {
            self.dismiss(list, cx);
            self.modals.show(crate::input_dialog::InputDialog::new("Chats", "Search chats for:".into(), Input::new("", 40), move |this, value, window, cx| {
                this.search_chats(project, chats, value, window, cx);
            }).boxed());
            cx.notify();
            return true;
        }
        if key == "f9" {
            self.strip_ask(project, chats, index, list, cx);
            return true;
        }
        if !matches!(key, "f8" | "delete") {
            return false;
        }
        let Some(chat) = index.checked_sub(1).and_then(|i| chats.get(i).cloned()) else {
            return true;
        };
        // Після видалення курсор — на chat, що стояв за видаленим, а на
        // останньому — на попередньому (PJ-4.1).
        let after = chats.get(index).or_else(|| index.checked_sub(2).and_then(|i| chats.get(i))).map(|next| next.session.clone());
        // Список лишається під питанням: No — він і є (PJ-4.1).
        self.modals.show(crate::query::QueryDialog::new("Chats", format!("Delete chat \"{}\"?\nIt is removed from Claude Code on this host.", mc_text::truncate_right(&chat.title, 40)), &["&Yes", "&No"], 1, false, {
            move |this, answer, window, cx| {
                if answer == Some(0) {
                    this.remove_chat(project, chat.chat, after, list, window, cx);
                }
            }
        }).boxed());
        cx.notify();
        true
    }

    /// F9 у діалозі chats (CS-5.7): питання з розміром до й після, порахованим
    /// на хості без зміни файла. Відкритий chat не чіпається: відмову `Live`
    /// дає сама дія (PT-6.28). Список лишається під питанням і
    /// повідомленнями (PJ-4.1).
    fn strip_ask(&mut self, project: String, chats: Vec<mc_session::agent::ClaudeChat>, index: usize, list: crate::modals::Ticket, cx: &mut Context<Self>) {
        let Some(chat) = index.checked_sub(1).and_then(|i| chats.get(i).cloned()) else {
            return;
        };
        let handle = chat.chat.clone();
        let work = move |_: mc_session::Session| async move { Ok::<_, mc_vfs::VfsError>(open_or(handle.strip(true).await)) };
        // Пробний прохід читає весь транскрипт: заглушка тримає клавіші й дає
        // Esc, тож повтор F9 не ставить двох питань (O-1.4, R-109). Список
        // зник — питати нема про що.
        let target = crate::targets::Target::Modal(list);
        self.call(target, crate::call::Call::action().wait().context("Cannot read Claude Code chats"), work, move |this, count, _| {
                this.modals.show(match count {
                    None => crate::messages::message("Chats", "The chat is open: close it first"),
                    Some(Err(err)) => crate::messages::message("Chats", format!("Claude Code chat: {err}")),
                    Some(Ok((0, _, _))) => crate::messages::message("Chats", "There are no old screenshots in the chat"),
                    Some(Ok((removed, before, after))) => crate::query::QueryDialog::new("Chats", format!(
                            "Remove {removed} old screenshots from chat \"{}\"?\n{} -> {}",
                            mc_text::truncate_right(&chat.title, 40),
                            mc_panel::size_trunc(before, 7).trim(),
                            mc_panel::size_trunc(after, 7).trim()
                        ), &["&Yes", "&No"], 1, false, {
                        move |this, answer, window, cx| {
                            if answer == Some(0) {
                                // Час транскрипту змінився — список перечитується.
                                this.strip_chat(project, chat.chat, Some(chat.session.clone()), list, window, cx);
                            }
                        }
                    }).boxed(),
                });
            }, cx);
    }

    /// Старі знімки геть — з транскрипту на хості (CS-5.7); далі chats,
    /// перечитані, з курсором на тому самому рядку.
    pub(crate) fn strip_chat(&mut self, project: String, chat: mc_session::agent::Chat, keep: Option<String>, list: crate::modals::Ticket, window: &mut Window, cx: &mut Context<Self>) {
        // Переписування — під заглушкою: друга чистка того самого chat поруч
        // не стартує (R-109).
        self.call_result_in(self.link_target(), crate::call::Call::action().wait(),
            move |_| async move { Ok::<_, std::convert::Infallible>(open_or(chat.strip(false).await)) },
            move |this, stripped, window, cx| match stripped.value() {
                // Chat відкрили, поки стояло питання: відмова — над тим самим
                // списком, як у видаленні (CS-5.7, PJ-4.1, R-110).
                None => {
                    this.modals.message("Chats", "The chat is open: close it first");
                    cx.notify();
                }
                stripped => {
                    // Свій список — наново, лише якщо він ще є (O-2.2).
                    if this.dismiss(list, cx) {
                        this.chat_list_at(project, keep.clone(), window, cx);
                    }
                    if let Some(Err(err)) = stripped {
                        this.notice(format!("Claude Code chat: {err}"), cx);
                    }
                }
            },
            window,
            cx,
        );
    }

    /// Chats проєкту, у транскрипті чи назві яких є `text` (CS-5.5), — тим
    /// самим діалогом. Шукає Opsbox на хості.
    pub(crate) fn search_chats(&mut self, project: String, chats: Vec<mc_session::agent::ClaudeChat>, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.project_local_dir(&project) else {
            return;
        };
        // Знайдене — на хості цього зв'язку, як і сам список chats.
        let link = self.link_target();
        self.call_in(link, crate::call::Call::action().context("Cannot search Claude Code chats"), move |host| host.claude().search(&dir, &text), move |this, found, window, cx| {
            let chats = chats.into_iter().filter(|chat| found.contains(&chat.session)).collect();
            this.show_chats(project, chats, 0, window, cx);
        }, window, cx);
    }

    /// Видалити chat з Claude Code на хості табору (CS-5.6); відкритий — ні:
    /// відмову `Live` дає сама дія (PT-6.28). Далі chats, перечитані з хоста,
    /// курсор — на рядку видаленого (PJ-4.1).
    pub(crate) fn remove_chat(&mut self, project: String, chat: mc_session::agent::Chat, keep: Option<String>, list: crate::modals::Ticket, window: &mut Window, cx: &mut Context<Self>) {
        let work = move |_: mc_session::Session| async move { Ok::<_, mc_vfs::VfsError>(open_or(chat.delete().await)) };
        let link = self.link_target();
        self.call_in(link, crate::call::Call::action().context("Cannot read Claude Code chats"), work, move |this, deleted, window, cx| match deleted {
                // Відкритий chat не видаляється; список — під повідомленням.
                None => {
                    this.modals.message("Chats", "The chat is open: close it first");
                    cx.notify();
                }
                Some(deleted) => {
                    // Свій список — наново, лише якщо він ще є (O-2.2, R-109).
                    if this.dismiss(list, cx) {
                        this.chat_list_at(project, keep.clone(), window, cx);
                    }
                    if let Err(err) = deleted {
                        this.notice(format!("Claude Code chat: {err}"), cx);
                    }
                }
            }, window, cx);
    }

    /// Chat `session` проєкту (`None` — новий) у каталозі проєкту на хості
    /// табору (CS-5.2). Каталог на іншому хості — людині сказано, як бути
    /// (D7). `prompt` — перше повідомлення нового chat (доручення агентові,
    /// SPEC lscode LC-3.7).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_chat(&mut self, project: String, session: Option<String>, title: String, fork: bool, prompt: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.projects.iter().any(|p| p.name == project) {
            return;
        }
        // Агент працює з файлами лише на хості табору (DR-127).
        let cwd = match self.project_camp_dir(&project) {
            Ok(cwd) => cwd,
            Err(text) => {
                self.modals.message("Claude Code", text);
                cx.notify();
                return;
            }
        };
        // Табір на іншому хості: логін Claude Code — з цієї машини (A-6.2, CS-4.5).
        let login = self.camp.claude_login_from_pult().then(claude_credentials);
        let git = self.projects.iter().find(|p| p.name == project).map(|p| p.git.clone()).unwrap_or_default();
        let machine = self.camp.machine_name();
        let probe = cwd.clone();
        // Перевірки йдуть до хоста цього зв'язку: chat після перепідключення
        // чи переїзду не відкривається в новій сесії.
        let link = self.link_target();
        self.call_result_in(link, crate::call::Call::action(),
            move |host| async move {
                // Директорії ще нема: з git repo — запропонувати клон (A-7.3).
                // Інший збій перевірки — не «нема» і не «не встановлено»:
                // помилка виклику (CE-3.4, R-111).
                match host.files().metadata(&mc_vfs::VfsPath::Local(probe), true).await {
                    Err(mc_vfs::VfsError::NotFound) => return Ok(ChatCheck::NoDir),
                    Err(err) => return Err(err),
                    Ok(_) => {}
                }
                // `claude` ставить людина (CS-4.4): лише коли Opsbox відповів,
                // що його нема.
                if host.claude().available().await?.is_none() {
                    return Ok(ChatCheck::NotInstalled);
                }
                let login = match login {
                    Some(credentials) => host.claude().login(&credentials).await.err().map(|err| err.to_string()),
                    None => None,
                };
                Ok(ChatCheck::Ready(login))
            },
            move |this, check, _, cx| {
                let Some(check) = check.or(|err| {
                    this.modals.message("Claude Code", format!("Cannot start the chat\n{err}"));
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                match check {
                    ChatCheck::NoDir => {
                        this.modals.show(if git.is_empty() {
                            crate::messages::message("Claude Code", format!("There is no directory {}", cwd.display()))
                        } else {
                            crate::query::QueryDialog::new("Claude Code", format!("There is no directory\n{}\nClone {git} into it?", cwd.display()), &["&Yes", "&No"], 0, false, {
                                let project = project.clone();
                                move |this, answer, _, cx| {
                                    if answer == Some(0) { this.clone_project(&project, cx); }
                                }
                            }).boxed()
                        });
                    }
                    ChatCheck::NotInstalled => {
                        this.modals.message("Claude Code", format!("Claude Code is not installed on {machine}:\ninstall it there (see claude.ai/code)"));
                    }
                    ChatCheck::Ready(login) => {
                        if let Some(err) = login {
                            this.notice(format!("Claude Code login: {err}"), cx);
                        }
                        this.open_chat_shell(project, cwd, session, title, fork, prompt, cx);
                    }
                }
            },
            window,
            cx,
        );
    }

    /// Chat screen (CS-4.1, SH-14.4): Run з терміналом, у якому `claude`
    /// продовжує chat `session` чи починає новий із наперед відомою сесією.
    #[allow(clippy::too_many_arguments)]
    fn open_chat_shell(&mut self, project: String, cwd: PathBuf, session: Option<String>, title: String, fork: bool, prompt: Option<String>, cx: &mut Context<Self>) {
        // Продовжити як новий chat (CS-8.2): нову сесію дасть Claude Code.
        let (session, flag) = match session {
            Some(session) if fork => (session, "--fork-session --resume"),
            Some(session) => (session, "--resume"),
            None => (uuid::Uuid::new_v4().to_string(), "--session-id"),
        };
        let quote = mc_paths::shell::quote;
        let mut command = format!("claude {flag} {session} --settings {}", quote(CLAUDE_SETTINGS));
        // Перше повідомлення — позиційний prompt `claude`.
        if let Some(prompt) = prompt {
            command.push_str(" -- ");
            command.push_str(&quote(&prompt));
        }
        // Продовжений як новий — теж chat screen проєкту (Ctl-x Ctl-a), але
        // без номера сесії: нову дасть Claude Code, а відкриття старого chat
        // не мусить знайти цей shell (codeReview261006 WGF #92).
        let session = if fork { String::new() } else { session };
        let chat = Some(ChatShell { project, session, title });
        self.launch(
            crate::runs::Launch {
                cmd: command,
                name: None,
                started: None,
                dir: cwd,
                origin: mc_session::run::Origin::Chat,
                back: crate::shelllayer::Back::Nowhere,
                chat,
                script: None,
                copies: Vec::new(),
                quiet: false,
                block: None,
            },
            cx,
        );
    }

    /// `git clone` репозиторію проєкту в його директорію — окремим Run:
    /// вивід — у Main log, паролі й питання git — діалогами ZMC.
    pub(crate) fn clone_project(&mut self, project: &str, cx: &mut Context<Self>) {
        let Some(project) = self.projects.iter().find(|p| p.name == project).cloned() else {
            return;
        };
        let command = format!("git clone {} {}", mc_ext::macros::name_quote(&project.git), mc_ext::macros::name_quote(&project.dir));
        // Run не з Prompt (SL-10.3): своє походження, щоб не потрапляти в
        // правила Prompt.
        // З Code layer, як user menu (ST-4.1): видно в strip, якщо людина досі там.
        let back = self.here();
        // Каталог запуску — домівка на хості табору, а не каталог панелі:
        // директорія проєкту абсолютна, клон від каталогу запуску не залежить,
        // а панель в архіві чи на сервері відмовила б (A-7.3, R-106).
        let dir = self.host_facts().home().unwrap_or_else(|| PathBuf::from("/"));
        self.launch(crate::runs::Launch { cmd: command, name: None, started: None, dir, origin: mc_session::run::Origin::Clone, back, chat: None, script: None, copies: Vec::new(), quiet: false, block: None }, cx);
    }

    /// Ctl-x Ctl-a (CS-11.2, PJ-5): позначені файли активної панелі (нема
    /// — під курсором), у Code screen — його файл, — згадками `@шлях` у ввід
    /// `claude` останнього показаного chat поточного проєкту; далі
    /// показується цей chat.
    pub(crate) fn claude_mention(&mut self, _: &crate::ClaudeMention, _window: &mut Window, cx: &mut Context<Self>) {
        let files: Vec<mc_vfs::VfsPath> = match self.file() {
            Some(file) => file.named().cloned().into_iter().collect(),
            None => {
                let list = self.list(self.active);
                let mut marked: Vec<usize> = list.marked.iter().copied().collect();
                marked.sort_unstable();
                let mut files: Vec<mc_vfs::VfsPath> = marked.into_iter().filter_map(|i| list.entries().get(i)).map(|e| e.path()).collect();
                if files.is_empty() {
                    files.extend(list.selected().map(|e| e.path()));
                }
                files
            }
        };
        // Будь-які файли хоста табору (PJ-5.2): архів, SFTP, інший хост — ні.
        let local: Option<Vec<PathBuf>> = files
            .iter()
            .map(|f| match f {
                mc_vfs::VfsPath::Local(path) => Some(path.clone()),
                _ => None,
            })
            .collect();
        let Some(paths) = local.filter(|paths| !paths.is_empty()) else {
            self.modals.message("Claude Code", "Only files on the camp host can be mentioned");
            cx.notify();
            return;
        };
        let Some((project, dir)) = self.current_project().map(|p| (p.name.clone(), p.dir.clone())) else {
            let text = format!("There is no current project: choose one in {}", self.with_key("Valises", "ValiseList"));
            self.modals.message("Claude Code", &text);
            cx.notify();
            return;
        };
        let running = |this: &Self, id: &u64| this.session.shell.runs.get(*id).is_some_and(|run| run.running() && run.chat().is_some_and(|chat| chat.project == project));
        let shell_id = self
            .session.last_chat
            .get(&project)
            .copied()
            .filter(|id| running(self, id))
            .or_else(|| self.session.shell.runs.list.iter().map(|run| run.id()).find(|id| running(self, id)));
        let Some(shell) = shell_id else {
            self.modals.message("Claude Code", format!("No open chat of project \"{project}\""));
            cx.notify();
            return;
        };
        let text = mention_text(&paths, &dir);
        self.run_screen_paste(shell, &text, cx);
        self.show_shell_screen(crate::runs::ShellScreen::Run(shell));
        cx.notify();
    }

    /// Директорія проєкту валізи, у якій лежить `path` (найглибша).
    pub(crate) fn project_dir_of(&self, path: &std::path::Path) -> Option<PathBuf> {
        let name = self.project_of(path)?;
        self.projects.iter().find(|p| p.name == name).map(|p| PathBuf::from(&p.dir))
    }

    /// Проєкт валізи, у директорії якого `cwd` (найглибший).
    fn project_of(&self, cwd: &std::path::Path) -> Option<String> {
        let cwd = cwd.to_string_lossy();
        self.projects
            .iter()
            .filter(|p| !p.dir.is_empty() && (cwd == p.dir.trim_end_matches('/') || cwd.starts_with(&format!("{}/", p.dir.trim_end_matches('/')))))
            .max_by_key(|p| p.dir.len())
            .map(|p| p.name.clone())
    }
}

/// Згадки `@шлях` (PJ-5.5): у каталозі проєкту `dir` — відносно нього, поза
/// ним — повний; шлях із пробілом — у лапках. Порівняння — за компонентами
/// і як текст, без `realpath` (PJ-5.6).
fn mention_text(paths: &[PathBuf], dir: &str) -> String {
    paths
        .iter()
        .map(|p| {
            let rel = match dir {
                "" => None,
                dir => p.strip_prefix(dir).ok().filter(|rel| !rel.as_os_str().is_empty()),
            };
            let shown = rel.unwrap_or(p).to_string_lossy().into_owned();
            if shown.contains(' ') { format!("@\"{shown}\" ") } else { format!("@{shown} ") }
        })
        .collect()
}

/// Назва нового проєкту за його каталогом (PJ-3.3): ім'я останнього
/// компонента; корінь чи порожньо — порожня.
fn name_of_dir(dir: &str) -> String {
    dir.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string()
}

/// Поточний проєкт `name` серед `projects`: прибраний — уже не поточний
/// (PJ-1.1).
fn current_of<'a>(projects: &'a [Project], name: Option<&str>) -> Option<&'a Project> {
    projects.iter().find(|p| Some(p.name.as_str()) == name)
}

/// Файл логіну Claude Code цієї машини (`~/.claude/.credentials.json`,
/// `CLAUDE_CONFIG_DIR`, якщо задано); нема — порожньо.
fn claude_credentials() -> Vec<u8> {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude"));
    let file = mc_paths::PultPath::new(config.join(".credentials.json"));
    std::fs::read(file.fs_path()).unwrap_or_default()
}

/// Дія над chat (PT-6.28): `None` — chat відкритий у Claude Code (відмова
/// `Live`), інакше її результат.
fn open_or<T>(done: mc_vfs::VfsResult<T>) -> Option<mc_vfs::VfsResult<T>> {
    match done {
        Err(mc_vfs::VfsError::Live(_)) => None,
        done => Some(done),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn поточний_лише_поки_є_у_валізі() {
        let mut projects = vec![Project { name: "a".into(), ..Default::default() }, Project { name: "b".into(), ..Default::default() }];
        assert_eq!(current_of(&projects, Some("b")).map(|p| p.name.as_str()), Some("b"));
        assert!(current_of(&projects, None).is_none());
        mc_valise::agents::apply_project_op(&mut projects, &ProjectOp::Remove("b".into()));
        assert!(current_of(&projects, Some("b")).is_none(), "прибраний — не поточний");
    }

    #[test]
    fn згадки_відносно_проєкту_й_повні() {
        let paths: Vec<PathBuf> = ["/a/b/src/main.rs", "/a/bc/x.rs", "/other/my file.rs"].into_iter().map(PathBuf::from).collect();
        assert_eq!(mention_text(&paths, "/a/b"), "@src/main.rs @/a/bc/x.rs @\"/other/my file.rs\" ");
        assert_eq!(mention_text(&paths[..1], "/a/b/"), "@src/main.rs ");
        assert_eq!(mention_text(&[PathBuf::from("/a/b")], "/a/b"), "@/a/b ", "сам каталог — повним шляхом");
        assert_eq!(mention_text(&paths[..1], ""), "@/a/b/src/main.rs ");
    }

    #[test]
    fn назва_нового_проєкту_з_каталогу() {
        assert_eq!(name_of_dir("/home/u/proj/"), "proj");
        assert_eq!(name_of_dir("/home/u/proj"), "proj");
        assert_eq!(name_of_dir("/"), "");
        assert_eq!(name_of_dir(""), "");
    }
}
