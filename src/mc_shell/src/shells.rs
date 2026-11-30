//! Shells вікна (shell-layer SL-3…SL-5): відображення Shell'ів сесії в Pult.
//! Кожен Shell — інтерактивний bash в Opsbox зі своїм screen; тут — його
//! полотно, стан за подіями мосту й набране наперед, яке Prompt забирає, щойно
//! стає над цим Shell. Дзеркало Shell живе в сесії (`mc_session`).

use std::path::PathBuf;

use futures::StreamExt as _;
use mc_session::shell::{CommandOutcome, HideOutcome, PromptPlace, Refused, ShellEvent, ShellFailure, ShellInfo, ShellMirror, ShellState};
use mc_termview::canvas::Canvas;

use super::*;
use crate::runs::ShellScreen;
use crate::shelllayer::{Back, End, Fit};

/// Що вигляд Shell застосовує в порядку кадрів полотна (NF-3): подія мосту
/// чи відповідь, що несе стан запрошення (`notRun`, `hide`, NF-3.4).
pub(crate) enum ShellStep {
    Event(ShellEvent),
    Commanded(Option<String>, CommandOutcome),
    Hidden(PathBuf, HideOutcome),
}

impl ShellStep {
    /// Номер стану terminal (NF-2.4); 0 — без номера.
    fn seq(&self) -> u64 {
        match self {
            ShellStep::Event(event) => event.seq(),
            ShellStep::Commanded(_, CommandOutcome::NotRun { prompt, .. }) | ShellStep::Hidden(_, HideOutcome::Done { prompt, .. }) => prompt.seq,
            _ => 0,
        }
    }
}

/// Shell вікна: стан за подіями мосту й полотно screen.
pub(crate) struct ShellView {
    id: u64,
    /// Дзеркало Shell у сесії (PT-3.18): переживає обрив.
    handle: ShellMirror,
    state: ShellState,
    cwd: PathBuf,
    title: String,
    /// Команда, що працює (порожньо — жодної): рядок, що пішов мостом.
    cmd: String,
    /// Місце запрошення на екрані (SL-3.5): рядок і стовпець мітки `B`.
    /// Читає його лише `prompt_place`.
    place: PromptPlace,
    /// Програма чекає вводу (SL-3.10): питання й чи секрет.
    waiting: Option<(String, bool)>,
    alt: bool,
    canvas: Canvas,
    attached: bool,
    scroll: Option<crate::runscroll::RunScroll>,
    selection: Option<mc_termview::canvas::Selection>,
    /// Набране, поки Shell не приймав вводу (SL-3.8): Prompt забере, щойно
    /// стане над цим бекендом.
    typeahead: Vec<u8>,
    /// Клавіші, віддані цьому Shell, і їхні байти (SL-5.8a): за ними вікно
    /// впізнає набране після кінця команди й віддає його Prompt клавішами.
    sent_keys: Vec<(gpui::Keystroke, Vec<u8>)>,
    /// Набране після кінця команди — клавішами, що чекають Prompt над цим
    /// Shell (SL-5.8a).
    replay: Vec<gpui::Keystroke>,
    /// Скрипт службової команди (дія за типом, user menu): живе, поки
    /// команда не скінчилась — до наступного запрошення (R-21).
    script: Option<mc_session::CopyGuard>,
    focus_sent: Option<bool>,
    /// Рядок запрошення, з якого пішла поточна команда (ST-3.4, ST-6.3):
    /// наскрізний логічний рядок мітки `B` у мить Enter. Відомий лише з
    /// Enter у цьому вікні.
    command_line: Option<u64>,
    /// Рядок початку виводу з події `started` (ST-6.3): ним рахує рядки
    /// команда, яку вікно застало вже запущеною (ST-3.4).
    started_line: Option<u64>,
    /// Номер команди, що йде: повтор `started` зі знімка — та сама команда.
    running: Option<u64>,
    /// Рядок пішов із цього вікна (Enter у Prompt, службова команда), а
    /// `started` ще не прийшов.
    launched: bool,
    /// Номер останньої закритої команди: `finished` із ним чи меншим —
    /// повтор зі знімка, нічого не робить (PT-2.16).
    closed: u64,
    /// Приховані `cd` цього Shell (PT-3.20).
    hides: HideTrack,
    /// Події, що чекають кадру з їхнім станом (NF-3).
    gate: crate::gate::Gate<ShellStep>,
    /// Кінець команди (мітка `D`), що чекає нового запрошення: показ кінця —
    /// на ньому (NF-5.1).
    ended: Option<End>,
    _events: Option<gpui::Task<()>>,
    _frames: Option<gpui::Task<()>>,
}

impl ShellView {
    fn new(id: u64, handle: ShellMirror) -> Self {
        Self {
            id,
            handle,
            state: ShellState::Starting,
            cwd: PathBuf::new(),
            title: String::new(),
            cmd: String::new(),
            place: PromptPlace::default(),
            waiting: None,
            alt: false,
            canvas: Canvas::default(),
            attached: false,
            scroll: None,
            selection: None,
            typeahead: Vec::new(),
            sent_keys: Vec::new(),
            replay: Vec::new(),
            script: None,
            focus_sent: None,
            command_line: None,
            started_line: None,
            running: None,
            launched: false,
            closed: 0,
            hides: HideTrack::default(),
            gate: crate::gate::Gate::default(),
            ended: None,
            _events: None,
            _frames: None,
        }
    }

    pub(crate) fn handle(&self) -> &ShellMirror {
        &self.handle
    }

    /// Shell вільний: Prompt над ним видно (SL-5.2).
    pub(crate) fn free(&self) -> bool {
        matches!(self.state, ShellState::Free | ShellState::Hidden)
    }

    pub(crate) fn busy(&self) -> bool {
        self.state == ShellState::Busy
    }

    /// Shell ще не дав першого запрошення.
    pub(crate) fn starting(&self) -> bool {
        self.state == ShellState::Starting
    }

