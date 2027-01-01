//! Стан Shell layer вікна (SPEC §40.4, shell-layer §5, §6): Shell'и, Runs,
//! показаний екран, бекенд, що тримає Prompt (`holder`), поточний екран
//! (`current_screen`), питання на місці Prompt, Viewer на виводі Run, висота
//! strip і показ команди (shell-layer-strip ST-3 – ST-5, модуль `show`). Один
//! об'єкт зі своїм скиданням: нова сесія — новий `ShellLayer`, і показ
//! команди зникає разом зі старим.

use crate::runs::{Runs, ShellScreen};
use crate::runs_screen::MainLog;
use crate::shells::Shells;

/// Бекенд, що тримає Prompt (shell-layer SL-5.2): Shell за номером чи Parent
/// shell (екран Runs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Shell(u64),
    Parent,
}

impl Backend {
    /// Бекенд screen: Shell — свій, Runs — Parent shell; Run screen — не
    /// screen бекенду (SL-6.2).
    pub(crate) fn of(screen: ShellScreen) -> Option<Backend> {
        match screen {
            ShellScreen::Shell(id) => Some(Backend::Shell(id)),
            ShellScreen::Runs => Some(Backend::Parent),
            ShellScreen::Run(_) => None,
        }
    }
}

/// Де стоїть Prompt зараз (SL-5.10, SL-7.1): місце, що його показує, якщо
/// бекенд Prompt вільний.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptAt {
    /// Рядок під Panels (`command_prompt`).
    Panels,
    /// Screen вільного Shell — на місці readline (SL-5.3).
    Shell(u64),
    /// Нижній рядок Runs.
    Runs,
}

/// Захоплення Prompt (SL-6.2, SL-6.3) — чиста модель без GPUI: хто тримає
/// Prompt, за подіями показу й станом бекендів. Стан бекенду дає `state`:
/// `None` — бекенду нема, `Some(free)` — є, вільний чи зайнятий; Parent shell
/// вільний завжди, поки Runs відкрито.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Capture {
    holder: Option<Backend>,
}

impl Capture {
    pub(crate) fn holder(&self) -> Option<Backend> {
        self.holder
    }

    /// F12 і Sht-F12 (правило 3): бекенд захоплює Prompt за командою.
    pub(crate) fn fresh(&mut self, backend: Backend) {
        self.holder = Some(backend);
    }

    /// Правила SL-6.2 після будь-якої події. `shown` — показаний screen Shell
    /// layer; `current` — current screen; `under_panels` — видно Panels з
    /// рядком Prompt. Повертає, чи змінився `holder`.
    pub(crate) fn settle(&mut self, shown: Option<ShellScreen>, current: Option<ShellScreen>, under_panels: bool, state: impl Fn(Backend) -> Option<bool>) -> bool {
        let before = self.holder;
        // Правило 5: закритий бекенд Prompt відпускає.
        if self.holder.is_some_and(|holder| state(holder).is_none()) {
            self.holder = None;
        }
        // Чий screen видно: у Shell layer — показаного; під Panels — рядок
        // бекенду Prompt, коли він вільний, інакше низ current screen (SL-7.1).
        let visible = match shown {
            Some(screen) => Backend::of(screen),
            None if under_panels => match self.holder {
                Some(holder) if state(holder) == Some(true) => Some(holder),
                _ => current.and_then(Backend::of),
            },
            None => None,
        };
        // Правила 1, 2 і 4: захоплює лише вільний показаний бекенд; зайнятий
        // Prompt не віддає й не бере.
        if let Some(backend) = visible
            && state(backend) == Some(true)
        {
            self.holder = Some(backend);
        }
        self.holder != before
    }

    /// Бекенд Prompt вільний: Prompt видно (SL-5.2).
    pub(crate) fn free(&self, state: impl Fn(Backend) -> Option<bool>) -> bool {
        self.holder.is_some_and(|holder| state(holder) == Some(true))
    }

    /// Де Prompt зараз (SL-5.10): `shown` — показаний screen Shell layer,
    /// `under_panels` — Code layer показує Panels з рядком Prompt.
    pub(crate) fn at(&self, shown: Option<ShellScreen>, under_panels: bool, state: impl Fn(Backend) -> Option<bool>) -> Option<PromptAt> {
        if !self.free(&state) {
            return None;
        }
        match shown {
            Some(ShellScreen::Shell(id)) if self.holder == Some(Backend::Shell(id)) => Some(PromptAt::Shell(id)),
            Some(ShellScreen::Runs) if self.holder == Some(Backend::Parent) => Some(PromptAt::Runs),
            Some(_) => None,
            None if under_panels => Some(PromptAt::Panels),
            None => None,
        }
    }
}

/// Екран Code layer над strip (ST-2.2): від нього залежать висота strip у
/// спокої і місткість strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeScreen {
    /// Panels; `command_prompt` — рядок Prompt під ними (`layout.command_prompt`);
    /// `horizontal` — горизонтальний поділ панелей.
    Panels { command_prompt: bool, horizontal: bool },
    /// Відкритий файл чи різниця: Viewer, Editor, Diff.
    File,
}

impl CodeScreen {
    /// Під екраном стоїть рядок Prompt: лише під Panels з Command prompt
    /// (ST-2.2).
    pub(crate) fn prompt_row(self) -> bool {
        matches!(self, CodeScreen::Panels { command_prompt: true, .. })
    }

    /// Скільки рядків екрана strip мусить лишити (ST-2.4): Panels — мінімум
    /// MC на панель, удвічі для горизонтального поділу; Viewer, Editor і Diff
    /// мінімуму не мають.
    fn min_rows(self) -> usize {
        match self {
            CodeScreen::Panels { horizontal, .. } => crate::navigation::PANEL_MINHEIGHT * (1 + usize::from(horizontal)),
            CodeScreen::File => 0,
        }
    }
}

/// Вікно очима strip: екран Code layer над ним і всі рядки вікна.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Room {
    pub code: CodeScreen,
    pub rows: usize,
    /// Скільки рядків просить Prompt (SH-7.13); звичайний — один.
    pub prompt: usize,
}

impl Room {
    /// Вікно з Prompt на один рядок.
    pub(crate) fn new(code: CodeScreen, rows: usize) -> Self {
        Self { code, rows, prompt: 1 }
    }

    /// Рядки Prompt (SH-7.13): скільки просить, але не більше половини вікна, а
    /// під Panels — ще й не більше, ніж лишає їхній мінімум (ST-2.4).
    pub(crate) fn prompt_rows(self) -> usize {
        self.prompt.min(self.rows / 2).min(self.rows.saturating_sub(self.code.min_rows())).max(1)
    }

    /// Місткість strip (ST-3.5, ST-12.3): третина рядків вікна, округлена
    /// вниз, а під Panels ще й не більше, ніж лишає мінімум Panels (ST-2.4).
    pub(crate) fn capacity(self) -> usize {
        (self.rows / 3).min(self.rows.saturating_sub(self.code.min_rows()))
    }

    /// Strip у спокої (ST-3.3): рядки Prompt під Panels з Command prompt; нуль
    /// без нього і під Viewer, Editor і Diff, а поки є питання Run, чий
    /// terminal не показано (`question`), — один рядок-повідомлення.
    pub(crate) fn rest(self, question: bool) -> usize {
        let rest = if self.code.prompt_row() { self.prompt_rows() } else { usize::from(question) };
        rest.min(self.rows)
    }
}

#[derive(Default)]
pub(crate) struct ShellLayer {
    pub runs: Runs,
    pub shells: Shells,
    /// Показаний екран; `None` — Code layer.
    shown: Option<ShellScreen>,
    /// Хто тримає Prompt (SL-6.1): лише за правилами `Capture`.
    capture: Capture,
    /// Runs відкрито (Sht-F12, SL-10.1); на старті нема.
    runs_open: bool,
    /// Відвідані екрани, останній — згори (SPEC §35.1).
    trail: Vec<ShellScreen>,
    /// Показ команди (ST-3.2): у strip, на весь екран чи в паузі.
    display: Display,
    main_log: MainLog,
}


impl ShellLayer {
    /// Показаний екран. Run screen, що зник (Run скінчився), чи Shell, що
    /// вийшов, — похідне, а не латка в `render`.
    pub(crate) fn shown(&self) -> Option<ShellScreen> {
        match self.shown {
            Some(ShellScreen::Run(id)) if !self.run_screen(id) => self.fallback_screen(),
            Some(ShellScreen::Shell(id)) if self.shells.get(id).is_none() => self.fallback_screen(),
            Some(ShellScreen::Runs) if !self.runs_open => self.fallback_screen(),
            shown => shown,
        }
    }

    /// Чи на екрані саме `screen` — збережене значення, а не похідне
    /// `shown()`: питання, поставлене до прибирання й після, має одну
    /// відповідь (shown SH-1.1, R-26, R-63).
    pub(crate) fn shows(&self, screen: ShellScreen) -> bool {
        self.shown == Some(screen)
    }

    /// Куди вести, коли показаний екран зник: останній у трасі, що ще є.
    fn fallback_screen(&self) -> Option<ShellScreen> {
        let items = self.items();
        self.trail.iter().rev().find(|screen| items.contains(screen)).copied()
    }

    /// Run screen є (ST-4.8): поки Run працює (тихий — коли людина відклала
    /// його питання), і в паузі після кінця, до першої клавіші (ST-5.4).
    pub(crate) fn run_screen(&self, id: u64) -> bool {
        self.runs.get(id).is_some_and(|run| run.screen() || self.display.paused(ShellScreen::Run(id)))
    }

    pub(crate) fn holder(&self) -> Option<Backend> {
        self.capture.holder()
    }

    /// Стан бекенду для моделі: `None` — нема, `Some(free)`.
    fn backend_state(&self, backend: Backend) -> Option<bool> {
        match backend {
            Backend::Shell(id) => self.shells.get(id).map(crate::shells::ShellView::free),
            Backend::Parent => self.runs_open.then_some(true),
        }
    }

