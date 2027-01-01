//! Модальні діалоги: показ, навігація полями, підтвердження (§7, §22).

use super::*;

/// Де можна підтримати ZMC (I-7.10); та сама адреса — у README і `.github/FUNDING.yml`.
const SUPPORT_URL: &str = "https://www.patreon.com/mustafirus";

/// Вихід чи переїзд, що йде (OP-4.5): питання про те, що пропаде, і
/// переїзд після закриття сесії. Знімається на Cancel, на скасуванні кроку
/// і після самого переїзду чи виходу.
pub(crate) struct Quitting {
    /// Номер виходу (archReview261124 Н7): продовження кроку звіряють його,
    /// тож відповідь, що прийшла для скасованого чи заміненого виходу, нічого
    /// не робить.
    token: u64,
    /// Очікування кроків належать виходу: скасований вихід кидає їх разом із
    /// собою, і пізня відповідь не має куди прийти.
    tasks: Vec<gpui::Task<()>>,
    pub(crate) relocation: Option<crate::valises::Relocation>,
    /// Змінені копії робочого столу пишуться на місце: вихід чекає.
    flushing: bool,
    /// Мітка невдач справ вікна на початку виходу (quit-debts QD-2.1):
    /// справа, що не вдалась відтоді, скасовує вихід.
    debts_mark: u64,
}

/// Скільки файлів питання виходу називає поіменно.
const QUIT_LIST: usize = 10;

/// Скільки вихід чекає справ вікна (quit-debts QD-2.1).
const DEBTS_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Номер виходу.
static QUIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Quitting {
    fn new(relocation: Option<crate::valises::Relocation>, debts_mark: u64) -> Self {
        let token = QUIT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        Self { token, tasks: Vec::new(), relocation, flushing: false, debts_mark }
    }

    /// Переїзд: спершу закриття сесії, як вихід (P-13.4).
    pub(crate) fn relocate(relocation: crate::valises::Relocation, debts_mark: u64) -> Self {
        Self::new(Some(relocation), debts_mark)
    }
}


/// Заголовок-ключ списку «Viewed/edited files history».
pub(crate) const FILE_HISTORY: &str = "Viewed/edited files history";
/// Позначка в підписі переглядача, чий вивід команди не записався повністю
/// (PT-6.10).
const FILTER_INCOMPLETE: &str = " (output incomplete)";

impl McShell {
    /// `view_file_cmd`: «View file», ім'я під курсором.
    pub(crate) fn view_file(&mut self, _: &ViewFile, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        self.modals.show(crate::input_dialog::InputDialog::new("View file", "Filename:".into(), self.history_input(entry.display_name(), 40, "mc.fm.view-file"), |this, value, window, cx| {
            if value.is_empty() { return; }
            match this.resolve_screen_path(&value) { Ok(path) => this.open_file(crate::open::OpenRequest::new(path, crate::open::Open::Raw), window, cx), Err(bad) => { this.modals.error(bad.to_string()); } }
        }).boxed());
        cx.notify();
    }

    /// `view_filtered_cmd` (F-8.15): команда з рядка або ім'я під курсором.
    pub(crate) fn view_filtered(&mut self, _: &ViewFiltered, _w: &mut Window, cx: &mut Context<Self>) {
        let initial = if self.prompt.is_empty() {
            let Some(entry) = self.list(self.active).selected() else {
                return;
            };
            entry.display_name()
        } else {
            self.prompt.line().value().to_string()
        };
        self.modals.show(crate::input_dialog::InputDialog::new("Filtered view", "Filter command and arguments:".into(), self.history_input(initial, 40, "mc.fm.filtered-view"), |this, value, window, cx| {
            if value.is_empty() { return; }
            this.run_filtered(value, None, Vec::new(), |_| {}, window, cx);
        }).boxed());
        cx.notify();
    }

    /// `edit_symlink_cmd`: Alt-F4 на символьному посиланні (DR-520); ціль
    /// читає Opsbox.
    pub(crate) fn edit_symlink(&mut self, cx: &mut Context<Self>) {
        if !self.fs_allowed(crate::fsop::FsCommand::EditSymlink, None, cx) {
            return;
        }
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        let name = entry.display_name();
        let path = entry.path();
        // Посилання — справжнім шляхом запису, а не іменем для показу: ім'я
        // не в UTF-8 лишається тим самим (stored-path SP-2.1, R-39).
        let link = path.clone();
        self.call_result(self.panel_in_target(self.active), crate::call::Call::action().wait(),
            move |host| async move { host.files().read_link(&path).await },
            move |this, target, cx| {
                // Посилання не прочиталось (зникло, обрив) — сам збій (CE-1.1).
                let target = target.or(|err| {
                    this.modals.error(format!("Cannot read the symbolic link\n{err}"));
                    crate::call::Handled::Shown
                });
                if let Some(target) = target {
                    let old = target.to_string_lossy().into_owned();
                    this.modals.show(crate::input_dialog::InputDialog::new("Edit symlink", format!("Symlink '{}' points to:", mc_text::truncate_middle(&name, 32)), this.history_input(old.clone(), 40, "mc.fm.edit-link"), move |this, value, _, cx| {
                        this.edit_symlink_done(link, old, value, cx);
                    }).boxed());
                }
                cx.notify();
            },
            cx,
        );
    }

