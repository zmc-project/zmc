//! Модальні діалоги: показ, навігація полями, підтвердження (§7, §22).

use super::*;

/// Вихід чи переїзд, що йде (OP-4.5): відповідь на «Still running», екрани,
/// які ще чекають рішення людини, і переїзд після закриття сесії. Переїзд
/// переживає питання «Still running»; знімається на Cancel у ньому, на
/// скасуванні в будь-якому екрані виходу і після самого переїзду чи виходу.
#[derive(Default)]
pub(crate) struct Quitting {
    pub(crate) relocation: Option<crate::valises::Relocation>,
    /// Відповідь на «Still running» (`Some(true)` — Keep) чи «нічого не
    /// працює» (`Some(false)`); `None` — ще не питали.
    keep: Option<bool>,
    /// Пункти, незбережене яких пропаде, уже отримали екрани (bigjob
    /// screen-cache EK-4.3).
    gathered: bool,
    /// Номери екранів виходу, по черзі.
    remaining: Vec<u64>,
    /// Список уже складено.
    started: bool,
    /// Змінені копії робочого столу пишуться на місце: вихід чекає.
    flushing: bool,
}

impl Quitting {
    /// Переїзд: спершу закриття сесії, як вихід (P-13.4).
    pub(crate) fn relocate(relocation: crate::valises::Relocation) -> Self {
        Self { relocation: Some(relocation), ..Self::default() }
    }
}


/// Заголовок-ключ списку «Viewed/edited files history».
pub(crate) const FILE_HISTORY: &str = "Viewed/edited files history";
/// Позначка в підписі переглядача, чий вивід команди не записався повністю
/// (PT-6.10).
const FILTER_INCOMPLETE: &str = " (output incomplete)";

impl McShell {
    // Пункти меню Options відкривають конф-файли в редакторі (DR-055).
    pub(crate) fn options_panel(&mut self, _: &OptionsPanel, window: &mut Window, cx: &mut Context<Self>) {
        self.open_conf("panels.conf", window, cx);
    }

    pub(crate) fn options_confirm(&mut self, _: &OptionsConfirm, window: &mut Window, cx: &mut Context<Self>) {
        self.open_conf("confirmation.conf", window, cx);
    }

    pub(crate) fn options_editor(&mut self, _: &OptionsEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.open_conf("editor.conf", window, cx);
    }