    /// Правила захоплення після події (SL-6.2): `under_panels` — Code layer
    /// показує Panels з рядком Prompt. `true` — `holder` змінився. Видно —
    /// terminal, якому належить ввід: strip з командою показує саме його
    /// (ST-7.3), і правила захоплення від strip не міняються.
    pub(crate) fn settle(&mut self, under_panels: bool) -> bool {
        let (shown, current) = (self.input_terminal(), self.last());
        let mut capture = self.capture;
        let changed = capture.settle(shown, current, under_panels, |backend| self.backend_state(backend));
        self.capture = capture;
        changed
    }

    /// F12 і Sht-F12: бекенд захоплює Prompt одразу (правило 3).
    pub(crate) fn fresh(&mut self, backend: Backend) {
        self.capture.fresh(backend);
    }

    /// Бекенд Prompt вільний (SL-5.2).
    pub(crate) fn prompt_free(&self) -> bool {
        self.capture.free(|backend| self.backend_state(backend))
    }

    /// Де Prompt зараз (SL-5.10); `None` — схований чи його тут нема. Поки
    /// strip з командою і людина в ній, Prompt нема ніде, хоч би бекенд був
    /// вільний (ST-7.3).
    pub(crate) fn prompt_at(&self, under_panels: bool) -> Option<PromptAt> {
        if self.display.in_strip().is_some() {
            return None;
        }
        self.capture.at(self.shown(), under_panels, |backend| self.backend_state(backend))
    }

    pub(crate) fn runs_open(&self) -> bool {
        self.runs_open
    }

    /// Відкрити Runs (Sht-F12, SL-10.1).
    pub(crate) fn open_runs(&mut self) {
        self.runs_open = true;
    }

    /// Закрити Runs (SL-10.2): екран зникає; Parent відпускає Prompt на
    /// найближчому `settle` (правило 5).
    pub(crate) fn close_runs(&mut self) {
        self.runs_open = false;
    }

    /// Екран — на екран і в трасу останніх; Run чи Shell screen — побачено.
    pub(crate) fn show(&mut self, screen: ShellScreen) {
        if screen == ShellScreen::Runs {
            self.runs_open = true;
        }
        self.shown = Some(screen);
        self.push_trail(screen);
        // Strip з командою, з якого людина пішла на весь екран, далі видно
        // на весь екран (ST-4.5).
        self.display.on_show();
        self.seen();
    }

    /// Terminal Run, якому належить ввід, показано: позначки screen — геть
    /// (ST-6.4).
    fn seen(&mut self) {
        match self.input_terminal() {
            Some(ShellScreen::Run(id)) => {
                if let Some(run) = self.runs.get_mut(id) {
                    run.seen();
                }
            }
            Some(ShellScreen::Shell(id)) => {
                if let Some(shell) = self.shells.get_mut(id) {
                    shell.seen();
                }
            }
            _ => {}
        }
    }

    /// F12 зі strip з командою (SL-12.2, ST-4.4): новий Shell — current
    /// screen без показу на весь екран, тож Ctl-o і F2 ведуть на нього.
    pub(crate) fn make_current(&mut self, screen: ShellScreen) {
        self.push_trail(screen);
    }

    /// Екран — у трасу останніх, згори: він тепер current screen.
    fn push_trail(&mut self, screen: ShellScreen) {
        self.trail.retain(|seen| *seen != screen);
        self.trail.push(screen);
    }

    /// Code layer. Людина, що була в strip з командою, з нього пішла, а
    /// команда працює далі (ST-4.3). Повертає terminal, з якого людина
    /// пішла: показаний на весь екран чи в strip з командою.
    pub(crate) fn hide(&mut self) -> Option<ShellScreen> {
        let left = self.input_terminal();
        self.shown = None;
        self.display.leave();
        left
    }

    /// Terminal, якому належить ввід (ST-3.1a): показаний на весь екран чи
    /// в strip з командою. Про terminal питають тут; `shown()` — лише рендер
    /// і переходи між screens.
    pub(crate) fn input_terminal(&self) -> Option<ShellScreen> {
        self.display.input_terminal(self.shown())
    }

    /// Екрани Shell layer: Shell'и, Runs (якщо відкрито), Run screens
    /// (SL-6.4). Порядок — за часом відкриття: Shell'и, Runs, Run screens.
    pub(crate) fn items(&self) -> Vec<ShellScreen> {
        let shells = self.shells.ids().into_iter().map(ShellScreen::Shell);
        let runs = self.runs_open.then_some(ShellScreen::Runs);
        let run_screens = self.runs.list.iter().map(|run| run.id()).filter(|id| self.run_screen(*id)).map(ShellScreen::Run);
        shells.chain(runs).chain(run_screens).collect()
    }

    /// Останній показаний екран, що ще є; `None` — жодного (усе закрито).
    pub(crate) fn last(&self) -> Option<ShellScreen> {
        let items = self.items();
        self.trail.iter().rev().find(|screen| items.contains(screen)).copied().or_else(|| items.first().copied())
    }

    /// Вільний Shell, показаний останнім; не показували жодного — перший
    /// вільний.
    pub(crate) fn free_shell(&self) -> Option<u64> {
        let free = |id: &u64| self.shells.get(*id).is_some_and(crate::shells::ShellView::free);
        let seen = self.trail.iter().rev().filter_map(|screen| match screen {
            ShellScreen::Shell(id) => Some(*id),
            _ => None,
        });
        seen.chain(self.shells.ids()).find(free)
    }

    /// Скільки нижніх рядків вікна в Code layer займає strip (ST-3.5): вікно
    /// бере висоту лише тут і саме нічого не вирішує (ST-2.2); згладжування
    /// росту, якщо його колись робитимуть, — теж тут (ST-3.8). Поки показу
    /// команди нема, це strip у спокої (ST-3.3): один рядок під Panels — як
    /// командний рядок MC, нуль без Command prompt — як у MC панелі без
    /// командного рядка на весь екран (`layout.c:816–817`), і нуль під
    /// Viewer, Editor і Diff — рядка під ними нема.
    ///
    /// Висоту дає модель показу (`Display::strip_rows`); strip, що в спокої
    /// має нуль рядків, займає рядок-повідомлення, поки є питання Run, чий
    /// terminal не показано (ST-3.3).
    pub(crate) fn strip_rows(&self, room: Room) -> usize {
        self.display.strip_rows(self.shown(), room, self.question_notice().is_some())
    }

    /// Рядки strip у спокої (ST-3.5) — без команди й паузи, хоч би що зараз
    /// показано: від них панель рахує вікно списку (ST-2.3).
    pub(crate) fn strip_rest_rows(&self, room: Room) -> usize {
        room.rest(self.question_notice().is_some())
    }

    /// Shell закрито: прибрати з траси; Prompt він відпускає на найближчому
    /// `settle` (правило 5).
    pub(crate) fn shell_closed(&mut self, id: u64) {
        self.trail.retain(|screen| *screen != ShellScreen::Shell(id));
        // Закритий screen знімає показ (ST-3.2).
        self.display.closed(ShellScreen::Shell(id));
    }

    /// Run, чиє питання стоїть на місці Prompt (SH-8.8): перший, що питає й
    /// не відкладений, чий terminal не показаний ні в strip, ні на весь
    /// екран (ST-4.9), — коли Prompt порожній.
    pub(crate) fn question(&self, prompt_empty: bool) -> Option<u64> {
        if !prompt_empty {
            return None;
        }
        let shown = self.input_terminal();
        self.runs
            .list
            .iter()
            .find(|run| shown != Some(ShellScreen::Run(run.id())) && run.facts().open_question().is_some())
            .map(|run| run.id())
    }

    /// Run, чиє питання видно в рядку-повідомленні strip, що в спокої має
    /// нуль рядків (ST-3.3, ST-4.9): Run питає (і відкладене Esc теж), а
    /// його terminal не показаний ні в strip, ні на весь екран. Рядок лише
    /// повідомляє: поля відповіді нема, набору він не бере.
    pub(crate) fn question_notice(&self) -> Option<u64> {
        let shown = self.input_terminal();
        self.runs.list.iter().find(|run| shown != Some(ShellScreen::Run(run.id())) && run.facts().asking().is_some()).map(|run| run.id())
    }

    /// Чи чекає відповіді Run, якого людина зараз не бачить (SH-8.5a): його
    /// terminal не показаний ні в strip, ні на весь екран (ST-4.9).
    /// Shell, чия програма чекає вводу, — так само, як Run (R-202).
    pub(crate) fn waits_unseen(&self) -> bool {
        let shown = self.input_terminal();
        let runs = self.runs.list.iter().any(|run| {
            shown != Some(ShellScreen::Run(run.id())) && run.running() && matches!(run.state(), mc_session::run::RunState::Waiting | mc_session::run::RunState::Reading)
        });
        runs || self.shells.list.iter().any(|shell| shown != Some(ShellScreen::Shell(shell.id())) && shell.busy() && shell.waiting().is_some())
    }

    pub(crate) fn main_log(&self) -> &MainLog {
        &self.main_log
    }

    pub(crate) fn main_log_mut(&mut self) -> &mut MainLog {
        &mut self.main_log
    }
}

/// Модель показу команди (ST-3 – ST-5) — чиста, без GPUI. Shell layer знає,
/// як його видно, і відповідає вікну, скільки рядків займає strip; кожен
/// перехід повертає, що вікну зробити (`Go`), а показ на весь екран і фокус
/// вікно виконує саме, як `show_shell_screen` і `return_to` (ST-3.7).
mod show {
    use super::{Room, ShellLayer};
    use crate::runs::ShellScreen;

