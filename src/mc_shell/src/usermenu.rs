//! Меню користувача з команд (`argy/tasks/user-menu-commands.md`):
//! `UserMenu (F11)` на всіх екранах, пункти — користувацькі команди, контекст
//! — змінні оточення (CMD-SPEC CI-4.4). Формат меню MC прибрано.

use std::path::{Path, PathBuf};

use futures::channel::oneshot;
use mc_cmd::env;
use mc_cmd::usercmd::{Screen as CmdScreen, UserCommand};

use super::*;

/// Блок редактора, відданий команді файлом `ZMC_EDIT_BLOCK`: якщо команда
/// файл змінила, його вміст заміняє блок (`edit_user_menu`, `edit.c:1810`).
/// Зміну видно за вмістом, а не за часом зміни, як у MC: швидкий скрипт
/// переписує файл у межах одного кроку годинника ядра.
pub(crate) struct PendingBlock {
    /// Файл блоку — копія вікна на хості (EN-4.4): запобіжник відпускає
    /// її разом з блоком — після застосування, заміни чи скидання, а також
    /// при збої скрипта чи відмові запуску.
    file: mc_session::CopyGuard,
    /// Блок байтами файла (OP-3.6): з ними звіряється, чи команда його
    /// змінила.
    bytes: Vec<u8>,
    /// Екран редактора, якому належить блок: блок лягає лише в нього, і
    /// лише поки він відкритий (SPEC dialog-continuation §2). Береться лише
    /// після кінця свого Run, як MC (`edit_user_menu`, `edit.c:1810`): до
    /// того блок — поле Run (TS-11).
    editor: crate::targets::Target,
    /// Місце блоку (чи курсора) на мить запиту: результат лягає сюди, а не
    /// в те, що виділено, коли Run скінчився (TS-11.1, R-06).
    place: mc_editor::BlockPlace,
}

/// `export K='v'` для скрипту `/bin/sh`.
pub(crate) fn env_exports(vars: &[(String, String)]) -> String {
    vars.iter()
        .map(|(key, value)| format!("export {key}={}\n", shell_quote(value)))
        .collect()
}

/// Одинарні лапки: усередині них shell не розгортає нічого.
pub(crate) fn shell_quote(text: &str) -> String {
    mc_paths::shell::quote(text)
}

/// Список для змінної: шляхи через LF; задовгий — не кладеться (CI-4.5).
fn list_var(paths: &[PathBuf]) -> Option<String> {
    let text = paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n");
    (text.len() <= env::LIST_LIMIT).then_some(text)
}

impl McShell {
    /// Каталоги команд від загальнішого: пакета, системні, користувача.
    pub(crate) fn command_dirs(&self) -> Vec<PathBuf> {
        vec![
            mc_paths::package_commands_dir(mc_cmd::SOURCE_COMMANDS).fs_path().to_path_buf(),
            PathBuf::from(mc_paths::SYSTEM_COMMANDS),
            mc_paths::user_commands_dir().fs_path().to_path_buf(),
        ]
    }

    /// Команди з каталогів — читаються щоразу: додана чи змінена команда діє
    /// без перезапуску (CM-5.6), стежити за каталогами не треба.
    pub(crate) fn user_commands(&mut self, cx: &mut Context<Self>) -> Vec<UserCommand> {
        let mut warnings = Vec::new();
        let commands = mc_cmd::usercmd::scan(&self.command_dirs(), &mut warnings);
        self.warn_once(warnings, cx);
        commands
    }

    /// Попередження показуються раз, а не при кожному відкритті меню.
    pub(crate) fn warn_once(&mut self, warnings: Vec<String>, cx: &mut Context<Self>) {
        for warning in warnings {
            if self.shown_warnings.insert(warning.clone()) {
                self.notice(warning, cx);
            }
        }
    }

    /// Екран, з якого відкрито меню чи запущено команду.
    pub(crate) fn context_screen(&self) -> CmdScreen {
        match self.screen() {
            _ if self.session.shell.input_terminal().is_some() => CmdScreen::FileManager,
            Screen::File(file) if file.mode() == crate::views::FileMode::Edit => CmdScreen::Editor,
            Screen::File(_) => CmdScreen::Viewer,
            Screen::Diff(_) => CmdScreen::Diff,
            Screen::Panels => CmdScreen::FileManager,
        }
    }

