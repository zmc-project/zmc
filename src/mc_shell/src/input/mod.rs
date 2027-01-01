//! Шари введення (SPEC §42.3): хто бере клавішу, вирішує одне місце.
//!
//! Шари — стек згори вниз: меню, модалка (і вікно операції), екран Shell
//! layer чи Code layer, накладки над ним (швидкий пошук, питання програми на
//! місці Prompt) і Prompt (B-133). Зі стека беруться і контекст keymap у
//! `render`, і розбір клавіш у `modal_key` — обхід згори до першого, хто
//! взяв, — і умови в діях: інакше прив'язка GPUI, що спрацьовує раніше за
//! `on_key_down`, бачила б інший шар, ніж розбір клавіш.
//!
//! Шар володіє меню й модалками (codeReview261018 R-51): їхній сирий стан —
//! чи відкрите меню, чи є модалка — видно лише тут, а назовні — рішення:
//! хто бере клавішу (`input_layer`), чи заблоковане введення
//! (`InputStack::blocked`), чи можна показати нову модалку (`can_show_modal`).

use super::*;

pub(crate) mod menubar;
pub(crate) mod modals;

/// Шар введення (B-133): кожен — свій рівень стека [`InputStack`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum InputLayer {
    Menu,
    /// Верхня модалка (і вікно операції — теж діалог, TS-14).
    Modal,
    /// Run screen: клавіші — програмі.
    Run(u64),
    /// Screen Shell (shell-layer SL-5.10): програма чи, коли Shell вільний,
    /// Prompt над ним.
    Shell(u64),
    Runs,
    Viewer,
    DiffViewer,
    Editor,
    Panels,
    /// Швидкий пошук — накладка над Panels.
    QuickSearch,
    /// Питання програми на місці Prompt (SH-8.8) — накладка над Panels чи
    /// Main log.
    Question,
    /// Prompt під Panels (`command_prompt`) і внизу Main log: бере набір,
    /// якого не взяли шари над ним.
    Prompt,
}

impl InputLayer {
    /// Шар, що забирає клавіатуру повністю: нижчі його клавіш не бачать.
    fn blocking(self) -> bool {
        matches!(self, InputLayer::Menu | InputLayer::Modal | InputLayer::Run(_) | InputLayer::Shell(_))
    }

    /// Шар екрана: режим keymap, над яким лежать накладки.
    fn screen(self) -> bool {
        matches!(self, InputLayer::Run(_) | InputLayer::Shell(_) | InputLayer::Runs | InputLayer::Viewer | InputLayer::DiffViewer | InputLayer::Editor | InputLayer::Panels)
    }
}

/// Шари введення згори вниз (B-133, B-135): клавіша йде від верхнього до
/// першого, хто її взяв, і не нижче за шар, що забирає клавіатуру.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct InputStack(Vec<InputLayer>);