    pub(crate) fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }

    /// Де стоїть Prompt над цим Shell (SL-3.5): рядок і стовпець мітки `B`
    /// події `prompt`. Єдине місце, що його читає: звідки воно береться,
    /// може змінити бігджоб opsbox-protocol.
    pub(crate) fn prompt_place(&self) -> PromptPlace {
        self.place
    }

    pub(crate) fn waiting(&self) -> Option<&(String, bool)> {
        self.waiting.as_ref()
    }

    pub(crate) fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    /// Полотно для малювання (NF-1 PRD): рядок пішов із цього вікна, а кадру,
    /// де bash його намалював, ще нема (до `started`) — набране стоїть після
    /// запрошення, як його покаже bash; команда не зникає з рядка між Enter і
    /// цим кадром. Багаторядковий рядок bash малює інакше — тоді як є. Курсор
    /// полотна пішов із рядка запрошення — рядок уже намалював сам bash.
    pub(crate) fn drawn(&self) -> std::borrow::Cow<'_, Canvas> {
        let on_prompt = self.canvas.cursor.0 == usize::from(self.place.row);
        if !self.launched || self.running.is_some() || self.cmd.contains('\n') || !on_prompt {
            return std::borrow::Cow::Borrowed(&self.canvas);
        }
        let mut canvas = self.canvas.clone();
        canvas.echo(usize::from(self.place.row), usize::from(self.place.col), &self.cmd);
        std::borrow::Cow::Owned(canvas)
    }

    pub(crate) fn scroll(&self) -> Option<&crate::runscroll::RunScroll> {
        self.scroll.as_ref()
    }

    pub(crate) fn scroll_mut(&mut self) -> &mut Option<crate::runscroll::RunScroll> {
        &mut self.scroll
    }

    pub(crate) fn selection(&self) -> Option<mc_termview::canvas::Selection> {
        self.selection
    }

    pub(crate) fn set_selection(&mut self, selection: Option<mc_termview::canvas::Selection>) {
        self.selection = selection;
    }

    /// Набране наперед — Prompt; після цього черга порожня.
    pub(crate) fn take_typeahead(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.typeahead)
    }

    /// Найбільше клавіш у журналі відданих Shell: набране після кінця
    /// команди — кілька слів, а не сторінка.
    const SENT_KEYS: usize = 512;

    /// Клавішу віддано цьому Shell (SL-5.8a).
    fn sent_key(&mut self, keystroke: &gpui::Keystroke, bytes: &[u8]) {
        if self.sent_keys.len() >= Self::SENT_KEYS {
            self.sent_keys.remove(0);
        }
        self.sent_keys.push((keystroke.clone(), bytes.to_vec()));
    }

    /// Подія `typeahead` (SL-5.8, SL-5.8a): останні `typed` байтів набрано
    /// після кінця команди. Якщо вони — рівно хвіст клавіш, які це вікно
    /// віддало Shell, вони стають клавішами для Prompt; решта — текстом.
    /// Не впізнано (вставка, мишa, інше вікно) — усе текстом, як досі.
    fn take_event_typeahead(&mut self, bytes: Vec<u8>, typed: usize) {
        let split = bytes.len() - typed.min(bytes.len());
        let keys = (typed > 0).then(|| tail_keys(&self.sent_keys, &bytes[split..])).flatten();
        log::debug!("shell {}: typeahead {:?}, typed {typed}, keys {:?}", self.id, String::from_utf8_lossy(&bytes), keys.as_ref().map(Vec::len));
        // Журнал живе до наступної команди: набране одного запрошення може
        // прийти кількома подіями (DR-318), і хвіст наступної ще попереду.
        if keys.is_some() {
            self.sent_keys.clear();
        }
        match keys {
            Some(keys) => {
                self.typeahead.extend_from_slice(&bytes[..split]);
                self.replay.extend(keys);
            }
            None => self.typeahead.extend(bytes),
        }
    }

    /// Назва Shell для списку екранів і заголовка (SL-6.5): `Shell N`,
    /// заголовок програми чи каталог; зайнятий — ще й команда.
    pub(crate) fn label(&self, facts: &mc_panel::Host) -> String {
        let title = self.title.trim();
        let where_ = if title.is_empty() { facts.tilde(&self.cwd.to_string_lossy()) } else { title.to_string() };
        let mut label = format!("Shell {} {}", self.id, where_);
        if self.busy() && !self.cmd.is_empty() {
            label.push_str(&format!(": {}", self.cmd.replace('\n', " ↵ ")));
        }
        label
    }

    /// Рядки команди на екрані (ST-3.4): від рядка запрошення, з якого
    /// пішла команда (а коли його вікно не знає — від рядка початку виводу),
    /// до рядка курсора; після нового запрошення — до його рядка.
    pub(crate) fn command_rows(&self) -> CommandRows {
        let end = if self.busy() { self.canvas.cursor.0 } else { usize::from(self.place.row) };
        command_rows(&self.canvas, self.command_line.or(self.started_line), end)
    }

    /// Що terminal каже показу команди (ST-3.4, ST-3.6). Події доходять за
    /// кадрами (NF-3), тож і на кінці рядки рахує полотно (NF-5.2).
    pub(crate) fn fit(&self) -> Fit {
        let rows = self.command_rows();
        Fit { rows: rows.rows.len(), alt: self.alt, escaped: rows.escaped }
    }

    /// Рядок пішов із цього вікна: від рядка запрошення, на якому стоїть
    /// Prompt (ST-3.4).
    fn launch_line(&mut self) {
        self.command_line = Some(self.place.line);
        self.started_line = None;
        self.launched = true;
    }
}

/// Рядки команди на екрані terminal (ST-3.4): рядки полотна від рядка
/// команди до `end` включно і чи програма вийшла за них (ST-3.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandRows {
    pub rows: std::ops::Range<usize>,
    /// Рядка команди на екрані нема (стерто `clear` чи виїхав угору) чи
    /// курсор піднявся над ним: тоді рядки — увесь екран до `end`.
    pub escaped: bool,
}

/// Рядки команди на полотні (ST-3.4): `top` — логічний рядок, з якого
/// команда почалася (рядок мітки `B` у мить Enter чи рядок початку виводу),
/// `end` — рядок екрана, яким вона кінчається (курсор чи нове запрошення).
/// Багаторядкове запрошення дає лише свій рядок `B`: рахунок іде від
/// першого рядка екрана, на якому лежить логічний рядок `top`.
pub(crate) fn command_rows(canvas: &Canvas, top: Option<u64>, end: usize) -> CommandRows {
    let first = top.and_then(|line| canvas.rows_of(line as usize..line as usize + 1)).map(|rows| rows.start);
    match first {
        Some(first) if first <= end => CommandRows { rows: first..end + 1, escaped: false },
        _ => CommandRows { rows: 0..end + 1, escaped: true },
    }
}

/// Приховані `cd` одного Shell (PT-3.20): скільки їх у дорозі, куди пішов
/// останній, куди `cd` не вдався.
#[derive(Debug, Default)]
pub(crate) struct HideTrack {
    /// Поки є хоч один, подія `prompt` панелі не веде — відповідь `hide`
    /// прийде сама.
    hiding: usize,
    wanted: Option<PathBuf>,
    /// Не повторюється, доки панель не перейде деінде.
    failed: Option<PathBuf>,
}

impl HideTrack {
    /// Чи слати прихований `cd` у `dir`, коли bash у `cwd`; так — він
    /// уже в дорозі.
    pub(crate) fn want(&mut self, dir: &std::path::Path, cwd: &std::path::Path) -> bool {
        let target = if self.hiding > 0 { self.wanted.as_deref() } else { Some(cwd) };
        if target == Some(dir) || self.failed.as_deref() == Some(dir) {
            return false;
        }
        self.failed = None;
        self.hiding += 1;
        self.wanted = Some(dir.to_path_buf());
        true
    }

    /// Відповідь прихованого `cd` у `dir`: невдалий пам'ятається. `true` —
    /// у дорозі більше нема.
    pub(crate) fn done(&mut self, dir: PathBuf, entered: Option<bool>) -> bool {
        self.hiding = self.hiding.saturating_sub(1);
        if entered == Some(false) {
            self.failed = Some(dir);
        }
        if self.hiding == 0 {
            self.wanted = None;
        }
        self.hiding == 0
    }

    /// Запрошення з каталогом `cwd`, коли вигляд знав `known`: чи це каталог,
    /// змінений повз функцію (SL-9.5), за яким іде панель.
    pub(crate) fn moved(&self, known: &std::path::Path, cwd: &std::path::Path) -> bool {
        self.hiding == 0 && known != cwd
    }
}

/// Shells вікна; самі Shell'и — у сесії Opsbox (`mc_session`).
#[derive(Default)]
pub(crate) struct Shells {
    pub list: Vec<ShellView>,
    /// Розмір screen Shell: колонки, рядки.
    pub size: (u16, u16),
}

impl Shells {
    pub(crate) fn get(&self, id: u64) -> Option<&ShellView> {
        self.list.iter().find(|shell| shell.id == id)
    }

    pub(crate) fn get_mut(&mut self, id: u64) -> Option<&mut ShellView> {
        self.list.iter_mut().find(|shell| shell.id == id)
    }

    /// Номери Shell'ів у порядку відкриття.
    pub(crate) fn ids(&self) -> Vec<u64> {
        self.list.iter().map(|shell| shell.id).collect()
    }

    /// Чи є хоч один Shell.
    pub(crate) fn any(&self) -> bool {
        !self.list.is_empty()
    }

    /// Зайняті Shell'и (SL-13.2): у «Still running».
    pub(crate) fn busy_labels(&self, facts: &mc_panel::Host, width: usize) -> Vec<String> {
        self.list.iter().filter(|shell| shell.busy()).map(|shell| mc_text::truncate_right(&shell.label(facts), width)).collect()
    }
}

/// Скільки старт вікна чекає першого Shell для черги Prompt (SL-5.8b): як
/// межа першого запрошення bash (PT-3.9).
const STARTUP_SHELL: std::time::Duration = std::time::Duration::from_secs(15);

impl McShell {
    /// Новий Shell (F12, SL-12.2): bash у current dir; людину веде на його
    /// screen, коли він вільний.
    pub(crate) fn open_shell(&mut self, cx: &mut Context<Self>) {
        self.open_shell_showing(true, true, cx);
    }