    /// `view_file_cmd`: «View file», ім'я під курсором.
    pub(crate) fn view_file(&mut self, _: &ViewFile, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        self.modals.show(crate::input_dialog::InputDialog::new("View file", "Filename:".into(), self.history_input(entry.display_name(), 40, "mc.fm.view-file"), |this, value, window, cx| {
            if value.is_empty() { return; }
            match this.resolve_screen_path(&value) { Ok(path) => this.open_file(crate::open::OpenRequest::new(path, crate::open::Open::Text(Box::new(|_| {}))), window, cx), Err(bad) => { this.modals.error(bad.to_string()); } }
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

    /// `edit_symlink_cmd` (Ctrl+X Ctrl+S): ціль читає Opsbox.
    pub(crate) fn edit_symlink(&mut self, _: &EditSymlink, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.fs_allowed(crate::fsop::FsCommand::EditSymlink, None, cx) {
            return;
        }
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        let name = entry.display_name();
        let is_link = matches!(entry.kind, mc_panel::EntryKind::Symlink);
        let path = entry.path();
        self.call_result(self.content_dir_target(self.active), crate::call::Call::action().wait(),
            move |host| async move { host.files().read_link(&path).await },
            move |this, target, cx| {
                this.modals.show(match target {
                    Ok(target) if is_link => {
                        let old = target.to_string_lossy().into_owned();
                        crate::input_dialog::InputDialog::new("Edit symlink", format!("Symlink '{}' points to:", mc_text::truncate_middle(&name, 32)), this.history_input(old.clone(), 40, "mc.fm.edit-link"), move |this, value, _, cx| {
                            this.edit_symlink_done(name, old, value, cx);
                        }).boxed()
                    }
                    _ => crate::messages::error(format!("'{name}' is not a symbolic link")),
                });
                cx.notify();
            },
            cx,
        );
    }

    /// Нова ціль посилання `name` (була `old`) — атомарно (I-13.5, B-093):
    /// нове посилання поруч під тимчасовим іменем і `rename` на місце
    /// старого — посилання не зникає ні на мить, а при помилці лишається
    /// старе.
    pub(crate) fn edit_symlink_done(&mut self, name: String, old: String, value: String, cx: &mut Context<Self>) {
        if value.is_empty() || value == old {
            return;
        }
        let cwd = self.list(self.active).cwd.clone();
        let link = cwd.join(&name);
        let temp = cwd.join(format!(".{name}.zmc-tmp"));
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
                    return Some(format!("Cannot edit symlink\n{value}\n{err}"));
                }
                if let Err(err) = moved {
                    // Прибирається саме створене посилання — на його вузлі.
                    let _ = made.object.remove().await;
                    return Some(format!("Edit symlink, unable to replace\n{name}\n{err}"));
                }
                None
            },
            |this, error, cx| {
                if let Some(body) = error {
                    this.modals.error(body);
                }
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
                let mc_session::launch::Filtered { mirror, output, probe, mut events } = match started {
                    Ok(started) => started,
                    Err(err) => {
                        this.modals.error(err.to_string());
                        return;
                    }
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
            Screen::File(file) if file.filter.as_ref().is_some_and(|filter| filter.id() == id) => match file.view_mut() {
                Some(crate::views::FileView::Text(viewer)) => Some(&mut **viewer),
                _ => None,
            },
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
            move |host| async move { host.operations().compare(&compare_dirs.0, &compare_dirs.1, &contents, cancel, progress).await },
            move |this, outcome, _| match outcome {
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

    pub(crate) fn options_config(&mut self, _: &OptionsConfig, window: &mut Window, cx: &mut Context<Self>) {
        self.open_conf("configuration.conf", window, cx);
    }

    pub(crate) fn sort_order(&mut self, action: &Sort, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_checks(crate::options::ChecksKind::Sort, action.side.unwrap_or(self.active));
        cx.notify();
    }

    pub(crate) fn options_layout(&mut self, _: &OptionsLayout, window: &mut Window, cx: &mut Context<Self>) {
        self.open_conf("layout.conf", window, cx);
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
                // Вставка, як її робить термінал під MC: Shift+Insert чи
                // Ctrl+Shift+V. На панелях без діалогу вставка — команда
                // `ClipboardPaste`: там можуть бути файли. Файли з буфера —
                // шляхами цього табору, як у Main log (codeReview261011 R-03).
                if mc_termview::is_paste_key(keystroke) && self.paste_target().is_some() {
                    self.paste_clipboard_text(false, cx);
                    return true;
                }
                // Alt+H у полі діалогу з історією — список історії (B-019).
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
            L::Run(id) => self.run_screen_key(id, keystroke, cx),
            // Screen Shell (SL-5.10): клавіші — програмі, крім тих, що забрав
            // keymap; над вільним Shell Prompt стоїть вище в стеку.
            L::Shell(id) => self.shell_screen_key(id, keystroke, cx),
            // Питання програми на місці Prompt (SH-8.8).
            L::Question => self.prompt.answer_key(keystroke),
            // Main log: прокрутка, далі — Prompt.
            L::Runs => self.main_log_key(keystroke, window, cx),
            L::Prompt => {
                // Esc прибирає вставку кількох рядків (SH-7.8).
                if self.prompt.escape_paste(keystroke) {
                    return true;
                }
                // Ctrl+D на порожньому Prompt закриває бекенд (SL-5.9):
                // Shell виходить сам, Parent закриває Runs; посеред рядка —
                // стирання знака.
                if self.prompt.is_empty() && is_ctrl_d(keystroke) {
                    self.prompt_eof(cx);
                    return true;
                }
                // Набір у Prompt — його розбір (I-15.3).
                self.prompt.command_key(keystroke)
            }
            // Клавіші екранів — прив'язки keymap.
            L::Viewer | L::DiffViewer | L::Editor | L::Panels => false,
        }
    }

    /// Куди йде вставка з буфера обміну: поле з фокусом у діалозі, а без
    /// діалогу на панелях — командний рядок.
    pub(crate) fn paste_target(&mut self) -> Option<&mut Input> {
        // Куди — вирішує шар введення (OP-6.6), а не своя перевірка екранів.
        let layer = self.input_layer();
        match layer.top() {
            crate::input::InputLayer::Menu => return None,
            crate::input::InputLayer::Modal => {}
            // Питання програми на місці Prompt — вставка у відповідь, а не в
            // Prompt, звідки Enter виконав би пароль як команду
            // (codeReview261009 #4).
            _ if layer.question() => return Some(self.prompt.answer_mut()),
            // Prompt — під Panels і в Main log (№14).
            _ if layer.prompt() => return Some(self.prompt.line_mut()),
            _ => return None,
        }
        let ticket = self.modals.top_ticket()?;
        self.dialog_field(ticket)
    }

    /// Вставляє текст у [`Self::paste_target`]. `false` — вставляти нікуди.
    pub(crate) fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        // Відповідь — один рядок: пароль із менеджера паролів часто несе
        // перевід рядка в кінці.
        let text = if self.input_layer().question() { text.lines().next().unwrap_or_default() } else { text };
        let Some(input) = self.paste_target() else {
            return false;
        };
        input.paste(text);
        cx.notify();
        true
    }

    pub(crate) fn about(&mut self, _: &About, _w: &mut Window, cx: &mut Context<Self>) {
        self.modals.message(
            "About",
            concat!(
                "ZMC ",
                env!("CARGO_PKG_VERSION"),
                " - a two-panel file manager on Zed engines. GPL-3.0-or-later."
            ),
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

    /// Вихід (bigjob screen-cache EK-4.2): питання про відкриті екрани —
    /// з числом пунктів списку сесії й місцевих екранів.
    pub(crate) fn quit_cmd(&mut self, quiet: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Без зв'язку (EK-4.6) і на кінці сесії робочого столу (EK-4.7) вікно
        // закривається одразу, без питань і без leftoff, як падіння Pult:
        // сесія лишається в таборі незайнятою й буде в списку при запуску.
        if !self.link.is_held() || self.desktop_ending {
            self.conf_save(cx);
            cx.quit();
            return;
        }
        if self.quiet().is_none() {
            let others = self.code_screen_count();
            self.quit_screens(quiet, others, window, cx);
            return;
        }
        // Не прочитався список — виходу нема, як і на питанні про
        // незбережене (B-144).
        let link = self.link_target();
        self.call_in(link, crate::call::Call::action().context("Cannot list the files of the session"), |host| host.list_entries(), move |this, entries, window, cx| {
            let others = this.code_rows(entries).len();
            this.quit_screens(quiet, others, window, cx);
        }, window, cx);
    }

    /// `quit_cmd_internal` (`filemanager.c:992`): відкриті екрани — питання
    /// завжди, навіть тихий вихід (Shift+F10); «Do you really want to quit?»
    /// — лише для звичайного і з `confirm_exit`.
    fn quit_screens(&mut self, quiet: bool, others: usize, window: &mut Window, cx: &mut Context<Self>) {
        // Вихід — не переїзд: переїзд, скасований раніше на питанні, тут
        // уже не діє.
        self.quit = None;
        let text = if others != 0 {
            Some(if others == 1 {
                "You have 1 opened screen. Quit anyway?".to_string()
            } else {
                format!("You have {others} opened screens. Quit anyway?")
            })
        } else if !quiet && self.conf.config().confirm.exit {
            Some("Do you really want to quit?".to_string())
        } else {
            None
        };
        match text {
            Some(text) => {
                self.modals.show(crate::query::QueryDialog::new("mc", text, &["&Yes", "&No"], usize::from(others != 0), false, move |this, answer, window, cx| {
                    if answer == Some(0) { this.quit_now(window, cx); }
                }).boxed());
                cx.notify();
            }
            None => self.quit_now(window, cx),
        }
    }

    /// Хрестик вікна чи Alt+F4 — та сама команда Quit, що й F10, з тими
    /// самими питаннями. Вікно не закривається саме: вихід — після закриття
    /// сесії.
    pub fn window_should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.quit_cmd(false, window, cx);
        false
    }

    /// Вихід; налаштування — у файли (вони й є сховищем, DR-055). Спершу —
    /// `dialog_switch_shutdown`: кожен змінений файл питає «Save before
    /// close?» (`edit_quit`), і Cancel скасовує вихід.
    pub(crate) fn quit_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quit_answered(None, window, cx);
    }

    /// Крок виходу (bigjob screen-cache EK-4.2), з відповіддю на «Still
    /// running» (`keep` — лишити сесію) чи ще без неї (`None`). Спершу «Still
    /// running»: Keep лишає сесію з усім списком і про файли не питає. Далі
    /// пункти, незбережене яких пропаде, отримують екрани, і вихід іде екран
    /// за екраном зі `remaining` (OP-4.5): закрито екран виходу — він виходить
    /// зі списку, і вихід іде далі; закриття іншого екрана вихід не рухає.
    pub(crate) fn quit_answered(&mut self, answered: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        let quit = self.quit.get_or_insert_with(Quitting::default);
        if answered.is_some() {
            quit.keep = answered;
        }
        if quit.keep.is_none() {
            // Запущене в shells — питання (P-13.4).
            if !self.session_close_confirmed(cx) {
                return;
            }
            if let Some(quit) = self.quit.as_mut() {
                quit.keep = Some(false);
            }
        }
        let Some(quit) = self.quit.as_mut() else { return };
        if quit.keep == Some(true) {
            self.quit_finish(true, window, cx);
            return;
        }
        if !quit.gathered {
            quit.gathered = true;
            self.quit_gather(window, cx);
            return;
        }
        let pending: Vec<u64> = self.screens_with_ids().filter(|(_, screen)| screen.needs_decision(cx)).map(|(id, _)| id).collect();
        let Some(quit) = self.quit.as_mut() else { return };
        if !quit.started {
            quit.started = true;
            quit.remaining = pending.clone();
        }
        // Екрани, що закрились чи вже не чекають рішення, — геть зі списку.
        quit.remaining.retain(|id| pending.contains(id));
        if let Some(&id) = quit.remaining.first() {
            self.activate_screen(id);
            self.focus_active(window, cx);
            // Крок закриття екрана; його продовження — відповідь на питання,
            // кінець запису — веде вихід далі (`quit_screen_closed`), а
            // «лишитися» скасовує вихід (EN-14.1). Злите в буфер переглядачем
            // різниць доходить до редактора раніше за «Save before close?»
            // (`dview_ok_to_exit`): екрани йдуть по черзі.
            match self.close_step(id, window, cx) {
                crate::screens::CloseStep::Ask(dialog) => {
                    self.modals.show(dialog);
                }
                // Зайнятий екран скасовує вихід тим самим повідомленням, що й
                // закриття (EN-14.2).
                crate::screens::CloseStep::Busy => {
                    self.quit = None;
                    self.modals.message("Quit", crate::screens::BUSY_TEXT);
                }
                crate::screens::CloseStep::Closed | crate::screens::CloseStep::Pending => {}
            }
            cx.notify();
            return;
        }
        self.quit_finish(false, window, cx);
    }

    /// Пункти, незбережене яких пропаде із закриттям сесії (EK-4.3), без
    /// екрана у вікні отримують екрани редактора: «Save before close?»
    /// питає з екрана. Відкрито всі — вихід іде далі.
    fn quit_gather(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.quiet() else {
            self.quit_answered(None, window, cx);
            return;
        };
        let closing = host.closing_entries();
        cx.spawn_in(window, async move |this, cx| {
            let closing = closing.await;
            this.update_in(cx, |this, window, cx| {
                // Збій запиту — не «незбереженого нема»: вихід скасовується, і
                // людина повторить його (B-144).
                let entries = match closing {
                    Ok(entries) => entries,
                    Err(err) => {
                        this.quit = None;
                        this.modals.message("Quit", format!("Cannot list unsaved files of the session:\n{err}"));
                        cx.notify();
                        return;
                    }
                };
                let missing: Vec<_> = entries.into_iter().filter(|entry| this.screen_of_entry(entry.entry).is_none()).collect();
                if missing.is_empty() {
                    this.quit_answered(None, window, cx);
                    return;
                }
                let left = std::rc::Rc::new(std::cell::Cell::new(missing.len()));
                for entry in missing {
                    let left = left.clone();
                    let request = crate::open::OpenRequest::edit(entry.place).entry(entry.entry).then(move |this, _, window, cx| {
                        left.set(left.get() - 1);
                        if left.get() == 0 && this.quit.is_some() {
                            this.quit_answered(None, window, cx);
                        }
                    });
                    this.open_file(request, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Останній крок виходу чи переїзду. Спершу змінені копії робочого
    /// столу — на місце (I-21.16, EN-4.4a): вихід чекає записів, а невдалий
    /// запис скасовує вихід і називає лишену людині копію.
    fn quit_finish(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(quit) = self.quit.as_mut() else { return };
        if quit.flushing {
            return;
        }
        quit.flushing = true;
        let flushed = self.flush_desktop_copies(cx);
        cx.spawn_in(window, async move |this, cx| {
            let failed = flushed.await;
            this.update_in(cx, |this, window, cx| {
                if let Some(failed) = failed {
                    this.quit = None;
                    this.modals.message("Quit", failed);
                    cx.notify();
                    return;
                }
                this.quit_finish_now(keep, window, cx);
            })
            .ok();
        })
        .detach();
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

    /// Екран `id` закрито: якщо він був екраном виходу, вихід іде далі.
    pub(crate) fn quit_screen_closed(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(quit) = self.quit.as_mut() else { return };
        if !quit.remaining.contains(&id) {
            return;
        }
        quit.remaining.retain(|seen| *seen != id);
        // Далі — завжди: закритий екран міг повернути на стек відкладене на
        // нього (результати Find), і з умовою «стек порожній» вихід мовчки
        // ставав би (codeReview261011 R-03). Наступне питання лягає зверху;
        // скасований вихід лишає відкладене людині.
        self.quit_answered(None, window, cx);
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
                    crate::chooser::ChooserEnd::Key(key, _) => this.file_history_open(&chosen, Some(key == "f4"), window, cx),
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
        self.call_result(self.link_target(), crate::call::Call::action(), move |host| host.history().forget(&[gone]), |_, _, _| {}, cx);
    }

    /// Shift+Delete у списку історії файлів `list` (`listbox.c:322`):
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
        self.call_result(self.link_target(), crate::call::Call::action(), move |host| host.history().forget(&items), |_, _, _| {}, cx);
    }

    /// Вибір з історії файлів: `edit` — F4 чи F3, `None` — Enter: каталог
    /// файлу в панель і курсор на нього.
    pub(crate) fn file_history_open(&mut self, name: &str, edit: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        // Запис — шлях екрана: локальний чи адреса файла з сервера
        // (codeReview261006 #28); відкриття одне, де б файл не лежав (OP-5.7).
        let Some(file) = crate::paths::parse_stored_path(name) else {
            self.modals.error(format!("Cannot open {name}"));
            return;
        };
        match edit {
            Some(true) => self.open_file(crate::open::OpenRequest::edit(file), window, cx),
            Some(false) => self.open_file(crate::open::OpenRequest::view(file), window, cx),
            None => {
                let dir = file.parent().unwrap_or_else(|| file.clone());
                self.select_after_load(self.active, file.file_name());
                // Сервер — тим самим шляхом, що й hotlist: з'єднання, пароль,
                // повернення з кореня сервера.
                if matches!(dir, mc_vfs::VfsPath::Sftp { .. } | mc_vfs::VfsPath::Ops { .. }) {
                    self.sftp_cd(self.active, &dir.display(), cx);
                    return;
                }
                let failure = format!("Cannot change directory to\n{}", dir.display());
                self.navigate(self.active, crate::panelload::Nav::Cd(dir, failure), cx);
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
    ) {
        let (target_dir, target_mask) = split_target(path, raw, is_dir, sources.len() == 1, options.dive_into_existing);
        let masks = mc_fileops::Masks {
            source: source_mask,
            target: target_mask,
        };
        self.start_copy(mode, sources, target_dir, masks, options, background, origin, cx);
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
            let wild = name.contains(['*', '?', '\\']);
            let keep_name = if dive {
                (!only_one && !wild) || (only_one && is_dir)
            } else {
                !wild && (!only_one || is_dir)
            };
            if keep_name {
                (path, whole())
            } else {
                (path.parent().unwrap_or_else(|| path.clone()), name)
            }
        }
        None => (path, whole()),
    }
}

/// Ctrl+D без інших модифікаторів.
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