impl InputStack {
    /// Стек зі стану вікна: що відкрито згори вниз. `shell` — екран Shell
    /// layer на виду, `screen` — екран Code layer під ним; `prompt` — де
    /// Prompt зараз (модель стану Shell layer, SL-5.10), `command_prompt` —
    /// рядок Prompt під Panels є в розкладці.
    #[allow(clippy::too_many_arguments)]
    fn build(menu: bool, modal: bool, shell: Option<crate::runs::ShellScreen>, prompt: Option<crate::shelllayer::PromptAt>, screen: InputLayer, question: bool, quick_search: bool, command_prompt: bool) -> Self {
        use crate::shelllayer::PromptAt;
        let mut layers = Vec::new();
        if menu {
            layers.push(InputLayer::Menu);
        }
        if modal {
            layers.push(InputLayer::Modal);
        }
        match shell {
            Some(crate::runs::ShellScreen::Run(id)) => layers.push(InputLayer::Run(id)),
            // Вільний Shell: Prompt над `shellterm` (SL-5.10); зайнятий —
            // лише програма.
            Some(crate::runs::ShellScreen::Shell(id)) => {
                if prompt == Some(PromptAt::Shell(id)) {
                    layers.push(InputLayer::Prompt);
                }
                layers.push(InputLayer::Shell(id));
            }
            Some(crate::runs::ShellScreen::Runs) => {
                if question {
                    layers.push(InputLayer::Question);
                }
                layers.push(InputLayer::Runs);
                if prompt == Some(PromptAt::Runs) {
                    layers.push(InputLayer::Prompt);
                }
            }
            None if screen == InputLayer::Panels => {
                if quick_search {
                    layers.push(InputLayer::QuickSearch);
                }
                // Питання програми — у рядку Prompt: без цього рядка його нема
                // де показати (codeReview261009 #49).
                if question && command_prompt {
                    layers.push(InputLayer::Question);
                }
                layers.push(InputLayer::Panels);
                // Prompt — лише коли його бекенд вільний (SL-7.1): інакше
                // клавіші йдуть панелям, а не в невидимий рядок (R-19).
                if prompt == Some(PromptAt::Panels) {
                    layers.push(InputLayer::Prompt);
                }
            }
            None => layers.push(screen),
        }
        Self(layers)
    }

    /// Шари, що бачать клавішу: згори до першого, що забирає клавіатуру.
    pub(crate) fn walk(&self) -> impl Iterator<Item = InputLayer> + '_ {
        let blocking = self.0.iter().position(|layer| layer.blocking()).map_or(self.0.len(), |at| at + 1);
        self.0[..blocking].iter().copied()
    }

    /// Верхній шар.
    pub(crate) fn top(&self) -> InputLayer {
        self.0.first().copied().unwrap_or(InputLayer::Panels)
    }

    /// Шар екрана під накладками, якщо над ним нема меню й модалки.
    pub(crate) fn screen(&self) -> Option<InputLayer> {
        self.walk().find(|layer| layer.screen())
    }

    fn has(&self, layer: InputLayer) -> bool {
        self.walk().any(|known| known == layer)
    }

    /// Над вікном меню чи діалог: дії вікна й виклики ззовні чекають.
    pub(crate) fn blocked(&self) -> bool {
        matches!(self.top(), InputLayer::Menu | InputLayer::Modal)
    }

    /// Prompt видно й він бере набір: під Panels і в Main log.
    pub(crate) fn prompt(&self) -> bool {
        self.has(InputLayer::Prompt)
    }

    /// Питання програми на місці Prompt (SH-8.8).
    pub(crate) fn question(&self) -> bool {
        self.has(InputLayer::Question)
    }

    pub(crate) fn quick_search(&self) -> bool {
        self.has(InputLayer::QuickSearch)
    }
}

/// Вид контексту keymap (OP-6.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextKind {
    /// Режим із власними прив'язками: розділ у keymap.
    Mode,
    /// Шар: Code, Shell, вікно.
    Layer,
    /// Додатковий ідентифікатор поверх режиму (питання програми, швидкий
    /// пошук).
    Overlay,
    /// Без власних прив'язок: клавіші розбирає код (Insert literal, списки
    /// hotlist, валіз, Advanced chown тощо).
    Raw,
}

/// Контекст keymap: ім'я, вид і під якими режимами він буває.
pub struct KeyContext {
    pub name: &'static str,
    pub kind: ContextKind,
    pub under: &'static [&'static str],
}

const fn mode(name: &'static str) -> KeyContext {
    KeyContext { name, kind: ContextKind::Mode, under: &[] }
}

/// Діалог на базі без власних прив'язок: лише ім'я поверх `dialog`
/// (bigjob dialog-base DB-2.1).
const fn dialog_overlay(name: &'static str) -> KeyContext {
    KeyContext { name, kind: ContextKind::Overlay, under: &["dialog"] }
}

const fn raw(name: &'static str) -> KeyContext {
    KeyContext { name, kind: ContextKind::Raw, under: &[] }
}

