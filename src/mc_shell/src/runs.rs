//! Runs у Pult (SPEC §37.3, §37.7, §37.9, §37.10, §37.12): кожна команда —
//! окремий Run у Runner сесії. Тут — факти Run, які Pult отримує подіями
//! (`Facts`, shell-layer-strip ST-6.2), Run screen і полотно від старту
//! (ST-4.8), питання програми на місці Prompt. Як команду видно — у strip,
//! на весь екран чи в паузі, — вирішує Shell layer (ST-3.2).

use std::path::PathBuf;

use futures::StreamExt as _;
use mc_session::run::{Finished, Origin, RunEvent, RunInfo, RunMirror, RunState, RunnerEvent};
use mc_termview::canvas::Canvas;

use crate::shelllayer::{Back, End, Fit};
use crate::shells::CommandRows;

use super::*;

/// Згортання запису Main log (SH-9.5): довший — 2 рядки згори, 3 знизу.
/// Межа — 6, а не 5: згорнуті 6 рядків займали б ті самі 6 рядків, а рядок
/// «… 1 lines» ховав би один рядок виводу.
pub(crate) const FOLD: u32 = 6;
const HEAD: u32 = 2;
const TAIL: u32 = 3;

/// Фаза Run з подій Opsbox.
#[derive(Clone, Debug)]
enum Phase {
    Running,
    /// Програма питає (SH-8.8); `dismissed` — людина відклала питання (Esc).
    Asking { question: String, secret: bool, dismissed: bool },
    /// Читає stdin без питання.
    Reading,
    Finished(Finished),
}

/// Факти Run (ST-6.2): стан із подій, ознака «людина відклала питання»,
/// повний екран і позначки screen (ST-6.4). Поля закриті: міняють їх лише
/// переходи — ті самі події з тими самими правилами (RM-1.5). Як Run видно,
/// тут не живе: це показ команди Shell layer.
#[derive(Clone, Debug)]
pub(crate) struct Facts {
    phase: Phase,
    /// Тихо у фоні (`Launch.quiet`, CM-5.5, ST-6.5): Run screen і показу,
    /// поки Run працює, нема.
    quiet: bool,
    /// Тихий Run, чиє питання людина відклала Esc: питання чекає на Run
    /// screen свого Run (SH-8.8), і screen є до кінця (ST-4.8).
    revealed: bool,
    /// Програма взяла альтернативний екран (подія `screen`).
    alt: bool,
    /// Дзвінок і вивід, коли terminal не показано ні в strip, ні на весь
    /// екран (SH-11.2, ST-6.4).
    bell: bool,
    unseen: bool,
}

impl Facts {
    pub(crate) fn new(quiet: bool) -> Self {
        Self { phase: Phase::Running, quiet, revealed: false, alt: false, bell: false, unseen: false }
    }

    /// Run, якого вікно ще не знало (обрив, підхоплення, SH-14.6): стан — з
    /// опису Opsbox цілком, питання уточнить знімок. Кінець такого Run вікно
    /// не обробляє: запис лягає в Runs, показу нема (ST-4.7, ST-5.7).
    pub(crate) fn adopted(info: &RunInfo) -> Self {
        let mut facts = Self::new(false);
        if info.state == RunState::Finished {
            facts.phase = Phase::Finished(Finished { exit: mc_session::run::Exit::Code(info.exit), ended_at: info.ended_at, lines: info.lines, leftovers: Vec::new(), seq: 0 });
            facts.unseen = true;
        }
        // Run screen, що працює, — `•` лише за позначкою Opsbox «змінене без
        // вікна» (S-2.4, S-5.2 п. 3), а не за першим повним кадром.
        if info.changed {
            facts.unseen = true;
        }
        facts
    }

    pub(crate) fn running(&self) -> bool {
        !matches!(self.phase, Phase::Finished(_))
    }

    pub(crate) fn finished(&self) -> Option<&Finished> {
        match &self.phase {
            Phase::Finished(finished) => Some(finished),
            _ => None,
        }
    }

    /// Стан протоколу — для підписів і Runs.
    pub(crate) fn state(&self) -> RunState {
        match &self.phase {
            Phase::Running => RunState::Running,
            Phase::Asking { .. } => RunState::Waiting,
            Phase::Reading => RunState::Reading,
            Phase::Finished(_) => RunState::Finished,
        }
    }

    pub(crate) fn quiet(&self) -> bool {
        self.quiet
    }

    pub(crate) fn alt(&self) -> bool {
        self.alt
    }

    /// Run screen є (ST-4.8): поки Run працює, крім тихого; тихий — коли
    /// людина відклала його питання. Run screen у паузі тримає Shell layer.
    pub(crate) fn screen(&self) -> bool {
        self.running() && (!self.quiet || self.revealed)
    }

    /// Питання, що чекає відповіді й не відкладене: його можна ставити на
    /// місце Prompt (SH-8.8).
    pub(crate) fn open_question(&self) -> Option<(&str, bool)> {
        match &self.phase {
            Phase::Asking { question, secret, dismissed: false } => Some((question, *secret)),
            _ => None,
        }
    }

    /// Питання, що чекає відповіді, і відкладене теж: його текст стоїть у
    /// рядку-повідомленні strip (ST-3.3).
    pub(crate) fn asking(&self) -> Option<&str> {
        match &self.phase {
            Phase::Asking { question, .. } => Some(question),
            _ => None,
        }
    }

    pub(crate) fn bell(&self) -> bool {
        self.bell
    }

    pub(crate) fn unseen(&self) -> bool {
        self.unseen
    }

    /// Програма взяла чи відпустила альтернативний екран (подія `screen`).
    pub(crate) fn screen_taken(&mut self, alt: bool) {
        if self.running() {
            self.alt = alt;
        }
    }

    /// Програма чекає вводу. Той самий стан удруге (знімок після обриву) —
    /// нічого: відкладене питання лишається відкладеним; нове — знову на
    /// місце Prompt. Скінчений Run не питає.
    pub(crate) fn waiting(&mut self, question: String, has_question: bool, secret: bool) {
        if !self.running() {
            return;
        }
        self.phase = match &self.phase {
            Phase::Asking { question: known, dismissed, .. } if has_question && *known == question => Phase::Asking { question, secret, dismissed: *dismissed },
            _ if has_question => Phase::Asking { question, secret, dismissed: false },
            _ => Phase::Reading,
        };
    }

    /// Програма прочитала ввід (Pult — щойно людина натиснула Enter, Opsbox
    /// — коли програма прочитала; удруге нічого). Людину відповідь нікуди не
    /// веде (ST-4.9, ST-12.15).
    pub(crate) fn answered(&mut self) {
        if matches!(self.phase, Phase::Asking { .. } | Phase::Reading) {
            self.phase = Phase::Running;
        }
    }

    /// `Started` відомого Run — знімок нового з'єднання (TS-13.3, PT-4.9,
    /// RH-1.6): питання старого з'єднання знято; живе прийде наново
    /// наступною подією знімка.
    pub(crate) fn started(&mut self) {
        self.answered();
    }

    /// Esc на питанні: питання чекає на Run screen свого Run (SH-8.8); у
    /// тихого Run screen з'являється саме тепер.
    pub(crate) fn dismiss(&mut self) {
        let Phase::Asking { dismissed, .. } = &mut self.phase else { return };
        *dismissed = true;
        self.revealed = true;
    }

    /// Run скінчився. Кінець удруге (знімок після обриву) — нічого (`false`).
    /// Дзвінок належав Run screen, якого вже нема (codeReview261009 #27).
    pub(crate) fn finish(&mut self, finished: Finished) -> bool {
        if !self.running() {
            return false;
        }
        self.phase = Phase::Finished(finished);
        self.bell = false;
        true
    }

    /// Вивід чи дзвінок, коли terminal не показано.
    pub(crate) fn output_unseen(&mut self, bell: bool) {
        self.unseen = true;
        self.bell |= bell;
    }

    /// Terminal показано — у strip чи на весь екран.
    pub(crate) fn seen(&mut self) {
        self.bell = false;
        self.unseen = false;
    }
}

/// Кінець Run словами: код — «`label` N», загиблий Run — причина (CE-4.1).
pub(crate) fn exit_text(exit: &mc_session::run::Exit, label: &str) -> String {
    match exit {
        mc_session::run::Exit::Code(code) => format!("{label} {code}"),
        mc_session::run::Exit::Lost(reason) => reason.clone(),
    }
}

/// Що показувати на кінці Run (ST-5.1, SH-8.3): код не 0 — показати; вивід
/// є — показати. Вивід — і рядки файла журналу, і рядки terminal під рядком
/// команди (`fit`): Run-виняток і Run з правилом «кадр» журналу не пишуть,
/// а вивід мають (R-44). Тихий — лише код не 0, хоч би Runs був закритий:
/// тоді поруч із паузою стоїть ще й повідомлення з кодом (ST-5.6, CM-5.5,
/// SL-10.3).
pub(crate) fn run_end(finished: &Finished, fit: Fit, quiet: bool) -> End {
    let output = finished.lines > 0 || fit.rows > 1;
    let show = if quiet { finished.exit.failed() } else { finished.exit.failed() || output };
    End { show, quiet }
}

/// Що Run каже показу команди (ST-3.4, ST-3.6): рядки terminal від рядка
/// команди. Кінець доходить за кадром із останнім виводом (NF-3), тож
/// рядки рахує полотно й на кінці (NF-5.3).
pub(crate) fn run_fit(rows: &CommandRows, alt: bool) -> Fit {
    Fit { rows: rows.rows.len().max(1), alt, escaped: rows.escaped }
}

