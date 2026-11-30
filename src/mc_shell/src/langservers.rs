//! lscode у вікні (bigjob lscode, SPEC LC-): один процес на проєкт, стан
//! індексу, переходи до визначення й назад, використання, тип під
//! курсором, реалізації, пошук символу в проєкті, доповнення, список
//! символів файла з розбору буфера. Сам клієнт LSP — `mc_lsp`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use mc_lsp::client::{Client, Event, IndexState, Place, REQUEST_TIMEOUT};
use mc_lsp::lsp;
use mc_text::column::{TextPos, byte_col, char_col};

use super::*;
use mc_textfile::usertext::UserText as _;

/// Запит за позицією курсора (LC-5.2, LC-5.3).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Call {
    Definition,
    Usages,
    Hover,
    Implementations,
}

/// Місце для переходів: файл, рядок з 0 і стовпець у байтах UTF-8, як їх
/// дає lscode (LC-5.1). На межу знака й у знак стовпець стає за текстом
/// рядка, коли файл відкрито.
#[derive(Clone, Debug)]
pub(crate) struct Spot {
    path: PathBuf,
    row: u32,
    column: usize,
}

impl Spot {
    fn at(path: PathBuf, position: lsp::Position) -> Self {
        Self { path, row: position.line, column: position.character as usize }
    }
}

/// Стан індексу проєкту у вікні (LC-4.3), поки живе процес.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IndexView {
    pub(crate) ready: bool,
    /// Коли індекс востаннє змінено, секунди Unix; `None` — невідомо.
    pub(crate) at: Option<i64>,
    /// Індексація йде: фаза (`report`), порожня — ще без фази.
    pub(crate) indexing: Option<String>,
    /// Помилка останньої індексації.
    pub(crate) error: Option<String>,
}

impl IndexView {
    fn from_state(state: &IndexState) -> Self {
        Self { ready: state.ready, at: state.updated_at.as_deref().and_then(iso_timestamp), indexing: None, error: state.error.clone() }
    }

    /// Подія ходу індексації (LC-4.2).
    fn apply(&mut self, event: &Event, now: i64) {
        match event {
            Event::Begin => self.indexing = Some(String::new()),
            Event::Report(phase) => self.indexing = Some(phase.clone().unwrap_or_default()),
            Event::End(None) => {
                *self = Self { ready: true, at: Some(now), indexing: None, error: None };
            }
            Event::End(Some(error)) => {
                self.indexing = None;
                self.error = Some(error.clone());
            }
            Event::Log(_) => {}
        }
    }

    /// Показ стану (LC-4.3): `indexing фаза`, `indexed Nov 18 10:40`,
    /// `no index`, `failed[, indexed …]`.
    pub(crate) fn shown(&self) -> String {
        if let Some(phase) = &self.indexing {
            return if phase.is_empty() { "indexing".into() } else { format!("indexing {phase}") };
        }
        let index = match (self.ready, self.at) {
            (true, Some(at)) => format!("indexed {}", mc_panel::file_date(at)),
            (true, None) => "indexed".into(),
            (false, _) => "no index".into(),
        };
        match (&self.error, self.ready) {
            (Some(_), true) => format!("failed, {index}"),
            (Some(_), false) => "failed".into(),
            (None, _) => index,
        }
    }

    /// Готовий без помилки — порожня відповідь не потребує пояснення.
    fn settled(&self) -> bool {
        self.ready && self.indexing.is_none() && self.error.is_none()
    }

    /// Індексу нема й він не будується (LC-6.1).
    fn missing(&self) -> bool {
        !self.ready && self.indexing.is_none()
    }
}

/// ISO 8601 з часовим поясом (`updatedAt`) → секунди Unix.
fn iso_timestamp(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once('T')?;
    let mut ymd = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (ymd.next()??, ymd.next()??, ymd.next()??);
    let time_len = rest.find(['Z', '+', '-']).unwrap_or(rest.len());
    let (time, zone) = rest.split_at(time_len);
    let mut hms = time.split(':').map(|p| p.split('.').next().unwrap_or(p).parse::<i64>().ok());
    let (hh, mm, ss) = (hms.next()??, hms.next()??, hms.next().flatten().unwrap_or(0));
    let offset = match zone.chars().next() {
        None | Some('Z') => 0,
        Some(sign) => {
            let zone = zone.strip_prefix(sign)?;
            let (zh, zm) = zone.split_once(':').unwrap_or((zone, "0"));
            let minutes = zh.parse::<i64>().ok()? * 60 + zm.parse::<i64>().ok()?;
            if sign == '-' { -minutes * 60 } else { minutes * 60 }
        }
    };
    // Дні від епохи для григоріанської дати (алгоритм Говарда Гіннанта).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss - offset)
}

fn now_timestamp() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Що зробити з клієнтом, коли він запуститься.
type Then = Box<dyn FnOnce(&mut McShell, Arc<Client>, &mut Window, &mut Context<McShell>)>;

/// Процес lscode проєкту (LC-2.2).
struct Running {
    id: usize,
    root: PathBuf,
    client: Option<Arc<Client>>,
    index: IndexView,
    /// Дії, що чекають запуску.
    waiting: Vec<Then>,
}

/// lscode вікна.
#[derive(Default)]
pub(crate) struct LspRegistry {
    running: Vec<Running>,
    next_id: usize,
    /// Стек переходів і позиція в ньому (Alt+- / Alt++).
    stack: Vec<Spot>,
    stack_pos: usize,
    /// Місце, з якого показано список: у стек лягає лише з вибором.
    list_from: Option<Spot>,
    /// Корені, де знайдено `.lscode.json` (LC-6.1): «нема» не запам'ятовується.
    described: std::collections::HashSet<PathBuf>,
    /// Знайдене Alt+H для спливного вікна редактора.
    hover_ready: HoverReady,
    /// Лічильник `version` для `didChange` (lscode його не читає).
    version: Arc<AtomicI32>,
}

pub(crate) const DEFINITIONS_TITLE: &str = "Definitions";
pub(crate) const USAGES_TITLE: &str = "Usages";
pub(crate) const IMPLEMENTATIONS_TITLE: &str = "Implementations";
pub(crate) const SYMBOLS_TITLE: &str = "Symbols";
const TITLE: &str = "Code index";

fn uri(path: &Path) -> Option<lsp::Uri> {
    lsp::Uri::from_file_path(path).ok()
}

fn uri_path(uri: &lsp::Uri) -> Option<PathBuf> {
    uri.to_file_path().ok()
}

/// Скрипт на хості табору: stdout, stderr, чи вдалося.
pub(crate) type HostShell = futures::future::LocalBoxFuture<'static, Result<(String, String, bool), String>>;

/// Одинарні лапки shell.
pub(crate) fn sh_quote(text: &str) -> String {
    mc_lsp::launch::quote(text)
}

/// Команди встановлення індексаторів з контракту (LC-4.4): лише їх ZMC
/// упізнає в тексті помилки lscode.
const INSTALL_COMMANDS: [&str; 3] = ["sudo apt install lscode-scip-clang", "rustup component add rust-analyzer", "sudo apt install rust-analyzer"];

fn install_command(text: &str) -> Option<&'static str> {
    INSTALL_COMMANDS.iter().copied().find(|command| text.contains(command))
}