/// Усі контексти keymap (OP-6.5): з цієї таблиці беруть і `render`
/// (`InputLayer`), і перевірка keymap людини (`zmc`). Ім'я контексту поза
/// таблицею — помилка тесту, а не тихі прив'язки, що ніколи не спрацюють.
pub const KEY_CONTEXTS: &[KeyContext] = &[
    KeyContext { name: "zmc", kind: ContextKind::Layer, under: &[] },
    KeyContext { name: "code", kind: ContextKind::Layer, under: &[] },
    KeyContext { name: "shell", kind: ContextKind::Layer, under: &[] },
    mode("filemanager"),
    mode("editor"),
    mode("viewer"),
    mode("diffviewer"),
    mode("terminal"),
    mode("runs"),
    mode("shellterm"),
    mode("menu"),
    dialog_overlay("operation"),
    mode("dialog"),
    dialog_overlay("query"),
    dialog_overlay("conflict"),
    dialog_overlay("operror"),
    mode("chmod"),
    dialog_overlay("chown"),
    dialog_overlay("chooser"),
    dialog_overlay("quick"),
    dialog_overlay("listing"),
    dialog_overlay("finddialog"),
    mode("findresults"),
    // Шари над режимом — окремі вкладені вузли (SL-5.10, R-100), тож вони
    // режими зі своїми розділами, а не імена поверх вузла режиму.
    mode("prompt"),
    mode("question"),
    mode("quicksearch"),
    raw("rawkey"),
    dialog_overlay("hotlist"),
    dialog_overlay("achown"),
    dialog_overlay("panelize"),
    dialog_overlay("saveas"),
    dialog_overlay("jobs"),
    dialog_overlay("editsearch"),
    dialog_overlay("valises"),
    // Списки з командами над рядком — свій розділ у кожного (DB-2.1a).
    dialog_overlay("projects"),
    dialog_overlay("chats"),
    dialog_overlay("sessions"),
    dialog_overlay("extensions"),
    dialog_overlay("filehistory"),
    dialog_overlay("shellscreens"),
    dialog_overlay("rename"),
];

/// Ім'я контексту з таблиці: у коді — лише так, тож опечатку в імені ловить
/// тест таблиці, а не людина з мовчазною клавішею.
/// Контекст GPUI розділу keymap. `[menu]` — розділ MC, але `menu` ставить і
/// редактор Zed, коли відкрите його меню доповнення (`showing_completions`):
/// з тим самим ім'ям прив'язки меню MC забирали в меню доповнення Enter і
/// стрілки (SPEC lscode LC-5.6). Тож у GPUI меню MC — `mcmenu`.
pub fn gpui_context(name: &str) -> &str {
    if name == "menu" { "mcmenu" } else { name }
}