    /// Нова ціль посилання `name` (була `old`) — атомарно (I-13.5, B-093):
    /// нове посилання поруч під тимчасовим іменем і `rename` на місце
    /// старого — посилання не зникає ні на мить, а при помилці лишається
    /// старе.
    pub(crate) fn edit_symlink_done(&mut self, link: mc_vfs::VfsPath, old: String, value: String, cx: &mut Context<Self>) {
        if value.is_empty() || value == old {
            return;
        }
        // Тимчасове посилання — поруч із самим посиланням (R-70), ім'ям з
        // байтів його імені (R-39).
        let Some(leaf) = link.file_name() else { return };
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(&leaf);
        temp_name.push(".zmc-tmp");
        let Some(temp) = link.parent().map(|dir| dir.join(&temp_name)) else { return };
        let name = leaf.to_string_lossy().into_owned();
        self.call_result(self.link_target(), crate::call::Call::action().wait(),
            // Посилання і `rename` на його вузлі — конвеєром, одним
            // очікуванням (bigjob opsbox-protocol PT-6.17). Тимчасове ім'я,
            // що лишилось від давнього збою, — `AlreadyExists`: лише тоді
            // воно прибирається, і спроба повторюється.
            move |host| async move {
                let attempt = || {
                    let made = host.files().symlink(std::path::Path::new(&value), &temp);
                    let renamed = made.object.rename(&link);
                    (made, renamed)
                };
                let (mut made, mut renamed) = attempt();
                let (mut created, mut moved) = futures::join!(made.reply, renamed.reply);
                if created == Err(mc_vfs::VfsError::AlreadyExists) {
                    let _ = host.files().remove(&temp).await;
                    (made, renamed) = attempt();
                    (created, moved) = futures::join!(made.reply, renamed.reply);
                }
                if let Err(err) = created {
                    return Err(format!("Cannot edit symlink\n{value}\n{err}"));
                }
                if let Err(err) = moved {
                    // Прибирається саме створене посилання — на його вузлі.
                    let _ = made.object.remove().await;
                    return Err(format!("Edit symlink, unable to replace\n{name}\n{err}"));
                }
                Ok(())
            },
            |this, edited, cx| {
                let _ = edited.or(|body| {
                    this.modals.error(body);
                    crate::call::Handled::Shown
                });
                this.refresh_both(cx);
            },
            cx,
        );
    }

    /// Вивід команди в переглядачі (`mcview_viewer (command, …)`): переглядач
    /// відкривається одразу, вивід дописується в міру надходження, як у MC.
    /// stderr — повідомленням «Error», коли команда скінчилась. `label` — що
    /// писати в рядку стану замість команди (файл дії `%view` з `mc.ext.ini`).
    /// Команда фільтрованого перегляду (EN-5): живе в сесії Opsbox, вивід
    /// — у файлі на його хості, який переглядач читає лише як відкритий
    /// файл `Filter.output` (PT-6.25, PT-12.28); копії вікна `copies` (скрипт
    /// і копія файла дії) переходять до неї. Обрив виводу не обрізає: на
    /// поверненні сесія підключає команду в той самий канал зі знімком, а
    /// переглядач знаходить вивід наново `output` (PT-6.24).
    pub(crate) fn run_filtered(
        &mut self,
        value: String,
        label: Option<String>,
        copies: Vec<mc_session::CopyGuard>,
        setup: impl FnOnce(&mut mc_viewer::Viewer) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.local_dir(self.active);
        let command = value.clone();
        self.call_result_in(self.link_target(), crate::call::Call::action().wait(),
            move |session| session.run_filtered(&command, &cwd, copies),
            move |this, started, window, cx| {
                let Some(mc_session::launch::Filtered { mirror, output, probe, mut events }) = started.or_report(this, cx) else {
                    return;
                };
                // Файл, що росте: розмір кажуть події Opsbox, а ще порожній
                // вивід — не файл без розміру.
                let head = if probe.whole { Vec::new() } else { probe.head };
                let mut viewer = mc_viewer::Viewer::new(std::path::PathBuf::new(), probe.size, head, false);
                viewer.command = Some(label.unwrap_or(value));
                setup(&mut viewer);
                let id = mirror.id();
                let output = crate::open::FilterOutput { mirror, file: output };
                this.open_file(crate::open::OpenRequest::new(mc_vfs::DocPlace::Unnamed, crate::open::Open::Output(Box::new(viewer), Some(output))), window, cx);
                cx.spawn(async move |this, cx| {
                    use futures::StreamExt as _;
                    while let Some(event) = events.next().await {
                        let alive = this.update(cx, |this, cx| {
                            let Some(viewer) = this.filter_view(id) else {
                                return false;
                            };
                            match event {
                                // Вивід лише росте: подія, що відстала від
                                // першої сторінки `output`, розміру не меншить.
                                mc_session::launch::FilterEvent::Grew(size) => {
                                    viewer.set_size(size.max(viewer.size));
                                    this.viewer_fetch(cx);
                                }
                                // Вивід команди, як у MC (`mcview_show_error`):
                                // stderr — повідомленням «Error». Вивід, що не
                                // записався (PT-6.10), — ще й причина, а
                                // переглядач каже, що вивід неповний; сигнал —
                                // як будь-який інший кінець.
                                mc_session::launch::FilterEvent::Finished { stderr, end } => {
                                    let mut lines = Vec::new();
                                    if let mc_session::launch::FilterEnd::OutputFailed(text) = end {
                                        if let Some(command) = &mut viewer.command {
                                            command.push_str(FILTER_INCOMPLETE);
                                        }
                                        lines.push(text);
                                    }
                                    let stderr = stderr.trim_end();
                                    if !stderr.is_empty() {
                                        lines.push(stderr.to_string());
                                    }
                                    if !lines.is_empty() {
                                        this.modals.error(lines.join("\n"));
                                    }
                                }
                            }
                            cx.notify();
                            true
                        });
                        if !matches!(alive, Ok(true)) {
                            break;
                        }
                    }
                })
                .detach();
            },
            window,
            cx,
        );
    }