    /// Новий Shell; `fresh` — захоплює Prompt одразу (F12, SL-6.3, правило
    /// 3), `show` — і веде на свій screen. Старт сесії створює Shell без
    /// показу: він стає current_screen, а Prompt під Panels (SL-1.1, SL-14.1).
    /// F12 зі strip з командою лишає людину в Code layer (ST-4.5).
    pub(crate) fn open_shell_showing(&mut self, fresh: bool, show: bool, cx: &mut Context<Self>) {
        let Some(session) = self.quiet() else {
            self.no_session(cx);
            return;
        };
        let dir = self.here_dir().unwrap_or_else(|| self.host_facts().home().unwrap_or_default());
        let (cols, rows) = self.session.shell.shells.size;
        let spec = mc_session::shell::ShellSpec { dir, cols: cols.max(2), rows: rows.max(1), palette: Some(self.run_palette()) };
        let started = session.open_shell(&spec);
        cx.spawn(async move |this, cx| {
            let result = started.await;
            this.update(cx, |this, cx| {
                // Та сама сесія, а не те саме з'єднання: відкриття, що чекало
                // переприв'язки, доходить після неї (PT-2.17).
                if !this.link.is_session(&session) {
                    return;
                }
                match result {
                    Ok((mirror, id, events)) => {
                        this.startup_shell = None;
                        this.add_shell(mirror, id, events, cx);
                        this.attach_shell_canvas(id, cx);
                        // F12 захоплює Prompt одразу (SL-6.3, правило 3) і веде на screen.
                        if fresh {
                            this.session.shell.fresh(crate::shelllayer::Backend::Shell(id));
                        }
                        if show {
                            this.show_shell_screen(ShellScreen::Shell(id));
                        }
                        // Старт: Shell стає current, Prompt захоплює, коли вільний.
                        this.settle_prompt(cx);
                    }
                    // Bash нема (PT-3.21).
                    Err(mc_vfs::VfsError::NotFound) => {
                        this.startup_shell = None;
                        this.modals.error("The shell did not start: bash not found");
                    }
                    Err(err) => {
                        this.startup_shell = None;
                        this.modals.error(format!("{err}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Shell, якого вікно не знає (`ShellAdopted`, SL-14.1, PT-3.18):
    /// підхоплена сесія чи Shell, що з'явився за обрив. Стан — з опису,
    /// уточнює знімок.
    pub(crate) fn adopt_shell(&mut self, mirror: ShellMirror, info: ShellInfo, events: futures::channel::mpsc::UnboundedReceiver<ShellEvent>, cx: &mut Context<Self>) {
        if self.session.shell.shells.get(info.id).is_some() {
            return;
        }
        self.add_shell(mirror, info.id, events, cx);
        let facts = self.host_facts();
        if let Some(shell) = self.session.shell.shells.get_mut(info.id) {
            shell.describe(&info, &facts);
        }
        self.resize_shell(info.id, cx);
        self.attach_shell_canvas(info.id, cx);
        self.session.shell.shells.list.sort_by_key(|shell| shell.id);
        // Prompt захоплює перший показаний вільний бекенд (SL-14.1).
        self.settle_prompt(cx);
        cx.notify();
    }

    /// Opsbox перезапускався (PT-2.21): вигляди Shells — геть без виходу з
    /// вікна (SL-3.11, SL-13.3); номери нового Opsbox не стикаються зі
    /// старими.
    pub(crate) fn shells_lost(&mut self, cx: &mut Context<Self>) {
        for id in self.session.shell.shells.ids() {
            self.drop_shell_view(id, cx);
        }
    }

    fn add_shell(&mut self, handle: ShellMirror, id: u64, events: futures::channel::mpsc::UnboundedReceiver<ShellEvent>, cx: &mut Context<Self>) {
        let mut shell = ShellView::new(id, handle);
        shell.focus_sent = None;
        self.session.shell.shells.list.push(shell);
        self.listen_shell(id, events, cx);
    }

    fn listen_shell(&mut self, id: u64, mut events: futures::channel::mpsc::UnboundedReceiver<ShellEvent>, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let alive = this.update(cx, |this, cx| this.shell_gated(id, ShellStep::Event(event), cx));
                if alive.is_err() {
                    break;
                }
            }
        });
        if let Some(shell) = self.session.shell.shells.get_mut(id) {
            shell._events = Some(task);
        }
    }

    /// Подія чи відповідь Shell — у порядку кадрів (NF-3.1): полотно вже має
    /// її стан — одразу, ні — у чергу до кадру чи до `gate::WAIT`.
    fn shell_gated(&mut self, id: u64, step: ShellStep, cx: &mut Context<Self>) {
        let seq = step.seq();
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        let canvas = shell.canvas.seq;
        match shell.gate.push(seq, canvas, std::time::Instant::now(), step) {
            Some(step) => self.shell_step(id, step, cx),
            None => self.gate_wait(ShellScreen::Shell(id), cx),
        }
    }

    /// Кадр застосовано чи вийшов час (NF-3.1, NF-3.3): готове з черги.
    pub(crate) fn shell_gate_ready(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        let canvas = shell.canvas.seq;
        for step in shell.gate.ready(canvas, std::time::Instant::now()) {
            self.shell_step(id, step, cx);
        }
    }

    fn shell_step(&mut self, id: u64, step: ShellStep, cx: &mut Context<Self>) {
        match step {
            ShellStep::Event(event) => self.shell_event(id, event, cx),
            ShellStep::Commanded(line, outcome) => self.shell_commanded(id, line, outcome, cx),
            ShellStep::Hidden(dir, outcome) => self.shell_hidden(id, dir, outcome, cx),
        }
    }

    fn shell_event(&mut self, id: u64, event: ShellEvent, cx: &mut Context<Self>) {
        match event {
            ShellEvent::Prompt { place, cwd, .. } => {
                let was_starting = self.session.shell.shells.get(id).is_some_and(|shell| shell.state == ShellState::Starting);
                // Каталог bash до команди: панель іде слідом, лише коли команда
                // його змінила (SL-9.5), а не коли панель перейшла, поки
                // Shell був зайнятий (SL-9.2 п. 4). Поки прихований `cd` у
                // дорозі, запрошення панелі не веде (PT-3.20): відповідь
                // `hide` прийде сама.
                let moved = self.session.shell.shells.get(id).is_some_and(|shell| shell.hides.moved(&shell.cwd, &cwd));
                if let Some(shell) = self.session.shell.shells.get_mut(id) {
                    shell.state = ShellState::Free;
                    // Службова команда скінчилась: її скрипт більше не потрібен.
                    shell.script = None;
                    shell.place = place;
                    shell.cwd = cwd;
                    shell.cmd.clear();
                    shell.waiting = None;
                }
                // Перше запрошення — Shell готовий; показаний вільний бекенд
                // захоплює Prompt (SL-6.2, правило 2).
                let _ = was_starting;
                // Кінець команди — на новому запрошенні (NF-5.1): полотно вже
                // має вивід і запрошення, Shell вільний, тож пауза стає одразу
                // з Prompt, а рядки рахує полотно.
                if let Some(end) = self.session.shell.shells.get_mut(id).and_then(|shell| shell.ended.take()) {
                    let fit = self.session.shell.shells.get(id).map(ShellView::fit).unwrap_or_default();
                    self.shell_finished(id, end, fit, cx);
                }
                // Рядки паузи кінчаються новим запрошенням (ST-3.5).
                self.shell_fit_changed(id, cx);
                self.settle_prompt(cx);
                self.drain_shell_typeahead(id, cx);
                // Каталог bash міг змінитись повз функцію (SL-9.5); не
                // змінився — вільний bash отримує current dir (SL-9.2 п. 2).
                if moved && let Some(cwd) = self.session.shell.shells.get(id).map(|s| s.cwd().to_path_buf()) {
                    self.follow_shell_dir(id, &cwd, cx);
                } else {
                    self.sync_shell_dir(cx);
                }
            }
            ShellEvent::Place { place, .. } => {
                if let Some(shell) = self.session.shell.shells.get_mut(id) {
                    shell.place = place;
                }
            }
            ShellEvent::Started { number, line, .. } => {
                if let Some(shell) = self.session.shell.shells.get_mut(id) {
                    // Повтор зі знімка команди, яку вже закрито (PT-2.16).
                    if number <= shell.closed {
                        return;
                    }
                    shell.state = ShellState::Busy;
                    shell.waiting = None;
                    // Рядок початку виводу (ST-6.3). Нова команда, набрана не з
                    // Prompt цього вікна (на screen Shell), рядка запрошення не
                    // має: рахує від рядка початку виводу (ST-3.4).
                    shell.started_line = Some(line);
                    if shell.running != Some(number) {
                        shell.running = Some(number);
                        // Нова команда: клавіші до неї — не набране після її кінця.
                        shell.sent_keys.clear();
                        if !std::mem::take(&mut shell.launched) {
                            shell.command_line = None;
                        }
                    }
                }
                self.settle_prompt(cx);
            }
            ShellEvent::Finished { number, code, from, to, .. } => {
                let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
                // Кінець, який уже закрито, — повтор зі знімка (PT-2.16).
                if number <= shell.closed {
                    return;
                }
                shell.closed = number;
                shell.waiting = None;
                shell.running = None;
                // Що показувати — правила SH-8.3 над виводом між запрошеннями
                // (ST-5.1): межі `finished` — вивід команди. Показ кінця — на
                // новому запрошенні, що за ним іде (NF-5.1).
                shell.ended = Some(End { show: code != 0 || to > from, quiet: false });
            }
            ShellEvent::Typeahead { bytes, typed } => {
                if let Some(shell) = self.session.shell.shells.get_mut(id) {
                    shell.take_event_typeahead(bytes, typed);
                }
                // Якщо Prompt уже над цим Shell — забрати одразу.
                self.drain_shell_typeahead(id, cx);
            }
            ShellEvent::Waiting { question, secret } => {
                if let Some(shell) = self.session.shell.shells.get_mut(id) {
                    shell.waiting = Some((question, secret));
                }
            }
            ShellEvent::Answered => {
                if let Some(shell) = self.session.shell.shells.get_mut(id) {
                    shell.waiting = None;
                }
            }
            ShellEvent::Screen { alt, .. } => {
                if let Some(shell) = self.session.shell.shells.get_mut(id) {
                    shell.alt = alt;
                }
                // Програма взяла альтернативний екран — strip переростає
                // (ST-3.6).
                self.shell_fit_changed(id, cx);
            }
            ShellEvent::Title(title) => {
                if let Some(shell) = self.session.shell.shells.get_mut(id) {
                    shell.title = title;
                }
            }
            ShellEvent::Warning(text) => self.warn_once(vec![text], cx),
            ShellEvent::Exited(_) => {
                self.close_shell_view(id, cx);
                return;
            }
            // Shell скінчився, поки вікна не було (PT-3.18): причина
            // повідомленням, вигляд — геть без виходу з вікна (SL-13.3).
            ShellEvent::Ended(reason) => {
                if self.session.shell.shells.get(id).is_some() {
                    self.modals.message("Shell", format!("Shell {id}: {reason}"));
                    self.drop_shell_view(id, cx);
                }
                return;
            }
            // Shell не стартував (PT-3.21): причина повідомленням, вигляд —
            // геть, а вікно лишається з `F12 fresh prompt` (SL-13.3).
            ShellEvent::Failed(failure) => {
                let text = match failure {
                    ShellFailure::NoPrompt => "The shell did not start: no prompt in 15 seconds (does ~/.bashrc exec another shell or wait for input?)".to_string(),
                    ShellFailure::ExitedEarly(code) => format!("The shell did not start: bash exited with code {code} before its prompt"),
                };
                self.modals.error(text);
                self.drop_shell_view(id, cx);
                return;
            }
        }
        cx.notify();
    }

    /// Shell зник (bash вийшов, Ctrl+D): його screen і бекенд — геть; вихід,
    /// коли не лишилось Shell'ів і Runs (SL-13).
    pub(crate) fn close_shell_view(&mut self, id: u64, cx: &mut Context<Self>) {
        self.drop_shell_view(id, cx);
        self.exit_if_empty(cx);
    }

    /// Вигляд Shell — геть без виходу з вікна: Shell не стартував (PT-3.21).
    fn drop_shell_view(&mut self, id: u64, cx: &mut Context<Self>) {
        self.session.shell.shells.list.retain(|shell| shell.id != id);
        self.session.shell.shell_closed(id);
        if matches!(self.session.shell.shown(), Some(ShellScreen::Shell(sid)) if sid == id) {
            self.leave_shell_screen(cx);
        }
        self.settle_prompt(cx);
        cx.notify();
    }

    /// Набране наперед цього Shell — у Prompt, якщо Prompt над ним.
    pub(crate) fn drain_shell_typeahead(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.session.shell.holder() != Some(crate::shelllayer::Backend::Shell(id)) {
            return;
        }
        let bytes = self.session.shell.shells.get_mut(id).map(|shell| shell.take_typeahead()).unwrap_or_default();
        if !bytes.is_empty() {
            self.prompt.prepend_typeahead(&bytes);
            cx.notify();
        }
        // Набране після кінця команди — клавішами, коли Prompt вільний над
        // цим Shell: як натиснуті щойно, разом з Enter (SL-5.8a).
        if !self.session.shell.prompt_free() {
            return;
        }
        let keys = self.session.shell.shells.get_mut(id).map(|shell| std::mem::take(&mut shell.replay)).unwrap_or_default();
        if let (false, Some(window)) = (keys.is_empty(), self.window_handle) {
            cx.spawn(async move |_, cx| {
                cx.update_window(window, |_, window, cx| {
                    for key in keys {
                        window.dispatch_keystroke(key, cx);
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    /// Полотно screen Shell: кадри застосовуються до сітки (SL-15.1).
    pub(crate) fn attach_shell_canvas(&mut self, id: u64, cx: &mut Context<Self>) {
        let palette = self.run_palette();
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        if shell.attached {
            return;
        }
        shell.attached = true;
        let mut frames = shell.handle.canvas(Some(&palette));
        shell._frames = Some(cx.spawn(async move |this, cx| {
            while let Some((frame, applied)) = frames.next().await {
                let alive = this.update(cx, |this, cx| {
                    if let Some(shell) = this.session.shell.shells.get_mut(id) {
                        let (_bell, clipboard) = shell.canvas.apply(&frame);
                        if let Some(text) = clipboard {
                            mc_clipboard::write_text(text, cx);
                        }
                    }
                    // Події, що чекали цього кадру (NF-3.1).
                    this.shell_gate_ready(id, cx);
                    // Кадр terminal, що в strip: рядки команди (ST-3.6).
                    this.shell_fit_changed(id, cx);
                    cx.notify();
                });
                let _ = applied.send(());
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// Розмір screen Shell іде за вікном (SL-10.5 — як Run).
    pub(crate) fn resize_shells(&mut self, cols: u16, rows: u16, cx: &mut Context<Self>) {
        if self.session.shell.shells.size == (cols, rows) {
            return;
        }
        self.session.shell.shells.size = (cols, rows);
        for id in self.session.shell.shells.ids() {
            self.resize_shell(id, cx);
        }
    }

    pub(crate) fn resize_shell(&self, id: u64, cx: &mut Context<Self>) {
        let (cols, rows) = self.session.shell.shells.size;
        let Some(shell) = self.session.shell.shells.get(id) else { return };
        let resize = shell.handle.resize(cols.max(2), rows.max(1));
        cx.spawn(async move |_, _| resize.await).detach();
    }

    /// Команда Shell скінчилась (ST-5.1): спершу рядки, з якими вона
    /// скінчилась, — strip, що переріс, стає на весь екран (ST-3.6), — далі
    /// кінець: пауза в strip чи на весь екран, або одразу спокій (розділ 5).
    fn shell_finished(&mut self, id: u64, end: End, fit: Fit, cx: &mut Context<Self>) {
        let screen = ShellScreen::Shell(id);
        let room = self.strip_room();
        let go = self.session.shell.command_frame(screen, fit, room);
        self.apply_go(go, cx);
        let go = self.session.shell.command_finished(screen, end, fit);
        self.apply_go(go, cx);
    }

    /// Рядки команди Shell змінились (кадр, подія `screen`, нове
    /// запрошення): Shell layer вирішує, чи strip переріс (ST-3.6).
    fn shell_fit_changed(&mut self, id: u64, cx: &mut Context<Self>) {
        let screen = ShellScreen::Shell(id);
        if self.session.shell.showing().is_none_or(|showing| showing.screen != screen) {
            return;
        }
        let Some(fit) = self.session.shell.shells.get(id).map(ShellView::fit) else { return };
        let room = self.strip_room();
        let go = self.session.shell.command_frame(screen, fit, room);
        self.apply_go(go, cx);
    }

    /// Клавіша на screen Shell (SL-5.10): програмі; `true` — взято.
    pub(crate) fn shell_screen_key(&mut self, id: u64, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return false };
        // Клавіша повертає з прокрутки до живого екрана.
        *shell.scroll_mut() = None;
        let handle = shell.handle.clone();
        let Some(key) = shell.canvas.key(keystroke) else { return false };
        shell.selection = None;
        // Сигнальна клавіша — сигналом поза потоком вводу (PT-2.39).
        let sent: futures::future::LocalBoxFuture<'static, ()> = match key {
            mc_termview::canvas::KeyInput::Bytes(bytes) => {
                shell.sent_key(keystroke, &bytes);
                Box::pin(handle.input(&bytes))
            }
            mc_termview::canvas::KeyInput::Control(control) => Box::pin(handle.signal(crate::runs::control_signal(control))),
        };
        cx.spawn(async move |_, _| sent.await).detach();
        true
    }

    pub(crate) fn shell_screen_paste(&mut self, id: u64, text: &str, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        let bytes = shell.canvas.paste(text);
        let handle = shell.handle.clone();
        cx.spawn(async move |_, _| handle.input(&bytes).await).detach();
        cx.notify();
    }
}

impl ShellView {
    /// Стан зі списку Opsbox (підхоплення).
    fn describe(&mut self, info: &ShellInfo, _facts: &mc_panel::Host) {
        self.state = info.state;
        self.cwd = info.dir.clone();
        self.title = info.title.clone();
        // Команда, що йде, — підпис; скінчена — уже закрита: її кінець зі
        // знімка не показується вдруге (PT-2.16).
        self.cmd = if info.last.finished.is_none() { info.last.line.clone() } else { String::new() };
        if info.last.finished.is_some() {
            self.closed = info.last.number;
        } else if info.last.number > 0 {
            // Команду вікно застало вже запущеною: рядки — від рядка початку
            // виводу, без рядка команди (ST-3.4).
            self.running = Some(info.last.number);
            self.started_line = Some(info.last.from);
            self.command_line = None;
        }
        self.place = info.place;
        self.waiting = info.waiting.clone();
        self.alt = info.alt;
    }

    /// Команда, що пішла мостом, — у стан (для підпису).
    pub(crate) fn set_running(&mut self, cmd: String) {
        self.cmd = cmd;
        self.state = ShellState::Busy;
    }
}

impl McShell {
    /// Current dir передається бекенду Prompt (SL-9.2, SL-9.3): вільний Shell,
    /// що тримає Prompt, отримує каталог активної панелі прихованою командою
    /// `cd`, якщо його каталог інший; каталог VFS bash не чіпає (SL-9.2 п. 3).
    /// Каталог — `Dir`, який панель уже тримає (PT-3.25): перемикання панелі,
    /// звільнення Shell, захоплення Prompt.
    pub(crate) fn sync_shell_dir(&mut self, cx: &mut Context<Self>) {
        let list = self.list(self.active);
        let Some(dir) = self.content(self.active).watch.as_ref().filter(|held| held.path == list.cwd).map(|held| held.dir.clone()) else { return };
        let path = list.cwd.clone();
        self.hide_shell_into(&dir, &path, cx);
    }

    /// Прихований `cd` у каталог `dir` панелі, що йде чи стоїть у `path`
    /// (PT-3.24, PT-3.25): `dir` може бути ще не відкритим — `hide` іде
    /// конвеєром за `Panel.open`. Відповідь `hide` (PT-3.20) веде каталог і
    /// місце Prompt вигляду Shell, а панелі не веде: це результат власного
    /// запиту. Невдалий `cd` пам'ятається за каталогом; каталог, що не
    /// відкрився (`noDir`), — ні: панель туди однаково не перейшла.
    pub(crate) fn hide_shell_into(&mut self, dir: &mc_session::Dir, path: &mc_vfs::VfsPath, cx: &mut Context<Self>) {
        let Some(crate::shelllayer::Backend::Shell(id)) = self.session.shell.holder() else { return };
        let Some(local) = path.as_local().map(std::path::Path::to_path_buf).filter(|_| path.is_local()) else { return };
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        if !shell.free() {
            return;
        }
        // Куди bash іде чи вже стоїть; туди, де `cd` не вдався, — не по колу.
        let cwd = shell.cwd.clone();
        if !shell.hides.want(&local, &cwd) {
            return;
        }
        let hide = shell.handle().hide(dir);
        cx.spawn(async move |this, cx| {
            let outcome = hide.await;
            this.update(cx, |this, cx| this.shell_gated(id, ShellStep::Hidden(local, outcome), cx)).ok();
        })
        .detach();
    }

    /// Прихований `cd` скінчився (PT-3.20): каталог і місце Prompt — з
    /// відповіді; невдалий — пам'ятати каталог.
    fn shell_hidden(&mut self, id: u64, dir: PathBuf, outcome: HideOutcome, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        let entered = match outcome {
            HideOutcome::Done { entered, prompt } => {
                shell.place = prompt.place;
                shell.cwd = prompt.cwd;
                Some(entered)
            }
            HideOutcome::Refused(refused) => {
                log::info!("shell {id}: hidden cd refused: {refused:?}");
                None
            }
        };
        // Панель могла піти далі, поки `cd` ішов.
        if shell.hides.done(dir, entered) {
            self.sync_shell_dir(cx);
        }
        cx.notify();
    }

    /// Каталог bash змінився повз функцію (SL-9.5): панель іде туди, bash не
    /// чіпається. Лише коли цей Shell тримає Prompt і каталог локальний.
    fn follow_shell_dir(&mut self, id: u64, cwd: &std::path::Path, cx: &mut Context<Self>) {
        if self.session.shell.holder() != Some(crate::shelllayer::Backend::Shell(id)) {
            return;
        }
        let list = self.list(self.active);
        let same = list.cwd.as_local() == Some(cwd) && list.cwd.is_local();
        if same || !list.cwd.is_local() {
            return;
        }
        let failure = format!("Cannot change directory to
{}", cwd.display());
        self.navigate(self.active, crate::panelload::Nav::Cd(mc_vfs::VfsPath::Local(cwd.to_path_buf()), failure), cx);
    }

    /// Code layer показує Panels з рядком Prompt (`command_prompt`), і Shell
    /// layer не на екрані: Prompt визирає під Panels (SL-7.1).
    pub(crate) fn under_panels(&self) -> bool {
        self.session.shell.shown().is_none() && self.code_on_panels() && self.conf.config().layout.command_prompt
    }

    /// Де Prompt зараз (SL-5.10): одна умова для малювання і стеку вводу.
    pub(crate) fn prompt_at(&self) -> Option<crate::shelllayer::PromptAt> {
        self.session.shell.prompt_at(self.under_panels())
    }

    /// Prompt під Panels не видно лише тому, що Shell, якому він дістанеться,
    /// ще стартує (SL-5.8b): старт вікна чи F12. Дістанеться — тому, хто вже
    /// тримає Prompt, а без нього — current screen (правило 1, SL-6.2).
    pub(crate) fn prompt_pending(&self) -> bool {
        use crate::shelllayer::Backend;
        if !self.under_panels() || self.prompt_at().is_some() {
            return false;
        }
        let starting = |backend: Backend| match backend {
            Backend::Shell(id) => self.session.shell.shells.get(id).is_some_and(ShellView::starting),
            Backend::Parent => false,
        };
        match self.session.shell.holder() {
            Some(holder) => starting(holder),
            None => match self.session.shell.last().and_then(Backend::of) {
                Some(current) => starting(current),
                // Старт вікна: перший Shell ще відкривається (SL-1.1), але не
                // довше, ніж bash має дати перше запрошення (PT-3.9).
                None => self.startup_shell.is_some_and(|at| at.elapsed() < STARTUP_SHELL),
            },
        }
    }

    /// Клавіша, поки Prompt чекає свого Shell (SL-5.8b): як набір наперед
    /// відкриття (FO-2) — клавіші належать тому, для кого їх натиснуто.
    /// Чергу починає знак тексту під Panels; далі в неї йде все, по порядку,
    /// доки Prompt не видно; Esc чергу скасовує. `true` — клавішу взято.
    pub(crate) fn prompt_pending_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        if !self.prompt_ahead.is_empty() {
            // Prompt уже видно, а черга ще не віддана: ця клавіша — за нею.
            self.release_prompt_ahead(cx);
            if keystroke.key == "escape" && keystroke.modifiers == gpui::Modifiers::none() {
                self.prompt_ahead.clear();
            } else {
                self.prompt_ahead.push(keystroke.clone());
            }
            return true;
        }
        let modifiers = keystroke.modifiers;
        let text = !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !modifiers.function
            && keystroke.key_char.as_deref().is_some_and(|c| c.chars().all(|ch| !ch.is_control()) && !c.is_empty());
        if !text || self.input_layer().top() != crate::input::InputLayer::Panels || !self.prompt_pending() {
            return false;
        }
        self.prompt_ahead.push(keystroke.clone());
        true
    }

    /// Prompt став видно (чи його Shell не стартував): черга SL-5.8b —
    /// клавішами, як натиснуті щойно.
    pub(crate) fn release_prompt_ahead(&mut self, cx: &mut Context<Self>) {
        if self.prompt_ahead.is_empty() || self.prompt_ahead_release || self.prompt_pending() {
            return;
        }
        let Some(window) = self.window_handle else { return };
        self.prompt_ahead_release = true;
        // Черга забирається вже в задачі: клавіша, що прийде раніше за неї,
        // стане в ту саму чергу, і порядок набору не зміниться.
        cx.spawn(async move |this, cx| {
            let keys = this
                .update(cx, |this, _| {
                    this.prompt_ahead_release = false;
                    std::mem::take(&mut this.prompt_ahead)
                })
                .unwrap_or_default();
            cx.update_window(window, |_, window, cx| {
                for key in keys {
                    window.dispatch_keystroke(key, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Правила захоплення Prompt (SL-6.2) після події — рішення моделі стану
    /// Shell layer; тут лише наслідки: новий holder-Shell отримує current
    /// dir (SL-9.3) і своє набране наперед (SL-5.8). Кличеться з подій
    /// бекендів і з кожного `render`, тож показ екрана будь-яким шляхом
    /// доходить до моделі.
    pub(crate) fn settle_prompt(&mut self, cx: &mut Context<Self>) {
        if !self.session.shell.settle(self.under_panels()) {
            return;
        }
        if let Some(crate::shelllayer::Backend::Shell(id)) = self.session.shell.holder() {
            self.sync_shell_dir(cx);
            self.drain_shell_typeahead(id, cx);
        }
    }

    pub(crate) fn leave_shell_screen_pub(&mut self, cx: &mut Context<Self>) {
        self.leave_shell_screen(cx);
    }

    /// Показаний Shell вийшов: на останній екран, що лишився, чи на панелі.
    fn leave_shell_screen(&mut self, cx: &mut Context<Self>) {
        match self.session.shell.last() {
            Some(screen) => self.show_shell_screen(screen),
            None => {
                self.session.shell.hide();
                self.activate_panels();
                self.refocus(cx);
            }
        }
    }

    /// Службова команда в Shell (SL-8.2): видно в прокрутці Shell, в історію
    /// не йде. `back` — звідки людина запускала (ST-6.6): з Code layer
    /// команда видна в strip (ST-4.1).
    pub(crate) fn shell_service(&mut self, id: u64, cmd: String, script: Option<mc_session::CopyGuard>, back: Back, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        shell.set_running(cmd.clone());
        shell.launch_line();
        shell.script = script;
        let send = shell.handle().command(&cmd, true);
        cx.spawn(async move |this, cx| {
            let outcome = send.await;
            this.update(cx, |this, cx| this.shell_gated(id, ShellStep::Commanded(None, outcome), cx)).ok();
        })
        .detach();
        self.shell_launched(id, back, cx);
        cx.notify();
    }

    /// Рядок пішов у Shell: Shell layer ставить показ команди (ST-4.1,
    /// ST-4.6), якщо людина досі там, звідки запускала.
    fn shell_launched(&mut self, id: u64, back: Back, cx: &mut Context<Self>) {
        let Some(fit) = self.session.shell.shells.get(id).map(ShellView::fit) else { return };
        let here = self.here();
        let go = self.session.shell.command_launched(ShellScreen::Shell(id), back, here, false, fit);
        self.apply_go(go, cx);
    }

    /// Відповідь `command` (PT-3.19, PT-3.26). `line` — рядок з Prompt: на
    /// відмові він вертається в Prompt.
    fn shell_commanded(&mut self, id: u64, line: Option<String>, outcome: CommandOutcome, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        match outcome {
            CommandOutcome::Started(_) => return,
            // Bash рядок прийняв, але нічого не виконав: Shell вільний, Prompt
            // уже порожній — на нове місце (PT-3.26). Межі — від рядка
            // запрошення до нового: є щось, крім рядків самої команди, — це
            // повідомлення bash, і воно тримається в паузі, як кінець команди
            // (ST-5.1).
            CommandOutcome::NotRun { prompt, from, to } => {
                let lines = shell.cmd.split('\n').count() as u64;
                shell.state = ShellState::Free;
                shell.cmd.clear();
                shell.script = None;
                shell.launched = false;
                shell.place = prompt.place;
                shell.cwd = prompt.cwd;
                let end = End { show: to > from + lines, quiet: false };
                // Відповідь дійшла за кадром із новим запрошенням (NF-3.4):
                // рядки рахує полотно (NF-5.2).
                let fit = shell.fit();
                self.shell_finished(id, end, fit, cx);
                self.settle_prompt(cx);
                self.drain_shell_typeahead(id, cx);
            }
            // Відмова: Shell такий, яким був, рядок — назад у Prompt.
            CommandOutcome::Refused(refused) => {
                // Команда людини йде — Shell і далі зайнятий нею; інакше
                // вільний, як був до Enter.
                shell.state = if refused == Refused::Busy { ShellState::Busy } else { ShellState::Free };
                shell.cmd.clear();
                shell.script = None;
                shell.launched = false;
                // Рядок не пішов: показ, поставлений на Enter, знімається.
                let go = self.session.shell.command_finished(ShellScreen::Shell(id), End::default(), Fit::default());
                self.apply_go(go, cx);
                if let Some(line) = line
                    && self.prompt.line().value().is_empty()
                {
                    self.prompt.line_mut().set_value(line);
                }
                self.modals.error(refusal_text(&refused, true));
                self.settle_prompt(cx);
            }
        }
        cx.notify();
    }

    /// Enter у Prompt над Shell (SL-5.4): повноту рядка каже bash; повний —
    /// команда мостом, неповний — перевід рядка в Prompt.
    pub(crate) fn shell_enter(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get(id) else { return };
        if !shell.free() {
            return;
        }
        let line = self.prompt.line().value().to_string();
        if line.trim().is_empty() {
            return;
        }
        let handle = shell.handle().clone();
        let parse = handle.parse(&line);
        let link = self.link_target();
        // Звідки людина запускала — у мить Enter (ST-6.6).
        let back = self.here();
        cx.spawn(async move |this, cx| {
            let parsed = parse.await;
            this.update(cx, |this, cx| {
                if !this.still(&link) {
                    return;
                }
                // Міст відмовив: рядок не виконується й лишається в Prompt з
                // причиною (PT-3.19); неповний рядок командою не йде.
                let complete = match parsed {
                    Ok(complete) => complete,
                    Err(refused) => {
                        this.modals.error(refusal_text(&refused, false));
                        cx.notify();
                        return;
                    }
                };
                if !complete {
                    // Неповний рядок лишається в Prompt з переводом рядка (SL-5.4).
                    let at = this.prompt.line().cursor();
                    this.prompt.line_mut().set_value_at(format!("{line}\n"), at + 1);
                    cx.notify();
                    return;
                }
                let Some(shell) = this.session.shell.shells.get_mut(id) else { return };
                shell.set_running(line.clone());
                shell.launch_line();
                let send = shell.handle().command(&line, false);
                // Як Enter над Parent shell: позиція історії — в кінець,
                // інакше нова історія з Opsbox застане її посередині, і Alt+P
                // дасть не останню команду.
                this.prompt.take_command();
                cx.spawn(async move |this, cx| {
                    let outcome = send.await;
                    this.update(cx, |this, cx| this.shell_gated(id, ShellStep::Commanded(Some(line), outcome), cx)).ok();
                })
                .detach();
                this.shell_launched(id, back, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Tab у Prompt над Shell (SL-5.5): доповнення мостом; кинута задача
    /// скасовує запит.
    pub(crate) fn shell_complete(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get(id) else { return };
        let dir = shell.cwd().to_path_buf();
        let handle = shell.handle().clone();
        let line = self.prompt.line().value().to_string();
        let cursor = self.prompt.line().cursor();
        let asked = line.clone();
        let task = self.call_owned_in(self.link_target(), crate::call::Call::action(), move |_session| async move { handle.complete(&asked, cursor, &dir).await }, move |this, found, window, cx| {
            let completion = match found {
                Ok(completion) => completion,
                // Shell зайнятий — доповнення нема; міст не відповідає —
                // причина, а не порожній список (PT-3.19).
                Err(Refused::Busy) => return,
                Err(refused) => {
                    this.modals.error(refusal_text(&refused, false));
                    cx.notify();
                    return;
                }
            };
            if this.prompt.line().value() == line && this.prompt.line().cursor() == cursor {
                this.complete_with(line, cursor, completion, window, cx);
            }
        }, window, cx);
        self.prompt.set_completion_task(task);
    }

    /// Ctrl+D на порожньому Prompt (SL-5.9): закрити бекенд, що тримає
    /// Prompt. Shell виходить сам (`\x04` у pty), Parent закриває Runs.
    pub(crate) fn prompt_eof(&mut self, cx: &mut Context<Self>) {
        match self.session.shell.holder() {
            Some(crate::shelllayer::Backend::Shell(id)) => {
                if let Some(shell) = self.session.shell.shells.get(id) {
                    let eof = shell.handle().eof();
                    cx.spawn(async move |_, _| eof.await).detach();
                }
            }
            Some(crate::shelllayer::Backend::Parent) => self.close_runs_screen(cx),
            None => {}
        }
    }

    /// F12 (`FreshPrompt`, SL-12.2): новий Shell у current dir.
    pub(crate) fn fresh_prompt(&mut self, _: &FreshPrompt, window: &mut Window, cx: &mut Context<Self>) {
        // Зі strip з командою людина лишається в Code layer, strip — у спокої,
        // а новий Shell захоплює Prompt (ST-4.5, ST-12.18).
        if matches!(self.session.shell.strip_state(), crate::shelllayer::StripState::Command(_)) {
            self.leave_terminal(window, cx);
            self.open_shell_showing(true, false, cx);
            return;
        }
        self.open_shell(cx);
    }

    /// Shift+F12 (`SuperFreshPrompt`, SL-12.1): відкрити Runs і дати Prompt
    /// Parent shell.
    pub(crate) fn super_fresh_prompt(&mut self, _: &SuperFreshPrompt, _w: &mut Window, cx: &mut Context<Self>) {
        self.session.shell.open_runs();
        self.session.shell.fresh(crate::shelllayer::Backend::Parent);
        self.show_shell_screen(ShellScreen::Runs);
        self.settle_prompt(cx);
        cx.notify();
    }

    /// Закрити Shell (SH-11.1, SL-12.5) — Ctrl+Shift+W і Delete у списку
    /// екранів: вільний — одразу; зайнятий — питання про програму, що
    /// працює, з Close / Cancel, як `close_runs_screen`.
    pub(crate) fn close_shell(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get(id) else { return };
        if !shell.busy() {
            let close = shell.handle().close(false);
            cx.spawn(async move |_, _| close.await).detach();
            return;
        }
        let text = format!("The shell is running a command:\n  {}", mc_text::truncate_right(&shell.label(&self.host_facts()), 70));
        self.modals.show(crate::query::QueryDialog::new("Close", text, &["&Close", "C&ancel"], 1, false, move |this, answer, _, cx| {
            if answer == Some(0)
                && let Some(shell) = this.session.shell.shells.get(id)
            {
                let close = shell.handle().close(true);
                cx.spawn(async move |_, _| close.await).detach();
            }
        }).boxed());
        cx.notify();
    }

    /// Закрити Runs (SL-10.2): якщо є Run'и, що працюють, — питання з
    /// переліком і кнопками Close / Cancel, як «Still running».
    pub(crate) fn close_runs_screen(&mut self, cx: &mut Context<Self>) {
        let running: Vec<String> = self
            .session
            .shell
            .runs
            .list
            .iter()
            .filter(|r| r.running())
            .map(|r| mc_text::truncate_right(&r.label(&self.host_facts()), 70))
            .collect();
        if running.is_empty() {
            self.do_close_runs(cx);
            return;
        }
        let mut text = String::from("Still running in this window:");
        for line in running {
            text.push_str("\n  ");
            text.push_str(&line);
        }
        self.modals.show(crate::query::QueryDialog::new("Close Runs", text, &["&Close", "C&ancel"], 1, false, move |this, answer, _, cx| {
            if answer == Some(0) {
                this.do_close_runs(cx);
            }
        }).boxed());
        cx.notify();
    }

    /// Закрити Runs насправді: Run'ам, що працюють, — SIGHUP; журнал зникає.
    fn do_close_runs(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.quiet()
            && let Some(runner) = session.runner()
        {
            let close = runner.close_runs();
            cx.spawn(async move |_, _| close.await).detach();
        }
        self.forget_runs(&self.session.shell.runs.list.iter().map(|r| r.id()).collect::<Vec<_>>(), cx);
        self.session.shell.close_runs();
        self.leave_shell_screen_pub(cx);
        self.settle_prompt(cx);
        self.exit_if_empty(cx);
        cx.notify();
    }

    /// Вихід, коли не лишилось ні Shell'ів, ні Runs (SL-13.1): як F10.
    fn exit_if_empty(&mut self, cx: &mut Context<Self>) {
        if self.session.shell.shells.any() || self.session.shell.runs_open() {
            return;
        }
        let Some(window) = self.window_handle else { return };
        cx.spawn(async move |this, cx| {
            cx.update_window(window, |_, window, cx| {
                this.update(cx, |this, cx| this.quit_cmd(false, window, cx)).ok();
            })
            .ok();
        })
        .detach();
    }
}

impl McShell {
    /// Колесо на screen Shell: звіт програмі (альтернативний екран), інакше
    /// прокрутка буфера, як на Run screen.
    pub(crate) fn shell_wheel(&mut self, id: u64, at: (usize, usize), delta: gpui::ScrollDelta, up: bool, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get(id) else { return };
        let modes = shell.canvas().modes;
        let bytes = if let Some(bytes) = shell.canvas().mouse_report(at, if up { 64 } else { 65 }, true, false) {
            bytes
        } else if modes.contains(mc_termview::canvas::Modes::ALT_SCREEN) && modes.contains(mc_termview::canvas::Modes::ALTERNATE_SCROLL) {
            let arrow: &[u8] = if modes.contains(mc_termview::canvas::Modes::APP_CURSOR) {
                if up { b"\x1bOA" } else { b"\x1bOB" }
            } else if up {
                b"\x1b[A"
            } else {
                b"\x1b[B"
            };
            arrow.repeat(3)
        } else if !modes.contains(mc_termview::canvas::Modes::ALT_SCREEN) {
            self.shell_scroll_wheel(id, delta, cx);
            return;
        } else {
            return;
        };
        let handle = shell.handle().clone();
        cx.spawn(async move |_, _| handle.input(&bytes).await).detach();
    }

    /// Точка документа під мишею з урахуванням прокрутки.
    fn shell_doc_point(&self, id: u64, at: (usize, usize)) -> Option<mc_termview::canvas::DocPoint> {
        let shell = self.session.shell.shells.get(id)?;
        match shell.scroll().filter(|scroll| scroll.ready) {
            Some(scroll) => self.scroll_point(scroll, self.session.shell.shells.size.0 as usize, at),
            None => shell.canvas().point_at(at),
        }
    }

    /// Клітинка екрана під мишею.
    fn shell_cell(&self, position: gpui::Point<gpui::Pixels>) -> (usize, usize) {
        let (lh, cw) = (f32::from(self.metrics.line_height), f32::from(self.metrics.cell_width));
        ((f32::from(position.y).max(0.) / lh) as usize, (f32::from(position.x).max(0.) / cw) as usize)
    }

    /// Миша на screen Shell (SL-5): звіт програмі, якщо вона просила (без
    /// Shift), інакше виділення, як на Run screen.
    pub(crate) fn shell_mouse(&mut self, id: u64, position: gpui::Point<gpui::Pixels>, pressed: bool, shift: bool, cx: &mut Context<Self>) {
        let at = self.shell_cell(position);
        let point = self.shell_doc_point(id, at);
        let Some(shell) = self.session.shell.shells.get_mut(id) else { return };
        if !shift
            && shell.scroll().is_none()
            && let Some(bytes) = shell.canvas().mouse_report(at, 0, pressed, false)
        {
            let handle = shell.handle().clone();
            cx.spawn(async move |_, _| handle.input(&bytes).await).detach();
            return;
        }
        if pressed {
            shell.set_selection(point.map(|p| (p, p)));
        } else if shell.selection().is_some_and(|(a, b)| a != b) {
            self.shell_copy(id, true, cx);
        } else {
            shell.set_selection(None);
        }
        cx.notify();
    }

    /// Протягування: виділення до точки під мишею.
    pub(crate) fn shell_drag(&mut self, id: u64, position: gpui::Point<gpui::Pixels>, _height: gpui::Pixels, shift: bool, cx: &mut Context<Self>) {
        let at = self.shell_cell(position);
        let live = self.session.shell.shells.get(id).is_some_and(|s| s.scroll().is_none());
        if !shift
            && live
            && let Some(shell) = self.session.shell.shells.get(id)
            && let Some(bytes) = shell.canvas().mouse_report(at, 0, true, true)
        {
            let handle = shell.handle().clone();
            cx.spawn(async move |_, _| handle.input(&bytes).await).detach();
            return;
        }
        let point = self.shell_doc_point(id, at);
        if let Some(shell) = self.session.shell.shells.get_mut(id)
            && let (Some((start, _)), Some(point)) = (shell.selection(), point)
        {
            shell.set_selection(Some((start, point)));
            cx.notify();
        }
    }

    /// Виділене на screen Shell — у буфер обміну; рядки з полотна, решта — з
    /// `Shell.lines`.
    pub(crate) fn shell_copy(&mut self, id: u64, primary: bool, cx: &mut Context<Self>) {
        let Some(shell) = self.session.shell.shells.get(id) else { return };
        let Some((a, b)) = shell.selection() else { return };
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let mut known = shell.canvas().line_texts();
        let missing = (start.line..=end.line).any(|line| !known.contains_key(&line));
        let handle = shell.handle().clone();
        cx.spawn(async move |_, cx| {
            if missing
                && let Ok((lines, _)) = handle.lines(start.line as u32, (end.line - start.line + 1) as u32).await
            {
                for (index, line) in lines.iter().enumerate() {
                    known.entry(start.line + index).or_insert_with(|| mc_text::sgr::strip(line));
                }
            }
            let mut out = Vec::new();
            for line in start.line..=end.line {
                let text = known.get(&line).cloned().unwrap_or_default();
                let chars: Vec<char> = text.chars().collect();
                let from = if line == start.line { start.ch.min(chars.len()) } else { 0 };
                let to = if line == end.line { (end.ch + 1).min(chars.len()) } else { chars.len() };
                let piece: String = chars[from..to.max(from)].iter().collect();
                out.push(piece.trim_end().to_string());
            }
            let text = out.join("\n");
            if !text.is_empty() {
                cx.update(|cx| {
                    if primary {
                        cx.write_to_primary(gpui::ClipboardItem::new_string(text));
                    } else {
                        mc_clipboard::write_text(text, cx);
                    }
                });
            }
        })
        .detach();
    }
}

/// Причина відмови мосту людині (PT-3.19). `command` — відмова самої
/// команди (рядок повернуто в Prompt).
fn refusal_text(refused: &Refused, command: bool) -> String {
    match refused {
        Refused::Busy => "The shell is already running a command".to_string(),
        Refused::Lost(_) if command => "The command did not reach the shell".to_string(),
        Refused::Gone | Refused::NoAnswer | Refused::Unknown | Refused::NoDir | Refused::Lost(_) => "The shell does not answer; F12 opens a fresh one".to_string(),
    }
}

/// Клавіші з кінця журналу, чиї байти разом — рівно `tail` (SL-5.8a).
fn tail_keys(sent: &[(gpui::Keystroke, Vec<u8>)], tail: &[u8]) -> Option<Vec<gpui::Keystroke>> {
    let mut len = 0;
    for start in (0..sent.len()).rev() {
        len += sent[start].1.len();
        if len == tail.len() {
            let joined: Vec<u8> = sent[start..].iter().flat_map(|(_, bytes)| bytes.iter().copied()).collect();
            return (joined == tail).then(|| sent[start..].iter().map(|(key, _)| key.clone()).collect());
        }
        if len > tail.len() {
            return None;
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    /// SL-5.8a: хвіст журналу, що дає рівно набране після кінця, — клавіші;
    /// інакше нічого.
    #[test]
    fn клавіші_набраного_після_кінця() {
        let key = |text: &str| gpui::Keystroke::parse(text).unwrap();
        let sent = vec![(key("a"), b"a".to_vec()), (key("b"), b"b".to_vec()), (key("enter"), b"\r".to_vec())];
        let keys = tail_keys(&sent, b"b\r").unwrap();
        assert_eq!(keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["b", "enter"]);
        assert_eq!(tail_keys(&sent, b"x\r"), None, "байти не ті");
        assert_eq!(tail_keys(&sent, b"zab\r"), None, "довше за журнал");
    }

    use super::*;
    use mc_session::frame::{Frame, FrameCursor, FrameLine};

    /// Полотно з рядків `(логічний рядок, знак початку, текст)` згори вниз і
    /// курсором на рядку `cursor`; `alt` — альтернативний екран.
    pub(crate) fn canvas(rows: &[(u32, u32, &str)], cursor: u16, alt: bool) -> Canvas {
        let lines = rows
            .iter()
            .enumerate()
            .map(|(row, (line, offset, text))| FrameLine { row: row as u16, wrap: false, text: text.to_string(), runs: vec![text.chars().count() as u32], line: *line, offset: *offset })
            .collect();
        let modes = if alt { mc_termview::canvas::Modes::ALT_SCREEN.0 } else { 0 };
        let frame = Frame { cols: 20, rows: rows.len() as u16, full: true, lines, cursor: FrameCursor { row: cursor, col: 0, shape: 0, visible: true, blink: false }, modes, ..Frame::default() };
        let mut canvas = Canvas::default();
        canvas.apply(&frame);
        canvas
    }

    /// ST-10.2, рядки команди Shell: від рядка `B` запрошення до курсора;
    /// багаторядкове запрошення дає лише рядок `B`; довгий рядок команди,
    /// перенесений на два рядки екрана, — від першого з них; після нового
    /// запрошення — до його рядка.
    #[test]
    fn рядки_команди_shell() {
        // Запрошення на два рядки (5 — `user@host ~`, 6 — `$ ls` з міткою
        // `B`), вивід — рядок 7, курсор — на рядку 8.
        let screen = canvas(&[(4, 0, "old"), (5, 0, "user@host ~"), (6, 0, "$ ls"), (7, 0, "a  b  c"), (8, 0, "")], 4, false);
        assert_eq!(command_rows(&screen, Some(6), 4), CommandRows { rows: 2..5, escaped: false });
        // Нове запрошення (рядки 8 і 9, мітка `B` на 9-му): рядки паузи
        // кінчаються ним.
        let done = canvas(&[(5, 0, "user@host ~"), (6, 0, "$ ls"), (7, 0, "a  b  c"), (8, 0, "user@host ~"), (9, 0, "$ ")], 4, false);
        assert_eq!(command_rows(&done, Some(6), 4).rows, 1..5);
        // Рядок команди, перенесений на два рядки екрана.
        let wrapped = canvas(&[(6, 0, "$ echo aaaaaaaaaaaaa"), (6, 20, "aaaa"), (7, 0, "aaaaaaaaaaaaaaaaaaaa"), (8, 0, "")], 3, false);
        assert_eq!(command_rows(&wrapped, Some(6), 3).rows, 0..4);
    }

    /// ST-3.6 через рядки команди: курсор піднявся над рядком команди чи сам
    /// рядок стерто (`clear`) — програма вийшла за strip, рядки — увесь екран
    /// до курсора.
    #[test]
    fn рядки_команди_за_межами() {
        let screen = canvas(&[(5, 0, "x"), (6, 0, "$ top"), (7, 0, "y")], 0, false);
        assert_eq!(command_rows(&screen, Some(6), 0), CommandRows { rows: 0..1, escaped: true });
        let cleared = canvas(&[(9, 0, "12:00:01"), (10, 0, "")], 1, false);
        assert_eq!(command_rows(&cleared, Some(6), 1), CommandRows { rows: 0..2, escaped: true });
    }

    /// ST-10.1, «після обриву»: зайнятий Shell зі знімка рахує рядки команди
    /// від `started.line`, без рядка команди (ST-3.4).
    #[test]
    fn після_обриву_від_started_line() {
        let screen = canvas(&[(5, 0, "user@host ~"), (6, 0, "$ sleep 10; ls"), (7, 0, ""), (8, 0, "")], 2, false);
        // Рядок запрошення вікно не знає: від рядка початку виводу (7).
        assert_eq!(command_rows(&screen, Some(7), 2), CommandRows { rows: 2..3, escaped: false });
        let screen = canvas(&[(6, 0, "$ sleep 10; ls"), (7, 0, "a"), (8, 0, "b"), (9, 0, "")], 3, false);
        assert_eq!(command_rows(&screen, Some(7), 3).rows, 1..4);
    }

    /// PT-3.20, PT-10.2: поки прихований `cd` у дорозі, запрошення панелі не
    /// веде; другий перехід поспіль іде слідом, повтор того самого — ні;
    /// невдалий `cd` не повторюється, доки панель не перейде деінде.
    #[test]
    fn приховані_cd() {
        let (home, a, b) = (PathBuf::from("/h"), PathBuf::from("/a"), PathBuf::from("/b"));
        let mut hides = HideTrack::default();
        assert!(hides.want(&a, &home));
        assert!(!hides.want(&a, &home), "той самий каталог уже в дорозі");
        assert!(hides.want(&b, &home), "другий перехід поспіль");
        assert!(!hides.moved(&home, &a), "запрошення під час прихованого cd панелі не веде");
        assert!(!hides.done(a.clone(), Some(true)));
        assert!(hides.done(b.clone(), Some(true)));
        assert!(hides.moved(&b, &a), "каталог, змінений повз функцію, веде панель");
        assert!(!hides.moved(&b, &b));
        // Невдалий: не по колу, але після переходу деінде — знову.
        assert!(hides.want(&a, &b));
        assert!(hides.done(a.clone(), Some(false)));
        assert!(!hides.want(&a, &b), "невдалий cd повторюється");
        assert!(hides.want(&home, &b));
        assert!(hides.done(home.clone(), Some(true)));
        assert!(hides.want(&a, &home), "після переходу деінде — знову");
    }
}