/// Рядки команди Run на полотні (ST-3.4): рядки terminal від верхнього —
/// рядка команди, який Opsbox пише в terminal першим (B-167), — до рядка
/// курсора. Рядок курсора, порожній і з курсором на початку, у скінченого
/// Run не рахується. Програма вийшла за strip (ST-3.6), коли перший рядок,
/// який terminal показав (`top`, рядок команди), зник з екрана (`clear`, ED 2,
/// ED 3, прокрутка),
/// чи курсор став вище за найнижчий рядок виводу, що вже був (`reach`).
/// Рядки — логічні рядки документа, тож перенос рядків при зміні ширини
/// вікна критерію не міняє.
pub(crate) fn run_rows(canvas: &Canvas, finished: bool, top: Option<usize>, reach: Option<usize>) -> CommandRows {
    if canvas.rows == 0 {
        return CommandRows { rows: 0..0, escaped: false };
    }
    let row = canvas.cursor.0.min(canvas.rows - 1);
    let at = canvas.point_at((row, 0));
    let blank = canvas.cursor.1 == 0 && at.is_some_and(|point| point.ch == 0 && canvas.line_texts().get(&point.line).is_none_or(|text| text.trim().is_empty()));
    let end = if finished && blank { row } else { row + 1 };
    let gone = top.is_some_and(|line| canvas.rows_of(line..line + 1).is_none());
    let above = matches!((reach, at), (Some(reach), Some(point)) if point.line < reach);
    CommandRows { rows: 0..end, escaped: gone || above }
}

/// Екран Shell layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellScreen {
    /// Екран Runs (колишній Main log, shell-layer SL-10).
    Runs,
    Run(u64),
    /// Screen Shell за номером (shell-layer SL-5).
    Shell(u64),
}

/// Run вікна: факти з подій (`Facts`) і те, що тримає GPUI. Поля приватні:
/// стан міняють лише переходи в цьому модулі.
pub(crate) struct RunView {
    id: u64,
    /// Ім'я команди для людини (`Launch::name`).
    name: Option<String>,
    /// Дзеркало Run у сесії: переживає з'єднання (EN-8).
    handle: RunMirror,
    cmd: String,
    dir: PathBuf,
    /// Рядок запрошення в мить Enter (Main log).
    prompt: String,
    pub(crate) origin: Origin,
    /// Run не з Prompt за переліком SL-10.3 (тихий, chat, клон, з копіями чи
    /// блоком, що лишився Run'ом при Prompt у Shell): ставиться на запуску,
    /// а не виводиться з походження (shown SH-3.2, R-124).
    pub(crate) detached: bool,
    facts: Facts,
    /// Файл виводу на хості.
    log: Option<PathBuf>,
    /// Рядків виводу всього; згорнутий запис — `head` і `tail`.
    lines: u32,
    head: Vec<Vec<u8>>,
    tail: Vec<Vec<u8>>,
    dropped: bool,
    keep_output: bool,
    canvas: Canvas,
    /// Полотно під'єднане до Opsbox. Скінчений Run тримає його, поки стоїть
    /// пауза: кадр з останнім виводом приходить за подією кінця (ST-5.4).
    attached: bool,
    /// Підхоплений Run: перший кадр — повний знімок, а не новий вивід, і
    /// позначки `•` не ставить (S-2.4).
    primed: bool,
    /// Вікно саме змінило розмір: перемальовування програми на SIGWINCH до
    /// цієї миті — не вивід без людини (S-2.4, SH-11.2, R-85).
    hushed: Option<std::time::Instant>,
    /// Логічний рядок, який terminal показав першим у рядку 0, і найнижчий
    /// логічний рядок з виводом (ST-3.6, `run_rows`).
    top: Option<usize>,
    reach: Option<usize>,
    /// Прокрутка Run screen назад (SH-10.6); `None` — живий екран.
    scroll: Option<crate::runscroll::RunScroll>,
    /// Виділення мишею — у точках документа (SH-10.7): не залежить ні від
    /// прокрутки, ні від нового виводу.
    selection: Option<crate::termselect::TermSelection>,
    /// Chat Claude Code (SH-14.4).
    chat: Option<crate::agents::ChatShell>,
    /// Що востаннє сказано програмі про фокус (CS-9.1); `None` — нічого.
    focus_sent: Option<bool>,
    /// Блок редактора команди меню, поки Run живе (TS-11): кінець Run
    /// переносить його в чергу готових.
    block: Option<crate::usermenu::PendingBlock>,
    /// Події, що чекають кадру з їхнім станом (NF-3).
    gate: crate::gate::Gate<RunEvent>,
    /// Viewer з виводом цього Run (SH-9.8, RH-1.3): тримач Run.
    viewer: Option<OutputView>,
    /// Run лежить у журналі Runs (RH-1.1): з Prompt — від старту, не з
    /// Prompt — скінчений при відкритому Runs, підхоплений скінчений —
    /// одразу; закриття Runs журнал спорожняє (SL-10.2).
    journal: bool,
    /// Запис Runs прочитано після кінця (RH-1.2).
    recorded: bool,
    /// Скільки невдач повернення копій уже показано (RH-1.6, EN-4.4): Opsbox
    /// шле список, що лише росте, і знімком — наново.
    failures_shown: usize,
    _events: Option<gpui::Task<()>>,
    _frames: Option<gpui::Task<()>>,
}

/// Viewer з виводом Run (SH-9.8, RH-1.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OutputView {
    /// Екран Viewer; `None` — ще відкривається.
    pub screen: Option<u64>,
    /// Закриття веде в Runs (F3 у Runs), інакше нікуди (F3 у повідомленні,
    /// SL-10.3).
    pub back: bool,
}

/// Хто тримає скінчений Run у вікні (RH-1.1, DR-457): журнал Runs,
/// повідомлення «exit code N», Viewer з його виводом, пауза. Ознаки не
/// зберігаються, а беруться щоразу в їхніх хазяїв (`McShell::run_hold`), тож
/// тримач, що зник будь-яким шляхом, перестає тримати сам.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunHold {
    pub runs: bool,
    pub notice: bool,
    pub viewer: bool,
    pub pause: bool,
}

impl RunHold {
    /// Run, що скінчився і якого не тримає ніхто, відпускається (RH-1.2);
    /// Run, що працює, — ніколи.
    pub(crate) fn frees(&self, running: bool) -> bool {
        !running && !(self.runs || self.notice || self.viewer || self.pause)
    }
}

/// Скільки після зміни розміру, яку зробило вікно, вивід Run чи Shell —
/// перемальовування на SIGWINCH, а не вивід без людини (S-2.4, R-85).
pub(crate) const REDRAW_HUSH: std::time::Duration = std::time::Duration::from_secs(1);

impl RunView {
    /// Наступний повний кадр — не вивід без людини (R-112).
    pub(crate) fn prime(&mut self) {
        self.primed = true;
    }

    /// Opsbox каже: змінено без вікна (S-2.4).
    pub(crate) fn changed_unseen(&mut self) {
        self.facts.output_unseen(false);
    }