    /// Переглядач виводу команди `id` — поки його екран відкритий.
    fn filter_view(&mut self, id: u64) -> Option<&mut mc_viewer::Viewer> {
        self.all_screens_mut().find_map(|screen| match screen {
            Screen::File(file) if file.filter.as_ref().is_some_and(|filter| filter.id() == id) => file.view_mut().and_then(crate::views::FileView::viewer_mut),
            _ => None,
        })
    }

    pub(crate) fn compare_dirs(&mut self, _: &CompareDirs, _w: &mut Window, cx: &mut Context<Self>) {
        if [Side::Left, Side::Right].iter().any(|side| self.mode(*side) != PanelMode::Listing) {
            self.modals.error("Both panels should be in the listing mode\nto use this command");
        } else {
            self.modals.show(crate::query::QueryDialog::new("Compare directories", "Select compare method:".into(), &["&Quick", "&Size only", "&Thorough", "&Cancel"], 0, false, move |this, answer, _, cx| {
                let mode = match answer {
                    Some(0) => Some(mc_panel::CompareMode::Quick),
                    Some(1) => Some(mc_panel::CompareMode::SizeOnly),
                    Some(2) => Some(mc_panel::CompareMode::Thorough),
                    _ => None,
                };
                if let Some(mode) = mode { this.compare_dirs_with(mode, cx); }
            }).boxed());
        }
        cx.notify();
    }

    /// Активна панель проти сусідньої, потім навпаки (`compare_dir` двічі).
    /// Розмір і час — тут; вміст пар однакового розміру (Thorough) порівнює
    /// Opsbox під вікном прогресу (OP-8.1). Позначки ставляться за іменами,
    /// якщо панелі тим часом лишились у тих самих каталогах; Abort —
    /// позначки як були.
    fn compare_dirs_with(&mut self, mode: mc_panel::CompareMode, cx: &mut Context<Self>) {
        let (active, other) = (self.active, self.active.other());
        let compared = mc_panel::compare_dirs(&self.list(active).entries_snapshot(), &self.list(other).entries_snapshot(), mode);
        let contents = compared.contents();
        if contents.is_empty() {
            let (left, right) = compared.settle(&std::collections::HashSet::new());
            self.list_mut(active).mark_names(&left);
            self.list_mut(other).mark_names(&right);
            return;
        }
        // Вміст порівнює Opsbox: без з'єднання — сказати, а не мовчати
        // (OP-8.1a).
        if !self.session_ready(cx) {
            return;
        }
        let dirs = (self.list(active).cwd.clone(), self.list(other).cwd.clone());
        let cancel = mc_fileops::Cancel::new();
        let (progress, events) = futures::channel::mpsc::unbounded();
        self.launch_operation(crate::operations::OpLaunch::Compare { cancel: cancel.clone(), progress: events }, cx);
        let compare_dirs = dirs.clone();
        self.call_result(self.link_target(), crate::call::Call::action(),
            // Збій порівняння — сам вид відповіді (`Compared::Failed`).
            move |host| async move { crate::call::in_reply(host.operations().compare(&compare_dirs.0, &compare_dirs.1, &contents, cancel, progress)).await },
            move |this, outcome, _| match outcome.value() {
                mc_fileops::Compared::Done(differ) => {
                    if (this.list(active).cwd.clone(), this.list(other).cwd.clone()) == dirs {
                        let (left, right) = compared.settle(&differ.into_iter().collect());
                        this.list_mut(active).mark_names(&left);
                        this.list_mut(other).mark_names(&right);
                    }
                }
                mc_fileops::Compared::Cancelled => {}
                mc_fileops::Compared::Failed(err) => {
                    this.modals.error(err.to_string());
                }
            },
            cx,
        );
    }

    pub(crate) fn sort_order(&mut self, action: &Sort, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_checks(crate::options::ChecksKind::Sort, action.side.unwrap_or(self.active));
        cx.notify();
    }

    /// Esc, якого не взяв діалог (EN-12): меню, швидкий пошук.
    pub(crate) fn dialog_cancel(&mut self, _: &DialogCancel, _w: &mut Window, cx: &mut Context<Self>) {
        if self.menubar.close() {
            cx.notify();
            return;
        }
        // Esc — верхньому: модалці над швидким пошуком, а не пошуку під нею.
        if self.input_layer().top() == crate::input::InputLayer::QuickSearch && self.stop_search() {
            cx.notify();
        }
    }