    /// Шляхи панелі: файл під курсором, каталог, позначені. Усередині архіву —
    /// у нотації VFS (SPEC §21).
    pub(crate) fn panel_paths(&self, side: Side) -> (Option<PathBuf>, PathBuf, Vec<PathBuf>) {
        let list = self.list(side);
        let path = |entry: &mc_panel::FileEntry| PathBuf::from(entry.path().display());
        let dir = PathBuf::from(list.cwd.display());
        // `..` — не файл: `Get file` і `selected` на ньому — нічого, а не
        // батьківський каталог (codeReview260927 WGF #75).
        let file = list.selected().filter(|e| !e.is_parent).map(path);
        let tagged = list
            .entries()
            .iter()
            .enumerate()
            .filter(|(i, _)| list.is_marked(*i))
            .map(|(_, e)| path(e))
            .collect();
        (file, dir, tagged)
    }

    /// Те саме місцями панелі, а не їхнім показом: `Get … local` (TS-3.3).
    pub(crate) fn panel_places(&self, side: Side) -> (Option<mc_vfs::VfsPath>, mc_vfs::VfsPath, Vec<mc_vfs::VfsPath>) {
        let list = self.list(side);
        let file = list.selected().filter(|e| !e.is_parent).map(|e| e.path().clone());
        let tagged = list.entries().iter().enumerate().filter(|(i, _)| list.is_marked(*i)).map(|(_, e)| e.path().clone()).collect();
        (file, list.cwd.clone(), tagged)
    }

    /// Файл екрана редактора, переглядача чи diff (лівої половини) і файл
    /// другої половини diff.
    pub(crate) fn screen_files(&self) -> Option<(PathBuf, Option<PathBuf>)> {
        match self.screen() {
            _ if self.session.shell.input_terminal().is_some() => None,
            Screen::File(file) => Some((crate::views::name_of_place(file.path()), None)),
            Screen::Diff(diff) => {
                let left = diff.ord();
                Some((crate::views::name_of(diff.side(left).path()), Some(crate::views::name_of(diff.side(1 - left).path()))))
            }
            Screen::Panels => None,
        }
    }

    /// Контекст для програми, яку запускає ZMC (CI-4.4): знімок на момент
    /// запуску, залежно від екрана.
    pub(crate) fn context_env(&self, cx: &mut Context<Self>) -> Vec<(String, String)> {
        fn set(vars: &mut Vec<(String, String)>, key: &str, value: &Path) {
            vars.push((key.into(), value.to_string_lossy().into_owned()));
        }
        let mut vars: Vec<(String, String)> = Vec::new();
        match self.screen_files() {
            None => {
                let (file, dir, tagged) = self.panel_paths(self.active);
                if let Some(file) = &file {
                    set(&mut vars, env::FILE, file);
                }
                set(&mut vars, env::DIR, &dir);
                if let Some(list) = list_var(&tagged) {
                    vars.push((env::TAGGED.into(), list));
                }
                // Незалежно від режиму іншої панелі (Info, Quick view): так само
                // відповідає `Get other-dir`, і скрипт не дістане порожнього
                // каталогу — `$ZMC_OTHER_DIR/ім'я` стало б `/ім'я`.
                let (file, dir, tagged) = self.panel_paths(self.active.other());
                if let Some(file) = &file {
                    set(&mut vars, env::OTHER_FILE, file);
                }
                set(&mut vars, env::OTHER_DIR, &dir);
                if let Some(list) = list_var(&tagged) {
                    vars.push((env::OTHER_TAGGED.into(), list));
                }
            }
            Some((file, other)) => {
                set(&mut vars, env::FILE, &file);
                if let Some(dir) = file.parent() {
                    set(&mut vars, env::DIR, dir);
                }
                if let Some(other) = other {
                    set(&mut vars, env::OTHER_FILE, &other);
                    if let Some(dir) = other.parent() {
                        set(&mut vars, env::OTHER_DIR, dir);
                    }
                }
                // Колонка — у знаках з 1, як `Get edit-col` (B-125); рядок —
                // файла, а не вікна першого етапу (FS-1.4, R-137). Поки `base`
                // невідомий, змінних нема.
                if self.active_editor().is_some()
                    && let Some(crate::open::Placed::At(place)) = self.caret_place(self.active_screen(), mc_textfile::place::ColumnUnit::Char, cx)
                    && let mc_textfile::place::FileColumn::Char(column) = place.column
                {
                    vars.push((env::EDIT_LINE.into(), place.line_number().to_string()));
                    vars.push((env::EDIT_COL.into(), (column + 1).to_string()));
                }
            }
        }
        vars
    }