    fn new(id: u64, handle: RunMirror, facts: Facts) -> Self {
        Self {
            id,
            name: None,
            handle,
            cmd: String::new(),
            dir: PathBuf::new(),
            prompt: String::new(),
            origin: Origin::Prompt,
            detached: false,
            facts,
            log: None,
            lines: 0,
            head: Vec::new(),
            tail: Vec::new(),
            dropped: false,
            keep_output: true,
            canvas: Canvas::default(),
            attached: false,
            primed: false,
            hushed: None,
            top: None,
            reach: None,
            scroll: None,
            selection: None,
            chat: None,
            focus_sent: None,
            block: None,
            gate: crate::gate::Gate::default(),
            viewer: None,
            journal: false,
            recorded: false,
            failures_shown: 0,
            _events: None,
            _frames: None,
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn handle(&self) -> &RunMirror {
        &self.handle
    }

    pub(crate) fn cmd(&self) -> &str {
        &self.cmd
    }

    pub(crate) fn prompt(&self) -> &str {
        &self.prompt
    }

    pub(crate) fn facts(&self) -> &Facts {
        &self.facts
    }

    pub(crate) fn running(&self) -> bool {
        self.facts.running()
    }

    pub(crate) fn state(&self) -> RunState {
        self.facts.state()
    }

    pub(crate) fn finished(&self) -> Option<&Finished> {
        self.facts.finished()
    }

    /// Run screen є, поки Run працює (ST-4.8); у паузі його тримає Shell
    /// layer (`ShellLayer::run_screen`).
    pub(crate) fn screen(&self) -> bool {
        self.facts.screen()
    }

    /// Terminal показано: дзвінок і непобачене — геть (ST-6.4).
    pub(crate) fn seen(&mut self) {
        self.facts.seen();
    }

    /// Рядки команди на полотні (ST-3.4), з рядком команди.
    pub(crate) fn command_rows(&self) -> CommandRows {
        run_rows(&self.canvas, !self.running(), self.top, self.reach)
    }

    /// Що terminal каже показу команди (ST-3.4, ST-3.6): рядок команди й
    /// рядки terminal.
    pub(crate) fn fit(&self) -> Fit {
        run_fit(&self.command_rows(), self.facts.alt())
    }

    /// Рядки команди на кінці, ще до того, як факти скажуть «скінчився»:
    /// порожній рядок курсора вже не рахується (ST-3.4).
    fn end_fit(&self) -> Fit {
        run_fit(&run_rows(&self.canvas, true, self.top, self.reach), self.facts.alt())
    }

    /// Кадр застосовано: перший показаний рядок і найнижчий рядок з виводом
    /// (ST-3.6).
    fn track_rows(&mut self) {
        if self.canvas.rows == 0 {
            return;
        }
        if self.top.is_none() {
            self.top = self.canvas.point_at((0, 0)).map(|point| point.line);
        }
        // Лише рядки не нижче курсора — ті, що лягають у рядки команди:
        // смуга прогресу внизу екрана (apt) під курсором показу не розтягує
        // (R-268).
        let cursor_line = self.canvas.point_at((self.canvas.cursor.0, 0)).map(|point| point.line);
        let lowest = self
            .canvas
            .line_texts()
            .into_iter()
            .filter(|(line, text)| !text.trim().is_empty() && cursor_line.is_none_or(|cursor| *line <= cursor))
            .map(|(line, _)| line)
            .max();
        if lowest.is_some() {
            self.reach = self.reach.max(lowest);
        }
    }

    pub(crate) fn log(&self) -> Option<&PathBuf> {
        self.log.as_ref()
    }

    /// Viewer з виводом цього Run (RH-1.3).
    pub(crate) fn viewer(&self) -> Option<OutputView> {
        self.viewer
    }

    pub(crate) fn set_viewer(&mut self, viewer: Option<OutputView>) {
        self.viewer = viewer;
    }

    /// Закриття Runs (SL-10.2): журнал спорожнюється.
    pub(crate) fn leave_journal(&mut self) {
        self.journal = false;
    }

    /// Нові невдачі повернення копій зі списку, що лише росте (RH-1.6):
    /// показані раніше — вдруге ні.
    fn fresh_failures(&mut self, failures: Vec<mc_session::run::CopyFailure>) -> Vec<mc_session::run::CopyFailure> {
        let fresh: Vec<_> = failures.into_iter().skip(self.failures_shown).collect();
        self.failures_shown += fresh.len();
        fresh
    }

    pub(crate) fn lines(&self) -> u32 {
        self.lines
    }

    pub(crate) fn head(&self) -> &[Vec<u8>] {
        &self.head
    }

    pub(crate) fn tail(&self) -> &[Vec<u8>] {
        &self.tail
    }

    /// Вивід є в Main log: не виняток і не «кадр».
    pub(crate) fn has_output(&self) -> bool {
        self.keep_output && !self.dropped
    }

    pub(crate) fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    pub(crate) fn scroll(&self) -> Option<&crate::runscroll::RunScroll> {
        self.scroll.as_ref()
    }

    pub(crate) fn scroll_mut(&mut self) -> &mut Option<crate::runscroll::RunScroll> {
        &mut self.scroll
    }

    /// Де малювати виділене.
    pub(crate) fn selection(&self) -> Option<mc_termview::canvas::Selection> {
        self.selection.as_ref().and_then(crate::termselect::TermSelection::span)
    }

    pub(crate) fn taken(&self) -> Option<&crate::termselect::TermSelection> {
        self.selection.as_ref()
    }

    pub(crate) fn taken_mut(&mut self) -> &mut Option<crate::termselect::TermSelection> {
        &mut self.selection
    }

    pub(crate) fn chat(&self) -> Option<&crate::agents::ChatShell> {
        self.chat.as_ref()
    }

    pub(crate) fn chat_mut(&mut self) -> Option<&mut crate::agents::ChatShell> {
        self.chat.as_mut()
    }

    /// Назва chat на екрані (CS-4.2): поки `claude` працює — заголовок його
    /// термінала, знак стану й назва (CS-3.9); без своєї назви в заголовку
    /// (`Claude Code`) чи після кінця Run — назва з діалогу chats.
    pub(crate) fn chat_title(&self) -> Option<String> {
        let chat = self.chat.as_ref()?;
        let title = self.canvas.title.trim();
        if !self.running() || title.is_empty() {
            return Some(chat.title.clone());
        }
        let (sign, name) = match title.split_once(' ') {
            Some((sign, name)) if !sign.chars().any(char::is_alphanumeric) => (Some(sign), name.trim()),
            _ => (None, title),
        };
        let name = if name.is_empty() || name == "Claude Code" { chat.title.as_str() } else { name };
        Some(match sign {
            Some(sign) => format!("{sign} {name}"),
            None => name.to_string(),
        })
    }

    /// Назва chat із проєктом — для списку екранів і заголовка (SH-11.2).
    pub(crate) fn chat_label(&self) -> Option<String> {
        Some(format!("{} [{}]", self.chat_title()?, self.chat.as_ref()?.project))
    }

    /// Рядок команди для списку екранів і заголовка (SH-11.2).
    pub(crate) fn label(&self, facts: &mc_panel::Host) -> String {
        format!("{} {}", self.shown_cmd().replace('\n', " ↵ "), facts.tilde(&self.dir.as_path().into()).display())
    }

    /// Команда так, як її знає людина: ім'я команди user menu замість
    /// службового рядка.
    pub(crate) fn shown_cmd(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.cmd)
    }
}

/// Runs вікна; Runner — у сесії (`mc_session::Session::runner`).
#[derive(Default)]
pub(crate) struct Runs {
    pub list: Vec<RunView>,
    pub _events: Option<gpui::Task<()>>,
    /// Розмір Run screen: колонки, рядки.
    pub size: (u16, u16),
}

impl Runs {
    pub(crate) fn get(&self, id: u64) -> Option<&RunView> {
        self.list.iter().find(|run| run.id == id)
    }