    /// Ввід повз систему дій: діалог, швидкий пошук, Run screen, Prompt
    /// з'їдають клавішу самі, інакше кожна літера мусила б бути біндом.
    /// Клавіша йде стеком шарів згори вниз до першого, хто її взяв (B-133).
    pub(crate) fn modal_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stack = self.input_layer();
        for layer in stack.walk() {
            if self.layer_key(layer, &event.keystroke, window, cx) {
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
    }

    /// Клавіша шару `layer`: `true` — шар її взяв.
    fn layer_key(&mut self, layer: crate::input::InputLayer, keystroke: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use crate::input::InputLayer as L;
        let m = &keystroke.modifiers;
        match layer {
            L::Menu => !m.control && !m.alt && self.menu_hotkey(&keystroke.key, window, cx),
            L::Modal => {
                // Alt-h у полі діалогу з історією — список історії (B-019).
                if keystroke.key == "h" && m.alt && !m.control && !m.shift && self.field_history_list(window, cx) {
                    return true;
                }
                // Діалог-об'єкт розбирає клавішу сам (EN-12).
                self.dialog_key(keystroke, window, cx).unwrap_or(false)
            }
            // Швидкий пошук — накладка панелі: модалка над ним бере клавіші
            // першою (archReview261011 §9.10).
            L::QuickSearch => self.quick_search_key(keystroke),
            // SH-11.3: на Run screen клавіші йдуть програмі, крім тих, що
            // забрав keymap.
            L::Run(id) => self.run_screen_key(id, keystroke),
            // Screen Shell (SL-5.10): клавіші — програмі, крім тих, що забрав
            // keymap. Над вільним Shell стоїть Prompt: клавіша, від якої він
            // відмовився, нічого не робить — вільний bash повз Prompt нічого
            // не отримує (SL-3.8), і колом через набране наперед вона не
            // вертається (SPEC prompt-commitment PC-3.1, R-55).
            L::Shell(id) if self.prompt_at() == Some(crate::shelllayer::PromptAt::Shell(id)) => true,
            L::Shell(id) => self.shell_screen_key(id, keystroke),
            // Питання програми на місці Prompt (SH-8.8).
            L::Question => self.prompt.answer_key(keystroke),
            // Main log: прокрутка, далі — Prompt.
            L::Runs => self.main_log_key(keystroke, window, cx),
            // Питання програми володіє клавішами набору (PC-2.1): чого не
            // взяла відповідь, того не бере й схований рядок під нею.
            L::Prompt if self.input_layer().question() => false,
            L::Prompt => {
                // Esc скасовує доповнення, що рахується (SH-7.4), і прибирає
                // вставку кількох рядків (SH-7.8).
                if self.prompt.escape_completion(keystroke) || self.prompt.escape_paste(keystroke) {
                    return true;
                }
                // Ctl-d на порожньому Prompt закриває бекенд (SL-5.9):
                // Shell виходить сам, Parent закриває Runs; посеред рядка —
                // стирання знака.
                if self.prompt.is_empty() && is_ctrl_d(keystroke) {
                    self.prompt_eof(cx);
                    return true;
                }
                // Ctl-c дійшов до Prompt — бекенд вільний, сигнал нікому
                // (DR-451), а копіювати нічого: позначене взяла б команда
                // `ClipboardCopy` розділу `[prompt]` (MK-2.5). Рядок
                // відкинуто, як у bash.
                if is_ctrl_c(keystroke) {
                    self.prompt.interrupt();
                    return true;
                }
                // Набір у Prompt — його розбір (I-15.3).
                self.prompt.command_key(keystroke)
            }
            // Клавіші екранів — прив'язки keymap.
            L::Viewer | L::DiffViewer | L::Editor | L::Panels => false,
        }
    }

    /// Текст — у ціль вставки (`paste_target`, MK-2.3): з буфера обміну
    /// текстом і PRIMARY середньою кнопкою. `false` — вставляти нікуди.
    pub(crate) fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let layer = self.input_layer();
        match self.paste_target() {
            crate::clipboard::PasteTarget::Terminal(crate::runs::ShellScreen::Run(id)) => self.run_screen_paste(id, text, cx),
            crate::clipboard::PasteTarget::Terminal(crate::runs::ShellScreen::Shell(id)) => self.shell_screen_paste(id, text, cx),
            // Prompt пам'ятає вставку кількох рядків, щоб Esc прибрав саме її
            // (SH-7.8); посеред Ctl-r вставка приймає пошук і йде в знайдений
            // рядок.
            crate::clipboard::PasteTarget::Field | crate::clipboard::PasteTarget::Panels if layer.prompt() && !layer.question() && !layer.blocked() => {
                self.prompt.search_accept();
                self.prompt.paste(text);
            }
            crate::clipboard::PasteTarget::Field => {
                // Відповідь — один рядок: пароль із менеджера паролів часто
                // несе перевід рядка в кінці.
                let text = if layer.question() { text.lines().next().unwrap_or_default() } else { text };
                let Some(input) = self.input_field() else { return false };
                input.paste(text);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(crate) fn about(&mut self, _: &About, _w: &mut Window, cx: &mut Context<Self>) {
        let text = format!(
            "ZMC {} - a two-panel file manager on Zed engines. GPL-3.0-or-later.\nSupport ZMC: {SUPPORT_URL}",
            crate::VERSION
        );
        // Enter закриває, як і досі: кнопка за замовчуванням — OK.
        self.modals.show(
            crate::query::QueryDialog::new("About", text, &["&Support", "&OK"], 1, false, |_, answer, _, cx| {
                if answer == Some(0) {
                    cx.open_url(SUPPORT_URL);
                }
            })
            .boxed(),
        );
        cx.notify();
    }

    /// `quit_cmd_internal`: з іншими відкритими екранами — запитання про
    /// них; інакше з `confirm exit` — «Do you really want to quit?».
    pub(crate) fn quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        // Поки на screen працює програма (Run чи зайнятий Shell), F10 іде їй
        // (SL-12.7).
        if self.program_running_on_screen() {
            cx.propagate();
            return;
        }
        self.quit_cmd(false, window, cx);
    }

    /// У terminal, якому належить ввід (на весь екран чи в strip з
    /// командою, ST-3.1a), працює програма: Run працює, чи Shell зайнятий
    /// (SL-12.7).
    pub(crate) fn program_running_on_screen(&self) -> bool {
        match self.session.shell.input_terminal() {
            Some(crate::runs::ShellScreen::Run(id)) => self.session.shell.runs.get(id).is_some_and(|run| run.running()),
            Some(crate::runs::ShellScreen::Shell(id)) => self.session.shell.shells.get(id).is_some_and(|s| s.busy()),
            _ => false,
        }
    }

    /// Вихід чи переїзд скасовано (людина лишилась, крок не вдався, сесію
    /// змінено): очікування його кроків кинуто разом із ним (Н7).
    pub(crate) fn quit_cancel(&mut self) {
        self.quit = None;
    }

    /// Вихід, що йде, — той самий, що почав крок `token`.
    fn quit_still(&self, token: u64) -> bool {
        self.quit.as_ref().is_some_and(|quit| quit.token == token)
    }

    /// Очікування кроку — виходу, що йде.
    fn quit_hold(&mut self, task: gpui::Task<()>) {
        if let Some(quit) = self.quit.as_mut() {
            quit.tasks.push(task);
        }
    }

    /// Вихід (PRD §36.3.2, EK-4.2): без зв'язку чи на кінці сесії робочого
    /// столу — одразу; інакше — оцінка того, що пропаде, й одне питання.
    pub(crate) fn quit_cmd(&mut self, quiet: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Без зв'язку (EK-4.6) і на кінці сесії робочого столу (EK-4.7) вікно
        // закривається одразу, без питань і без leftoff, як падіння Pult:
        // сесія лишається в таборі незайнятою й буде в списку при запуску.
        if !self.asks_before_leaving() || self.desktop_ending {
            self.quit_now(cx);
            return;
        }
        // Вихід — не переїзд: переїзд, скасований раніше на питанні, тут
        // уже не діє.
        self.quit_cancel();
        self.quit = Some(Quitting::new(None, self.debts.mark()));
        self.quit_assess(quiet, window, cx);
    }

    /// Вихід без питань і без `leftoff.conf`, як падіння Pult (EK-4.6, EK-4.7).
    fn quit_now(&mut self, cx: &mut Context<Self>) {
        self.quit_cancel();
        self.conf_save(cx);
        // Тимчасовий корінь — геть і тут (EN-1.3, R-188).
        self.sftp_disconnect_all();
        cx.quit();
    }

    /// Закриття сесії — вихід чи переїзд (P-13.4): що пропаде з нею, —
    /// пункти, незбережене яких зникне з лічильником (EK-4.3), і злиття
    /// переглядачів різниць. `quiet` — без «Do you really want to quit?».
    pub(crate) fn quit_assess(&mut self, quiet: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Злиття, що пишеться, не обірвати й не відкотити: вихід чекати не
        // може (EN-14.2).
        if self.screens_with_ids().any(|(_, screen)| matches!(screen, crate::screens::Screen::Diff(state) if state.work == crate::diff_view::DiffWork::Writing)) {
            self.quit_cancel();
            self.modals.message("Quit", crate::screens::BUSY_TEXT);
            cx.notify();
            return;
        }
        // Сесії вікно не тримає — питати нема про що (WB-2.1, EK-4.6): вихід
        // одразу, переїзд — теж, і своя сесія, якої зв'язок не тримає,
        // лишається покинутою (Keep): закрити її без питання означало б
        // викинути незбережене (R-04).
        if !self.asks_before_leaving() {
            match self.quit.take().and_then(|quit| quit.relocation) {
                Some(relocation) => self.relocate(relocation, true, window, cx),
                None => self.quit_now(cx),
            }
            return;
        }
        // Сесію вікно тримає, а вона ще переприв'язується: оцінювати нема на
        // чому — вихід чи переїзд скасовано з поясненням (SO-1.4, R-224).
        let Some(host) = self.quiet() else {
            self.quit_cancel();
            self.no_session(cx);
            return;
        };
        let closing = host.closing_entries();
        let Some(token) = self.quit.as_ref().map(|quit| quit.token) else { return };
        let task = cx.spawn_in(window, async move |this, cx| {
            let closing = closing.await;
            this.update_in(cx, |this, window, cx| {
                if !this.quit_still(token) {
                    return;
                }
                match closing {
                    Ok(entries) => this.quit_ask(quiet, entries, window, cx),
                    // Збій запиту — не «незбереженого нема»: вихід скасовується, і
                    // людина повторить його (B-144).
                    Err(err) => {
                        this.quit_cancel();
                        this.modals.message("Quit", format!("Cannot list unsaved files of the session:\n{err}"));
                        cx.notify();
                    }
                }
            })
            .ok();
        });
        self.quit_hold(task);
    }

    /// Одне питання на закриття сесії (PRD §36.3.2): що працює і що
    /// пропаде; Keep — сесія лишається з усім, Quit — усе закривається без
    /// збереження, Cancel — лишитися. Втрачати нічого — без питання, хіба
    /// що «Do you really want to quit?» з `confirm_exit`, як у MC.
    fn quit_ask(&mut self, quiet: bool, entries: Vec<mc_session::document::EntryInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let relocation = self.quit.as_ref().and_then(|quit| quit.relocation.as_ref());
        let title = match relocation {
            Some(crate::valises::Relocation::Switch { name, .. }) => format!("Switch to \"{name}\""),
            Some(crate::valises::Relocation::Move { host, .. }) => format!("Move camp to {}", if host.is_empty() { "localhost" } else { host }),
            Some(crate::valises::Relocation::Pickup { label, .. }) => format!("Pick up \"{label}\""),
            None => "Close window".to_string(),
        };
        let relocating = relocation.is_some();
        let running = self.running_shells();
        let mut lost: Vec<String> = entries
            .iter()
            .map(|entry| match self.screen_of_entry(entry.entry).and_then(|id| self.file_by_id(id)) {
                Some(file) => file.name(usize::MAX, cx),
                None => entry.place.title(),
            })
            .collect();
        let named: Vec<u64> = entries.iter().map(|entry| entry.entry).collect();
        for (_, screen) in self.screens_with_ids() {
            match screen {
                // Змінене, якого Opsbox ще не знає: черга правок першого етапу
                // F4 (FS-3.4) — пропаде з вікном і на Keep теж.
                crate::screens::Screen::File(file) if file.closing_loses(cx) && file.entry().is_none_or(|entry| !named.contains(&entry)) => lost.push(file.name(usize::MAX, cx)),
                // Злите переглядачем різниць у файли (з резервними копіями)
                // Quit повертає з копій, як «No» на «Save with exit?» MC;
                // Keep лишає злитим і прибирає копії.
                crate::screens::Screen::Diff(state) if state.is_merged() => {
                    lost.push(format!("merges in {}", state.paths().iter().map(mc_vfs::VfsPath::display).collect::<Vec<_>>().join(" / ")));
                }
                _ => {}
            }
        }
        if running.is_empty() && lost.is_empty() {
            if !relocating && !quiet && self.conf.config().confirm.exit {
                self.modals.show(crate::query::QueryDialog::new("mc", "Do you really want to quit?".to_string(), &["&Yes", "&No"], 0, false, move |this, answer, window, cx| {
                    if answer == Some(0) {
                        this.quit_shoot(window, cx);
                    } else {
                        this.quit_cancel();
                    }
                }).boxed());
                cx.notify();
            } else {
                self.quit_finish(false, window, cx);
            }
            return;
        }
        let mut text = String::new();
        if !running.is_empty() {
            text.push_str("Still running in this window:");
            for line in &running {
                text.push_str("\n  ");
                text.push_str(line);
            }
        }
        if !lost.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("Unsaved changes will be lost:");
            for line in lost.iter().take(QUIT_LIST) {
                text.push_str("\n  ");
                text.push_str(&mc_text::truncate_middle(line, crate::valises::COLS));
            }
            if lost.len() > QUIT_LIST {
                text.push_str(&format!("\n  …and {} more", lost.len() - QUIT_LIST));
            }
        }
        let buttons: &'static [&'static str] = if relocating { &["&Close", "&Keep", "C&ancel"] } else { &["&Quit", "&Keep", "C&ancel"] };
        self.modals.show(crate::query::QueryDialog::new(Box::leak(title.into_boxed_str()), text, buttons, 2, false, move |this, answer, window, cx| match answer {
            Some(0) => this.quit_shoot(window, cx),
            Some(1) => this.quit_keep(window, cx),
            _ => this.quit_cancel(),
        }).boxed());
        cx.notify();
    }