    /// Рівні меню від найконкретнішого: валізи і вшите. Локального меню
    /// каталогу й системного нема (P-13.3).
    fn menu_levels(&mut self, cx: &mut Context<Self>) -> Vec<Vec<mc_cmd::menu::MenuLine>> {
        let mut texts: Vec<(PathBuf, String)> = Vec::new();
        if let Some(text) = self.binding.valise().and_then(|valise| valise.menu.clone()) {
            texts.push((PathBuf::from(mc_valise::files::MENU), text));
        }
        texts.push((PathBuf::new(), mc_cmd::usercmd::BUILTIN_MENU.to_string()));
        let mut levels = Vec::new();
        let mut warnings = Vec::new();
        for (path, text) in texts {
            let (lines, problems) = mc_cmd::menu::parse(&text);
            warnings.extend(problems.into_iter().map(|p| format!("{}: {p}", path.display())));
            levels.push(lines);
        }
        self.warn_once(warnings, cx);
        levels
    }

    /// `UserMenu (F11)`: пункти, що підходять екрану й файлу.
    /// `auto_menus` (`filemanager.c:1455`): меню користувача одразу після
    /// старту.
    pub fn startup_menus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.conf.config().options.auto_menus {
            self.user_menu(&UserMenu, window, cx);
        }
    }

    pub(crate) fn user_menu(&mut self, _: &UserMenu, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.user_commands(cx);
        let levels = self.menu_levels(cx);
        let screen = self.context_screen();
        let (file, has_tagged) = match self.screen_files() {
            Some((file, _)) => (Some(file), false),
            None => {
                let (file, _, tagged) = self.panel_paths(self.active);
                (file, !tagged.is_empty())
            }
        };
        let file_name = file
            .as_ref()
            .and_then(|f| f.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let matches = |mask: &str, name: &str| {
            let flags = mc_panel::MaskFlags {
                files_only: false,
                case_sensitive: true,
                shell_patterns: true,
            };
            mc_panel::Mask::new(mask, flags).is_ok_and(|m| m.matches(name))
        };
        let mut unknown = Vec::new();
        for item in mc_cmd::menu::merge(&levels) {
            if !commands.iter().any(|c| c.name == item.command) {
                unknown.push(format!("user menu: no command \"{}\"", item.command));
            }
        }
        // Літери роздаються вже над видимими пунктами: прихований (нема
        // команди чи не підходить екрану) не забирає літери (R-288).
        let visible = |name: &str| commands.iter().find(|c| c.name == name).is_some_and(|command| command.applies(screen, file_name.as_deref(), has_tagged, matches));
        let entries: Vec<(Option<char>, UserCommand)> = mc_cmd::menu::merge_visible(&levels, visible)
            .into_iter()
            .filter_map(|item| commands.iter().find(|c| c.name == item.command).map(|command| (item.key, command.clone())))
            .collect();
        self.warn_once(unknown, cx);
        if entries.is_empty() {
            self.modals.error("No suitable entries found in the user menu");
            cx.notify();
            return;
        }
        // `listbox_window_new (entries, max_cols + 2, "User menu")`: перша
        // літера рядка — гаряча клавіша.
        const MAX_ENTRY_LEN: usize = 60;
        let items: Vec<String> = entries
            .iter()
            .map(|(key, command)| {
                format!("{}  {}", key.unwrap_or(' '), command.description)
                    .chars()
                    .take(MAX_ENTRY_LEN)
                    .collect()
            })
            .collect();
        let max_cols = items
            .iter()
            .map(|t: &String| mc_text::display_width(t))
            .max()
            .unwrap_or(0)
            .min(MAX_ENTRY_LEN);
        let lines = self.screen_rows(window);
        let columns = self.window_columns(window);
        let rows = items.len().min(lines.saturating_sub(6)).max(1);
        let cols = (max_cols + 2)
            .max(mc_text::display_width("User menu") + 4)
            .min(columns.saturating_sub(6));
        let commands: Vec<mc_cmd::usercmd::UserCommand> = entries.into_iter().map(|(_, c)| c).collect();
        self.modals.show(
            crate::chooser::ChooserDialog::new("User menu", items, move |this, end, window, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end {
                    this.user_menu_run(commands, index, window, cx);
                }
            })
            .keys(crate::chooser::ChooserKeys::Hotkeys)
            .window(rows, cols)
            .boxed(),
        );
        cx.notify();
    }

    /// Вибраний пункт меню — команда без аргументів.
    pub(crate) fn user_menu_run(&mut self, mut commands: Vec<mc_cmd::usercmd::UserCommand>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= commands.len() {
            return;
        }
        let command = commands.swap_remove(index);
        drop(self.run_user_command(&command, &[], window, cx));
    }

    /// Клавіша з keymap, прив'язана до користувацької команди (CM-5.2).
    pub(crate) fn run_user_command_action(
        &mut self,
        action: &RunUserCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = self.user_commands(cx);
        match commands.into_iter().find(|c| c.name == action.name) {
            Some(command) => {
                drop(self.run_user_command(&command, &[], window, cx));
            }
            None => self.notice(format!("keymap: no command \"{}\"", action.name), cx),
        }
    }

    /// Запуск користувацької команди (CI-6.5–CI-6.7) — на хості shell
    /// (Opsbox, P-8.3). Результат — на старті в обох режимах: `Ok`, щойно
    /// Run запущено, `Err` з текстом, якщо не запустився; код виходу до
    /// клієнта не доходить (§26.1 «Команда меню в терміналі», R-163).
    pub(crate) fn run_user_command(
        &mut self,
        command: &UserCommand,
        args: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        let (done, result) = oneshot::channel();
        if !self.session_ready(cx) {
            let _ = done.send(Err(self.link.absent_text()));
            return result;
        }
        let vars = self.context_env(cx);
        // Блок редактора — файлом на хості; порожній, якщо блоку нема: тоді
        // написане командою вставляється в позицію курсора.
        // Блок — лише команді з редактора, тим самим правилом, що й
        // `ZMC_EDIT_LINE` (`context_screen`): з Shell над редактором блоку нема
        // (R-142).
        let block = match (self.active_editor(), self.context_screen() == CmdScreen::Editor) {
            (Some(state), true) => Some((state.block_bytes(cx).unwrap_or_default(), self.screen_target(), state.block_place(cx))),
            _ => None,
        };
        // Робочий каталог — каталог активної панелі; на VFS — домівка (CI-6.7).
        let cwd = match self.list(self.active).local_cwd() {
            Some(dir) => dir.to_path_buf(),
            None => self.host_facts().home().unwrap_or_else(|| PathBuf::from("/")),
        };
        let (command, args) = (command.clone(), args.to_vec());
        // Команда лежить на машині Pult; табір, якому її файл — не місце,
        // отримує її копію перед кожним запуском (EN-6.3).
        let on_camp = self.camp.pult_as_camp(&mc_paths::PultPath::new(command.path.clone())).and_then(|place| place.as_local().map(PathBuf::from));
        // Місце запуску — в мить запуску (ST-6.6): з нього Shell layer ставить
        // показ команди, і туди повертає кінець.
        let back = self.here();
        // Обидва режими — Run у терміналі (SH-14.3, SL-8.4); `background` —
        // тихо у фоні, без свого screen, вивід лише при помилці (CM-5.5).
        let quiet = command.mode == mc_cmd::usercmd::Mode::Background;
        let name = command.name.clone();
        let dir = cwd.clone();
        let work = move |host: mc_session::Session| async move {
            // Команда лежить на машині Pult; Opsbox на іншому хості отримує її
            // копію перед кожним запуском — змінена команда діє одразу (P-8.1).
            // Копія — копія вікна, що переходить до Run (EN-4.4).
            let mut copies = Vec::new();
            let program = if let Some(program) = on_camp {
                program
            } else {
                let name = command.path.file_name().unwrap_or(std::ffi::OsStr::new("command")).to_os_string();
                let uploaded = match std::fs::read(&command.path) {
                    Ok(bytes) => host.temp_copy(&name, &bytes, true).await.map_err(|err| err.to_string()),
                    Err(err) => Err(err.to_string()),
                };
                let copy = uploaded.map_err(|err| format!("{}: {err}", command.name))?;
                let path = copy.path().to_path_buf();
                copies.push(copy);
                path
            };
            let mut vars = vars;
            let block = match block {
                Some((bytes, editor, place)) => match host.temp_copy(std::ffi::OsStr::new("block"), &bytes, false).await {
                    Ok(file) => {
                        vars.push((env::EDIT_BLOCK.into(), file.path().to_string_lossy().into_owned()));
                        Some(PendingBlock { bytes, file, editor, place })
                    }
                    Err(_) => None,
                },
                None => None,
            };
            let quoted: Vec<String> = std::iter::once(&program.to_string_lossy().into_owned())
                .chain(&args)
                .map(|a| shell_quote(a))
                .collect();
            let text = format!(
                "{}cd {} || exit 1\nexec {}\n",
                env_exports(&vars),
                shell_quote(&dir.to_string_lossy()),
                quoted.join(" ")
            );
            let script = host
                .temp_copy(std::ffi::OsStr::new("mcusr"), text.as_bytes(), false)
                .await
                .map_err(|err| format!("Cannot create temporary command file: {err}"))?;
            copies.push(script);
            Ok::<_, String>((copies, block))
        };
        self.call_result_in(crate::targets::Target::Window, crate::call::Call::action(), work, move |this, prepared, _, cx| {
            let mut done = Some(done);
            let prepared = prepared.or(|message| {
                this.notice(message.clone(), cx);
                if let Some(done) = done.take() {
                    let _ = done.send(Err(message));
                }
                crate::call::Handled::Shown
            });
            let (Some((mut copies, block)), Some(done)) = (prepared, done) else { return };
            // Скрипт — останнім у копіях; решта — копії програми.
            let script = copies.pop();
            let path = script.as_ref().map(|script| script.path().to_string_lossy().into_owned()).unwrap_or_default();
            let line = format!("/bin/sh {}", mc_ext::escape(&path));
            // Каталог уже обчислено (на VFS — домівка, CI-6.7): не через
            // `run_here`, що на VFS відмовляє.
            let (started, start) = futures::channel::oneshot::channel();
            let launch = crate::runs::Launch {
                cmd: line,
                name: Some(name),
                started: Some(started),
                dir: cwd,
                origin: mc_session::run::Origin::UserMenu,
                back,
                chat: None,
                script,
                quiet,
                // Скрипт і копія програми — власність Run: зникають з ним,
                // а не з виходом Opsbox (codeReview260927 WGF #76); не
                // запущено — їх відпускає запобіжник.
                copies,
                // Блок — власність запуску, потім Run (TS-11).
                block,
            };
            // Відповідь — коли Run стартував чи не зміг (CI-2.7, R-141).
            if this.launch(launch, cx) {
                cx.spawn(async move |_, _| {
                    let _ = done.send(start.await.unwrap_or_else(|_| Err("Cannot run the command".to_string())));
                })
                .detach();
            } else {
                let _ = done.send(Err("Cannot run the command".to_string()));
            }
        }, window, cx);
        result
    }

    /// Блоки скінчених команд: блок застосовується, коли людина повернулась
    /// до свого редактора; блок, чий редактор закрито, — геть (копію
    /// відпускає запобіжник).
    pub(crate) fn check_ready_blocks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let blocks = std::mem::take(&mut self.session.ready_blocks);
        let target = self.screen_target();
        let editing = self.active_editor().is_some();
        let mut kept = Vec::new();
        for block in blocks {
            if editing && block.editor == target {
                self.apply_block(block, window, cx);
            } else if self.still(&block.editor) {
                kept.push(block);
            }
        }
        self.session.ready_blocks.extend(kept);
    }

    /// Змінений командою файл блоку заміняє блок, без блоку — вставляється в
    /// позицію курсора (`edit_user_menu`).
    fn apply_block(&mut self, block: PendingBlock, window: &mut Window, cx: &mut Context<Self>) {
        // Файл блоку — на хості: прочитати; копію відпускає блок.
        let file = mc_vfs::VfsPath::Local(block.file.path().to_path_buf());
        let editor = block.editor.when_active();
        let shown = block.file.path().display().to_string();
        self.call_result_in(editor, crate::call::Call::action(), move |host| async move { host.files().read_all(&file).await }, move |this, read, window, cx| {
            // Не прочитався — сказати, а не мовчки лишити блок як був (Н6).
            let read = read.or(|err| {
                this.modals.message("User menu", format!("Cannot read the block file\n{shown}\n{err}"));
                cx.notify();
                crate::call::Handled::Shown
            });
            let Some(read) = read else { return };
            // Порожній файл при непорожньому блоці — не зміна, як
            // `edit_user_menu` MC (`edit.c:1827`, `st_size != 0`): так
            // буває, коли скрипт обрізав файл раніше, ніж прочитав
            // (`sort "$F" > "$F"`), чи фільтр упав, — блок лишається (R-25).
            if read == block.bytes || (read.is_empty() && !block.bytes.is_empty()) {
                return;
            }
            let bytes = read;
            if let Some(state) = this.active_editor_mut() {
                let ranges = state.place_ranges(&block.place, cx);
                let had_block = ranges.iter().any(|range| !range.is_empty());
                let inserted = state.replace_output(ranges, bytes, cx);
                state.goto_offset(inserted.start, window, cx);
                // Був блок — вставлене виділяється, як `edit_user_menu`
                // (`edit.c:1850`): наступна команда бере його ж (R-289).
                if had_block {
                    state.set_stream_mark(Some(inserted), cx);
                }
            }
        }, window, cx);
    }
}