    pub(crate) fn get_mut(&mut self, id: u64) -> Option<&mut RunView> {
        self.list.iter_mut().find(|run| run.id == id)
    }
}

/// Що запустити (SH-4.1).
pub(crate) struct Launch {
    pub cmd: String,
    /// Ім'я команди для людини, коли `cmd` — службовий рядок (user menu:
    /// `/bin/sh '<скрипт>'`, SL-10.3).
    pub name: Option<String>,
    /// Кому сказати, чи Run стартував (відповідь `zmc-cmd` команди меню,
    /// CI-2.7, R-141): `Err` — текст помилки старту.
    pub started: Option<futures::channel::oneshot::Sender<Result<(), String>>>,
    pub dir: PathBuf,
    pub origin: Origin,
    /// Звідки людина запускала (ST-6.6) — у мить її дії; живе лише до
    /// старту: Shell layer ставить з нього показ команди (ST-4.1, ST-4.6).
    pub back: Back,
    pub chat: Option<crate::agents::ChatShell>,
    /// Скрипт команди (`mcext…`, `mcusr…`), що його виконує `/bin/sh`:
    /// окремо від копій файлів, бо він є завжди і службовій команді не
    /// заважає (R-21).
    pub script: Option<mc_session::CopyGuard>,
    /// Копії вікна, що переходять до Run (копія файла дії, програма команди
    /// меню, bigjob entities EN-4.4): запит пішов — вони Run, інакше їх
    /// відпускає запобіжник.
    pub copies: Vec<mc_session::CopyGuard>,
    /// Тихо у фоні (`mode = background`, CM-5.5): свого Run screen нема,
    /// вивід — лише при помилці.
    pub quiet: bool,
    /// Блок редактора команди меню (TS-11): між запитом і відповіддю — тут,
    /// далі — поле Run; запуск не вдався — блок кидається.
    pub block: Option<crate::usermenu::PendingBlock>,
}

impl McShell {
    /// Runner сесії (новий зв'язок, підхоплення): історія — з подій сесії.
    pub(crate) fn start_runner(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.quiet() else { return };
        let mut events = host.start_runner((self.conf.config().shell.log_size as u64) << 20);
        // Середовище хоста для `$X` — змінні Parent shell, однаково в Prompt
        // і в діалогах (SPEC §43.4); до відповіді — середовище Opsbox з
        // рукостискання. Сесія кешує його лише на успіх; Parent, що не
        // стартував, — причина один раз на сесію, тут, а повтор — мовчки,
        // коли `$X` знадобиться (PT-4.7).
        let environment = host.host_env();
        let link = self.link_target();
        cx.spawn(async move |this, cx| {
            match environment.await {
                Ok(()) => {}
                Err(mc_vfs::VfsError::NotStarted(reason)) => {
                    this.update(cx, |this, cx| {
                        if this.still(&link) {
                            this.modals.error(reason);
                            cx.notify();
                        }
                    })
                    .ok();
                }
                Err(err) => log::warn!("host environment: {err}"),
            }
        })
        .detach();
        self.session.shell.runs._events = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let alive = this.update(cx, |this, cx| match event {
                    RunnerEvent::History(lines) => {
                        this.prompt.set_history(lines);
                        cx.notify();
                    }
                    RunnerEvent::Forgotten(ids) => {
                        this.forget_runs(&ids, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// Opsbox забув ці скінчені Runs (бюджет SH-4.8, archReview261011 §9.8):
    /// вікно прибирає їх зі свого списку — їхніх логів більше нема. Закритий
    /// Run screen знімає показ (ST-3.2).
    pub(crate) fn forget_runs(&mut self, ids: &[u64], cx: &mut Context<Self>) {
        let gone: Vec<u64> = self.session.shell.runs.list.iter().filter(|run| !run.running() && ids.contains(&run.id())).map(RunView::id).collect();
        self.session.shell.runs.list.retain(|run| !gone.contains(&run.id()));
        for id in gone {
            self.session.shell.screen_closed(ShellScreen::Run(id));
        }
        cx.notify();
    }

    /// Opsbox перезапускався (bigjob screen-cache EK-5.7): Runs, що працювали,
    /// загинули разом із ним — скінчені, записи лишаються в Runs. Паузи й
    /// показу в них нема; хто був на Run screen, опиняється на панелях.
    pub(crate) fn runs_lost(&mut self, cx: &mut Context<Self>) {
        let ended_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let on_run = matches!(self.session.shell.shown(), Some(ShellScreen::Run(_)));
        let running: Vec<u64> = self.session.shell.runs.list.iter().filter(|run| run.running()).map(|run| run.id()).collect();
        for id in running {
            self.session.shell.screen_closed(ShellScreen::Run(id));
            let Some(run) = self.session.shell.runs.get_mut(id) else { continue };
            // Причина кінця — сам перезапуск, а не вигаданий код (CE-4.1, R-61).
            let exit = mc_session::run::Exit::Lost(mc_session::RESTARTED.to_string());
            run.facts.finish(mc_session::run::Finished { exit, ended_at, lines: 0, leftovers: Vec::new(), seq: 0 });
            self.run_ended(id, cx);
        }
        if on_run {
            self.session.shell.hide();
            self.activate_panels();
        }
        cx.notify();
    }

    /// Run підхопленої сесії (SH-14.6): запис Runs, а той, що працює, —
    /// Run screen; показу команди нема (ST-4.7). Факти — з опису цілком;
    /// питання й кінець уточнює знімок Opsbox (SPEC §40.1).
    pub(crate) fn adopt_run(&mut self, mirror: RunMirror, info: mc_session::run::RunInfo, events: futures::channel::mpsc::UnboundedReceiver<RunEvent>, cx: &mut Context<Self>) {
        let id = info.id;
        self.new_run(mirror, Facts::adopted(&info), events, cx, |run| {
            run.cmd = info.cmd.clone();
            run.dir = info.dir.clone();
            run.prompt = info.prompt.clone();
            run.origin = info.origin;
            // Підхоплений Run несе лише походження: тихий user menu від
            // нетихого тут не відрізнити, Enter на файлі й дія за типом — Run
            // бекенду Prompt (SL-8.3).
            run.detached = !matches!(info.origin, Origin::Prompt | Origin::EnterOnFile | Origin::FileAction);
            run.log = Some(info.log.clone());
            run.lines = info.lines;
            run.dropped = info.dropped;
            run.keep_output = info.keep_output;
            run.primed = true;
            run.chat = crate::agents::ChatShell::from_tag(&info.chat);
        });
        self.session.shell.runs.list.sort_by_key(|run| run.id);
        // Run, підхоплений з вікна іншого розміру, — під це вікно.
        self.resize_run(id);
        self.load_record(id, cx);
        if self.session.shell.runs.get(id).is_some_and(RunView::running) {
            self.attach_canvas(id, cx);
            if self.session.return_run == Some(id) {
                self.session.return_run = None;
                self.show_shell_screen(ShellScreen::Run(id));
            }
        }
        cx.notify();
    }

    /// Новий Run вікна: один конструктор для запущеного й підхопленого; канал
    /// подій слухається один раз — сесія переприв'язує його сама.
    fn new_run(&mut self, mirror: RunMirror, facts: Facts, events: futures::channel::mpsc::UnboundedReceiver<RunEvent>, cx: &mut Context<Self>, describe: impl FnOnce(&mut RunView)) {
        let id = mirror.id();
        let mut run = RunView::new(id, mirror, facts);
        describe(&mut run);
        // Журнал Runs: Run з Prompt — від старту, підхоплений скінчений —
        // одразу (RH-1.1, SH-14.6).
        run.journal = !run.detached || !run.running();
        self.session.shell.runs.list.push(run);
        self.listen_run(id, events, cx);
    }

    /// Команда з Prompt (SH-7.5): каталог — активної панелі; панель на VFS —
    /// відмова, як MC. Відданий рядок отримує кінець за відповіддю запуску
    /// (SPEC prompt-commitment PC-1.3): старт — виконано, будь-яка відмова,
    /// і та, що прийшла вже після Enter, — рядок назад у Prompt (R-29).
    pub(crate) fn run_prompt(&mut self, given: crate::prompt::Given, cx: &mut Context<Self>) {
        let back = self.here();
        let (started, answer) = futures::channel::oneshot::channel();
        if let Some(dir) = self.here_dir() {
            let cmd = given.line().to_string();
            self.launch(Launch { cmd, name: None, started: Some(started), dir, origin: Origin::Prompt, back, chat: None, script: None, copies: Vec::new(), quiet: false, block: None }, cx);
        }
        // Запуск, що не пішов, кинув `started` — та сама відмова.
        cx.spawn(async move |this, cx| {
            let ran = matches!(answer.await, Ok(Ok(())));
            this.update(cx, |this, cx| {
                if ran {
                    this.prompt.done(given);
                } else {
                    this.prompt.refused(given);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Де людина зараз — за layer (ST-6.6, PS-5.4): Code layer з його
    /// екраном чи screen Shell layer, на якому людина. Запуск бере його в
    /// мить дії людини, а Shell layer на старті звіряє з ним, чи людина досі
    /// там. Strip з командою — Code layer з позначкою цього strip: запуск
    /// звідси заміняє показ, а підготовлений деінде — ні (R-138).
    pub(crate) fn here(&self) -> Back {
        use crate::shelllayer::CodeAt;
        match self.session.shell.shown() {
            Some(screen) => Back::Shell(screen),
            None if let crate::shelllayer::StripState::Command(screen) = self.session.shell.strip_state() => Back::Code(CodeAt::Strip(screen)),
            None if self.panels_shown() => Back::Code(CodeAt::Panels),
            None => Back::Code(CodeAt::Screen(self.active_screen())),
        }
    }

    /// Команда в каталозі активної панелі.
    pub(crate) fn run_here(&mut self, cmd: String, origin: Origin, back: Back, cx: &mut Context<Self>) -> bool {
        let Some(dir) = self.here_dir() else {
            cx.notify();
            return false;
        };
        self.launch(Launch { cmd, name: None, started: None, dir, origin, back, chat: None, script: None, copies: Vec::new(), quiet: false, block: None }, cx)
    }

    /// Каталог активної панелі для команди; на VFS — відмова повідомленням.
    pub(crate) fn here_dir(&mut self) -> Option<PathBuf> {
        let dir = self.panel_local_dir();
        if dir.is_none() {
            self.modals.error("Cannot execute commands on non-local filesystems");
        }
        dir
    }

    /// Локальний каталог активної панелі; панель у VFS — `None`, без
    /// повідомлення: Shell, що відкривається, стартує тоді в домівці (R-54).
    pub(crate) fn panel_local_dir(&self) -> Option<PathBuf> {
        let list = self.list(self.active);
        list.cwd.command_dir().map(std::path::Path::to_path_buf)
    }

    /// Запустити Run (SH-4.1).
    pub(crate) fn launch(&mut self, mut launch: Launch, cx: &mut Context<Self>) -> bool {
        // Команда з-під Panels у бекенді Shell (SL-8.1, SL-8.2): Enter на
        // файлі, дія за типом і user menu йдуть службовою командою в живий
        // Shell, якщо він тримає Prompt. З копіями файлів чи блоком редактора
        // — лишаються Run (копії й блок тримає Run, §26.1); скрипт команди —
        // не копія: його тримає Shell, поки команда не скінчиться. Prompt
        // ніхто не тримає — Run Parent shell (SL-8.1).
        if matches!(launch.origin, Origin::EnterOnFile | Origin::FileAction | Origin::UserMenu)
            && !launch.quiet
            && launch.copies.is_empty()
            && launch.block.is_none()
            && let Some(crate::shelllayer::Backend::Shell(id)) = self.session.shell.holder()
        {
            match self.session.shell.shells.get(id).map(crate::shells::ShellView::free) {
                Some(true) => {
                    self.shell_service(id, launch.cmd.clone(), launch.script.take(), launch.back, cx);
                    if let Some(started) = launch.started.take() {
                        let _ = started.send(Ok(()));
                    }
                    return true;
                }
                // Shell стартує — команда чекає його першого запрошення
                // (SL-8.1, R-30); зайнятий — нема кому віддати, як MC.
                Some(false) => {
                    let (cmd, script) = (launch.cmd.clone(), launch.script.take());
                    if self.session.shell.shells.get_mut(id).is_some_and(|shell| shell.defer(cmd, script, launch.back)) {
                        if let Some(started) = launch.started.take() {
                            let _ = started.send(Ok(()));
                        }
                        return true;
                    }
                    self.modals.error("The shell is already running a command");
                    return false;
                }
                None => {}
            }
        }
        let Some(session) = self.quiet().filter(|session| session.runner().is_some()) else {
            self.no_session(cx);
            return false;
        };
        let (cols, rows) = self.session.shell.runs.size;
        let prompt = self.prompt_text(&launch.dir);
        let spec = mc_session::run::RunSpec {
            cmd: launch.cmd.clone(),
            dir: launch.dir.clone(),
            origin: launch.origin,
            keep_output: true,
            cols: cols.max(2),
            rows: rows.max(1),
            palette: Some(self.run_palette()),
            prompt: prompt.clone(),
            log_exceptions: self.conf.config().shell.log_exceptions.clone(),
            chat: launch.chat.as_ref().map(crate::agents::ChatShell::tag).unwrap_or_default(),
        };
        let by_shell = matches!(self.session.shell.holder(), Some(crate::shelllayer::Backend::Shell(_)));
        let detached = launch.quiet || matches!(launch.origin, Origin::Chat | Origin::Clone) || (by_shell && (!launch.copies.is_empty() || launch.block.is_some()));
        let mut copies = std::mem::take(&mut launch.copies);
        copies.extend(launch.script.take());
        let started = session.run(&spec, copies);
        cx.spawn(async move |this, cx| {
            let result = started.await;
            this.update(cx, |this, cx| {
                // Та сама сесія, а не те саме з'єднання: запуск, що чекав
                // переприв'язки, доходить після неї (PT-4.6). Сесія вже інша —
                // Run нікому, а тому, хто чекав старту, — та відмова, що
                // прийшла (CE-4.4, R-300).
                if !this.link.is_session(&session) {
                    if let (Err(err), Some(started)) = (&result, launch.started.take()) {
                        let _ = started.send(Err(err.to_string()));
                    }
                    return;
                }
                match result {
                    Ok((mirror, id, keep_output, events)) => {
                        this.new_run(mirror, Facts::new(launch.quiet), events, cx, |run| {
                            run.cmd = launch.cmd.clone();
                            run.name = launch.name.clone();
                            run.dir = launch.dir.clone();
                            run.prompt = prompt;
                            run.origin = launch.origin;
                            run.detached = detached;
                            run.keep_output = keep_output;
                            run.chat = launch.chat.clone();
                            run.block = launch.block.take();
                        });
                        this.main_log_follow();
                        // Полотно — від старту (ST-4.8): strip і Run screen із
                        // Runs показують Run з першого рядка. Тихий Run screen
                        // не має, але його вивід стає паузою в strip (ST-5.6).
                        this.attach_canvas(id, cx);
                        if launch.origin == Origin::Chat {
                            // Chat — одразу на своєму Run screen (SH-14.4), без
                            // показу команди (ST-4.7).
                            this.show_shell_screen(ShellScreen::Run(id));
                        } else {
                            this.run_launched(id, launch.back, launch.quiet, cx);
                        }
                    }
                    Err(err) => {
                        this.modals.error(format!("{err}"));
                        if let Some(started) = launch.started.take() {
                            let _ = started.send(Err(format!("{err}")));
                        }
                    }
                }
                if let Some(started) = launch.started.take() {
                    let _ = started.send(Ok(()));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        true
    }

    /// Run стартував: Shell layer ставить показ команди (ST-4.1, ST-4.6),
    /// якщо людина досі там, звідки запускала.
    fn run_launched(&mut self, id: u64, back: Back, quiet: bool, cx: &mut Context<Self>) {
        let Some(fit) = self.session.shell.runs.get(id).map(RunView::fit) else { return };
        let here = self.here();
        let go = self.session.shell.command_launched(ShellScreen::Run(id), back, here, quiet, fit);
        self.apply_go(go, cx);
    }

    /// Запрошення для запису Main log: як Prompt, з каталогом Run.
    fn prompt_text(&self, dir: &std::path::Path) -> String {
        format!("{}:{}$ ", self.host_facts().login_at_host(), self.host_facts().tilde(&dir.into()).display())
    }

    /// Палітра теми для відповідей програмам (SH-10.4).
    pub(crate) fn run_palette(&self) -> mc_session::run::Palette {
        let rgb = |color: gpui::Hsla| {
            let rgba: gpui::Rgba = color.into();
            [(rgba.r * 255.).round() as u8, (rgba.g * 255.).round() as u8, (rgba.b * 255.).round() as u8]
        };
        let palette = &self.theme.palette;
        mc_session::run::Palette { colors: palette.ansi().iter().map(|c| rgb(*c)).collect(), fg: rgb(palette.default_fg), bg: rgb(palette.default_bg) }
    }

    fn listen_run(&mut self, id: u64, mut events: futures::channel::mpsc::UnboundedReceiver<RunEvent>, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let alive = this.update(cx, |this, cx| this.run_gated(id, event, cx));
                if alive.is_err() {
                    break;
                }
            }
        });
        if let Some(run) = self.session.shell.runs.get_mut(id) {
            run._events = Some(task);
        }
    }

    /// Подія Run — у порядку кадрів (NF-3.1), як `shell_gated`.
    fn run_gated(&mut self, id: u64, event: RunEvent, cx: &mut Context<Self>) {
        let seq = event.seq();
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        let canvas = run.canvas.seq;
        match run.gate.push(seq, canvas, std::time::Instant::now(), event) {
            Some(event) => self.run_event(id, event, cx),
            None => self.gate_wait(ShellScreen::Run(id), cx),
        }
    }

    /// Кадр застосовано чи вийшов час (NF-3.1, NF-3.3): готове з черги.
    pub(crate) fn run_gate_ready(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        let canvas = run.canvas.seq;
        for event in run.gate.ready(canvas, std::time::Instant::now()) {
            self.run_event(id, event, cx);
        }
    }

    /// Подія стала в чергу (NF-3.3): за `gate::WAIT` черга віддає її й без
    /// кадру.
    pub(crate) fn gate_wait(&mut self, screen: ShellScreen, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(crate::gate::WAIT + std::time::Duration::from_millis(1)).await;
            this.update(cx, |this, cx| {
                match screen {
                    ShellScreen::Shell(id) => this.shell_gate_ready(id, cx),
                    ShellScreen::Run(id) => this.run_gate_ready(id, cx),
                    ShellScreen::Runs => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Подія Run: факти — у `RunView`, як його видно — Shell layer.
    fn run_event(&mut self, id: u64, event: RunEvent, cx: &mut Context<Self>) {
        match event {
            // `Started` відомого Run — знімок нового з'єднання: питання
            // старого з'єднання знято, живе прийде наступною подією знімка
            // (TS-13.3, PT-4.9, RH-1.6).
            RunEvent::Started { log, .. } => {
                if let Some(run) = self.session.shell.runs.get_mut(id) {
                    run.log = Some(log);
                    run.facts.started();
                }
            }
            // Програма взяла альтернативний екран — strip переростає (ST-3.6).
            RunEvent::Screen { full: alt, .. } => {
                if let Some(run) = self.session.shell.runs.get_mut(id) {
                    run.facts.screen_taken(alt);
                }
                self.run_fit_changed(id, cx);
            }
            RunEvent::Waiting { question, has_question, secret, .. } => {
                if let Some(run) = self.session.shell.runs.get_mut(id) {
                    run.facts.waiting(question, has_question, secret);
                }
            }
            // Відповідь людину нікуди не веде (ST-4.9).
            RunEvent::Answered => {
                if let Some(run) = self.session.shell.runs.get_mut(id) {
                    run.facts.answered();
                }
            }
            RunEvent::Finished(finished) => self.run_finished(id, finished, cx),
            // Run зник за обрив (забутий за бюджетом): його логу більше нема
            // (archReview261011 §9.8).
            RunEvent::Gone => self.forget_runs(&[id], cx),
            RunEvent::Suspended => self.run_suspended(id, cx),
            // Змінену програмою копію не вдалося повернути на місце: її лишено
            // людині (EN-4.4, `mc_ungetlocalcopy`).
            // Знімок шле весь список наново — показуються лише нові (RH-1.6).
            RunEvent::CopiesReturned(failures) => {
                let fresh = self.session.shell.runs.get_mut(id).map(|run| run.fresh_failures(failures)).unwrap_or_default();
                for failure in fresh {
                    self.notice(format!("Cannot write back {}\n{}\nThe edited copy is kept in\n{}", failure.place.display(), failure.error, failure.kept.display()), cx);
                }
            }
        }
        cx.notify();
    }

    /// Ctl-z у програмі Run (SH-8.6): людина просила Prompt — вільний Shell, а
    /// нема його — новий. Програма працює далі на своєму Run screen. Людина
    /// вже пішла з нього сама — нікуди її не вести.
    fn run_suspended(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.session.shell.input_terminal() != Some(ShellScreen::Run(id)) {
            return;
        }
        match self.session.shell.free_shell() {
            Some(shell) => self.show_shell_screen(ShellScreen::Shell(shell)),
            None => self.open_shell(cx),
        }
    }

    /// Рядки команди Run змінились (кадр, подія `screen`): Shell layer
    /// вирішує, чи strip переріс (ST-3.6); у паузі — лише нові рядки.
    fn run_fit_changed(&mut self, id: u64, cx: &mut Context<Self>) {
        let screen = ShellScreen::Run(id);
        if self.session.shell.showing().is_none_or(|showing| showing.screen != screen) {
            return;
        }
        let Some(fit) = self.session.shell.runs.get(id).map(RunView::fit) else { return };
        let room = self.strip_room();
        let go = self.session.shell.command_frame(screen, fit, room);
        self.apply_go(go, cx);
    }

    /// Полотно Run (SH-10): кадри застосовуються до сітки.
    pub(crate) fn attach_canvas(&mut self, id: u64, cx: &mut Context<Self>) {
        let palette = self.run_palette();
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        if run.attached {
            return;
        }
        run.attached = true;
        // Канал кадрів — постійний: на новому з'єднанні дзеркало підключає
        // полотно в нього само (TS-13.2).
        let mut frames = run.handle.canvas(Some(&palette));
        run._frames = Some(cx.spawn(async move |this, cx| {
            while let Some((frame, applied)) = frames.next().await {
                let alive = this.update(cx, |this, cx| {
                    let shown = this.session.shell.input_terminal() == Some(ShellScreen::Run(id));
                    let mut rang = false;
                    if let Some(run) = this.session.shell.runs.get_mut(id) {
                        let (bell, clipboard) = run.canvas.apply(&frame);
                        run.track_rows();
                        // Вивід на невидиме полотно — `•` у списку (SH-11.2):
                        // позначка screen, тож лише в Run, що його має.
                        let primed = std::mem::take(&mut run.primed);
                        // Перемальовування на зміну розміру вікном — не вивід,
                        // а дзвінок у ньому — дзвінок.
                        let hushed = run.hushed.is_some_and(|until| std::time::Instant::now() < until);
                        let marked = !shown && run.facts.screen() && !primed;
                        if marked && (bell || (!hushed && !frame.lines.is_empty())) {
                            run.facts.output_unseen(bell);
                        }
                        rang = bell && marked;
                        // Увага вікна: дзвонить невидимий screen чи видимий у
                        // вікні без фокуса — після звіту про фокус Claude Code
                        // дзвонить саме так (CS-9.2, R-90).
                        if bell && let Some(window) = this.window_handle {
                            gpui::AppContext::update_window(cx, window, |_, window, _| {
                                if rang || !window.is_window_active() {
                                    window.request_attention();
                                }
                            })
                            .ok();
                        }
                        if let Some(text) = clipboard {
                            mc_clipboard::write_text(text, cx);
                        }
                    }
                    // Події, що чекали цього кадру (NF-3.1).
                    this.run_gate_ready(id, cx);
                    // Кадр terminal, що в strip: рядки команди (ST-3.6).
                    this.run_fit_changed(id, cx);
                    // Невидимий Run, що подзвонив, — напис «Bell:» на тому, що
                    // зараз на екрані (CS-9.2); strip показує Run і в паузі, а
                    // рядок спокою — низ current screen.
                    let screen = ShellScreen::Run(id);
                    let visible = this.session.shell.showing().is_some_and(|showing| showing.screen == screen) || this.session.shell.last() == Some(screen);
                    if shown || rang || visible {
                        cx.notify();
                    }
                });
                let _ = applied.send(());
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    /// Run скінчився (розділ 5): спершу рядки, з якими він скінчився, — strip,
    /// що переріс, стає на весь екран (ST-3.6), — далі кінець: пауза в strip
    /// чи на весь екран, або одразу туди, звідки запускали. Кінець удруге
    /// нічого не робить (RM-1.5).
    fn run_finished(&mut self, id: u64, finished: Finished, cx: &mut Context<Self>) {
        let screen = ShellScreen::Run(id);
        let Some(run) = self.session.shell.runs.get(id).filter(|run| run.running()) else { return };
        let fit = run.end_fit();
        let end = run_end(&finished, fit, run.facts.quiet());
        let room = self.strip_room();
        let go = self.session.shell.command_frame(screen, fit, room);
        self.apply_go(go, cx);
        // Shell layer вирішує, поки Run screen ще є: пауза тримає його далі
        // (ST-5.4); без паузи він зникає, щойно факти скажуть «скінчився».
        let go = self.session.shell.command_finished(screen, end, fit);
        if let Some(run) = self.session.shell.runs.get_mut(id) {
            run.facts.finish(finished);
            // Після кінця документ — файл виводу (DR-431), а буфер прокрутки й
            // виділення зібрано в номерах емулятора: їх — геть, щоб не
            // зшивати одне з другим (SH-10.6a, R-198). Запам'ятований текст
            // виділеного від номерів не залежить і лишається (DR-562).
            run.scroll = None;
            run.selection = run.selection.take().and_then(crate::termselect::TermSelection::renumbered);
        }
        self.apply_go(go, cx);
        self.run_ended(id, cx);
    }

    /// Run скінчився (SH-8.2): блок редактора команди меню чекає свого
    /// редактора (TS-11); Runs закритий, а Run не з Prompt (тихе user menu,
    /// клон): помилка — повідомленням (SL-10.3), і тоді, коли стоїть пауза
    /// в strip: коду виходу strip не показує (ST-5.6). Полотно, запис Runs і
    /// відпускання — `settle_runs` (RH-1.2).
    fn run_ended(&mut self, id: u64, cx: &mut Context<Self>) {
        let runs_open = self.session.shell.runs_open();
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        if let Some(block) = run.block.take() {
            self.session.ready_blocks.push(block);
        }
        let Some(run) = self.session.shell.runs.get(id) else { return };
        let exit = run.finished().map_or_else(Default::default, |finished| finished.exit.clone());
        // Тихий Run, чия пауза не стала в strip (живий показ, з якого людина
        // пішла, лишається, ST-5.6), — повідомлення й при відкритому Runs:
        // інакше про помилку не каже ніщо (shown SH-4.4, R-62).
        let paused = self.session.shell.showing().is_some_and(|showing| showing.screen == ShellScreen::Run(id));
        let unshown = run.facts.quiet() && !paused;
        if (!runs_open || unshown) && run.detached && exit.failed() {
            let msg = format!("{}: {}", run.shown_cmd().replace('\n', " ↵ "), exit_text(&exit, "exit code"));
            self.notice_run(msg, id, cx);
        }
        cx.notify();
    }

    /// Хто тримає Run зараз (RH-1.1): кожна ознака — у свого хазяїна.
    pub(crate) fn run_hold(&self, run: &RunView) -> RunHold {
        RunHold {
            runs: run.journal,
            notice: self.notices.iter().any(|notice| notice.run == Some(run.id)),
            viewer: run.viewer.is_some_and(|view| view.screen.is_none_or(|screen| self.screen_open(screen))),
            pause: self.session.shell.paused(ShellScreen::Run(run.id)),
        }
    }

    /// Скінчені Runs після кожної зміни (RH-1.2, `settle`) — єдине місце, де
    /// Run відпускається: пауза скінчилась — полотно геть (ST-5.4); Run у
    /// журналі — запис; не тримає ніхто — Opsbox забуває Run разом із файлом
    /// виводу (SL-10.3; інакше він повертався б після обриву, R-178), а
    /// вікно прибирає запис. Один прохід списку: `settle` іде після кожного
    /// кадру.
    pub(crate) fn settle_runs(&mut self, cx: &mut Context<Self>) {
        // Відкритий Runs бере в журнал і Run не з Prompt (SL-10.3).
        if self.session.shell.runs_open() {
            for run in self.session.shell.runs.list.iter_mut().filter(|run| !run.running()) {
                run.journal = true;
            }
        }
        let (mut canvas, mut record, mut free) = (Vec::new(), Vec::new(), Vec::new());
        for run in self.session.shell.runs.list.iter().filter(|run| !run.running()) {
            let hold = self.run_hold(run);
            if run.attached && !hold.pause {
                canvas.push(run.id);
            } else if !run.attached && run.journal && !run.recorded {
                record.push(run.id);
            }
            if hold.frees(false) {
                free.push(run.id);
            }
        }
        for id in canvas {
            let Some(run) = self.session.shell.runs.get_mut(id) else { continue };
            run.attached = false;
            run._frames = None;
            run.handle.canvas_done();
            if run.journal && !run.recorded {
                record.push(id);
            }
        }
        for id in record.into_iter().filter(|id| !free.contains(id)) {
            self.load_record(id, cx);
        }
        if free.is_empty() {
            return;
        }
        if let Some(runner) = self.quiet().and_then(|session| session.runner()) {
            let forget = runner.forget(&free);
            cx.spawn(async move |_, _| forget.await).detach();
        }
        self.forget_runs(&free, cx);
    }

    /// Запис Main log: усі рядки, якщо їх до `FOLD`, інакше голова й хвіст.
    pub(crate) fn load_record(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        // Запис після кінця читається раз (RH-1.2); до кінця — лише частковий.
        run.recorded = !run.running();
        let handle = run.handle.clone();
        cx.spawn(async move |this, cx| {
            // Запис скінченого Run — рядки файла виводу від 0 (DR-431).
            let (head, total) = match handle.lines(0, FOLD).await {
                Ok(found) => (found.lines, found.end as u32),
                Err(err) => {
                    log::warn!("output of run {id}: {err}");
                    return;
                }
            };
            let tail = if total > FOLD { handle.lines((total - TAIL) as u64, TAIL).await.map(|found| found.lines).unwrap_or_default() } else { Vec::new() };
            this.update(cx, |this, cx| {
                if let Some(run) = this.session.shell.runs.get_mut(id) {
                    run.lines = total;
                    run.head = if total > FOLD { head.into_iter().take(HEAD as usize).collect() } else { head };
                    run.tail = tail;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Run, чиє питання стоїть на місці Prompt (SH-8.8) — похідне від фаз Runs.
    pub(crate) fn question(&self) -> Option<u64> {
        self.prompt.question(&self.session.shell)
    }

    /// Питання програми, що стоїть на місці Prompt.
    pub(crate) fn question_text(&self) -> Option<String> {
        let run = self.session.shell.runs.get(self.question()?)?;
        run.facts.open_question().map(|(question, _)| question.to_string())
    }

    /// Enter на питанні: відповідь — програмі, з відлунням у вивід.
    pub(crate) fn answer_question(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.question() else { return };
        let text = format!("{}\n", self.prompt.answer().value());
        self.prompt.answer_mut().set_value("");
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        // Відповідь пішла: питання зникає з місця Prompt, не чекаючи Opsbox, і
        // людину нікуди не веде (ST-4.9, ST-12.15).
        run.facts.answered();
        run.handle.input(text.as_bytes());
        cx.notify();
    }

    /// Esc на питанні: звичайний Prompt, питання чекає на Run screen (SH-8.8).
    pub(crate) fn dismiss_question(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.question() else { return };
        if let Some(run) = self.session.shell.runs.get_mut(id) {
            run.facts.dismiss();
        }
        self.prompt.answer_mut().set_value("");
        cx.notify();
    }

    /// Ctl-z на Run screen (SH-8.6): на Panels, Run працює далі.
    pub(crate) fn run_to_panels(&mut self, _: &RunToPanels, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.session.shell.input_terminal(), Some(ShellScreen::Run(_))) {
            cx.propagate();
            return;
        }
        if self.return_to_dialog(window, cx) {
            return;
        }
        self.session.shell.hide();
        self.activate_panels();
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(crate) fn main_log_prev(&mut self, _: &RunsPrev, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_run_step(-1, window, cx) {
            return;
        }
        if self.session.shell.shown() != Some(ShellScreen::Runs) {
            cx.propagate();
            return;
        }
        self.main_log_mark(-1, cx);
    }

    pub(crate) fn main_log_next(&mut self, _: &RunsNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_run_step(1, window, cx) {
            return;
        }
        if self.session.shell.shown() != Some(ShellScreen::Runs) {
            cx.propagate();
            return;
        }
        self.main_log_mark(1, cx);
    }

    pub(crate) fn main_log_view_action(&mut self, _: &RunsView, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.shell.shown() != Some(ShellScreen::Runs) {
            cx.propagate();
            return;
        }
        self.main_log_view(window, cx);
    }

    pub(crate) fn main_log_search_action(&mut self, _: &RunsSearch, _: &mut Window, cx: &mut Context<Self>) {
        if self.session.shell.shown() != Some(ShellScreen::Runs) {
            cx.propagate();
            return;
        }
        let last = self.session.shell.main_log().search.as_ref().map(|(text, ..)| text.clone()).unwrap_or_default();
        self.modals.show(crate::input_dialog::InputDialog::new("Search", "Enter search string:".into(), Input::new(last, 40), |this, value, window, cx| {
            this.main_log_search(value, window, cx);
        }).boxed());
        cx.notify();
    }

    /// Напис про дзвінок (CS-9.2): праворуч унизу, `base` рядків від низу
    /// вікна — над strip (`notice_rows`).
    pub(crate) fn render_bell_notice(&self, base: usize) -> Option<gpui::AnyElement> {
        use gpui::{IntoElement as _, ParentElement as _, Styled as _};
        let shown = self.session.shell.input_terminal();
        let rang_run = self.session.shell.runs.list.iter().find(|run| run.facts.bell() && shown != Some(ShellScreen::Run(run.id)));
        let name = match rang_run {
            // Chat — з проєктом, як у Screens (CS-4.2, R-270).
            Some(run) => run.chat_label().unwrap_or_else(|| run.shown_cmd().to_string()),
            // Невидимий Shell, що подзвонив, — той самий напис (SH-11.2).
            None => self.session.shell.shells.list.iter().find(|shell| shell.rang() && shown != Some(ShellScreen::Shell(shell.id())))?.label(&self.host_facts()),
        };
        let text = format!(" Bell: {} ", mc_text::truncate_right(&name, 60));
        let width = mc_text::display_width(&text);
        let style = mc_theme::Style::new(self.theme.palette.black, self.theme.palette.yellow);
        Some(gpui::div().absolute().right_0().bottom(self.metrics.line_height * base as f32).flex().child(self.text(text, style, Some(width))).into_any_element())
    }

    /// Екран Shell layer на екран і в трасу останніх.
    pub(crate) fn show_shell_screen(&mut self, screen: ShellScreen) {
        self.session.shell.show(screen);
        // Показ дією — правило діє й тоді, коли chat уже був показаний.
        self.shown_chat = None;
        self.settle_shown_chat();
    }

    /// Показано chat screen — його проєкт поточний, а chat — останній
    /// показаний свого проєкту (PJ-1.3 п. 3). Одне місце правила: і для
    /// показу дією, і для показу, що настав сам (`settle`, R-193).
    pub(crate) fn settle_shown_chat(&mut self) {
        let shown = match self.session.shell.shown() {
            Some(ShellScreen::Run(id)) if self.session.shell.runs.get(id).is_some_and(|run| run.chat.is_some()) => Some(id),
            _ => None,
        };
        if std::mem::replace(&mut self.shown_chat, shown) == shown {
            return;
        }
        let Some(id) = shown else { return };
        let Some(project) = self.session.shell.runs.get(id).and_then(|run| run.chat.as_ref()).map(|chat| chat.project.clone()) else { return };
        self.session.last_chat.insert(project.clone(), id);
        // Chat проєкту валізи робить його поточним (PJ-1.3 п. 3).
        if self.projects.iter().any(|p| p.name == project) {
            self.set_current_project(&project);
        }
    }

    /// Екрани Shell layer: Main log і Run screens (SH-11.1).
    pub(crate) fn shell_items(&self) -> Vec<ShellScreen> {
        self.session.shell.items()
    }

    /// Підпис екрана Shell layer (SH-11.2).
    pub(crate) fn shell_label(&self, screen: ShellScreen, width: usize) -> String {
        let text = match screen {
            ShellScreen::Runs => "Runs".to_string(),
            ShellScreen::Shell(id) => match self.session.shell.shells.get(id) {
                Some(shell) => {
                    let mark = if shell.marked() { "• " } else { "" };
                    // «Чекає вводу» — над «зайнятий», як у Run (SL-6.5, R-58):
                    // програма, що чекає вводу, і є зайнятим Shell.
                    let state = if shell.waiting().is_some() { " [waits for input]" } else if shell.busy() { " [busy]" } else { "" };
                    format!("{mark}{}{state}", shell.label(&self.host_facts()))
                }
                None => String::new(),
            },
            ShellScreen::Run(id) => match self.session.shell.runs.get(id) {
                Some(run) => {
                    let mark = if run.facts.bell() || run.facts.unseen() { "• " } else { "" };
                    let state = match run.state() {
                        RunState::Waiting => " [waits for input]",
                        RunState::Reading => " [reads input]",
                        _ => "",
                    };
                    let name = run.chat_label().unwrap_or_else(|| run.label(&self.host_facts()));
                    format!("{mark}{name}{state}")
                }
                None => String::new(),
            },
        };
        mc_text::truncate_middle(&text, width.saturating_sub(4))
    }

    /// Runs, що працюють (SH-14.5).
    pub(crate) fn running_runs(&self, width: usize) -> Vec<String> {
        // Втрачена сесія нічого не виконує: її Runs недосяжні, закривати
        // й лишати нічого (інакше «Still running» питав би про мертве).
        if self.link.gone() {
            return Vec::new();
        }
        let mut running: Vec<String> = self.session.shell.runs.list.iter().filter(|run| run.running()).map(|run| mc_text::truncate_right(&run.label(&self.host_facts()), width)).collect();
        running.extend(self.session.shell.shells.busy_labels(width));
        running
    }

    /// Розмір Run screen іде за вікном (SH-10.5).
    pub(crate) fn resize_runs(&mut self, cols: u16, rows: u16) {
        if self.session.shell.runs.size == (cols, rows) {
            return;
        }
        self.session.shell.runs.size = (cols, rows);
        let ids: Vec<u64> = self.session.shell.runs.list.iter().filter(|run| run.running()).map(|run| run.id).collect();
        for id in ids {
            self.resize_run(id);
        }
    }

    /// Розмір вікна — одному Run. Перемальовування, яке він викличе, —
    /// відповідь на дію вікна, а не вивід без людини (R-85).
    pub(crate) fn resize_run(&mut self, id: u64) {
        let (cols, rows) = self.session.shell.runs.size;
        let Some(run) = self.session.shell.runs.get_mut(id).filter(|run| run.running()) else { return };
        run.hushed = Some(std::time::Instant::now() + REDRAW_HUSH);
        run.handle.resize(cols.max(2), rows.max(1));
    }

    /// Клавіша на Run screen (SH-10.6): програмі; `true` — взято.
    pub(crate) fn run_screen_key(&mut self, id: u64, keystroke: &gpui::Keystroke) -> bool {
        let Some(run) = self.session.shell.runs.get_mut(id) else { return false };
        if !run.running() {
            return false;
        }
        // Клавіша повертає з прокрутки до живого екрана.
        run.scroll = None;
        let handle = run.handle.clone();
        let Some(key) = run.canvas.key(keystroke) else { return false };
        run.selection = None;
        // Сигнальна клавіша — сигналом поза потоком вводу (PT-2.39).
        match key {
            mc_termview::canvas::KeyInput::Bytes(bytes) => handle.input(&bytes),
            mc_termview::canvas::KeyInput::Control(control) => handle.signal(control_signal(control)),
        }
        true
    }

    /// `^C` / `^Z` програмі термінала, що має ввід (DR-525): Run, що
    /// працює, чи Shell, над яким не стоїть Prompt. Інакше клавіша йде далі.
    pub(crate) fn terminal_interrupt(&mut self, _: &crate::TerminalInterrupt, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal_signal(mc_session::run::Signal::Interrupt, cx);
    }

    pub(crate) fn terminal_suspend(&mut self, _: &crate::TerminalSuspend, _: &mut Window, cx: &mut Context<Self>) {
        self.terminal_signal(mc_session::run::Signal::Suspend, cx);
    }

    fn terminal_signal(&mut self, signal: mc_session::run::Signal, cx: &mut Context<Self>) {
        let free = |id| self.prompt_at() == Some(crate::shelllayer::PromptAt::Shell(id));
        match self.session.shell.input_terminal() {
            Some(ShellScreen::Run(id)) => {
                if let Some(run) = self.session.shell.runs.get_mut(id).filter(|run| run.running()) {
                    run.scroll = None;
                    run.selection = None;
                    run.handle.signal(signal);
                    cx.notify();
                    return;
                }
            }
            Some(ShellScreen::Shell(id)) if !free(id) && self.shell_signal(id, signal) => {
                cx.notify();
                return;
            }
            _ => {}
        }
        cx.propagate();
    }

    /// Вставка на Run screen.
    pub(crate) fn run_screen_paste(&mut self, id: u64, text: &str, cx: &mut Context<Self>) {
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        let bytes = run.canvas.paste(text);
        run.handle.input(&bytes);
        cx.notify();
    }

    /// Звіт про фокус програмам, що його ввімкнули (`?1004`, CS-9.1): їхній
    /// screen — Run чи Shell (S-2.4, R-108) — видно й вікно у фокусі —
    /// `ESC [I`, інакше `ESC [O`; лише на зміну. Без нього `claude` не
    /// дзвонить: вважає, що людина дивиться.
    pub(crate) fn report_run_focus(&mut self, window: &Window) {
        let shown = self.session.shell.input_terminal();
        let active = window.is_window_active();
        self.report_shell_focus(shown, active);
        for run in self.session.shell.runs.list.iter_mut() {
            if !run.running() || !run.canvas.modes.contains(mc_termview::canvas::Modes::FOCUS_IN_OUT) {
                run.focus_sent = None;
                continue;
            }
            let focused = active && shown == Some(ShellScreen::Run(run.id));
            if run.focus_sent == Some(focused) {
                continue;
            }
            run.focus_sent = Some(focused);
            let report: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            run.handle.input(report);
        }
    }
}

/// Сигнальна клавіша полотна — сигнал Run чи Shell (PT-2.39).
pub(crate) fn control_signal(control: mc_termview::canvas::Control) -> mc_session::run::Signal {
    match control {
        mc_termview::canvas::Control::Interrupt => mc_session::run::Signal::Interrupt,
        mc_termview::canvas::Control::Quit => mc_session::run::Signal::Quit,
        mc_termview::canvas::Control::Suspend => mc_session::run::Signal::Suspend,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shells::tests::canvas;

    fn done(exit: i32, lines: u32) -> Finished {
        Finished { exit: mc_session::run::Exit::Code(exit), ended_at: 1, lines, leftovers: Vec::new(), seq: 0 }
    }

    fn info(state: RunState) -> RunInfo {
        RunInfo {
            id: 1,
            cmd: "x".into(),
            dir: "/".into(),
            origin: Origin::Prompt,
            prompt: String::new(),
            started_at: 0,
            ended_at: 5,
            exit: 0,
            state,
            lines: 0,
            keep_output: true,
            dropped: false,
            log: "/tmp/x".into(),
            chat: String::new(),
            key: Default::default(),
            changed: false,
        }
    }

    /// ST-10.2, RM-1.5: кінець удруге нічого не робить; скінчений не питає й
    /// екрана не бере; Run screen зникає з кінцем.
    #[test]
    fn кінець_удруге_нічого_не_робить() {
        let mut facts = Facts::new(false);
        assert!(facts.screen(), "Run screen є від старту (ST-4.8)");
        assert!(facts.finish(done(1, 0)));
        assert!(!facts.finish(done(0, 7)));
        assert_eq!(facts.finished().map(|finished| finished.exit.clone()), Some(mc_session::run::Exit::Code(1)));
        facts.waiting("x".into(), true, false);
        assert_eq!((facts.state(), facts.asking()), (RunState::Finished, None), "скінчений не питає");
        facts.screen_taken(true);
        assert!(!facts.alt() && !facts.screen());
    }

    /// ST-10.2, ST-4.9: відповідь на питання людину нікуди не веде — ні миті,
    /// ні переходу; Run screen був і лишається.
    #[test]
    fn відповідь_нікуди_не_веде() {
        let mut facts = Facts::new(false);
        facts.waiting("Name? ".into(), true, false);
        assert_eq!(facts.open_question(), Some(("Name? ", false)));
        assert_eq!(facts.state(), RunState::Waiting);
        facts.answered();
        assert_eq!((facts.open_question(), facts.state()), (None, RunState::Running));
        assert!(facts.screen());
        facts.answered();
        assert_eq!(facts.state(), RunState::Running, "удруге нічого");
        facts.waiting(String::new(), false, false);
        assert_eq!((facts.state(), facts.asking()), (RunState::Reading, None));
    }

    /// ST-10.2, SH-8.8: те саме питання вдруге (знімок після обриву) лишає
    /// відкладене відкладеним, нове — знову на місце Prompt; відкладене видно
    /// в рядку-повідомленні strip (ST-3.3).
    #[test]
    fn відкладене_питання_лишається_відкладеним() {
        let mut facts = Facts::new(false);
        facts.waiting("Continue? [Y/n] ".into(), true, false);
        facts.dismiss();
        assert_eq!((facts.open_question(), facts.asking()), (None, Some("Continue? [Y/n] ")));
        facts.waiting("Continue? [Y/n] ".into(), true, false);
        assert!(facts.open_question().is_none(), "відкладене лишається відкладеним");
        facts.waiting("Really? ".into(), true, true);
        assert_eq!(facts.open_question(), Some(("Really? ", true)));
    }

    /// ST-5.1, SH-8.3: код 0 без виводу — нічого; код не 0 чи вивід —
    /// показати. Тихий (ST-5.6, CM-5.5) — лише код не 0, і від того, чи
    /// відкритий Runs, це не залежить: при закритому повідомлення стоїть
    /// поруч із паузою.
    #[test]
    fn правила_показу() {
        let bare = Fit { rows: 1, ..Fit::default() };
        assert!(!run_end(&done(0, 0), bare, false).show);
        assert!(run_end(&done(2, 0), bare, false).show);
        assert!(run_end(&done(0, 5), bare, false).show);
        // Журналу нема (Run-виняток), а на полотні вивід є (R-44).
        assert!(run_end(&done(0, 0), Fit { rows: 3, ..Fit::default() }, false).show);
        assert_eq!(run_end(&done(0, 40), bare, true), End { show: false, quiet: true });
        assert_eq!(run_end(&done(1, 40), bare, true), End { show: true, quiet: true });
    }

    /// CE-4.1, R-61: Run, що загинув з Opsbox, — не успіх і не вигаданий код:
    /// причина кінця — сам перезапуск.
    #[test]
    fn загиблий_run_з_причиною() {
        let lost = Finished { exit: mc_session::run::Exit::Lost(mc_session::RESTARTED.into()), ..Finished::default() };
        assert!(run_end(&lost, Fit { rows: 1, ..Fit::default() }, true).show);
        assert_eq!(exit_text(&lost.exit, "exit code"), mc_session::RESTARTED);
        assert_eq!(exit_text(&done(2, 0).exit, "exit code"), "exit code 2");
    }

    /// ST-4.7, ST-4.8, CM-5.5: тихий Run свого screen не має, поки людина не
    /// відклала його питання Esc; тоді screen є до кінця.
    #[test]
    fn тихий_run() {
        let mut facts = Facts::new(true);
        assert!(facts.quiet() && !facts.screen());
        facts.screen_taken(true);
        assert!(!facts.screen(), "альтернативний екран screen не відкриває");
        facts.waiting("Password: ".into(), true, true);
        assert!(!facts.screen());
        facts.dismiss();
        assert!(facts.screen());
        facts.answered();
        assert!(facts.screen(), "screen лишається до кінця");
        facts.finish(done(0, 1));
        assert!(!facts.screen());
    }

    /// SH-14.6, ST-4.7: підхоплений Run бере стан з опису цілком; той, що
    /// працює, має Run screen, скінчений — запис із непобаченим виводом.
    #[test]
    fn підхоплення_бере_стан_цілком() {
        let running = Facts::adopted(&info(RunState::Running));
        assert!(running.running() && running.screen() && !running.unseen());
        let finished = Facts::adopted(&info(RunState::Finished));
        assert!(finished.finished().is_some() && !finished.screen() && finished.unseen());
    }

    /// RH-1.1, RH-1.2: кожен із чотирьох тримачів сам тримає скінчений Run
    /// (R-32: пауза — і без повідомлення; R-270: повідомлення — і без Runs);
    /// Run, що працює, не вільний ніколи; вільний — лише без жодного.
    #[test]
    fn тримачі_run() {
        let none = RunHold::default();
        assert!(none.frees(false));
        assert!(!none.frees(true), "Run, що працює, не відпускається");
        for hold in [
            RunHold { runs: true, ..RunHold::default() },
            RunHold { notice: true, ..RunHold::default() },
            RunHold { viewer: true, ..RunHold::default() },
            RunHold { pause: true, ..RunHold::default() },
        ] {
            assert!(!hold.frees(false), "{hold:?} тримає сам");
        }
    }

    /// RH-1.6, TS-13.3, PT-4.9: `Started` відомого Run (знімок нового
    /// з'єднання) знімає питання старого; живе прийде наново.
    #[test]
    fn started_знімає_питання_старого_зєднання() {
        let mut facts = Facts::new(false);
        facts.waiting("Continue? ".into(), true, false);
        facts.dismiss();
        facts.started();
        assert!(facts.open_question().is_none() && facts.asking().is_none());
        facts.waiting("Continue? ".into(), true, false);
        assert_eq!(facts.open_question(), Some(("Continue? ", false)), "живе питання — наступною подією");
    }

    /// ST-6.4, codeReview261009 #27: дзвінок Run, що скінчився, не висить.
    #[test]
    fn дзвінок_знімається_з_кінцем() {
        let mut facts = Facts::new(false);
        facts.output_unseen(true);
        facts.finish(Finished::default());
        assert!(!facts.bell());
    }

    /// ST-6.4: дзвінок і непобачене — до показу terminal.
    #[test]
    fn дзвінок_і_непобачене_до_показу() {
        let mut facts = Facts::new(false);
        facts.output_unseen(false);
        facts.output_unseen(true);
        assert!(facts.unseen() && facts.bell());
        facts.seen();
        assert!(!facts.unseen() && !facts.bell());
    }

    /// ST-10.2, рядки команди Run: рядки terminal від рядка команди (його
    /// пише Opsbox першим рядком, B-167) до курсора; порожній рядок курсора
    /// скінченого Run не рахується, а того, що працює, — рахується; рядок з
    /// текстом рахується завжди.
    #[test]
    fn рядки_команди_run() {
        let ls = canvas(&[(0, 0, "user@host:~$ ls"), (1, 0, "a  b  c"), (2, 0, "")], 2, false);
        let running = run_rows(&ls, false, Some(0), Some(0));
        assert_eq!(running, CommandRows { rows: 0..3, escaped: false });
        assert_eq!(run_fit(&running, false).rows, 3, "рядок команди, вивід, рядок курсора");
        let finished = run_rows(&ls, true, Some(0), Some(0));
        assert_eq!(finished.rows, 0..2);
        assert_eq!(run_fit(&finished, false).rows, 2);
        // `read -p "go? "`: курсор на рядку з питанням.
        let asked = canvas(&[(0, 0, "user@host:~$ ./ask"), (1, 0, "go? y"), (2, 0, "")], 1, false);
        assert_eq!(run_rows(&asked, true, Some(0), Some(0)).rows, 0..2);
        // Полотна ще нема — strip однаково займає рядок.
        let empty = Canvas::default();
        assert_eq!(run_fit(&run_rows(&empty, false, None, None), false).rows, 1);
    }

    /// ST-3.6 для Run: рядок команди — рядок 0 (DR-436). Перший
    /// показаний рядок зник (`clear`, прокрутка) чи курсор вище за найнижчий
    /// рядок виводу — програма вийшла за strip.
    #[test]
    fn run_за_межами_strip() {
        let screen = canvas(&[(0, 0, "a"), (1, 0, "b"), (2, 0, "")], 2, false);
        assert!(!run_rows(&screen, false, Some(0), Some(1)).escaped);
        // `clear; date`: рядки виїхали вгору, на екрані — новий рядок 0.
        let cleared = canvas(&[(3, 0, "12:00:01"), (4, 0, "")], 1, false);
        assert!(run_rows(&cleared, false, Some(0), Some(1)).escaped);
        // Курсор піднявся над рядком виводу, що вже був (смуги прогресу
        // кількома рядками, `ESC [ A`).
        let up = canvas(&[(0, 0, "a"), (1, 0, "b"), (2, 0, "")], 0, false);
        assert!(run_rows(&up, false, Some(0), Some(1)).escaped);
        assert!(!run_rows(&up, false, Some(0), Some(0)).escaped, "рядок курсора — і є найнижчий рядок виводу");
    }
}