    /// Quit (PRD §36.3.2): закрити все без збереження. Злиття переглядачів
    /// різниць повертаються з копій; незбережене пунктів викидає закриття
    /// сесії в Opsbox (EK-4.4).
    fn quit_shoot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let merged: Vec<u64> = self
            .screens_with_ids()
            .filter(|(_, screen)| matches!(screen, crate::screens::Screen::Diff(state) if state.is_merged()))
            .map(|(id, _)| id)
            .collect();
        for id in merged {
            self.diff_finish(id, crate::diff_view::Finish::Abandon, cx);
        }
        self.quit_finish(false, window, cx);
    }

    /// Keep (EK-4.2): сесія лишається з усім незбереженим. Стан переглядача
    /// різниць живе лише в Pult і зникає з вікном, тож злиття завершуються,
    /// як «Save»: злите лишається у файлах, а копії `~~~` прибираються, бо
    /// жоден наступний запуск про них не знає (R-98).
    fn quit_keep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let merged: Vec<u64> = self
            .screens_with_ids()
            .filter(|(_, screen)| matches!(screen, crate::screens::Screen::Diff(state) if state.is_merged()))
            .map(|(id, _)| id)
            .collect();
        for id in merged {
            self.diff_finish(id, crate::diff_view::Finish::Save, cx);
        }
        self.quit_finish(true, window, cx);
    }

    /// Закриття вікна — та сама команда Quit, що й F10, з тими
    /// самими питаннями. Вікно не закривається саме: вихід — після закриття
    /// сесії.
    pub fn window_should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.quit_cmd(false, window, cx);
        false
    }

    /// Останній крок виходу чи переїзду. Спершу змінені копії робочого
    /// столу — на місце (I-21.16, EN-4.4a): вихід чекає записів, а невдалий
    /// запис скасовує вихід і називає лишену людині копію. Далі — справи,
    /// які вихід мусить дочекатись (quit-debts QD-2.1): повернення з копій
    /// злиття, закриття пунктів. Справа, що не вдалась від
    /// початку виходу, скасовує його: її повідомлення людина вже бачить.
    fn quit_finish(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(quit) = self.quit.as_mut() else { return };
        if quit.flushing {
            return;
        }
        quit.flushing = true;
        let (token, mark) = (quit.token, quit.debts_mark);
        let flushed = self.flush_desktop_copies(cx);
        // Справа, що зависла без зв'язку (запит у черзі сесії), не тримає
        // вікна без кінця: межа — `DEBTS_WAIT`.
        let settled = futures::future::select(Box::pin(self.debts.settled()), cx.background_executor().timer(DEBTS_WAIT));
        let task = cx.spawn_in(window, async move |this, cx| {
            let failed = flushed.await;
            settled.await;
            this.update_in(cx, |this, window, cx| {
                if !this.quit_still(token) {
                    return;
                }
                if let Some(failed) = failed {
                    this.quit_cancel();
                    this.modals.message("Quit", failed);
                    cx.notify();
                    return;
                }
                if this.debts.failed_since(mark) {
                    this.quit_cancel();
                    cx.notify();
                    return;
                }
                this.quit_finish_now(keep, window, cx);
            })
            .ok();
        });
        self.quit_hold(task);
    }

    /// Налаштування — у файли, далі переїзд або закриття сесії й вікна
    /// (`keep` — сесія лишається).
    fn quit_finish_now(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let relocation = self.quit.take().and_then(|quit| quit.relocation);
        self.conf_save(cx);
        // Switch valise і Move camp — вікно лишається, сесія нова (P-13.3):
        // копії «Open with» і корінь тимчасових каталогів живуть далі
        // (EN-4.4a, codeReview261012 R-02).
        if let Some(relocation) = relocation {
            self.relocate(relocation, keep, window, cx);
            return;
        }
        self.sftp_disconnect_all();
        self.close_link_and_quit(keep, cx);
    }

    /// `show_editor_viewer_history`: список під верхнім краєм екрана.
    pub(crate) fn editor_viewer_history(
        &mut self,
        _: &EditorViewerHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Історія файлів — з бази Opsbox (P-7.2); список — над екраном, з
        // якого просили, поки він той самий.
        self.call_in(self.screen_target(), crate::call::Call::action().context("Cannot read the file history"),
            move |host| host.history().files(),
            |this, items, window, _| {
                this.show_history(FILE_HISTORY, crate::chooser::ChooserKeys::FileHistory, items, None, (0, 0), window, |this, end, chosen, window, cx| match end {
                    // Enter у редакторі — редагувати, у переглядачі — дивитися
                    // (`editcmd.c:1153`, `actions_cmd.c:348`); на панелях —
                    // перейти до файла.
                    crate::chooser::ChooserEnd::Chosen(_) => {
                        let edit = this.file().map(|file| file.mode() == crate::views::FileMode::Edit);
                        this.file_history_open(&chosen, edit, window, cx);
                    }
                    crate::chooser::ChooserEnd::Row(command, _) => this.file_history_open(&chosen, Some(command == crate::chooser::RowCommand::Edit), window, cx),
                    crate::chooser::ChooserEnd::Cancelled => {}
                });
            },
            window,
            cx,
        );
    }

    /// Delete у списку історії файлів: запис `gone` уже знято зі списку —
    /// геть і з бази Opsbox.
    pub(crate) fn file_history_forget(&mut self, gone: String, cx: &mut Context<Self>) {
        // Збій забування — у журнал (SC-8.3): `forget` пише його сам.
        self.call(self.link_target(), crate::call::Call::action(), move |host| crate::call::in_reply(host.history().forget(&[gone])), |_, _, _| {}, cx);
    }

    /// Sht-Del у списку історії файлів `list` (`listbox.c:322`):
    /// питання «History cleanup» поверх списку; Yes — уся історія геть,
    /// разом зі списком, No — список лишається.
    pub(crate) fn file_history_clear_ask(&mut self, list: crate::modals::Ticket, items: Vec<String>, cx: &mut Context<Self>) {
        // Без `confirm_history_cleanup` MC чистить без питання.
        if !self.conf.config().confirm.history_cleanup {
            self.file_history_clear(list, items, cx);
            cx.notify();
            return;
        }
        self.modals.show(crate::query::QueryDialog::new("History cleanup", "Do you want clean this history?".into(), &["&Yes", "&No"], 0, true, move |this, answer, _, cx| {
            if answer == Some(0) {
                this.file_history_clear(list, items, cx);
            }
        }).boxed());
        cx.notify();
    }

    /// Уся історія файлів геть, разом зі списком `list`.
    fn file_history_clear(&mut self, list: crate::modals::Ticket, items: Vec<String>, cx: &mut Context<Self>) {
        self.dismiss(list, cx);
        self.call(self.link_target(), crate::call::Call::action(), move |host| crate::call::in_reply(host.history().forget(&items)), |_, _, _| {}, cx);
    }

    /// Вибір з історії файлів: `edit` — F4 чи F3, `None` — Enter: каталог
    /// файлу в панель і курсор на нього.
    pub(crate) fn file_history_open(&mut self, name: &str, edit: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        // Запис — шлях екрана: локальний чи адреса файла з сервера
        // (codeReview261006 #28); відкриття одне, де б файл не лежав (OP-5.7).
        // Запис — ключ `filepos`, оборотна форма (PF-1.2).
        let Some(file) = mc_vfs::VfsPath::parse_stored(name) else {
            self.modals.error(format!("Cannot open {name}"));
            return;
        };
        match edit {
            Some(true) => self.open_file(crate::open::OpenRequest::edit(file), window, cx),
            Some(false) => self.open_file(crate::open::OpenRequest::view(file), window, cx),
            None => {
                let dir = file.parent().unwrap_or_else(|| file.clone());
                // Курсор — на файл: ім'я їде в самому переході (AO-1.3).
                let select = file.file_name();
                // Сервер — тим самим шляхом, що й hotlist: з'єднання, пароль,
                // повернення з кореня сервера.
                if matches!(dir, mc_vfs::VfsPath::Sftp { .. } | mc_vfs::VfsPath::Ops { .. }) {
                    self.sftp_cd(self.active, &dir.display(), select, cx);
                    return;
                }
                let failure = format!("Cannot change directory to\n{}", dir.display());
                self.navigate_selecting(self.active, crate::panelload::Nav::Cd(dir, failure), select, cx);
            }
        }
    }
}