    /// Екран Code layer, з якого людина запускала (ST-6.6): щоб на старті
    /// перевірити, що вона досі там.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum CodeAt {
        Panels,
        /// Screen Code layer за номером (`Screens`): Viewer, Editor, Diff.
        Screen(u64),
        /// Людина в strip з командою цього terminal (ST-7.2): запуск звідси
        /// заміняє показ, а запуск, підготовлений деінде, — ні (shown SH-4.5,
        /// R-138).
        Strip(ShellScreen),
    }

    /// Звідки запущено команду і куди повертає перша клавіша після кінця
    /// (ST-3.2, ST-6.6) — за layer, а не пласким переліком місць.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Back {
        /// Code layer. Свій екран він пам'ятає сам, тож повертає перша
        /// клавіша в layer, а екран потрібен лише для перевірки на старті.
        Code(CodeAt),
        /// Screen Shell layer, на якому людина: Runs чи screen Shell. Тут
        /// screens рівноправні, тож повертає перша клавіша на сам screen.
        Shell(ShellScreen),
        /// Нікуди: запуски не від людини (ST-4.7) — chat, підхоплені.
        Nowhere,
    }

    /// Де видно команду (ST-3.1, ST-3.2).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Place {
        /// У strip; `away` — людина пішла в Code layer (Ctl-o, F1), а
        /// команда працює далі, і strip у спокої (ST-4.3).
        Strip { away: bool },
        /// На весь екран — mode Shell (ST-3.6, ST-4.5, ST-4.6). Чи людина
        /// на ньому, каже показаний screen.
        Full,
        /// Пауза в strip: команда скінчилась, її рядки стоять до першої
        /// клавіші (ST-5.2, ST-5.5).
        StripPause,
        /// Пауза на весь екран (ST-5.4).
        FullPause,
    }

    /// Що terminal команди каже показу (ST-3.4, ST-3.6). Рахує сам terminal
    /// (`ShellView`, `RunView`): лише він тримає свою сітку.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Fit {
        /// Рядки команди: від рядка команди до рядка курсора (ST-3.4); у Run
        /// — разом із рядком команди, у паузі Shell — разом із новим
        /// запрошенням.
        pub rows: usize,
        /// Програма взяла альтернативний екран (подія `screen`).
        pub alt: bool,
        /// Програма малює вище рядка команди: курсор піднявся над ним чи
        /// рядок команди стерто (`clear`); у Run — стерто екран чи курсор
        /// вище за найнижчий рядок виводу, що вже був у strip (ST-3.6).
        pub escaped: bool,
    }

    /// Кінець команди очима показу (ST-5.1).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct End {
        /// Є що показати — правила показу SH-8.3: для Run — над кодом і
        /// рядками виводу, для Shell — над виводом між запрошеннями, разом із
        /// рядком, який bash не виконав (PT-3.26). Тихий Run — лише код не 0,
        /// хоч би Runs був закритий; тоді ще й повідомлення (ST-5.6, SL-10.3).
        pub show: bool,
        /// Тихий Run (`Launch.quiet`, CM-5.5).
        pub quiet: bool,
    }

    /// Показ команди — одне значення Shell layer (ST-3.2).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct Showing {
        /// Terminal команди: screen Shell чи Run screen.
        pub screen: ShellScreen,
        pub back: Back,
        pub place: Place,
        /// Останнє, що terminal сказав про рядки команди.
        pub fit: Fit,
    }

    /// Що вікну зробити після переходу (ST-3.7).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Go {
        /// Нічого, крім перемалювати: висоту strip вікно бере на кадрі.
        Stay,
        /// Людина в terminal команди в strip: екран Code layer лишається,
        /// клавіатура — terminal (ST-4.1, ST-4.4, ST-7.1).
        Strip,
        /// Screen Shell layer на весь екран, людина в ньому
        /// (`show_shell_screen`): terminal, що переріс strip (ST-3.6), Run
        /// screen запуску з Runs (ST-4.6), current screen (ST-4.4), `back`
        /// після кінця (ST-5.4).
        Show(ShellScreen),
        /// Людина — у Code layer, на екрані, який він пам'ятає (ST-5.2,
        /// ST-5.4).
        Code,
        /// Показаний Run screen зник: людина на попередньому screen траси
        /// (ST-5.4, SL-6.3), його дає `shown()`.
        Trail,
    }

    /// Перша клавіша чи клік (ST-5.3, ST-5.4).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Key {
        /// Паузи нема: клавіша діє, як завжди.
        Pass,
        /// Пауза знята. `ended` — terminal паузи: Run screen зникає, screen
        /// Shell лишається (ST-5.4). `go` — куди людині: `Stay` — пауза була
        /// в strip, людина вже там, де клавіша діє, тож клавіша не з'їдена й
        /// діє одразу (ST-5.3); інакше — перехід, а клавіша — новому кадру з
        /// новим контекстом keymap (ST-5.4).
        Released { ended: ShellScreen, go: Go },
    }

    /// Що в strip, поки людина в Code layer (ST-3.1).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum StripState {
        /// Strip у спокої (ST-3.3).
        Rest,
        /// Рядки команди, і людина в її terminal (ST-4.2).
        Command(ShellScreen),
        /// Пауза: рядки скінченої команди до першої клавіші (ST-5.2).
        Pause(ShellScreen),
    }

    /// Модель показу: показ команди (один на вікно, ST-3.2) і Run screen без
    /// показу, що стоїть після кінця. Входи — показаний на весь екран screen
    /// (`shown`), рядки команди (`Fit`) і вікно (`Room`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Display {
        showing: Option<Showing>,
        /// Run screen без показу, на який людина прийшла сама і який
        /// скінчився з чим показати: стоїть до першої клавіші (ST-5.4,
        /// третій випадок).
        linger: Option<ShellScreen>,
    }

    impl Display {
        pub(crate) fn showing(&self) -> Option<Showing> {
            self.showing
        }

        /// Людина в terminal команди в strip — його screen.
        pub(crate) fn in_strip(&self) -> Option<ShellScreen> {
            match self.showing {
                Some(Showing { screen, place: Place::Strip { away: false }, .. }) => Some(screen),
                _ => None,
            }
        }

        /// Terminal, якому належить ввід (ST-3.1a): показаний на весь екран
        /// чи в strip з командою.
        pub(crate) fn input_terminal(&self, shown: Option<ShellScreen>) -> Option<ShellScreen> {
            shown.or(self.in_strip())
        }

        /// Що в strip (ST-3.1). У Shell layer strip нема (ST-2.5), і він
        /// там у спокої: таким його застане повернення в Code layer.
        pub(crate) fn strip(&self, shown: Option<ShellScreen>) -> StripState {
            match self.showing {
                Some(Showing { screen, place: Place::Strip { away: false }, .. }) => StripState::Command(screen),
                Some(Showing { screen, place: Place::StripPause, .. }) if shown.is_none() => StripState::Pause(screen),
                _ => StripState::Rest,
            }
        }

        /// Замовлення висоти strip (ST-3.5): у спокої — `Room::rest`; з
        /// командою — її рядки; у паузі — рядки команди й рядок спокою під
        /// ними. Для Shell рядок спокою під Panels — його нове запрошення,
        /// яким рядки команди кінчаються, тож окремо він не додається — лише
        /// рядки, на які Prompt виріс (SH-7.13); для
        /// Run — окремий рядок. Більше за місткість strip не буває: те, що не
        /// влазить, обрізається згори (ST-5.5).
        pub(crate) fn strip_rows(&self, shown: Option<ShellScreen>, room: Room, question: bool) -> usize {
            let rest = room.rest(question);
            let Some(showing) = self.showing else { return rest };
            match self.strip(shown) {
                StripState::Rest => rest,
                StripState::Command(_) => showing.fit.rows.min(room.capacity()),
                StripState::Pause(screen) => {
                    let extra = match screen {
                        ShellScreen::Shell(_) if room.code.prompt_row() => rest.saturating_sub(1),
                        _ => rest,
                    };
                    (showing.fit.rows + extra).min(room.capacity()).max(rest)
                }
            }
        }

        /// Людина в terminal команди, що має показ: у strip, на весь екран чи
        /// перед паузою. Чужий запуск такого показу не заміняє.
        fn engaged(&self, shown: Option<ShellScreen>) -> bool {
            self.showing.is_some_and(|showing| match showing.place {
                Place::Strip { away } => !away,
                Place::StripPause => shown.is_none(),
                Place::Full | Place::FullPause => shown == Some(showing.screen),
            })
        }

        /// Команда стартувала (ST-4.1, ST-4.6, ST-4.7): `back` — звідки
        /// запускали (параметр запуску), `here` — де людина зараз. З Code
        /// layer команда починає в strip, з Shell layer — на весь екран. Зі
        /// screen Shell вона йде в тому самому terminal, і нічого не
        /// міняється; тихий Run і запуски не від людини показу не мають.
        ///
        /// Людина, що вже пішла, поки запуск готувався, показу не бачить:
        /// він стає з позначкою «людина пішла», тож питання — на місці Prompt
        /// (ST-4.9), а кінець — за ST-5.5. Показу, в terminal якого людина
        /// зараз, такий запуск не заміняє.
        pub(crate) fn launch(&mut self, screen: ShellScreen, back: Back, here: Back, quiet: bool, fit: Fit, shown: Option<ShellScreen>) -> Go {
            if quiet || back == Back::Nowhere || back == Back::Shell(screen) {
                return Go::Stay;
            }
            let there = back == here;
            if !there && self.engaged(shown) {
                return Go::Stay;
            }
            let place = match back {
                Back::Code(_) => Place::Strip { away: !there },
                _ => Place::Full,
            };
            self.showing = Some(Showing { screen, back, place, fit });
            match place {
                Place::Strip { away: false } => Go::Strip,
                Place::Full if there => Go::Show(screen),
                _ => Go::Stay,
            }
        }

        /// Кадр terminal команди чи подія `screen` (ST-3.6): нові рядки
        /// команди; strip, у якому людина, переростає на весь екран.
        pub(crate) fn frame(&mut self, screen: ShellScreen, fit: Fit, room: Room) -> Go {
            let Some(showing) = self.showing.as_mut().filter(|showing| showing.screen == screen) else { return Go::Stay };
            showing.fit = fit;
            // Пауза лише оновлює рядки (кадр із новим запрошенням приходить
            // після події кінця), а на весь екран не переходить (ST-12.14).
            if matches!(showing.place, Place::StripPause | Place::FullPause) {
                return Go::Stay;
            }
            self.outgrow(room)
        }

        /// Вікно змінило розмір чи екран Code layer (ST-3.6).
        pub(crate) fn resize(&mut self, room: Room) -> Go {
            self.outgrow(room)
        }

        /// Strip з командою, у якому людина, переріс (ST-3.6): більше рядків,
        /// ніж місткість, альтернативний екран чи кадр вище рядка команди.
        /// Тоді — на весь екран, і назад у strip ця команда не повертається
        /// (ST-12.4). Strip, якого не видно, не переростає.
        fn outgrow(&mut self, room: Room) -> Go {
            match self.showing.as_mut() {
                Some(showing) if showing.place == (Place::Strip { away: false }) && !fits(showing.fit, room) => {
                    showing.place = Place::Full;
                    Go::Show(showing.screen)
                }
                _ => Go::Stay,
            }
        }

        /// Людина пішла в Code layer — Ctl-o, F1, F3, F4, F12, клік над
        /// strip (ST-4.3, ST-4.5, ST-7.4): команда працює далі, strip у
        /// спокої. `true` — людина була в strip з командою.
        pub(crate) fn leave(&mut self) -> bool {
            match self.showing.as_mut() {
                Some(showing) if showing.place == (Place::Strip { away: false }) => {
                    showing.place = Place::Strip { away: true };
                    true
                }
                _ => false,
            }
        }

        /// Людина на весь екран у Shell layer (будь-який screen): команду зі
        /// strip, повернувшись на її screen, далі видно на весь екран (ST-4.5).
        pub(crate) fn on_show(&mut self) {
            if let Some(showing) = self.showing.as_mut()
                && matches!(showing.place, Place::Strip { .. })
            {
                showing.place = Place::Full;
            }
        }

        /// Ctl-o чи F2 з Code layer — на current screen на весь екран
        /// (ST-4.4), як у MC Ctl-o веде в subshell. Strip — лише показ
        /// команди одразу після запуску: Ctl-o — явне «дивитись команду», і
        /// повернення в strip замкнуло б коло strip → панелі → strip, з якого
        /// команду, що влазить, на весь екран не відкрити. Показ команди, з
        /// якої людина пішла, далі видно на весь екран (`on_show`).
        pub(crate) fn return_to_current(&mut self, current: Option<ShellScreen>) -> Go {
            match current {
                Some(current) => Go::Show(current),
                None => Go::Stay,
            }
        }

        /// Команда скінчилась (розділ 5); `fit` — її останні рядки. Кінець
        /// удруге нічого не робить (RM-1.5).
        pub(crate) fn finish(&mut self, screen: ShellScreen, end: End, fit: Fit, shown: Option<ShellScreen>) -> Go {
            let Some(showing) = self.showing.filter(|showing| showing.screen == screen) else {
                return self.finish_unshown(screen, end, fit, shown);
            };
            let from_code = matches!(showing.back, Back::Code(_));
            let (place, go) = match showing.place {
                // Людина в strip (ST-5.2): є що показати — пауза в strip;
                // інакше одразу спокій. Людина вже в Code layer.
                Place::Strip { away: false } => (end.show.then_some(Place::StripPause), Go::Code),
                // Людина на весь екран на ній (ST-5.4).
                Place::Full if shown == Some(screen) => match end.show {
                    true => (Some(Place::FullPause), Go::Stay),
                    false => (None, back_go(showing.back)),
                },
                // Людина пішла (ST-5.5): з Code layer, і людина в Code layer, —
                // пауза в strip, а не на весь екран (ST-12.14); людина в Shell
                // layer чи команда з Shell layer — нічого.
                Place::Strip { away: true } | Place::Full => ((from_code && shown.is_none() && end.show).then_some(Place::StripPause), Go::Stay),
                Place::StripPause | Place::FullPause => return Go::Stay,
            };
            self.showing = place.map(|place| Showing { place, fit, ..showing });
            go
        }

        /// Кінець команди без показу (ST-5.4, ST-5.6). Людина на її Run
        /// screen, і є що показати, — screen стоїть до першої клавіші; нема
        /// що — зникає. Screen Shell лишається звичайним screen. Тихий Run з
        /// чим показати, поки людина в Code layer і strip у спокої, — пауза
        /// в strip.
        fn finish_unshown(&mut self, screen: ShellScreen, end: End, fit: Fit, shown: Option<ShellScreen>) -> Go {
            if shown == Some(screen) {
                return match screen {
                    ShellScreen::Run(_) if end.show => {
                        self.linger = Some(screen);
                        Go::Stay
                    }
                    ShellScreen::Run(_) => Go::Trail,
                    _ => Go::Stay,
                };
            }
            // Показ живої команди (у strip чи на весь екран, з якого людина
            // пішла) тихий Run не заміняє: показ заміняє лише нова команда
            // (ST-3.2), а вивід тихого лишається записом у Runs (ST-5.6).
            // Пауза на весь екран, з якої людина вже пішла, нічого не тримає.
            let free = matches!(self.showing.map(|showing| showing.place), None | Some(Place::FullPause));
            if end.quiet && end.show && shown.is_none() && free {
                self.showing = Some(Showing { screen, back: Back::Nowhere, place: Place::StripPause, fit });
            }
            Go::Stay
        }

        /// Перша клавіша чи клік (ST-5.3, ST-5.4): у паузі — повертає й
        /// діє.
        pub(crate) fn first_key(&mut self, shown: Option<ShellScreen>) -> Key {
            if let Some(showing) = self.showing {
                let go = match showing.place {
                    Place::StripPause if shown.is_none() => Some(Go::Stay),
                    Place::FullPause if shown == Some(showing.screen) => Some(back_go(showing.back)),
                    _ => None,
                };
                if let Some(go) = go {
                    self.showing = None;
                    return Key::Released { ended: showing.screen, go };
                }
            }
            match self.linger {
                Some(ended) if shown == Some(ended) => {
                    self.linger = None;
                    Key::Released { ended, go: Go::Trail }
                }
                _ => Key::Pass,
            }
        }

        /// Terminal стоїть у паузі: Run screen живе до першої клавіші
        /// (ST-4.8, ST-5.4).
        pub(crate) fn paused(&self, screen: ShellScreen) -> bool {
            self.linger == Some(screen) || self.showing.is_some_and(|showing| showing.screen == screen && matches!(showing.place, Place::StripPause | Place::FullPause))
        }

        /// Screen закрито: його показ зникає (ST-3.2).
        pub(crate) fn closed(&mut self, screen: ShellScreen) {
            if self.showing.is_some_and(|showing| showing.screen == screen) {
                self.showing = None;
            }
            if self.linger == Some(screen) {
                self.linger = None;
            }
        }
    }

    /// Рядки команди влазять у strip (ST-3.6).
    fn fits(fit: Fit, room: Room) -> bool {
        !fit.alt && !fit.escaped && fit.rows <= room.capacity()
    }

    /// Куди повертає кінець (ST-5.4): у Code layer, на screen Shell layer,
    /// звідки запускали; нікуди — на попередній у трасі.
    fn back_go(back: Back) -> Go {
        match back {
            Back::Code(_) => Go::Code,
            Back::Shell(screen) => Go::Show(screen),
            Back::Nowhere => Go::Trail,
        }
    }

    /// Переходи показу для вікна (ST-11.1): модель із показаним screen і
    /// трасою Shell layer.
    impl ShellLayer {
        pub(crate) fn showing(&self) -> Option<Showing> {
            self.display.showing()
        }

        /// Що в strip (ST-3.1): що малювати під екраном Code layer.
        pub(crate) fn strip_state(&self) -> StripState {
            self.display.strip(self.shown())
        }

        /// Команда стартувала (ST-4.1, ST-4.6): показ і current screen. Команда
        /// з показом у Code layer стає current screen без показу на весь
        /// екран (SL-6.3, «Команда з-під Panels»); на весь екран current
        /// screen ставить `show`.
        pub(crate) fn command_launched(&mut self, screen: ShellScreen, back: Back, here: Back, quiet: bool, fit: Fit) -> Go {
            let shown = self.shown();
            let go = self.display.launch(screen, back, here, quiet, fit, shown);
            // Current screen — terminal команди з Code layer (SL-6.3, SL-8.3), і
            // тоді, коли показу вона не дістала: людина в terminal іншої
            // команди (DR-424, ST-4.1).
            let from_code = !quiet && matches!(back, Back::Code(_));
            if shown.is_none() && (from_code || self.display.showing().is_some_and(|showing| showing.screen == screen)) {
                self.push_trail(screen);
            }
            self.seen();
            go
        }

        /// Кадр terminal чи подія `screen` (ST-3.6).
        pub(crate) fn command_frame(&mut self, screen: ShellScreen, fit: Fit, room: Room) -> Go {
            self.display.frame(screen, fit, room)
        }

        /// Вікно змінило розмір (ST-3.6).
        pub(crate) fn window_resized(&mut self, room: Room) -> Go {
            self.display.resize(room)
        }

        /// Ctl-o чи F2 з Code layer (ST-4.4).
        pub(crate) fn return_to_current(&mut self) -> Go {
            let current = self.last();
            let go = self.display.return_to_current(current);
            self.seen();
            go
        }

        /// Команда скінчилась (розділ 5).
        pub(crate) fn command_finished(&mut self, screen: ShellScreen, end: End, fit: Fit) -> Go {
            let shown = self.shown();
            self.display.finish(screen, end, fit, shown)
        }

        /// Перша клавіша чи клік (ST-5.3, ST-5.4).
        pub(crate) fn first_key(&mut self) -> Key {
            let shown = self.shown();
            self.display.first_key(shown)
        }

        /// Terminal у паузі (ST-5.4).
        pub(crate) fn paused(&self, screen: ShellScreen) -> bool {
            self.display.paused(screen)
        }

        /// Run screen закрито (ST-3.2); screen Shell — `shell_closed`.
        pub(crate) fn screen_closed(&mut self, screen: ShellScreen) {
            self.display.closed(screen);
        }
    }
}