impl McShell {
    /// Корінь lscode — каталог проєкту валізи, у якому лежить файл;
    /// вкладені — найглибший (LC-2.1). Поза проєктами lscode нема.
    pub(crate) fn lsp_project_root(&self, path: &Path) -> Option<PathBuf> {
        self.projects
            .iter()
            .filter(|project| !project.dir.is_empty())
            .map(|project| PathBuf::from(&project.dir))
            .filter(|dir| path.starts_with(dir))
            .max_by_key(|dir| dir.components().count())
    }

    /// Назва проєкту кореня.
    pub(crate) fn lscode_project_name(&self, root: &Path) -> String {
        self.projects.iter().find(|p| Path::new(&p.dir) == root).map(|p| p.name.clone()).unwrap_or_else(|| root.display().to_string())
    }

    /// Стан індексу кореня, якщо процес lscode живе (LC-4.3).
    pub(crate) fn lscode_index(&self, root: &Path) -> Option<IndexView> {
        self.lsp.running.iter().find(|r| r.root == root && r.client.is_some()).map(|r| r.index.clone())
    }

    /// Рядок стану редактора (LC-4.4): індексація проєкту файла йде чи
    /// впала.
    pub(crate) fn lsp_progress(&self) -> Option<String> {
        let path = self.file()?.host_path()?.to_path_buf();
        let index = self.lscode_index(&self.lsp_project_root(&path)?)?;
        if index.indexing.is_some() {
            Some(format!("lscode: {}", index.shown()))
        } else if index.error.is_some() {
            Some("lscode: failed".into())
        } else {
            None
        }
    }

    fn lsp_message(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        self.modals.message(TITLE, text);
        cx.notify();
    }

    /// Файл на екрані для запиту (LC-5.1, LC-6.1): шлях і корінь проєкту.
    /// Порожня помилка — нічого не казати (перегляд, LC-5.8).
    fn lsp_target(&self, position: bool) -> Result<(PathBuf, PathBuf), String> {
        let Some(file) = self.file() else {
            return Err(String::new());
        };
        if position && file.mode() != crate::views::FileMode::Edit {
            return Err(String::new());
        }
        if file.not_on_camp_disk() {
            return Err("No code index for files of other hosts".into());
        }
        let Some(path) = file.host_path().map(Path::to_path_buf) else {
            return Err(String::new());
        };
        if self.valise.is_none() {
            return Err("Projects live in a valise: there is no valise in this window".into());
        }
        let Some(root) = self.lsp_project_root(&path) else {
            return Err("The file is not in a project (Alt+Shift+P)".into());
        };
        if position {
            let window_utf8 = file.window.as_deref().is_none_or(|win| win.charset.is_none());
            let editor_utf8 = self.active_editor().is_none_or(|editor| editor.utf8());
            if !window_utf8 || !editor_utf8 {
                return Err("Not available: the file is not UTF-8".into());
            }
        }
        Ok((path, root))
    }

    /// Корінь для дій без позиції (пошук символу, Reindex, Code index):
    /// проєкт файла на екрані, інакше поточний проєкт вікна.
    pub(crate) fn lscode_root(&self) -> Result<PathBuf, String> {
        if self.valise.is_none() {
            return Err("Projects live in a valise: there is no valise in this window".into());
        }
        if let Some(file) = self.file()
            && !file.not_on_camp_disk()
            && let Some(root) = file.host_path().and_then(|path| self.lsp_project_root(path))
        {
            return Ok(root);
        }
        match self.current_project() {
            Some(project) if !project.dir.is_empty() => Ok(PathBuf::from(&project.dir)),
            _ => Err("There is no current project: choose one in Projects (Alt+Shift+P)".into()),
        }
    }

    /// Скрипт shell на хості табору (`Launch::capture`): той самий `PATH`,
    /// що й у lscode. `None` — сесії нема (людині вже пояснено).
    pub(crate) fn host_shell(&mut self, script: String, cx: &mut Context<Self>) -> Option<HostShell> {
        let script = format!("{}{script}", *mc_lsp::launch::SHELL_PRELUDE);
        if !self.session_ready(cx) {
            return None;
        }
        let run = self.quiet()?.launch().capture(&script, Path::new("/"));
        Some(Box::pin(async move {
            let (out, err, code) = run.await.map_err(|err| err.to_string())?;
            Ok((String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned(), code == Some(0)))
        }))
    }