fn ctx(name: &'static str) -> &'static str {
    debug_assert!(KEY_CONTEXTS.iter().any(|known| known.name == name), "контекст {name} не в KEY_CONTEXTS");
    name
}

impl McShell {
    /// Екран вільний для нової модалки (SO-2.4): жодної на ньому нема. Це
    /// інше питання, ніж «хто бере клавішу», — його ставлять ті, хто хоче
    /// щось показати (питання фонової операції, «Cannot read directory»).
    pub(crate) fn can_show_modal(&self) -> bool {
        self.modals.is_empty()
    }

    /// Модалки й меню поверх екрана — шари цього об'єкта, тож і їхній рендер
    /// вирішує він.
    pub(crate) fn render_front(&self, columns: usize, screen_rows: usize) -> Vec<AnyElement> {
        let mut front = Vec::new();
        // Верхній шар бере мишу (O-1.1, RH-2.2): щит на весь екран під
        // модалкою й меню — клік під ним нікуди не доходить, протягування —
        // виділення вікна. Заглушка очікування сама не малюється, а щит під
        // нею є.
        if !self.modals.is_empty() || self.menubar.is_open() {
            front.push(div().absolute().top_0().left_0().size_full().occlude().child(mc_widget::screen::record_window_drag()).into_any_element());
        }
        if !self.modals.is_empty() {
            front.push(self.render_modal(columns, screen_rows, crate::modal::Layer::Top));
        }
        if self.menubar.is_open() {
            front.push(self.render_menu(columns));
        }
        front
    }

    /// Шар екрана Code layer.
    fn code_layer(&self) -> InputLayer {
        if self.is_viewing() {
            InputLayer::Viewer
        } else if matches!(self.screen(), Screen::Diff(_)) {
            InputLayer::DiffViewer
        } else if self.active_editor().is_some() {
            InputLayer::Editor
        } else {
            InputLayer::Panels
        }
    }

    /// Шар, що бере клавіші, — для журналу ходів (P-4.4a): діалог — своїм
    /// контекстом keymap.
    pub(crate) fn move_place(&self) -> String {
        match self.input_layer().top() {
            InputLayer::Modal => format!("dialog {}", self.modals.top_dialog().map_or("?", |dialog| dialog.journal_name())),
            layer => format!("{layer:?}"),
        }
    }

    /// Code layer показує панелі.
    pub(crate) fn code_on_panels(&self) -> bool {
        self.code_layer() == InputLayer::Panels
    }

    /// Шари введення згори вниз — єдине місце, де це вирішується.
    pub(crate) fn input_layer(&self) -> InputStack {
        self.input_stack(self.menubar.is_open(), !self.modals.is_empty())
    }

    /// Стек шарів; `menu` і `modal` — чи враховувати меню й модалку над
    /// екраном.
    fn input_stack(&self, menu: bool, modal: bool) -> InputStack {
        let screen = self.code_layer();
        InputStack::build(
            menu,
            modal,
            // Terminal, якому належить ввід: на весь екран чи в strip з
            // командою (ST-7.1).
            self.session.shell.input_terminal(),
            self.prompt_at(),
            screen,
            self.question().is_some(),
            self.searching().is_some(),
            self.conf.config().layout.command_prompt,
        )
    }

    /// Контексти keymap (SPEC §35.2, SL-5.10): `zmc` → Code чи Shell layer
    /// → режим → шари над ним, кожен — окремий вкладений вузол у порядку
    /// ланцюга: Prompt, його питання, швидкий пошук. Глибший вузол перемагає
    /// (глибина GPUI), тож хто першим бере клавішу, вирішує ланцюг, а не
    /// порядок розділів keymap (R-100). Повертає шар і вузли від режиму до
    /// найглибшого. Code чи Shell — лише без меню й діалогу (і вікна
    /// операції): тоді клавіші переходу в діалоги не протікають.
    pub(crate) fn input_context(&self) -> (Option<&'static str>, Vec<String>) {
        self.stack_context(&self.input_layer())
    }

    /// Місце keymap, де зараз вікно (SPEC key-place KP-1.1): той самий стек, з
    /// якого `render` ставить `key_context`.
    pub(crate) fn key_place(&self) -> crate::keyplace::Place {
        let (layer, chain) = self.input_context();
        crate::keyplace::Place::new(layer, &chain)
    }

    /// Місце екрана без меню й діалогу над ним (KP-1.1): туди йде команда
    /// пункту меню, про нього кажуть повідомлення.
    pub(crate) fn screen_place(&self) -> crate::keyplace::Place {
        let (layer, chain) = self.stack_context(&self.input_stack(false, false));
        crate::keyplace::Place::new(layer, &chain)
    }

    /// Контексти keymap стека шарів `layer`.
    fn stack_context(&self, layer: &InputStack) -> (Option<&'static str>, Vec<String>) {
        let mode = match layer.top() {
            InputLayer::Menu => gpui_context(ctx("menu")).to_string(),
            // Діалог на базі — `dialog` і власне ім'я поверх (DB-2.1): клавіші бази
            // з `[dialog]` діють у кожному.
            InputLayer::Modal => match self.modals.top_dialog() {
                Some(dialog) if !dialog.widgets().is_empty() && dialog.context() != "dialog" => format!("{} {}", ctx("dialog"), ctx(dialog.context())),
                Some(dialog) => ctx(dialog.context()).to_string(),
                None => ctx("dialog").to_string(),
            },
            // Режим — шар екрана; шари над ним — вкладеними вузлами нижче.
            // Швидкий пошук — найглибший: поки він іде, літери його, а будь-яка
            // команда панелі закінчує пошук і виконується, як
            // `panel_execute_cmd` MC (`panel.c:3533`).
            _ => return (Self::screen_context(layer, self.session.shell.input_terminal().is_some()), Self::screen_chain(layer)),
        };
        (Self::screen_context(layer, self.session.shell.input_terminal().is_some()), vec![mode])
    }

    /// Вузли від режиму екрана до найглибшого шару над ним, коли над екраном
    /// нема меню й діалогу.
    fn screen_chain(layer: &InputStack) -> Vec<String> {
        let base = match layer.screen() {
            Some(InputLayer::Run(_)) => ctx("terminal"),
            Some(InputLayer::Shell(_)) => ctx("shellterm"),
            Some(InputLayer::Runs) => ctx("runs"),
            Some(InputLayer::Viewer) => ctx("viewer"),
            Some(InputLayer::DiffViewer) => ctx("diffviewer"),
            Some(InputLayer::Editor) => ctx("editor"),
            _ => ctx("filemanager"),
        };
        let mut chain = vec![base.to_string()];
        if layer.prompt() {
            chain.push(ctx("prompt").to_string());
        }
        if layer.question() {
            chain.push(ctx("question").to_string());
        }
        if layer.quick_search() {
            chain.push(ctx("quicksearch").to_string());
        }
        chain
    }

    /// Контекст шару: Code чи Shell, а над меню й діалогом — жодного.
    fn screen_context(layer: &InputStack, shell: bool) -> Option<&'static str> {
        match layer.top() {
            InputLayer::Menu | InputLayer::Modal => None,
            _ if shell => Some(ctx("shell")),
            _ => Some(ctx("code")),
        }
    }

    /// AnswerQuestion (Enter на питанні програми, SH-8.8): відповідь —
    /// програмі.
    pub(crate) fn answer_question_action(&mut self, _: &AnswerQuestion, _: &mut Window, cx: &mut Context<Self>) {
        self.answer_question(cx);
    }

    /// Клавіша редагування рядка — у відповідь на питання (codeReview261009
    /// #28): у шарі питання стрілки, Home і End не належать панелі.
    pub(crate) fn question_key(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.input_layer().question() {
            cx.propagate();
            return;
        }
        if let Ok(keystroke) = gpui::Keystroke::parse(key) {
            self.prompt.answer_mut().handle_key(&keystroke);
            cx.notify();
        }
    }

    /// DismissQuestion (Esc на питанні): звичайний Prompt.
    pub(crate) fn dismiss_question_action(&mut self, _: &DismissQuestion, _: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_question(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Розділи keymap `legacy`, крім розділу диктування (він — дія для всіх
    /// контекстів, а не розділ режиму).
    fn sections() -> Vec<Vec<String>> {
        include_str!("../../../zmc/assets/keymaps/legacy.keymap")
            .lines()
            .filter_map(|line| line.trim().strip_prefix('[')?.strip_suffix(']').map(str::to_string))
            .filter(|section| section != "input")
            .map(|section| section.split("||").map(|part| part.trim().to_string()).collect::<Vec<_>>())
            .filter(|parts| parts.len() < 10)
            .collect()
    }

    /// B-133, B-135: порядок шарів — згори вниз, і клавіша не йде нижче за
    /// шар, що забирає клавіатуру.
    #[test]
    fn порядок_шарів() {
        use InputLayer::*;
        use crate::runs::ShellScreen;
        use crate::shelllayer::PromptAt;
        let walk = |stack: InputStack| stack.walk().collect::<Vec<_>>();
        let panels = Some(PromptAt::Panels);
        assert_eq!(walk(InputStack::build(false, false, None, panels, Panels, true, true, true)), vec![QuickSearch, Question, Panels, Prompt]);
        assert_eq!(walk(InputStack::build(false, false, None, None, Panels, true, false, false)), vec![Panels], "питання без рядка Prompt нема де показати");
        // R-19: бекенд Prompt зайнятий — Prompt схований, клавіші панелям;
        // питання програми лишається в рядку.
        assert_eq!(walk(InputStack::build(false, false, None, None, Panels, false, false, true)), vec![Panels]);
        assert_eq!(walk(InputStack::build(false, false, None, None, Panels, true, false, true)), vec![Question, Panels]);
        assert_eq!(walk(InputStack::build(false, false, Some(ShellScreen::Runs), Some(PromptAt::Runs), Panels, true, false, false)), vec![Question, Runs, Prompt]);
        // Screen вільного Shell, що тримає Prompt, — Prompt над ним; зайнятого
        // чи чужого — лише Shell.
        assert_eq!(walk(InputStack::build(false, false, Some(ShellScreen::Shell(2)), Some(PromptAt::Shell(2)), Panels, false, false, true)), vec![Prompt, Shell(2)]);
        assert_eq!(walk(InputStack::build(false, false, Some(ShellScreen::Shell(2)), None, Panels, false, false, true)), vec![Shell(2)]);
        assert_eq!(walk(InputStack::build(false, false, Some(ShellScreen::Run(3)), None, Panels, false, false, true)), vec![Run(3)]);
        assert_eq!(walk(InputStack::build(false, true, None, None, Editor, false, false, true)), vec![Modal], "модалка забирає клавіатуру");
        assert_eq!(walk(InputStack::build(true, true, None, panels, Panels, false, false, true)), vec![Menu], "меню над модалкою");
        let stack = InputStack::build(false, true, None, panels, Panels, true, true, true);
        assert!(stack.blocked() && !stack.prompt() && !stack.question() && stack.screen().is_none());
        let stack = InputStack::build(false, false, None, None, Viewer, false, false, true);
        assert_eq!((stack.top(), stack.screen(), stack.prompt()), (Viewer, Some(Viewer), false));
    }

    /// ST-10.3 для Shell: strip з командою Shell — верхній шар `Shell`, що
    /// забирає клавіатуру, контексти `zmc` → `shell` → `shellterm` без
    /// `prompt`, хоч би під ним були Panels з Prompt і питанням; під Viewer і
    /// Editor — так само. Пауза — екран Code layer, як у спокої:
    /// `filemanager` і `prompt`. Поки strip з командою, `prompt_at` — нема
    /// і для вільного Parent shell.
    #[test]
    fn strip_з_командою_shell() {
        use InputLayer::*;
        use crate::runs::ShellScreen;
        use crate::shelllayer::{Back, CodeAt, CodeScreen, Fit, PromptAt, ShellLayer};
        let shell = Some(ShellScreen::Shell(1));
        // Ввід має Shell layer: terminal у strip, Prompt — нема (ST-7.3).
        for screen in [Panels, Viewer, Editor] {
            let stack = InputStack::build(false, false, shell, None, screen, true, true, true);
            assert_eq!(stack.walk().collect::<Vec<_>>(), vec![Shell(1)], "{screen:?}");
            assert_eq!(McShell::screen_context(&stack, true), Some("shell"));
            assert_eq!(McShell::screen_chain(&stack), vec!["shellterm".to_string()]);
        }
        // Пауза: Code layer і Prompt під Panels.
        let stack = InputStack::build(false, false, None, Some(PromptAt::Panels), Panels, false, false, true);
        assert_eq!(McShell::screen_context(&stack, false), Some("code"));
        assert_eq!(McShell::screen_chain(&stack), vec!["filemanager".to_string(), "prompt".to_string()]);
        // Prompt нема і для вільного Parent shell, поки людина в strip.
        let mut layer = ShellLayer::default();
        layer.open_runs();
        layer.fresh(crate::shelllayer::Backend::Parent);
        assert_eq!(layer.prompt_at(true), Some(PromptAt::Panels));
        let panels = Back::Code(CodeAt::Panels);
        layer.command_launched(ShellScreen::Shell(1), panels, panels, false, Fit { rows: 1, ..Fit::default() });
        assert_eq!(layer.input_terminal(), shell);
        assert_eq!(layer.prompt_at(true), None);
        let room = crate::shelllayer::Room::new(CodeScreen::Panels { command_prompt: true, horizontal: false }, 30);
        assert_eq!(layer.strip_rows(room), 1);
    }

    /// ST-10.3 для Run: strip з командою Run — верхній шар `Run`, що забирає
    /// клавіатуру, контексти `zmc` → `shell` → `terminal` без `prompt`, хоч
    /// би під ним були Panels з Prompt і питанням; під Viewer і Editor — так
    /// само. Пауза — екран Code layer, як у спокої: `filemanager` і `prompt`.
    /// Поки Run у strip, `prompt_at` — нема і для вільного Parent shell, а в
    /// паузі Prompt видно знову.
    #[test]
    fn strip_з_командою_run() {
        use InputLayer::*;
        use crate::runs::ShellScreen;
        use crate::shelllayer::{Back, CodeAt, CodeScreen, End, Fit, PromptAt, ShellLayer};
        let run = Some(ShellScreen::Run(5));
        for screen in [Panels, Viewer, Editor] {
            let stack = InputStack::build(false, false, run, None, screen, true, true, true);
            assert_eq!(stack.walk().collect::<Vec<_>>(), vec![Run(5)], "{screen:?}");
            assert!(!stack.prompt() && !stack.question());
            assert_eq!(McShell::screen_context(&stack, true), Some("shell"));
            assert_eq!(McShell::screen_chain(&stack), vec!["terminal".to_string()]);
        }
        let stack = InputStack::build(false, false, None, Some(PromptAt::Panels), Panels, false, false, true);
        assert_eq!(McShell::screen_context(&stack, false), Some("code"));
        assert_eq!(McShell::screen_chain(&stack), vec!["filemanager".to_string(), "prompt".to_string()]);
        // Run з Parent shell під Panels: Parent вільний, але Prompt нема, поки
        // людина в strip (ST-7.3); пауза — Prompt знову під Panels.
        let mut layer = ShellLayer::default();
        layer.open_runs();
        layer.fresh(crate::shelllayer::Backend::Parent);
        let panels = Back::Code(CodeAt::Panels);
        layer.command_launched(ShellScreen::Run(5), panels, panels, false, Fit { rows: 2, ..Fit::default() });
        assert_eq!((layer.input_terminal(), layer.prompt_at(true)), (run, None));
        let room = crate::shelllayer::Room::new(CodeScreen::Panels { command_prompt: true, horizontal: false }, 30);
        assert_eq!(layer.strip_rows(room), 2);
        layer.command_finished(ShellScreen::Run(5), End { show: true, quiet: false }, Fit { rows: 2, ..Fit::default() });
        assert!(layer.paused(ShellScreen::Run(5)));
        assert_eq!((layer.input_terminal(), layer.prompt_at(true)), (None, Some(PromptAt::Panels)));
        assert_eq!(layer.strip_rows(room), 3, "рядок спокою під виводом Run");
    }

    /// OP-6.5: кожен контекст keymap є в таблиці, і кожен режим
    /// таблиці має розділ.
    #[test]
    fn keymap_knows_contexts() {
        let sections = sections();
        for part in sections.iter().flatten() {
            assert!(KEY_CONTEXTS.iter().any(|known| known.name == part), "розділ [{part}] не в KEY_CONTEXTS");
        }
        for known in KEY_CONTEXTS.iter().filter(|known| known.kind == ContextKind::Mode) {
            assert!(sections.iter().flatten().any(|part| part == known.name), "режим {} без розділу в keymap", known.name);
        }
    }
}