impl McShell {
    /// Ціль F5/F6 з діалогу, коли вже відомо, чи вона наявний каталог.
    /// Останній сегмент — ім'я цілі, а не каталог, як у
    /// `file_mask_dialog` (`filegui.c:1492`): з маскою; або коли
    /// джерело одне, а такого каталогу нема — F6 `a.txt` → `b.txt`
    /// перейменовує. «Dive» міняє лише випадок кількох джерел.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn copy_to_target(
        &mut self,
        mode: mc_fileops::Mode,
        sources: Vec<crate::operations::Target>,
        path: mc_vfs::VfsPath,
        raw: &str,
        is_dir: bool,
        source_mask: String,
        options: mc_fileops::Options,
        background: bool,
        origin: crate::fsop::Origin,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (target_dir, target_mask) = split_target(path, raw, is_dir, sources.len() == 1, options.dive_into_existing);
        let masks = mc_fileops::Masks {
            source: source_mask,
            target: target_mask,
        };
        self.start_copy(mode, sources, target_dir, masks, options, background, origin, cx)
    }
}

/// Каталог цілі й маска призначення з рядка цілі F5/F6 (`file_mask_dialog`,
/// `filegui.c:1492`): останній сегмент — маска, якщо він із шаблоном або
/// джерело одне, а такого каталогу нема; інакше ціль — каталог, і ім'я
/// лишається цілком — `\0`, як у MC (`filegui.c:1498`), а не `*`: та бере
/// першу групу маски джерела й обрізала б `a.txt` маскою `*.txt` до `a`.
fn split_target(path: mc_vfs::VfsPath, raw: &str, is_dir: bool, only_one: bool, dive: bool) -> (mc_vfs::VfsPath, String) {
    let whole = || "\\0".to_string();
    let segment = path
        .file_name()
        .filter(|_| !raw.ends_with('/') && path.parent().is_some())
        .map(|name| name.to_string_lossy().into_owned());
    match segment {
        Some(name) => {
            // Шаблон — лише неекрановані `*`, `?` і `\0`…`\9` (`is_wildcarded`
            // MC, R-131): екрановане ім'я лишається іменем.
            let wild = mc_fileops::is_wildcarded(&name);
            let keep_name = if dive {
                (!only_one && !wild) || (only_one && is_dir)
            } else {
                !wild && (!only_one || is_dir)
            };
            if keep_name {
                // Ім'я в шляху — без екранування маски.
                let path = match path.parent() {
                    Some(parent) if name.contains('\\') => parent.join(mc_fileops::unescape_mask(&name)),
                    _ => path,
                };
                (path, whole())
            } else {
                (path.parent().unwrap_or_else(|| path.clone()), name)
            }
        }
        None => (path, whole()),
    }
}