use show::Display;
pub(crate) use show::{Back, CodeAt, End, Fit, Go, Key, StripState};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Стан бекендів для моделі: номер Shell → вільний; Parent — Runs відкрито.
    struct World {
        shells: HashMap<u64, bool>,
        runs: bool,
    }

    impl World {
        fn new(shells: &[(u64, bool)], runs: bool) -> Self {
            Self { shells: shells.iter().copied().collect(), runs }
        }

        fn state(&self) -> impl Fn(Backend) -> Option<bool> + '_ {
            |backend| match backend {
                Backend::Shell(id) => self.shells.get(&id).copied(),
                Backend::Parent => self.runs.then_some(true),
            }
        }
    }

    const SHELL1: ShellScreen = ShellScreen::Shell(1);
    const SHELL2: ShellScreen = ShellScreen::Shell(2);

    /// SL-6.3, «Старт»: перший Shell захоплює Prompt, коли вільний; поки
    /// стартує — ніхто.
    #[test]
    fn старт() {
        let mut capture = Capture::default();
        let starting = World::new(&[(1, false)], false);
        capture.settle(None, Some(SHELL1), true, starting.state());
        assert_eq!(capture.holder(), None);
        let free = World::new(&[(1, true)], false);
        assert!(capture.settle(None, Some(SHELL1), true, free.state()));
        assert_eq!(capture.holder(), Some(Backend::Shell(1)));
        assert_eq!(capture.at(None, true, free.state()), Some(PromptAt::Panels));
    }

    /// «Показано screen вільного бекенду → holder — цей бекенд» (R-06): Prompt
    /// тримав Shell 2, Ctl-[ на вільний Shell 1 — тепер Shell 1.
    #[test]
    fn показ_вільного_бекенду_захоплює() {
        let world = World::new(&[(1, true), (2, true)], true);
        let mut capture = Capture::default();
        capture.fresh(Backend::Shell(2));
        capture.settle(Some(SHELL1), Some(SHELL1), false, world.state());
        assert_eq!(capture.holder(), Some(Backend::Shell(1)));
        assert_eq!(capture.at(Some(SHELL1), false, world.state()), Some(PromptAt::Shell(1)));
        // Runs — Parent.
        capture.settle(Some(ShellScreen::Runs), Some(ShellScreen::Runs), false, world.state());
        assert_eq!(capture.holder(), Some(Backend::Parent));
        assert_eq!(capture.at(Some(ShellScreen::Runs), false, world.state()), Some(PromptAt::Runs));
        assert_eq!(capture.at(Some(SHELL1), false, world.state()), None, "Prompt Parent не на screen Shell");
    }

    /// «Показано screen зайнятого бекенду → без змін», і Prompt на ньому
    /// схований; «бекенд звільнився, його screen показано → цей бекенд».
    #[test]
    fn зайнятий_не_бере_звільнений_бере() {
        let mut capture = Capture::default();
        capture.fresh(Backend::Shell(1));
        let busy2 = World::new(&[(1, true), (2, false)], false);
        assert!(!capture.settle(Some(SHELL2), Some(SHELL2), false, busy2.state()));
        assert_eq!(capture.holder(), Some(Backend::Shell(1)));
        assert_eq!(capture.at(Some(SHELL2), false, busy2.state()), None);
        let free2 = World::new(&[(1, true), (2, true)], false);
        assert!(capture.settle(Some(SHELL2), Some(SHELL2), false, free2.state()));
        assert_eq!(capture.holder(), Some(Backend::Shell(2)));
    }

    /// «Бекенд звільнився, його screen не показано → без змін»; зайнятий
    /// holder Prompt не віддає (правило 4), а під Panels Prompt схований (R-19).
    #[test]
    fn зайнятий_holder_ховає_prompt_під_panels() {
        let mut capture = Capture::default();
        capture.fresh(Backend::Shell(1));
        let busy = World::new(&[(1, false), (2, true)], false);
        capture.settle(None, Some(SHELL1), true, busy.state());
        assert_eq!(capture.holder(), Some(Backend::Shell(1)));
        assert_eq!(capture.at(None, true, busy.state()), None, "клавіші — панелям");
        assert!(!capture.free(busy.state()));
        // Shell 2 звільнився деінде: його не видно — без змін.
        capture.settle(Some(ShellScreen::Run(7)), Some(ShellScreen::Run(7)), false, busy.state());
        assert_eq!(capture.holder(), Some(Backend::Shell(1)), "Run screen — не screen бекенду");
    }

    /// F12 і Sht-F12 (правило 3); Sht-F12 — Parent.
    #[test]
    fn fresh_і_superfresh() {
        let world = World::new(&[(1, true), (3, true)], true);
        let mut capture = Capture::default();
        capture.fresh(Backend::Shell(3));
        capture.settle(Some(ShellScreen::Shell(3)), Some(ShellScreen::Shell(3)), false, world.state());
        assert_eq!(capture.holder(), Some(Backend::Shell(3)));
        capture.fresh(Backend::Parent);
        capture.settle(Some(ShellScreen::Runs), Some(ShellScreen::Runs), false, world.state());
        assert_eq!(capture.holder(), Some(Backend::Parent));
    }

    /// «Бекенд закрито → ніхто, якщо закрито holder; далі правило 2»: під
    /// Panels — низ current screen, тож вільний Shell 1 бере Prompt.
    #[test]
    fn закритий_відпускає() {
        let mut capture = Capture::default();
        capture.fresh(Backend::Shell(2));
        let closed = World::new(&[(1, true)], false);
        assert!(capture.settle(None, Some(SHELL1), true, closed.state()));
        assert_eq!(capture.holder(), Some(Backend::Shell(1)));
        // Закрито все: Prompt ніхто не тримає.
        let none = World::new(&[], false);
        capture.settle(None, None, true, none.state());
        assert_eq!(capture.holder(), None);
        assert_eq!(capture.at(None, true, none.state()), None);
        // Runs закрито: Parent відпускає.
        let mut capture = Capture::default();
        capture.fresh(Backend::Parent);
        capture.settle(None, None, true, none.state());
        assert_eq!(capture.holder(), None);
    }

    /// PRD §39.7: з-під Panels пішов `make` у Shell 1 (зайнятий), людина
    /// відкрила Runs Sht-F12, повернулась на панелі — Prompt у Parent;
    /// `make` скінчився — Prompt лишається в Parent, бо Shell 1 не показано.
    #[test]
    fn сценарій_make_і_runs() {
        let mut capture = Capture::default();
        capture.fresh(Backend::Shell(1));
        let busy = World::new(&[(1, false)], true);
        capture.fresh(Backend::Parent);
        capture.settle(Some(ShellScreen::Runs), Some(ShellScreen::Runs), false, busy.state());
        capture.settle(None, Some(ShellScreen::Runs), true, busy.state());
        assert_eq!(capture.holder(), Some(Backend::Parent));
        let free = World::new(&[(1, true)], true);
        capture.settle(None, Some(ShellScreen::Runs), true, free.state());
        assert_eq!(capture.holder(), Some(Backend::Parent));
        assert_eq!(capture.at(None, true, free.state()), Some(PromptAt::Panels));
    }

    const PANELS: CodeScreen = CodeScreen::Panels { command_prompt: true, horizontal: false };
    const NO_PROMPT: CodeScreen = CodeScreen::Panels { command_prompt: false, horizontal: false };

    /// ST-10.1, «strip і Panels ділять рядки», у спокої (ST-2.2, ST-3.3):
    /// вікно 30 рядків — strip 1, Panels 29; без Command prompt — 0 і 30; під
    /// Viewer і Editor — 0; сума завжди дорівнює рядкам вікна.
    #[test]
    fn strip_і_panels_ділять_рядки_у_спокої() {
        use crate::navigation::code_screen_rows;
        let layer = ShellLayer::default();
        let split = |code| {
            let strip = layer.strip_rows(Room::new(code, 30));
            (strip, code_screen_rows(30, strip))
        };
        assert_eq!(split(PANELS), (1, 29));
        assert_eq!(split(NO_PROMPT), (0, 30));
        assert_eq!(split(CodeScreen::File), (0, 30));
        for rows in 0..=60 {
            for code in [PANELS, NO_PROMPT, CodeScreen::File] {
                let strip = layer.strip_rows(Room::new(code, rows));
                assert_eq!(strip + code_screen_rows(rows, strip), rows, "{code:?}, вікно {rows}");
            }
        }
    }

    /// ST-10.1, ST-2.4: у спокої Panels не нижчі за мінімум MC (`MINHEIGHT`
    /// на панель, `layout.c:117`) при вертикальному й горизонтальному поділі,
    /// хоч би яку висоту верхньої панелі задано.
    #[test]
    fn panels_у_спокої_не_нижчі_за_мінімум() {
        use crate::navigation::{code_screen_rows, panel_rect_for};
        use crate::Side;
        use mc_config::Layout;
        use crate::navigation::PANEL_MINHEIGHT as MINHEIGHT;
        let layer = ShellLayer::default();
        let lines = code_screen_rows(30, layer.strip_rows(Room::new(PANELS, 30)));
        let vertical = Layout::default();
        for side in [Side::Left, Side::Right] {
            assert_eq!(panel_rect_for(&vertical, false, side, 80, lines).3, 29);
        }
        for top_panel_size in [0, 1, 14, 28, 100] {
            let horizontal = Layout { vertical_split: false, horizontal_equal: false, top_panel_size, ..Layout::default() };
            let (top, bottom) = (panel_rect_for(&horizontal, false, Side::Left, 80, lines), panel_rect_for(&horizontal, false, Side::Right, 80, lines));
            assert!(top.3 >= MINHEIGHT && bottom.3 >= MINHEIGHT, "верхня {top_panel_size}: {top:?} {bottom:?}");
            assert_eq!(top.3 + bottom.3, lines);
        }
    }

    // Модель показу (ST-10.1): рядки команди й розмір вікна — вхід, переходи
    // `Go` виконує вікно-заглушка так само, як `McShell` (ST-3.7).

    use super::show::{Back, CodeAt, Display, End, Fit, Go, Key, Place, StripState};

    const FILE: CodeScreen = CodeScreen::File;
    const HORIZONTAL: CodeScreen = CodeScreen::Panels { command_prompt: true, horizontal: true };
    const RUN5: ShellScreen = ShellScreen::Run(5);
    const RUN6: ShellScreen = ShellScreen::Run(6);
    const RUNS: ShellScreen = ShellScreen::Runs;
    const FROM_PANELS: Back = Back::Code(CodeAt::Panels);
    const FROM_EDITOR: Back = Back::Code(CodeAt::Screen(3));
    const FROM_RUNS: Back = Back::Shell(ShellScreen::Runs);

    fn lines(rows: usize) -> Fit {
        Fit { rows, ..Fit::default() }
    }

    fn shown_end(show: bool) -> End {
        End { show, quiet: false }
    }

    /// Вікно для моделі показу: що на весь екран, екран Code layer, рядки
    /// вікна й попередній screen траси.
    struct Win {
        display: Display,
        shown: Option<ShellScreen>,
        room: Room,
        trail: Option<ShellScreen>,
    }

    impl Win {
        fn new(code: CodeScreen, rows: usize) -> Self {
            Self { display: Display::default(), shown: None, room: Room::new(code, rows), trail: None }
        }

        /// Виконати перехід, як вікно: `show_shell_screen`, `hide`.
        fn apply(&mut self, go: Go) -> Go {
            match go {
                Go::Show(screen) => self.show(screen),
                Go::Code => self.hide(),
                Go::Trail => self.shown = self.trail,
                Go::Stay | Go::Strip => {}
            }
            go
        }

        /// Screen Shell layer на весь екран (`ShellLayer::show`): F2, Ctl-[.
        fn show(&mut self, screen: ShellScreen) {
            self.shown = Some(screen);
            self.display.on_show();
        }

        /// Ctl-o, F1 (`ShellLayer::hide`).
        fn hide(&mut self) {
            self.shown = None;
            self.display.leave();
        }

        /// Де людина: екран Code layer чи screen Shell layer.
        fn here(&self) -> Back {
            match (self.shown, self.room.code) {
                (Some(screen), _) => Back::Shell(screen),
                (None, _) if let Some(screen) = self.display.in_strip() => Back::Code(CodeAt::Strip(screen)),
                (None, CodeScreen::File) => FROM_EDITOR,
                (None, CodeScreen::Panels { .. }) => FROM_PANELS,
            }
        }

        fn launch(&mut self, screen: ShellScreen, back: Back, fit: Fit) -> Go {
            let go = self.display.launch(screen, back, self.here(), false, fit, self.shown);
            self.apply(go)
        }

        fn frame(&mut self, screen: ShellScreen, fit: Fit) -> Go {
            let go = self.display.frame(screen, fit, self.room);
            self.apply(go)
        }

        fn resize(&mut self, rows: usize) -> Go {
            self.room.rows = rows;
            let go = self.display.resize(self.room);
            self.apply(go)
        }

        /// Ctl-o чи F2 з Code layer на current screen.
        fn return_to_current(&mut self, current: ShellScreen) -> Go {
            let go = self.display.return_to_current(Some(current));
            self.apply(go)
        }

        fn finish(&mut self, screen: ShellScreen, end: End, fit: Fit) -> Go {
            let go = self.display.finish(screen, end, fit, self.shown);
            self.apply(go)
        }

        fn key(&mut self) -> Key {
            let key = self.display.first_key(self.shown);
            if let Key::Released { go, .. } = key {
                self.apply(go);
            }
            key
        }

        fn strip(&self) -> usize {
            self.display.strip_rows(self.shown, self.room, false)
        }

        /// Рядки екрана Code layer над strip.
        fn code_rows(&self) -> usize {
            crate::navigation::code_screen_rows(self.room.rows, self.strip())
        }

        fn input(&self) -> Option<ShellScreen> {
            self.display.input_terminal(self.shown)
        }

        fn place(&self) -> Option<Place> {
            self.display.showing().map(|showing| showing.place)
        }
    }

    /// ST-10.1, «strip і Panels ділять рядки», з командою: вікно 30 — з
    /// командою на 5 рядків strip 5, Panels 25; під Viewer і Editor — так
    /// само 5; сума завжди дорівнює рядкам вікна.
    #[test]
    fn strip_і_panels_ділять_рядки_з_командою() {
        let mut win = Win::new(PANELS, 30);
        assert_eq!((win.strip(), win.code_rows()), (1, 29));
        assert_eq!(win.launch(SHELL1, FROM_PANELS, lines(5)), Go::Strip);
        assert_eq!((win.strip(), win.code_rows()), (5, 25));
        let mut win = Win::new(FILE, 30);
        assert_eq!(win.strip(), 0);
        assert_eq!(win.launch(RUN5, FROM_EDITOR, lines(5)), Go::Strip);
        assert_eq!((win.strip(), win.code_rows()), (5, 25));
        for rows in 0..=60 {
            for code in [PANELS, NO_PROMPT, HORIZONTAL, FILE] {
                let room = Room::new(code, rows);
                for command in 1..=room.capacity() {
                    let mut win = Win::new(code, rows);
                    win.launch(SHELL1, win.here(), lines(command));
                    assert_eq!(win.place(), Some(Place::Strip { away: false }));
                    assert_eq!(win.strip() + win.code_rows(), rows, "{code:?}, вікно {rows}, команда {command}");
                }
            }
        }
    }

    /// ST-10.1, ST-2.4: з командою Panels не нижчі за мінімум MC при
    /// вертикальному й горизонтальному поділі; strip, якому над мінімумом
    /// бракує місця, переростає.
    #[test]
    fn panels_з_командою_не_нижчі_за_мінімум() {
        use crate::navigation::{PANEL_MINHEIGHT as MINHEIGHT, panel_rect_for};
        use crate::Side;
        use mc_config::Layout;
        for rows in 2 * MINHEIGHT + 1..=60 {
            for code in [PANELS, HORIZONTAL] {
                let layout = match code {
                    HORIZONTAL => Layout { vertical_split: false, horizontal_equal: false, top_panel_size: 1, ..Layout::default() },
                    _ => Layout::default(),
                };
                for command in 1..=rows {
                    let mut win = Win::new(code, rows);
                    win.launch(SHELL1, FROM_PANELS, lines(1));
                    win.frame(SHELL1, lines(command));
                    if win.shown.is_some() {
                        continue;
                    }
                    for side in [Side::Left, Side::Right] {
                        let height = panel_rect_for(&layout, false, side, 80, win.code_rows()).3;
                        assert!(height >= MINHEIGHT, "{code:?}, вікно {rows}, команда {command}: {height}");
                    }
                }
            }
        }
        // Вікно 12 при горизонтальному поділі: Panels — 10, strip — до 2.
        let mut win = Win::new(HORIZONTAL, 12);
        win.launch(SHELL1, FROM_PANELS, lines(2));
        assert_eq!(win.code_rows(), 10);
        assert_eq!(win.frame(SHELL1, lines(3)), Go::Show(SHELL1));
    }

    /// ST-10.1, «strip росте»: кожен новий рядок команди додає рядок strip і
    /// забирає рядок у Panels.
    #[test]
    fn strip_росте() {
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(1));
        for rows in 1..=10 {
            assert_eq!(win.frame(RUN5, lines(rows)), Go::Stay);
            assert_eq!((win.strip(), win.code_rows()), (rows, 30 - rows));
            assert_eq!(win.input(), Some(RUN5), "клавіші — програмі");
        }
    }

    /// ST-10.1, «третина»: вікно 30, місткість 10 — 10 рядків лишаються в
    /// strip, 11 — на весь екран з `back` = Code layer; менше рядків,
    /// відпущений альтернативний екран і вище вікно назад не повертають.
    #[test]
    fn третина() {
        let mut win = Win::new(PANELS, 30);
        assert_eq!(win.room.capacity(), 10);
        win.launch(SHELL1, FROM_PANELS, lines(1));
        assert_eq!(win.frame(SHELL1, lines(10)), Go::Stay);
        assert_eq!(win.strip(), 10);
        assert_eq!(win.frame(SHELL1, lines(11)), Go::Show(SHELL1));
        assert_eq!(win.shown, Some(SHELL1));
        let showing = win.display.showing().unwrap();
        assert_eq!((showing.back, showing.place), (FROM_PANELS, Place::Full));
        assert_eq!(win.frame(SHELL1, lines(3)), Go::Stay);
        assert_eq!(win.resize(90), Go::Stay);
        assert_eq!(win.place(), Some(Place::Full));
        assert_eq!(win.input(), Some(SHELL1));
        // Відпущений альтернативний екран — так само.
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(1));
        win.frame(SHELL1, Fit { rows: 1, alt: true, escaped: false });
        assert_eq!(win.frame(SHELL1, lines(2)), Go::Stay);
        assert_eq!(win.place(), Some(Place::Full));
    }

    /// ST-10.1, «альтернативний екран»: подія `screen` з одним рядком
    /// команди — одразу весь екран; курсор вище рядка команди — так само;
    /// для Run стерти екран чи курсор вище за найнижчий рядок виводу, що вже
    /// був у strip, — так само, і `clear` у циклі в Run дає те саме, що в
    /// Shell.
    #[test]
    fn альтернативний_екран_і_курсор_вище() {
        for screen in [SHELL1, RUN5] {
            let mut win = Win::new(PANELS, 30);
            win.launch(screen, FROM_PANELS, lines(1));
            assert_eq!(win.frame(screen, Fit { rows: 1, alt: true, escaped: false }), Go::Show(screen), "{screen:?}");
            let mut win = Win::new(PANELS, 30);
            win.launch(screen, FROM_PANELS, lines(1));
            win.frame(screen, lines(3));
            assert_eq!(win.frame(screen, Fit { rows: 2, alt: false, escaped: true }), Go::Show(screen), "{screen:?}");
        }
        // `while :; do clear; date; sleep 1; done`: перший `clear` — весь
        // екран, і далі він там, хоч рядків щоразу один.
        let looped = |screen| {
            let mut win = Win::new(PANELS, 30);
            win.launch(screen, FROM_PANELS, lines(1));
            let mut trace = Vec::new();
            for _ in 0..3 {
                trace.push(win.frame(screen, Fit { rows: 1, alt: false, escaped: true }));
                trace.push(win.frame(screen, lines(2)));
            }
            (trace.iter().map(|step| matches!(step, Go::Show(_))).collect::<Vec<_>>(), win.place())
        };
        assert_eq!(looped(SHELL1), looped(RUN5));
        assert_eq!(looped(RUN5).1, Some(Place::Full));
    }

    /// ST-10.1, «Ctl-o»: зі strip з командою — strip у спокої, команда
    /// жива, «людина пішла»; Ctl-o чи F2 назад — команда на весь екран,
    /// хоч би її рядки й влазили в strip (як у MC); Ctl-o звідти — знову
    /// панелі, кінець — пауза на весь екран, клавіша — у Code layer.
    #[test]
    fn ctrl_o_і_назад() {
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(3));
        win.hide();
        assert_eq!(win.place(), Some(Place::Strip { away: true }));
        assert_eq!((win.strip(), win.input()), (1, None), "strip у спокої, клавіші — панелям");
        // Невидимий strip не переростає.
        assert_eq!(win.frame(SHELL1, lines(8)), Go::Stay);
        assert_eq!(win.strip(), 1);
        assert_eq!(win.return_to_current(SHELL1), Go::Show(SHELL1));
        assert_eq!((win.place(), win.shown, win.input()), (Some(Place::Full), Some(SHELL1), Some(SHELL1)));
        // Ctl-o з повного екрана — панелі, strip у спокої; Ctl-o знову —
        // весь екран, а не strip.
        win.hide();
        assert_eq!((win.place(), win.strip(), win.input()), (Some(Place::Full), 1, None));
        assert_eq!(win.return_to_current(SHELL1), Go::Show(SHELL1));
        assert_eq!(win.finish(SHELL1, shown_end(true), lines(9)), Go::Stay);
        assert_eq!(win.place(), Some(Place::FullPause));
        assert_eq!(win.key(), Key::Released { ended: SHELL1, go: Go::Code });
        assert_eq!(win.shown, None);
        // Рядків за відсутності людини стало більше за місткість — так само.
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(3));
        win.hide();
        win.frame(SHELL1, lines(15));
        assert_eq!(win.place(), Some(Place::Strip { away: true }));
        assert_eq!(win.return_to_current(SHELL1), Go::Show(SHELL1));
        assert_eq!((win.place(), win.input()), (Some(Place::Full), Some(SHELL1)));
        // Альтернативний екран за відсутності людини — так само весь екран.
        let mut win = Win::new(FILE, 30);
        win.launch(RUN5, FROM_EDITOR, lines(2));
        win.hide();
        win.frame(RUN5, Fit { rows: 2, alt: true, escaped: false });
        assert_eq!(win.return_to_current(RUN5), Go::Show(RUN5));
    }

    /// ST-4.4, ST-4.5: current screen став іншим — Ctl-o веде на нього на
    /// весь екран, а показ лишається; F2 зі strip на інший screen — команду
    /// потім видно на весь екран, і кінець повертає в Code layer.
    #[test]
    fn інший_current_screen_і_f2() {
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(3));
        win.hide();
        assert_eq!(win.return_to_current(SHELL2), Go::Show(SHELL2));
        assert_eq!(win.display.showing().map(|showing| (showing.screen, showing.place)), Some((SHELL1, Place::Full)));
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(3));
        win.show(RUNS);
        assert_eq!(win.place(), Some(Place::Full));
        win.show(SHELL1);
        assert_eq!(win.input(), Some(SHELL1));
        win.finish(SHELL1, shown_end(true), lines(4));
        assert_eq!(win.place(), Some(Place::FullPause));
        assert_eq!(win.key(), Key::Released { ended: SHELL1, go: Go::Code });
        assert_eq!(win.shown, None);
    }

    /// ST-10.1, «layer запуску»: запуск із Panels, Viewer і Editor однаковий
    /// — strip; із Runs — Run screen одразу на весь екран з `back` = Runs,
    /// ще до виводу; зі screen Shell — показу нема, screen той самий; chat —
    /// показу нема.
    #[test]
    fn layer_запуску() {
        for (code, back) in [(PANELS, FROM_PANELS), (NO_PROMPT, FROM_PANELS), (FILE, FROM_EDITOR)] {
            let mut win = Win::new(code, 30);
            assert_eq!(win.launch(RUN5, back, lines(1)), Go::Strip);
            assert_eq!((win.strip(), win.input(), win.shown), (1, Some(RUN5), None));
        }
        let mut win = Win::new(PANELS, 30);
        win.show(RUNS);
        assert_eq!(win.launch(RUN5, FROM_RUNS, lines(0)), Go::Show(RUN5));
        let showing = win.display.showing().unwrap();
        assert_eq!((showing.back, showing.place, win.input()), (FROM_RUNS, Place::Full, Some(RUN5)));
        let mut win = Win::new(PANELS, 30);
        win.show(SHELL1);
        assert_eq!(win.launch(SHELL1, Back::Shell(SHELL1), lines(1)), Go::Stay);
        assert_eq!((win.display.showing(), win.shown), (None, Some(SHELL1)));
        let mut win = Win::new(PANELS, 30);
        assert_eq!(win.launch(RUN5, Back::Nowhere, lines(1)), Go::Stay);
        assert_eq!(win.display.showing(), None);
    }

    /// ST-4.1: запуск, що готувався асинхронно, людину, яка пішла, не
    /// перекидає: показ «людина пішла», кінець — пауза в strip, якщо людина
    /// в Code layer (ST-5.5); показу, в terminal якого людина, не заміняє.
    #[test]
    fn людина_вже_пішла() {
        let mut win = Win::new(FILE, 30);
        assert_eq!(win.launch(RUN5, FROM_PANELS, lines(1)), Go::Stay);
        assert_eq!((win.place(), win.input(), win.strip()), (Some(Place::Strip { away: true }), None, 0));
        win.finish(RUN5, shown_end(true), lines(3));
        assert_eq!((win.place(), win.strip()), (Some(Place::StripPause), 3));
        // Людина в strip іншої команди — запуск, підготовлений на панелях,
        // її не висмикує.
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(2));
        let in_strip = Back::Code(CodeAt::Strip(SHELL1));
        assert_eq!(win.display.launch(RUN5, FROM_PANELS, in_strip, false, lines(1), None), Go::Stay);
        assert_eq!((win.input(), win.strip()), (Some(SHELL1), 2));
        // Запуск зі strip, у якому людина (F11 там), заміняє показ (ST-3.2,
        // R-138).
        let mut from_strip = Win::new(PANELS, 30);
        from_strip.launch(SHELL1, FROM_PANELS, lines(2));
        assert_eq!(from_strip.display.launch(RUN5, in_strip, in_strip, false, lines(1), None), Go::Strip);
        assert_eq!(from_strip.display.showing().map(|showing| showing.screen), Some(RUN5));
        // Людина на весь екран у terminal показу — так само.
        win.frame(SHELL1, lines(20));
        assert_eq!(win.display.launch(RUN5, FROM_EDITOR, FROM_PANELS, false, lines(1), win.shown), Go::Stay);
        assert_eq!(win.display.showing().map(|showing| showing.screen), Some(SHELL1));
    }

    /// ST-10.1, «Pause after run»: кінець у strip з виводом — пауза тієї самої
    /// висоти для Shell, на рядок вища для Run; кінець без виводу з кодом 0
    /// — одразу спокій; код не 0 без виводу — пауза з рядком команди.
    #[test]
    fn pause_after_run() {
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(1));
        win.frame(SHELL1, lines(4));
        // Рядки Shell кінчаються новим запрошенням: висота та сама.
        assert_eq!(win.finish(SHELL1, shown_end(true), lines(4)), Go::Code);
        assert_eq!((win.place(), win.strip(), win.input()), (Some(Place::StripPause), 4, None));
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(1));
        win.frame(RUN5, lines(4));
        assert_eq!(win.finish(RUN5, shown_end(true), lines(4)), Go::Code);
        assert_eq!(win.strip(), 5, "рядок спокою під виводом Run");
        // `true`: код 0, виводу нема.
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(1));
        assert_eq!(win.finish(RUN5, shown_end(false), lines(1)), Go::Code);
        assert_eq!((win.place(), win.strip(), win.key()), (None, 1, Key::Pass));
        // `false`: код не 0, виводу нема — рядок команди й рядок спокою.
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(1));
        win.finish(RUN5, shown_end(true), lines(1));
        assert_eq!(win.strip(), 2);
        // Пауза не більша за місткість.
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(10));
        win.finish(RUN5, shown_end(true), lines(10));
        assert_eq!(win.strip(), 10);
        // Кінець удруге нічого не робить.
        assert_eq!(win.finish(RUN5, shown_end(false), lines(1)), Go::Stay);
        assert_eq!(win.strip(), 10);
    }

    /// ST-10.1, «рядок, який bash не виконав»: межі з повідомленням bash —
    /// пауза до першої клавіші, як кінець команди; рядок із самим коментарем
    /// — одразу спокій.
    #[test]
    fn рядок_який_bash_не_виконав() {
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(1));
        win.finish(SHELL1, shown_end(true), lines(3));
        assert_eq!((win.place(), win.strip()), (Some(Place::StripPause), 3));
        assert_eq!(win.key(), Key::Released { ended: SHELL1, go: Go::Stay });
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(1));
        win.finish(SHELL1, shown_end(false), lines(2));
        assert_eq!((win.place(), win.strip()), (None, 1));
    }

    /// ST-10.1, «перша клавіша після кінця»: у паузі в strip — спокій, і
    /// клавіша не з'їдена; пауза на весь екран — повернення в `back` (Code
    /// layer чи Runs), клавіша — новому кадру; Run screen зникає, screen
    /// Shell лишається; без показу Run screen після клавіші — попередній у
    /// трасі.
    #[test]
    fn перша_клавіша_після_кінця() {
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(3));
        win.finish(RUN5, shown_end(true), lines(3));
        assert!(win.display.paused(RUN5));
        assert_eq!(win.key(), Key::Released { ended: RUN5, go: Go::Stay });
        assert_eq!((win.strip(), win.display.strip(win.shown)), (1, StripState::Rest));
        assert!(!win.display.paused(RUN5));
        assert_eq!(win.key(), Key::Pass);
        // Переріс — пауза на весь екран, клавіша повертає в Code layer.
        let mut win = Win::new(FILE, 30);
        win.launch(RUN5, FROM_EDITOR, lines(1));
        win.frame(RUN5, lines(20));
        assert_eq!(win.finish(RUN5, shown_end(true), lines(20)), Go::Stay);
        assert_eq!((win.place(), win.shown), (Some(Place::FullPause), Some(RUN5)));
        assert!(win.display.paused(RUN5));
        assert_eq!(win.key(), Key::Released { ended: RUN5, go: Go::Code });
        assert_eq!(win.shown, None);
        // Переріс, а показати нема що — одразу в Code layer.
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, Fit { rows: 1, alt: true, escaped: false });
        win.frame(SHELL1, Fit { rows: 1, alt: true, escaped: false });
        assert_eq!(win.finish(SHELL1, shown_end(false), lines(2)), Go::Code);
        assert_eq!((win.shown, win.place()), (None, None));
        // З Runs — пауза, клавіша повертає в Runs.
        let mut win = Win::new(PANELS, 30);
        win.show(RUNS);
        win.launch(RUN5, FROM_RUNS, lines(0));
        win.finish(RUN5, shown_end(true), lines(2));
        assert_eq!(win.key(), Key::Released { ended: RUN5, go: Go::Show(RUNS) });
        assert_eq!(win.shown, Some(RUNS));
        // `true` у Runs — одразу назад у Runs.
        win.launch(RUN6, FROM_RUNS, lines(0));
        assert_eq!(win.finish(RUN6, shown_end(false), lines(1)), Go::Show(RUNS));
        // Без показу: людина прийшла на Run screen сама.
        let mut win = Win::new(PANELS, 30);
        win.trail = Some(RUNS);
        win.show(RUN5);
        assert_eq!(win.finish(RUN5, shown_end(true), lines(4)), Go::Stay);
        assert!(win.display.paused(RUN5));
        assert_eq!(win.key(), Key::Released { ended: RUN5, go: Go::Trail });
        assert_eq!(win.shown, Some(RUNS));
        win.show(RUN6);
        assert_eq!(win.finish(RUN6, shown_end(false), lines(1)), Go::Trail, "нема що показати — зникає одразу");
        // Screen Shell без показу лишається звичайним screen.
        let mut win = Win::new(PANELS, 30);
        win.show(SHELL1);
        assert_eq!(win.finish(SHELL1, shown_end(true), lines(4)), Go::Stay);
        assert_eq!((win.shown, win.key()), (Some(SHELL1), Key::Pass));
    }

    /// ST-10.1, «кінець, поки людина пішла»: команда з Code layer, людина в
    /// Code layer (на панелях чи у Viewer) — пауза в strip, видно низ, що
    /// влазить; людина на іншому screen Shell layer — нічого; команда з Runs,
    /// людина пішла в Code layer, — нічого.
    #[test]
    fn кінець_поки_людина_пішла() {
        for code in [PANELS, FILE] {
            let mut win = Win::new(PANELS, 30);
            win.launch(RUN5, FROM_PANELS, lines(3));
            win.hide();
            win.room.code = code;
            assert_eq!(win.finish(RUN5, shown_end(true), lines(15)), Go::Stay);
            assert_eq!((win.place(), win.strip()), (Some(Place::StripPause), 10), "{code:?}");
        }
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(3));
        win.hide();
        win.show(SHELL2);
        assert_eq!(win.finish(RUN5, shown_end(true), lines(5)), Go::Stay);
        assert_eq!((win.place(), win.shown), (None, Some(SHELL2)));
        let mut win = Win::new(PANELS, 30);
        win.show(RUNS);
        win.launch(RUN5, FROM_RUNS, lines(0));
        win.hide();
        assert_eq!(win.finish(RUN5, shown_end(true), lines(5)), Go::Stay);
        assert_eq!((win.place(), win.strip()), (None, 1));
        // Переросла й людина пішла в Code layer — пауза в strip, а не на весь
        // екран (ST-12.14).
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(1));
        win.frame(SHELL1, lines(20));
        win.hide();
        assert_eq!(win.finish(SHELL1, shown_end(true), lines(21)), Go::Stay);
        assert_eq!((win.place(), win.shown, win.strip()), (Some(Place::StripPause), None, 10));
    }

    /// ST-10.1, «питання при нулі рядків»: людина пішла зі strip в Editor,
    /// Run спитав — strip займає рядок; набір — Editor, а не програмі;
    /// Ctl-o — terminal команди, клавіші програмі; після відповіді в Editor
    /// знову нуль рядків. Так само без Command prompt під Panels.
    #[test]
    fn питання_при_нулі_рядків() {
        for (code, back) in [(FILE, FROM_EDITOR), (NO_PROMPT, FROM_PANELS)] {
            let mut win = Win::new(code, 30);
            win.launch(RUN5, back, lines(2));
            win.hide();
            assert_eq!(win.strip(), 0);
            assert_eq!(win.display.strip_rows(win.shown, win.room, true), 1, "{code:?}");
            assert_eq!(win.input(), None, "набір — Editor чи панелям");
            assert_eq!(win.return_to_current(RUN5), Go::Show(RUN5));
            assert_eq!(win.input(), Some(RUN5), "клавіші — програмі");
            win.hide();
            assert_eq!(win.display.strip_rows(win.shown, win.room, false), 0);
        }
        // Під Panels рядок той самий, рядок Prompt.
        let win = Win::new(PANELS, 30);
        assert_eq!(win.display.strip_rows(None, win.room, true), 1);
    }

    /// ST-10.1: нова команда з Panels заміняє показ попередньої; закритий
    /// screen і скидання сесії знімають показ.
    #[test]
    fn нова_команда_заміняє_показ() {
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(2));
        win.hide();
        win.launch(RUN6, FROM_PANELS, lines(1));
        assert_eq!(win.display.showing().map(|showing| showing.screen), Some(RUN6));
        // Кінець заступленої команди в strip уже не показується (ST-12.12).
        win.hide();
        assert_eq!(win.finish(RUN5, shown_end(true), lines(4)), Go::Stay);
        assert_eq!(win.display.showing().map(|showing| (showing.screen, showing.place)), Some((RUN6, Place::Strip { away: true })));
        win.display.closed(RUN6);
        assert_eq!((win.display.showing(), win.strip()), (None, 1));
        let mut layer = ShellLayer::default();
        assert_eq!(layer.command_launched(SHELL1, FROM_PANELS, FROM_PANELS, false, lines(3)), Go::Strip);
        assert_eq!((layer.input_terminal(), layer.strip_rows(Room::new(PANELS, 30))), (Some(SHELL1), 3));
        layer.shell_closed(1);
        assert_eq!((layer.input_terminal(), layer.strip_rows(Room::new(PANELS, 30))), (None, 1));
        let layer = ShellLayer::default();
        assert_eq!((layer.showing(), layer.strip_rows(Room::new(PANELS, 30))), (None, 1), "нова сесія — без показу");
    }

    /// ST-10.1, ST-5.6: тихий Run показу не має; кінець з кодом 0 — нічого; з
    /// кодом не 0 на панелях — пауза в strip; людина в Shell layer — нічого.
    #[test]
    fn тихий_run() {
        let mut win = Win::new(PANELS, 30);
        assert_eq!(win.display.launch(RUN5, FROM_PANELS, FROM_PANELS, true, lines(1), None), Go::Stay);
        assert_eq!(win.display.showing(), None);
        assert_eq!(win.finish(RUN5, End { show: false, quiet: true }, lines(40)), Go::Stay);
        assert_eq!(win.display.showing(), None);
        assert_eq!(win.finish(RUN5, End { show: true, quiet: true }, lines(3)), Go::Stay);
        assert_eq!((win.place(), win.strip()), (Some(Place::StripPause), 4));
        assert_eq!(win.key(), Key::Released { ended: RUN5, go: Go::Stay });
        win.show(SHELL1);
        win.finish(RUN6, End { show: true, quiet: true }, lines(3));
        assert_eq!(win.display.showing(), None);
        // Показ живої команди, з якої людина пішла на панелі, тихий Run не
        // заміняє (ST-3.2); кінець самої команди — пауза в strip (ST-5.5).
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(3));
        win.hide();
        win.finish(RUN6, End { show: true, quiet: true }, lines(3));
        assert_eq!(win.display.showing().map(|showing| (showing.screen, showing.place)), Some((SHELL1, Place::Strip { away: true })));
        win.finish(SHELL1, shown_end(true), lines(3));
        assert_eq!(win.place(), Some(Place::StripPause));
    }

    /// ST-7.3, ST-5.8 з правилами `Capture`: поки strip з командою, Prompt
    /// нема ніде, хоч би Parent shell був вільний; захоплення strip не міняє
    /// (`holder` без змін на кінці й на першій клавіші), а Prompt видно знову
    /// в паузі.
    #[test]
    fn strip_і_захоплення_prompt() {
        let world = World::new(&[(1, true)], true);
        let mut capture = Capture::default();
        capture.fresh(Backend::Parent);
        let mut win = Win::new(PANELS, 30);
        win.launch(RUN5, FROM_PANELS, lines(1));
        let visible = win.input();
        assert!(!capture.settle(visible, Some(RUN5), true, world.state()));
        assert_eq!(capture.at(visible, true, world.state()), None, "Prompt схований");
        win.finish(RUN5, shown_end(true), lines(3));
        let visible = win.input();
        assert!(!capture.settle(visible, Some(RUN5), true, world.state()));
        assert_eq!(capture.at(visible, true, world.state()), Some(PromptAt::Panels), "пауза — Prompt знову видно");
        win.key();
        assert!(!capture.settle(win.input(), Some(RUN5), true, world.state()));
        assert_eq!(capture.holder(), Some(Backend::Parent));
        // Shell у strip: зайнятий Prompt не бере, кінець — без змін.
        let busy = World::new(&[(1, false), (2, true)], false);
        let mut capture = Capture::default();
        capture.fresh(Backend::Shell(2));
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(1));
        assert!(!capture.settle(win.input(), Some(SHELL1), true, busy.state()));
        assert_eq!(capture.at(win.input(), true, busy.state()), None);
        win.finish(SHELL1, shown_end(true), lines(3));
        assert!(!capture.settle(win.input(), Some(SHELL1), true, busy.state()));
        assert_eq!(capture.holder(), Some(Backend::Shell(2)));
    }

    /// ST-3.6: менше вікно — strip з командою переростає (ST-10.6, п. 10).
    #[test]
    fn менше_вікно_переростає() {
        let mut win = Win::new(PANELS, 30);
        win.launch(SHELL1, FROM_PANELS, lines(6));
        assert_eq!(win.resize(24), Go::Stay);
        assert_eq!(win.strip(), 6);
        assert_eq!(win.resize(15), Go::Show(SHELL1));
        assert_eq!(win.place(), Some(Place::Full));
    }
}