    /// Опис проєкту є — далі `then`; нема — питання «Code index» (LC-6.1).
    /// Знайдений опис запам'ятовується, «нема» перевіряється щоразу.
    fn lscode_described(&mut self, root: PathBuf, then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static, window: &mut Window, cx: &mut Context<Self>) {
        if self.lsp.described.contains(&root) {
            return then(self, window, cx);
        }
        let Some(check) = self.host_shell(format!("test -f {}", sh_quote(&root.join(".lscode.json").to_string_lossy())), cx) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let found = check.await.is_ok_and(|(_, _, ok)| ok);
            this.update_in(cx, |this, window, cx| {
                if found {
                    this.lsp.described.insert(root);
                    return then(this, window, cx);
                }
                let name = this.lscode_project_name(&root);
                this.modals.show(
                    crate::query::QueryDialog::new(TITLE, format!("Project \"{name}\" has no code index"), &["&Code index", "&Cancel"], 0, false, move |this, answer, window, cx| {
                        if answer == Some(0) {
                            this.code_index_open(root, window, cx);
                        }
                    })
                    .boxed(),
                );
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Чи знайдено опис кореня (LC-6.1).
    pub(crate) fn lscode_known_described(&self, root: &Path) -> bool {
        self.lsp.described.contains(root)
    }

    /// Опис знайдено чи записано (LC-6.1).
    pub(crate) fn lscode_mark_described(&mut self, root: &Path, described: bool) {
        if described {
            self.lsp.described.insert(root.to_path_buf());
        } else {
            self.lsp.described.remove(root);
        }
    }

    /// Клієнт кореня — наявний чи щойно запущений (LC-2.2); далі `then`.
    pub(crate) fn lscode_with(&mut self, root: PathBuf, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.lsp.running.iter_mut().find(|r| r.root == root) {
            match entry.client.clone() {
                Some(client) => return then(self, client, window, cx),
                None => return entry.waiting.push(then),
            }
        }
        self.lsp.next_id += 1;
        let id = self.lsp.next_id;
        let place = self.camp.lsp_place();
        let camp = self.camp.clone();
        let wrap = move |line: &str| camp.command(line);
        let binary = mc_lsp::client::binary(&mc_session::remote::mux_exe(), &place, &wrap, &mc_lsp::launch::launch_line(&root));
        let local_root = matches!(place, Place::Local);
        self.lsp.running.push(Running { id, root: root.clone(), client: None, index: IndexView::default(), waiting: vec![then] });
        let host = self.camp.label();
        let (events, mut received) = futures::channel::mpsc::unbounded();
        cx.spawn_in(window, async move |this, cx| {
            let started = mc_lsp::client::start(id, binary, &root, local_root, events, cx).await;
            this.update_in(cx, |this, window, cx| {
                let Some(index) = this.lsp.running.iter().position(|r| r.id == id) else {
                    // Зупинили, поки стартував.
                    if let Ok((client, _)) = started {
                        cx.spawn(async move |_, _| client.stop().await).detach();
                    }
                    return;
                };
                match started {
                    Ok((client, state)) => {
                        let client = Arc::new(client);
                        let entry = &mut this.lsp.running[index];
                        entry.client = Some(client.clone());
                        entry.index = IndexView::from_state(&state);
                        for then in std::mem::take(&mut entry.waiting) {
                            then(this, client.clone(), window, cx);
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        this.lsp.running.remove(index);
                        let text = format!("{err:#}");
                        // Рядок запуску сам каже, що програми нема (LC-2.6).
                        let text = if text.contains(mc_lsp::launch::NOT_INSTALLED) {
                            format!("lscode is not installed on {host}")
                        } else {
                            format!("Cannot start lscode\n{text}")
                        };
                        this.lsp_message(text, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(event) = received.next().await {
                if this.update_in(cx, |this, _, cx| this.lsp_event(id, event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn lsp_event(&mut self, id: usize, event: Event, cx: &mut Context<Self>) {
        let Some(entry) = self.lsp.running.iter_mut().find(|r| r.id == id) else {
            return;
        };
        if let Event::Log(line) = &event {
            log::info!("lscode {}: {line}", entry.root.display());
            return;
        }
        entry.index.apply(&event, now_timestamp());
        self.refresh_project_rows(cx);
        cx.notify();
    }

    /// Запит людини за позицією (LC-5.2, LC-5.3, LC-6.1).
    pub(crate) fn lsp_call(&mut self, call: Call, window: &mut Window, cx: &mut Context<Self>) {
        let (path, root) = match self.lsp_target(true) {
            Ok(target) => target,
            Err(text) => return self.lsp_message(text, cx),
        };
        self.lscode_described(
            root.clone(),
            move |this, window, cx| {
                this.lscode_with(
                    root.clone(),
                    Box::new(move |this, client, window, cx| {
                        let missing = this.lscode_index(&root).is_some_and(|index| index.missing());
                        if missing {
                            return this.lscode_ask_reindex(root, cx);
                        }
                        this.lsp_request(client, root, path, call, window, cx);
                    }),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    /// «Опис є, індексу нема» (LC-6.1): дія Reindex замість запиту.
    fn lscode_ask_reindex(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let name = self.lscode_project_name(&root);
        self.modals.show(
            crate::query::QueryDialog::new(TITLE, format!("Project \"{name}\" has no index yet"), &["&Reindex", "&Cancel"], 0, false, move |this, answer, window, cx| {
                if answer == Some(0) {
                    this.lscode_reindex(root, None, window, cx);
                }
            })
            .boxed(),
        );
        cx.notify();
    }

    /// Позиція курсора редактора для lscode (LC-5.1): рядок і байт у рядку;
    /// над вікном першого етапу F4 — від `base`, з відрізаним початком.
    /// `None` у вікні — `base` ще невідомий.
    fn lsp_position(&self, cx: &mut Context<Self>) -> Option<Option<lsp::Position>> {
        let editor = self.active_editor()?;
        let pos = editor.caret_pos(cx);
        let line = editor.line_text(pos.row, cx);
        let mut position = lsp::Position { line: pos.row, character: byte_col(&line, pos.column).get() as u32 };
        if let Some(win) = self.file().and_then(|file| file.window.as_deref()) {
            let Some(base) = win.base else {
                return Some(None);
            };
            if position.line == 0
                && let Some((_, bytes)) = win.cut
            {
                position.character += bytes as u32;
            }
            position.line += base as u32;
        }
        Some(Some(position))
    }

    fn lsp_request(&mut self, client: Arc<Client>, root: PathBuf, path: PathBuf, call: Call, window: &mut Window, cx: &mut Context<Self>) {
        let Some(position) = self.lsp_position(cx) else {
            return;
        };
        let Some(position) = position else {
            // Перший етап F4 без `base`: спитати й повторити.
            let Some(win) = self.file().and_then(|file| file.window.as_deref()) else { return };
            let (file, start, id) = (win.file.clone(), win.start, self.active_screen());
            let asked = file.line_of(start);
            cx.spawn_in(window, async move |this, cx| {
                let Ok(line) = asked.await else { return };
                this.update_in(cx, |this, window, cx| {
                    let Some(win) = this.file_by_id_mut(id).and_then(|screen| screen.window.as_deref_mut()) else { return };
                    if win.start != start {
                        return;
                    }
                    win.base = Some(line);
                    this.window_numbers(id, cx);
                    if this.active_screen() == id {
                        this.lsp_request(client, root, path, call, window, cx);
                    }
                })
                .ok();
            })
            .detach();
            return;
        };
        let Some(document) = uri(&path) else {
            return;
        };
        let at = lsp::TextDocumentPositionParams { text_document: lsp::TextDocumentIdentifier { uri: document.clone() }, position };
        let here = Spot::at(path.clone(), position);
        let goto = |at: lsp::TextDocumentPositionParams| lsp::GotoDefinitionParams { text_document_position_params: at, work_done_progress_params: Default::default(), partial_result_params: Default::default() };
        match call {
            Call::Definition | Call::Implementations => {
                let request: futures::future::LocalBoxFuture<'static, anyhow::Result<Option<lsp::GotoDefinitionResponse>>> = match call {
                    Call::Definition => {
                        let request = client.server.request::<lsp::request::GotoDefinition>(goto(at), REQUEST_TIMEOUT);
                        Box::pin(async move { request.await.into_response() })
                    }
                    _ => {
                        let request = client.server.request::<lsp::request::GotoImplementation>(goto(at), REQUEST_TIMEOUT);
                        Box::pin(async move { request.await.into_response() })
                    }
                };
                let title = if matches!(call, Call::Definition) { DEFINITIONS_TITLE } else { IMPLEMENTATIONS_TITLE };
                self.lsp_ask(root, request, move |this, root, reply, window, cx| {
                    let spots = reply.map(locations).unwrap_or_default();
                    this.lsp_show_spots(root, title, here, spots, window, cx);
                }, window, cx);
            }
            Call::Usages => {
                let request = client.server.request::<lsp::request::References>(
                    lsp::ReferenceParams {
                        text_document_position: at,
                        context: lsp::ReferenceContext { include_declaration: true },
                        work_done_progress_params: Default::default(),
                        partial_result_params: Default::default(),
                    },
                    REQUEST_TIMEOUT,
                );
                self.lsp_ask(root, async move { request.await.into_response() }, move |this, root, reply, window, cx| {
                    let spots: Vec<Spot> = reply.unwrap_or_default().iter().filter_map(spot).collect();
                    if spots.is_empty() {
                        return this.lsp_nothing(&root, cx);
                    }
                    this.lsp.list_from = Some(here);
                    this.lsp_show_list(USAGES_TITLE, spots, window, cx);
                }, window, cx);
            }
            Call::Hover => {
                let request = client.server.request::<lsp::request::HoverRequest>(
                    lsp::HoverParams { text_document_position_params: at, work_done_progress_params: Default::default() },
                    REQUEST_TIMEOUT,
                );
                let semantics = Semantics { ready: self.lsp.hover_ready.clone() };
                let screen_id = self.active_screen();
                self.lsp_ask(root, async move { request.await.into_response() }, move |this, root, reply, window, cx| {
                    let blocks = reply.map(|hover| hover_blocks(hover.contents)).unwrap_or_default();
                    if blocks.is_empty() {
                        return this.lsp_nothing(&root, cx);
                    }
                    let Some(editor) = this.file_by_id(screen_id).and_then(|file| file.editor()).map(|e| e.editor.clone()) else {
                        return;
                    };
                    *this.lsp.hover_ready.borrow_mut() = Some(vec![project::Hover { contents: blocks, range: None, language: None }]);
                    editor.update(cx, |editor, cx| {
                        editor.set_semantics_provider(Some(std::rc::Rc::new(semantics)));
                        editor::hover_popover::hover(editor, &editor::actions::Hover, window, cx);
                    });
                }, window, cx);
            }
        }
    }

    /// Запит до lscode (SO-1.12): відповідь — екранові, з якого спитали,
    /// лише поки він активний; помилка — повідомленням.
    fn lsp_ask<T: 'static>(
        &mut self,
        root: PathBuf,
        reply: impl std::future::Future<Output = anyhow::Result<T>> + 'static,
        show: impl FnOnce(&mut Self, PathBuf, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.active_screen_target();
        cx.spawn_in(window, async move |this, cx| {
            let reply = reply.await;
            this.update_in(cx, |this, window, cx| {
                if !this.still(&target) {
                    return;
                }
                match reply {
                    Ok(value) => show(this, root, value, window, cx),
                    Err(err) => this.lsp_message(format!("{err:#}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Порожня відповідь (LC-6.1): стан індексу — у кінці, якщо він не
    /// готовий без помилки.
    fn lsp_nothing(&mut self, root: &Path, cx: &mut Context<Self>) {
        let text = match self.lscode_index(root) {
            Some(index) if !index.settled() => format!("Nothing found (index: {})", index.shown()),
            _ => "Nothing found".into(),
        };
        self.lsp_message(text, cx);
    }

    /// «Reindex» (LC-4.1): весь проєкт чи перелік файлів.
    pub(crate) fn lscode_reindex(&mut self, root: PathBuf, files: Option<Vec<PathBuf>>, window: &mut Window, cx: &mut Context<Self>) {
        self.lscode_with(
            root.clone(),
            Box::new(move |_, client, window, cx| {
                // Рівно один об'єкт; без `files` — весь проєкт (контракт §3):
                // порожній масив `arguments` lscode не приймає.
                let arguments = match files {
                    Some(files) => {
                        let uris: Vec<String> = files.iter().filter_map(|path| uri(&root.join(path))).map(|uri| uri.to_string()).collect();
                        vec![mc_lsp::serde_json::json!({ "files": uris })]
                    }
                    None => vec![mc_lsp::serde_json::json!({})],
                };
                let request = client.server.request::<lsp::request::ExecuteCommand>(
                    lsp::ExecuteCommandParams { command: "lscode.reindex".into(), arguments, work_done_progress_params: Default::default() },
                    REQUEST_TIMEOUT,
                );
                cx.spawn_in(window, async move |this, cx| {
                    let reply = request.await.into_response();
                    this.update_in(cx, |this, _, cx| match reply {
                        Ok(_) => {
                            if let Some(entry) = this.lsp.running.iter_mut().find(|r| r.root == root)
                                && entry.index.indexing.is_none()
                            {
                                entry.index.indexing = Some(String::new());
                            }
                            cx.notify();
                        }
                        Err(err) => this.lscode_failed(format!("{err:#}"), cx),
                    })
                    .ok();
                })
                .detach();
            }),
            window,
            cx,
        );
    }

    /// Відмова lscode з текстом (LC-4.4): відома команда встановлення —
    /// кнопка Shell, що набирає її в Prompt.
    fn lscode_failed(&mut self, text: String, cx: &mut Context<Self>) {
        match install_command(&text) {
            Some(command) => {
                self.modals.show(
                    crate::query::QueryDialog::new(TITLE, text, &["&Shell", "&OK"], 1, false, move |this, answer, window, cx| {
                        if answer == Some(0) {
                            this.prompt.line_mut().set_value(command);
                            this.show_shell(&ShowShell, window, cx);
                        }
                    })
                    .boxed(),
                );
                cx.notify();
            }
            None => self.lsp_message(text, cx),
        }
    }

    /// Пошук символу в проєкті (LC-5.4): поле, далі `workspace/symbol`.
    pub(crate) fn lsp_find_symbol(&mut self, _: &LspFindSymbol, _: &mut Window, cx: &mut Context<Self>) {
        let root = match self.lscode_root() {
            Ok(root) => root,
            Err(text) => return self.lsp_message(text, cx),
        };
        let word = self.active_editor().map(|editor| {
            let text = editor.text(cx);
            let caret = editor.cursor_offset(cx).min(text.len());
            word_at(&text, caret)
        });
        self.modals.show(
            crate::input_dialog::InputDialog::new(SYMBOLS_TITLE, "Symbol:".into(), self.history_input(word.unwrap_or_default(), 40, "mc.zmc.symbol"), move |this, query, window, cx| {
                this.lsp_symbols(root, query, window, cx);
            })
            .boxed(),
        );
        cx.notify();
    }

    fn lsp_symbols(&mut self, root: PathBuf, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.lsp_here(cx);
        self.lscode_described(
            root.clone(),
            move |this, window, cx| {
                this.lscode_with(
                    root.clone(),
                    Box::new(move |this, client, window, cx| {
                        if this.lscode_index(&root).is_some_and(|index| index.missing()) {
                            return this.lscode_ask_reindex(root, cx);
                        }
                        let request = client.server.request::<lsp::request::WorkspaceSymbolRequest>(
                            lsp::WorkspaceSymbolParams { query, work_done_progress_params: Default::default(), partial_result_params: Default::default() },
                            REQUEST_TIMEOUT,
                        );
                        this.lsp_ask(root, async move { request.await.into_response() }, move |this, root, reply, window, cx| {
                            let found = symbols(reply);
                            if found.is_empty() {
                                return this.lsp_nothing(&root, cx);
                            }
                            this.lsp.list_from = here;
                            this.lsp_show_symbols(&root, found, window, cx);
                        }, window, cx);
                    }),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    fn lsp_show_symbols(&mut self, root: &Path, found: Vec<(String, lsp::SymbolKind, Spot)>, window: &mut Window, cx: &mut Context<Self>) {
        let width = (self.window_columns(window) * 4 / 5).max(40);
        let items: Vec<String> = found
            .iter()
            .map(|(name, kind, spot)| {
                let place = spot.path.strip_prefix(root).unwrap_or(&spot.path).display().to_string();
                mc_text::truncate_right(&format!("{name}  {}  {place}:{}", kind_name(*kind), spot.row + 1), width.saturating_sub(4))
            })
            .collect();
        let spots: Vec<Spot> = found.into_iter().map(|(_, _, spot)| spot).collect();
        let rows = items.len().min(self.screen_rows(window).saturating_sub(6)).max(1);
        self.modals.show(
            crate::chooser::ChooserDialog::new(SYMBOLS_TITLE, items, move |this, end, window, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end {
                    this.lsp_chosen(spots, index, window, cx);
                }
            })
            .window(rows, width)
            .boxed(),
        );
        cx.notify();
    }

    /// Список символів файла (LC-5.5): з розбору самого буфера редактора,
    /// без lscode.
    pub(crate) fn lsp_file_symbols(&mut self, _: &LspFileSymbols, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file() else { return };
        if file.mode() != crate::views::FileMode::Edit {
            return;
        }
        let name = crate::views::name_of_place(file.path()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Some(editor) = self.active_editor() else { return };
        let Some(buffer) = editor.buffer_entity(cx) else { return };
        let caret_row = editor.caret_pos(cx).row;
        let snapshot = buffer.read(cx).snapshot();
        let outline = snapshot.outline(None);
        if outline.items.is_empty() {
            return self.lsp_message("No symbols for this file", cx);
        }
        let rows: Vec<u32> = outline.items.iter().map(|item| text::ToPoint::to_point(&item.range.start, &snapshot).row).collect();
        let width = (self.window_columns(window) * 3 / 5).max(40);
        let items: Vec<String> = outline
            .items
            .iter()
            .zip(&rows)
            .map(|(item, row)| {
                let number = format!("{}", row + 1);
                let text = mc_text::truncate_right(&format!("{}{}", "  ".repeat(item.depth), item.text), width.saturating_sub(number.len() + 6));
                format!("{}{number}", mc_text::pad_right(&text, width.saturating_sub(number.len() + 4)))
            })
            .collect();
        let at = rows.iter().rposition(|row| *row <= caret_row).unwrap_or(0);
        let here = self.lsp_here(cx);
        let rows_shown = items.len().min(self.screen_rows(window).saturating_sub(6)).max(1);
        self.modals.show(
            crate::chooser::ChooserDialog::new(format!("Symbols in {name}"), items, move |this, end, window, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end
                    && let Some(row) = rows.get(index)
                {
                    if let Some(here) = here {
                        this.lsp_push(here);
                    }
                    if let Some(editor) = this.active_editor() {
                        editor.goto_pos(TextPos { row: *row, column: mc_text::column::CharCol::new(0) }, window, cx);
                    }
                }
            })
            .selected(at)
            .window(rows_shown, width)
            .boxed(),
        );
        cx.notify();
    }

    /// Доповнення (LC-5.6): Alt+Tab — `Complete` редактора. Провайдер
    /// ставиться на редактор файла проєкту з описом і індексом, далі —
    /// меню Zed.
    pub(crate) fn lsp_complete(&mut self, _: &LspComplete, window: &mut Window, cx: &mut Context<Self>) {
        let (path, root) = match self.lsp_target(true) {
            Ok(target) => target,
            Err(text) => return self.lsp_message(text, cx),
        };
        let Some(editor) = self.active_editor().map(|editor| editor.editor.clone()) else { return };
        let version = self.lsp.version.clone();
        self.lscode_described(
            root.clone(),
            move |this, window, cx| {
                this.lscode_with(
                    root.clone(),
                    Box::new(move |this, client, window, cx| {
                        if this.lscode_index(&root).is_some_and(|index| index.missing()) {
                            return this.lscode_ask_reindex(root, cx);
                        }
                        let Some(document) = uri(&path) else { return };
                        let provider = Completions { client, uri: document, version };
                        editor.update(cx, |editor, cx| {
                            editor.set_completion_provider(Some(std::rc::Rc::new(provider)));
                            editor.show_completions(&editor::actions::ShowCompletions, window, cx);
                        });
                    }),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    /// Клавіша без модифікаторів у редакторі з відкритим меню доповнення —
    /// меню (LC-5.6). `true` — взято.
    pub(crate) fn completion_menu_key(&mut self, keystroke: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if keystroke.modifiers != gpui::Modifiers::none() || self.file().is_none_or(|file| file.mode() != crate::views::FileMode::Edit) {
            return false;
        }
        let Some(editor) = self.active_editor() else { return false };
        editor.completion_menu_key(&keystroke.key, window, cx)
    }

    /// Зміна валізи чи табору, Move camp: процеси зупиняються, опис
    /// перевіряється наново.
    pub(crate) fn lsp_reset(&mut self, cx: &mut Context<Self>) {
        for running in std::mem::take(&mut self.lsp.running) {
            self.lsp_drop_instance(running, cx);
        }
        self.lsp.described.clear();
        self.lsp.stack.clear();
        self.lsp.stack_pos = 0;
        self.lsp.list_from = None;
    }

    /// Проєкт прибрали чи змінили його каталог: процеси коренів, яких серед
    /// проєктів нема, зупиняються (LC-2.2).
    pub(crate) fn lsp_projects_changed(&mut self, cx: &mut Context<Self>) {
        let dirs: std::collections::HashSet<PathBuf> = self.projects.iter().map(|p| PathBuf::from(&p.dir)).collect();
        let (keep, gone): (Vec<Running>, Vec<Running>) = std::mem::take(&mut self.lsp.running).into_iter().partition(|r| dirs.contains(&r.root));
        self.lsp.running = keep;
        for running in gone {
            self.lsp.described.remove(&running.root);
            self.lsp_drop_instance(running, cx);
        }
    }

    fn lsp_drop_instance(&mut self, running: Running, cx: &mut Context<Self>) {
        if let Some(client) = running.client {
            cx.spawn(async move |_, _| client.stop().await).detach();
        }
    }

    /// Такт (раз на секунду): впалі процеси й обрізаний stderr.
    pub(crate) fn lsp_idle_tick(&mut self, cx: &mut Context<Self>) {
        let dead: Vec<usize> = self.lsp.running.iter().filter(|r| r.client.as_ref().is_some_and(|c| !c.alive())).map(|r| r.id).collect();
        for id in dead {
            let Some(index) = self.lsp.running.iter().position(|r| r.id == id) else { continue };
            let running = self.lsp.running.remove(index);
            let tail = running.client.as_ref().map(|client| client.stderr_tail(5)).unwrap_or_default();
            self.notice(format!("lscode has stopped{}{tail}", if tail.is_empty() { "" } else { ":\n" }), cx);
            self.lsp_drop_instance(running, cx);
        }
        for running in &self.lsp.running {
            if let Some(client) = running.client.as_ref() {
                client.trim_stderr();
            }
        }
    }
}

impl McShell {
    /// Визначення й реалізації: одне — перехід, кілька — список.
    fn lsp_show_spots(&mut self, root: PathBuf, title: &'static str, here: Spot, spots: Vec<Spot>, window: &mut Window, cx: &mut Context<Self>) {
        match spots.as_slice() {
            [] => self.lsp_nothing(&root, cx),
            [spot] => {
                let spot = spot.clone();
                self.lsp_push(here);
                self.lsp_goto(&spot, window, cx);
            }
            _ => {
                self.lsp.list_from = Some(here);
                self.lsp_show_list(title, spots, window, cx);
            }
        }
    }

    /// Список місць з текстом рядка: з відкритого буфера, решта файлів — з
    /// хоста табору.
    fn lsp_show_list(&mut self, title: &'static str, spots: Vec<Spot>, window: &mut Window, cx: &mut Context<Self>) {
        let mut texts: std::collections::HashMap<PathBuf, String> = std::collections::HashMap::new();
        for screen in self.all_screens() {
            if let crate::screens::Screen::File(file) = screen
                && let Some(editor) = file.editor()
                && let Some(path) = file.host_path()
                && spots.iter().any(|spot| spot.path == path)
            {
                texts.insert(path.to_path_buf(), editor.text(cx));
            }
        }
        let mut missing: Vec<PathBuf> = spots.iter().map(|spot| spot.path.clone()).filter(|path| !texts.contains_key(path)).collect();
        missing.sort();
        missing.dedup();
        let host = self.quiet();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(host) = host {
                for path in missing {
                    if let Ok(bytes) = host.files().read_all(&mc_vfs::VfsPath::Local(path.clone())).await {
                        texts.insert(path, String::from_utf8_lossy(&bytes).into_owned());
                    }
                }
            }
            this.update_in(cx, |this, window, cx| this.lsp_list_ready(title, spots, texts, window, cx)).ok();
        })
        .detach();
    }

    fn lsp_list_ready(&mut self, title: &'static str, spots: Vec<Spot>, texts: std::collections::HashMap<PathBuf, String>, window: &mut Window, cx: &mut Context<Self>) {
        let width = (self.window_columns(window) * 4 / 5).max(40);
        let items: Vec<String> = spots
            .iter()
            .map(|spot| {
                let line = texts
                    .get(&spot.path)
                    .and_then(|text| text.lines().nth(spot.row as usize).map(|l| l.trim().to_string()))
                    .unwrap_or_default();
                // Файл проєкту — відносно кореня, як у списку символів.
                let place = match self.lsp_project_root(&spot.path) {
                    Some(root) => spot.path.strip_prefix(&root).unwrap_or(&spot.path).display().to_string(),
                    None => self.host_facts().tilde(&spot.path.to_string_lossy()),
                };
                mc_text::truncate_right(&format!("{place}:{}: {line}", spot.row + 1), width.saturating_sub(4))
            })
            .collect();
        let rows = items.len().min(self.screen_rows(window).saturating_sub(6)).max(1);
        self.modals.show(
            crate::chooser::ChooserDialog::new(title, items, move |this, end, window, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end {
                    this.lsp_chosen(spots, index, window, cx);
                }
            })
            .window(rows, width)
            .boxed(),
        );
        cx.notify();
    }

    /// Вибір у списку місць.
    pub(crate) fn lsp_chosen(&mut self, spots: Vec<Spot>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(spot) = spots.get(index).cloned() else {
            return;
        };
        if let Some(here) = self.lsp.list_from.take() {
            self.lsp_push(here);
        }
        self.lsp_goto(&spot, window, cx);
    }

    fn lsp_goto(&mut self, spot: &Spot, window: &mut Window, cx: &mut Context<Self>) {
        let (row, column) = (spot.row, spot.column);
        let request = crate::open::OpenRequest::edit(mc_vfs::VfsPath::Local(spot.path.clone())).then(move |this, id, window, cx| {
            if let Some(editor) = this.file_by_id(id).and_then(|file| file.editor()) {
                let line = editor.line_text(row, cx);
                let column = char_col(&line, line.clip(column));
                editor.goto_pos(TextPos { row, column }, window, cx);
            }
        });
        self.open_file(request, window, cx);
    }

    /// Новий перехід: місце, звідки пішли, — у стек; «вперед» зникає.
    fn lsp_push(&mut self, here: Spot) {
        self.lsp.stack.truncate(self.lsp.stack_pos);
        self.lsp.stack.push(here);
        self.lsp.stack_pos = self.lsp.stack.len();
    }

    /// Alt+- (`FilePrev`): назад по переходах; стек порожній — сусідній Code
    /// screen, як досі.
    pub(crate) fn lsp_back(&mut self, _: &LspBack, window: &mut Window, cx: &mut Context<Self>) {
        if self.lsp.stack_pos == 0 {
            return self.screen_prev(&ScreenPrev, window, cx);
        }
        // Перший крок назад запам'ятовує, де стоїмо, — щоб повернутись уперед.
        if self.lsp.stack_pos == self.lsp.stack.len()
            && let Some(here) = self.lsp_here(cx)
        {
            self.lsp.stack.push(here);
        }
        self.lsp.stack_pos -= 1;
        let spot = self.lsp.stack[self.lsp.stack_pos].clone();
        self.lsp_goto(&spot, window, cx);
    }

    /// Alt++ (`FileNext`).
    pub(crate) fn lsp_forward(&mut self, _: &LspForward, window: &mut Window, cx: &mut Context<Self>) {
        if self.lsp.stack_pos + 1 >= self.lsp.stack.len() {
            return self.screen_next(&ScreenNext, window, cx);
        }
        self.lsp.stack_pos += 1;
        let spot = self.lsp.stack[self.lsp.stack_pos].clone();
        self.lsp_goto(&spot, window, cx);
    }

    /// Де каретка: файл, рядок і байт у рядку буфера.
    fn lsp_here(&self, cx: &mut Context<Self>) -> Option<Spot> {
        let path = self.file()?.host_path()?.to_path_buf();
        let editor = self.active_editor()?;
        let pos = editor.caret_pos(cx);
        let line = editor.line_text(pos.row, cx);
        Some(Spot { path, row: pos.row, column: byte_col(&line, pos.column).get() })
    }

    pub(crate) fn lsp_definition(&mut self, _: &LspDefinition, window: &mut Window, cx: &mut Context<Self>) {
        self.lsp_call(Call::Definition, window, cx);
    }

    pub(crate) fn lsp_usages(&mut self, _: &LspUsages, window: &mut Window, cx: &mut Context<Self>) {
        self.lsp_call(Call::Usages, window, cx);
    }

    pub(crate) fn lsp_hover(&mut self, _: &LspHover, window: &mut Window, cx: &mut Context<Self>) {
        self.lsp_call(Call::Hover, window, cx);
    }

    pub(crate) fn lsp_implementations(&mut self, _: &LspImplementations, window: &mut Window, cx: &mut Context<Self>) {
        self.lsp_call(Call::Implementations, window, cx);
    }

    /// «Reindex» (LC-4.1): весь проєкт файла на екрані чи поточний.
    pub(crate) fn lsp_reindex_action(&mut self, _: &Reindex, window: &mut Window, cx: &mut Context<Self>) {
        match self.lscode_root() {
            Ok(root) => self.lscode_reindex(root, None, window, cx),
            Err(text) => self.lsp_message(text, cx),
        }
    }
}

/// Слово під курсором — пропозиція для пошуку символу.
fn word_at(text: &str, at: usize) -> String {
    text.part(text.word_around(text.clip(at), |c| c.is_alphanumeric() || c == '_')).to_string()
}

fn spot(location: &lsp::Location) -> Option<Spot> {
    Some(Spot::at(uri_path(&location.uri)?, location.range.start))
}

fn locations(response: lsp::GotoDefinitionResponse) -> Vec<Spot> {
    match response {
        lsp::GotoDefinitionResponse::Scalar(location) => spot(&location).into_iter().collect(),
        lsp::GotoDefinitionResponse::Array(list) => list.iter().filter_map(spot).collect(),
        lsp::GotoDefinitionResponse::Link(links) => {
            links.iter().filter_map(|link| Some(Spot::at(uri_path(&link.target_uri)?, link.target_selection_range.start))).collect()
        }
    }
}

/// Відповідь `workspace/symbol`: ім'я, вид і місце.
fn symbols(reply: Option<lsp::WorkspaceSymbolResponse>) -> Vec<(String, lsp::SymbolKind, Spot)> {
    match reply {
        Some(lsp::WorkspaceSymbolResponse::Flat(list)) => list.into_iter().filter_map(|s| Some((s.name, s.kind, spot(&s.location)?))).collect(),
        Some(lsp::WorkspaceSymbolResponse::Nested(list)) => list
            .into_iter()
            .filter_map(|s| match s.location {
                lsp::OneOf::Left(location) => Some((s.name, s.kind, spot(&location)?)),
                lsp::OneOf::Right(at) => Some((s.name, s.kind, Spot::at(uri_path(&at.uri)?, lsp::Position::default()))),
            })
            .collect(),
        None => Vec::new(),
    }
}

/// Вид символу коротко, як у сирцях.
fn kind_name(kind: lsp::SymbolKind) -> &'static str {
    match kind {
        lsp::SymbolKind::FUNCTION => "fn",
        lsp::SymbolKind::METHOD => "method",
        lsp::SymbolKind::STRUCT => "struct",
        lsp::SymbolKind::ENUM => "enum",
        lsp::SymbolKind::ENUM_MEMBER => "variant",
        lsp::SymbolKind::INTERFACE => "trait",
        lsp::SymbolKind::CLASS => "class",
        lsp::SymbolKind::MODULE | lsp::SymbolKind::NAMESPACE => "mod",
        lsp::SymbolKind::CONSTANT => "const",
        lsp::SymbolKind::VARIABLE => "var",
        lsp::SymbolKind::FIELD | lsp::SymbolKind::PROPERTY => "field",
        lsp::SymbolKind::TYPE_PARAMETER => "type",
        _ => "",
    }
}

/// Відповідь hover — блоки спливного вікна редактора.
fn hover_blocks(contents: lsp::HoverContents) -> Vec<project::HoverBlock> {
    let marked = |text: lsp::MarkedString| match text {
        lsp::MarkedString::String(text) => project::HoverBlock { text, kind: project::HoverBlockKind::Markdown },
        lsp::MarkedString::LanguageString(code) => project::HoverBlock { text: code.value, kind: project::HoverBlockKind::Code { language: code.language } },
    };
    let blocks = match contents {
        lsp::HoverContents::Scalar(text) => vec![marked(text)],
        lsp::HoverContents::Array(list) => list.into_iter().map(marked).collect(),
        lsp::HoverContents::Markup(markup) => vec![project::HoverBlock {
            text: markup.value,
            kind: match markup.kind {
                lsp::MarkupKind::Markdown => project::HoverBlockKind::Markdown,
                lsp::MarkupKind::PlainText => project::HoverBlockKind::PlainText,
            },
        }],
    };
    blocks.into_iter().filter(|block| !block.text.trim().is_empty()).collect()
}

/// Знайдене Alt+H, яке редактор забирає, показуючи підказку.
pub(crate) type HoverReady = std::rc::Rc<std::cell::RefCell<Option<Vec<project::Hover>>>>;

/// Семантика редактора від lscode: лише знайдене Alt+H; hover мишею нема
/// (LC-5.2).
struct Semantics {
    ready: HoverReady,
}

impl editor::SemanticsProvider for Semantics {
    fn hover(&self, _: &gpui::Entity<language::Buffer>, _: text::Anchor, _: &mut gpui::App) -> Option<gpui::Task<Option<Vec<project::Hover>>>> {
        self.ready.borrow_mut().take().map(|found| gpui::Task::ready(Some(found)))
    }

    fn inline_values(&self, _: gpui::Entity<language::Buffer>, _: std::ops::Range<text::Anchor>, _: &mut gpui::App) -> Option<gpui::Task<anyhow::Result<Vec<project::InlayHint>>>> {
        None
    }

    fn applicable_inlay_chunks(&self, _: &gpui::Entity<language::Buffer>, _: &[std::ops::Range<text::Anchor>], _: &mut gpui::App) -> Vec<std::ops::Range<language::BufferRow>> {
        Vec::new()
    }

    fn invalidate_inlay_hints(&self, _: &collections::HashSet<text::BufferId>, _: &mut gpui::App) {}

    fn inlay_hints(
        &self,
        _: project::InvalidationStrategy,
        _: gpui::Entity<language::Buffer>,
        _: Vec<std::ops::Range<text::Anchor>>,
        _: Option<(clock::Global, collections::HashSet<std::ops::Range<language::BufferRow>>)>,
        _: &mut gpui::App,
    ) -> Option<collections::HashMap<std::ops::Range<language::BufferRow>, gpui::Task<anyhow::Result<project::lsp_store::CacheInlayHints>>>> {
        None
    }

    fn semantic_tokens(
        &self,
        _: gpui::Entity<language::Buffer>,
        _: &mut gpui::App,
    ) -> Option<futures::future::Shared<gpui::Task<std::result::Result<project::lsp_store::BufferSemanticTokens, Arc<anyhow::Error>>>>> {
        None
    }

    fn supports_inlay_hints(&self, _: &gpui::Entity<language::Buffer>, _: &mut gpui::App) -> bool {
        false
    }

    fn supports_semantic_tokens(&self, _: &gpui::Entity<language::Buffer>, _: &mut gpui::App) -> bool {
        false
    }

    fn document_highlights(&self, _: &gpui::Entity<language::Buffer>, _: text::Anchor, _: &mut gpui::App) -> Option<gpui::Task<anyhow::Result<Vec<project::DocumentHighlight>>>> {
        None
    }

    fn definitions(
        &self,
        _: &gpui::Entity<language::Buffer>,
        _: text::Anchor,
        _: editor::GotoDefinitionKind,
        _: &mut gpui::App,
    ) -> Option<gpui::Task<anyhow::Result<Option<Vec<project::LocationLink>>>>> {
        None
    }

    fn range_for_rename(&self, _: &gpui::Entity<language::Buffer>, _: text::Anchor, _: &mut gpui::App) -> gpui::Task<anyhow::Result<Option<editor::RenameTarget>>> {
        gpui::Task::ready(Ok(None))
    }

    fn perform_rename(
        &self,
        _: &gpui::Entity<language::Buffer>,
        _: text::Anchor,
        _: String,
        _: Option<lsp::LanguageServerId>,
        _: &mut gpui::App,
    ) -> Option<gpui::Task<anyhow::Result<project::ProjectTransaction>>> {
        None
    }
}

/// Доповнення від lscode (LC-5.6): перед кожним запитом — `didChange` з
/// рядком до курсора; порядок і відбір — lscode, меню Zed не сортує й не
/// фільтрує, а набір у відкритому меню перепитує lscode.
struct Completions {
    client: Arc<Client>,
    uri: lsp::Uri,
    version: Arc<AtomicI32>,
}

/// Рядок і байт у рядку тексту (UTF-8, LC-5.1).
fn line_position(text: &str, at: usize) -> lsp::Position {
    let before = &text.as_bytes()[..at];
    let line = before.iter().filter(|b| **b == b'\n').count() as u32;
    let start = before.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    lsp::Position { line, character: (at - start) as u32 }
}

/// Зміщення в тексті за рядком і байтом.
fn text_offset(text: &str, position: lsp::Position) -> usize {
    let mut start = text.start();
    for _ in 0..position.line {
        match text.find_from("\n", start) {
            Some(at) => start = text.clip(at.get() + 1),
            None => return text.len(),
        }
    }
    let end = text.line_end(start);
    text.clip((start.get() + position.character as usize).min(end.get())).get()
}

/// `didChange` перед доповненням (контракт §6): діапазон від початку рядка
/// до курсора, текст — рядок до курсора.
fn typed_line(text: &str, at: usize, version: i32, uri: lsp::Uri) -> (lsp::DidChangeTextDocumentParams, lsp::Position) {
    let position = line_position(text, at);
    let start = at - position.character as usize;
    let change = lsp::TextDocumentContentChangeEvent {
        range: Some(lsp::Range { start: lsp::Position { line: position.line, character: 0 }, end: position }),
        range_length: None,
        text: text.part(text.clip(start)..text.clip(at)).to_string(),
    };
    (lsp::DidChangeTextDocumentParams { text_document: lsp::VersionedTextDocumentIdentifier { uri, version }, content_changes: vec![change] }, position)
}

impl editor::CompletionProvider for Completions {
    fn completions(
        &self,
        buffer: &gpui::Entity<language::Buffer>,
        buffer_position: text::Anchor,
        _trigger: editor::CompletionContext,
        _window: &mut Window,
        cx: &mut Context<editor::Editor>,
    ) -> gpui::Task<anyhow::Result<Vec<project::CompletionResponse>>> {
        let snapshot = buffer.read(cx).snapshot();
        let text = snapshot.text();
        let at = text.clip(text::ToOffset::to_offset(&buffer_position, &snapshot)).get();
        let version = self.version.fetch_add(1, Ordering::Relaxed) + 1;
        let (change, position) = typed_line(&text, at, version, self.uri.clone());
        // У тому самому каналі, що й запит після нього: `notify` Zed
        // серіалізує у фоні, і запит міг би його обігнати (латка 0010).
        let _ = self.client.server.notify_ordered::<lsp::notification::DidChangeTextDocument>(change);
        let request = self.client.server.request::<lsp::request::Completion>(
            lsp::CompletionParams {
                text_document_position: lsp::TextDocumentPositionParams { text_document: lsp::TextDocumentIdentifier { uri: self.uri.clone() }, position },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            },
            REQUEST_TIMEOUT,
        );
        let word_start = text.word_around(text.clip(at), |c| c.is_alphanumeric() || c == '_').start.get();
        cx.spawn(async move |_, _| {
            let reply = request.await.into_response()?;
            let (items, is_incomplete) = match reply {
                Some(lsp::CompletionResponse::Array(items)) => (items, true),
                Some(lsp::CompletionResponse::List(list)) => (list.items, list.is_incomplete),
                None => (Vec::new(), true),
            };
            let completions = items
                .into_iter()
                .map(|item| {
                    let (range, new_text) = match &item.text_edit {
                        Some(lsp::CompletionTextEdit::Edit(edit)) => (text_offset(&text, edit.range.start)..text_offset(&text, edit.range.end), edit.new_text.clone()),
                        Some(lsp::CompletionTextEdit::InsertAndReplace(edit)) => (text_offset(&text, edit.replace.start)..text_offset(&text, edit.replace.end), edit.new_text.clone()),
                        None => (word_start..at, item.insert_text.clone().unwrap_or_else(|| item.label.clone())),
                    };
                    let label = match &item.detail {
                        Some(detail) if !detail.is_empty() => format!("{}  {detail}", item.label),
                        _ => item.label.clone(),
                    };
                    project::Completion {
                        replace_range: snapshot.anchor_before(range.start)..snapshot.anchor_after(range.end),
                        new_text,
                        label: language::CodeLabel::plain(label, item.filter_text.as_deref().or(Some(&item.label))),
                        documentation: None,
                        source: project::CompletionSource::Custom,
                        icon_path: None,
                        icon_color: None,
                        match_start: None,
                        snippet_deduplication_key: None,
                        insert_text_mode: None,
                        confirm: None,
                        group: None,
                    }
                })
                .collect();
            Ok(vec![project::CompletionResponse { completions, display_options: Default::default(), is_incomplete }])
        })
    }

    /// Само меню не з'являється — це вимикає `show_completions_on_input`
    /// (налаштування редактора); тут лише чи перепитувати lscode, коли меню
    /// вже відкрите на Alt+Tab: на знаках слова й тригерах lscode — так.
    fn is_completion_trigger(&self, _: &gpui::Entity<language::Buffer>, _: language::Anchor, text: &str, _: bool, _: &mut Context<editor::Editor>) -> bool {
        text.chars().last().is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | ':' | '>'))
    }

    fn sort_completions(&self) -> bool {
        false
    }

    fn filter_completions(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn рядок_до_курсора_перед_доповненням() {
        let text = "fn a() {}\n    foo.ba\nїжак";
        let at = text.find("ba").unwrap() + 2;
        let uri = lsp::Uri::from_file_path("/tmp/a.rs").unwrap();
        let (change, position) = typed_line(text, at, 7, uri);
        assert_eq!(position, lsp::Position { line: 1, character: 10 });
        let range = change.content_changes[0].range.unwrap();
        assert_eq!((range.start, range.end), (lsp::Position { line: 1, character: 0 }, position));
        assert_eq!(change.content_changes[0].text, "    foo.ba");
        assert_eq!(change.text_document.version, 7);
    }

    #[test]
    fn позиція_в_байтах_utf8() {
        let text = "аб\nїжак x";
        let at = text.find('x').unwrap();
        let position = line_position(text, at);
        assert_eq!(position, lsp::Position { line: 1, character: "їжак ".len() as u32 });
        assert_eq!(text_offset(text, position), at);
        assert_eq!(text_offset(text, lsp::Position { line: 5, character: 0 }), text.len());
    }

    #[test]
    fn стан_індексу_з_initialize_і_ходу() {
        let mut index = IndexView::from_state(&IndexState::default());
        assert!(index.missing());
        assert_eq!(index.shown(), "no index");
        index.apply(&Event::Begin, 0);
        assert_eq!(index.shown(), "indexing");
        index.apply(&Event::Report(Some("rust".into())), 0);
        assert_eq!(index.shown(), "indexing rust");
        index.apply(&Event::End(Some("boom".into())), 0);
        assert_eq!(index.shown(), "failed");
        index.apply(&Event::End(None), 0);
        assert!(index.settled());
        let ready = IndexView::from_state(&IndexState { ready: true, updated_at: None, error: Some("x".into()) });
        assert_eq!(ready.shown(), "failed, indexed");
        assert!(!ready.missing() && !ready.settled());
    }

    #[test]
    fn час_iso_8601() {
        assert_eq!(iso_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_timestamp("2026-11-18T10:40:12+02:00"), Some(1_794_991_212));
        assert_eq!(iso_timestamp("2000-03-01T00:00:00+00:00"), Some(951_868_800));
    }

    #[test]
    fn команда_встановлення_лише_відома() {
        assert_eq!(install_command("нема Indexer'а: sudo apt install lscode-scip-clang"), Some("sudo apt install lscode-scip-clang"));
        assert_eq!(install_command("run: sudo apt install something"), None);
    }
}