/// Ctl-c без інших модифікаторів: у Prompt — відкинути рядок, програмі —
/// сигнал (DR-451).
pub(crate) fn is_ctrl_c(keystroke: &gpui::Keystroke) -> bool {
    let m = &keystroke.modifiers;
    keystroke.key == "c" && m.control && !m.alt && !m.shift && !m.platform
}

/// Ctl-d без інших модифікаторів.
fn is_ctrl_d(keystroke: &gpui::Keystroke) -> bool {
    let m = &keystroke.modifiers;
    keystroke.key == "d" && m.control && !m.alt && !m.shift && !m.platform
}

#[cfg(test)]
mod tests {
    use super::split_target;
    use mc_vfs::VfsPath;
    use std::path::PathBuf;

    /// Ціль — наявний каталог, маска джерела `*.txt`: ім'я лишається цілим
    /// (`\0`, `filegui.c:1498`), а не обрізається до першої групи.
    #[test]
    fn ціль_каталог_лишає_ім_я_цілим() {
        let other = VfsPath::Local(PathBuf::from("/other"));
        for (raw, is_dir, only_one) in [("/other/", true, false), ("/other", true, true), ("/other", true, false)] {
            let (dir, mask) = split_target(other.clone(), raw, is_dir, only_one, false);
            assert_eq!(dir, other);
            assert_eq!(mc_fileops::rename_with("*.txt", &mask, "a.txt", true).as_deref(), Some("a.txt"));
            assert_eq!(mc_fileops::rename_with("a?c", &mask, "abc", true).as_deref(), Some("abc"));
            assert_eq!(mc_fileops::rename_with("^a", &mask, "abc", false).as_deref(), Some("abc"));
        }
        // Одне джерело, каталогу нема — останній сегмент стає маскою.
        let (dir, mask) = split_target(VfsPath::Local(PathBuf::from("/other/b.txt")), "/other/b.txt", false, true, false);
        assert_eq!(dir, other);
        assert_eq!(mask, "b.txt");
    }
}

