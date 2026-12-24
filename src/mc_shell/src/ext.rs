//! Запуск дій `mc.ext.ini` (`exec_extension`, `ext.c`): `%cd` — перехід
//! панеллю, `%view` — у переглядач, решта — `/bin/sh` у терміналі.


use mc_vfs::VfsPath;

use super::*;

/// Скрипт дії, що чекає на відповіді `%{…}`.
#[derive(Clone, Debug)]
pub(crate) struct PendingScript {
    pub script: mc_ext::macros::Script,
    pub answers: Vec<String>,
    pub ext: Box<ExtRun>,
}

/// Що робити зі скриптом після запитів `%{…}`.
#[derive(Clone, Debug)]
pub(crate) struct ExtRun {
    pub cd: Option<String>,
    pub view: Option<mc_ext::ViewFlags>,
    pub written_nonspace: bool,
    /// Файл, на якому викликано дію (B-123: шлях VFS, а не ім'я).
    pub path: VfsPath,
    /// Копія файла на хості, якщо хост не може передати програмі сам файл
    /// (OP-5.4): `%f` — вона; переходить до Run дії, і змінену Opsbox пише
    /// на місце після кінця процесу (EN-4.4). Стан клонується (діалог
    /// параметра), тож запобіжник — спільний: Esc чи порожня відповідь
    /// відпускають копію разом з останнім клоном.
    pub copy: Option<mc_session::SharedCopy>,
}

impl McShell {
    /// Дія `action` з `mc.ext.ini` для `path` — одна для F3 і F4 (OP-5.4),
    /// не чекаючи `file` на головному потоці (B-052). `Some` — відповідь уже є; `None` — правилу
    /// потрібен тип файла: `file` іде у фоні, а `retry` викликається, коли
    /// тип уже в кеші (тоді відповідь буде одразу).
    pub(crate) fn ext_action(
        &mut self,
        path: &VfsPath,
        facts: mc_ext::ext_ini::FileFacts,
        action: mc_ext::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
        retry: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Option<Option<String>> {
        let name = crate::views::name_of(path);
        match self.ext.lookup(&name, facts, action) {
            mc_ext::ext_ini::Lookup::Found(value) => Some(value),
            mc_ext::ext_ini::Lookup::NeedsType => {
                // `file` — на хості файла (Opsbox, P-8.3); файл не на машині
                // табору (сервер, архів) `file` не бачить — тип порожній
                // (B-123).
                let describe = path.as_local().and_then(|local| self.quiet().map(|host| host.launch().describe_file(local)));
                let path = name;
                // Дія — лише якщо людина ще на тому самому екрані: повторні F3
                // до відповіді `file` не відкривають файл поверх відкритого
                // першою відповіддю (codeReview260929 #88).
                let origin = self.active_screen_target();
                cx.spawn_in(window, async move |this, cx| {
                    let text = match describe {
                        Some(describe) => describe.await.unwrap_or_else(|err| {
                            log::warn!("file type of {}: {err}", path.display());
                            String::new()
                        }),
                        None => String::new(),
                    };
                    this.update_in(cx, |this, window, cx| {
                        this.ext.remember_type(&path, facts, text);
                        if this.still(&origin) {
                            retry(this, window, cx);
                        }
                    })
                    .ok();
                })
                .detach();
                None
            }
        }
    }

    /// Дія зі значенням, уже знайденим у `mc.ext.ini` (щоб не шукати й не
    /// запускати `file` вдруге).
    pub(crate) fn run_ext_value(
        &mut self,
        path: &VfsPath,
        file: &str,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `[Include/editor]` (`%var{EDITOR:vi} %f`) — сирці: редактор у ZMC
        // свій, Zed, а не зовнішній `vi` (DR-071).
        if value.trim_start().starts_with("%var{EDITOR") {
            self.open_file(crate::open::OpenRequest::edit(path.clone()), window, cx);
            return;
        }
        // Місце, яке хост не може передати програмі шляхом (сервер, архів,
        // розділ Markdown), — копія на хості, як `mc_getlocalcopy` MC
        // (`ext.c:447`); `%cd` і `%view` без команди працюють із самим місцем.
        let needs_copy = path.as_local().is_none() && {
            let probe = self.with_macro_context(|ctx| mc_ext::ext_ini::expand(&value, file, ctx));
            probe.cd.is_none() && (probe.view.is_none() || probe.written_nonspace)
        };
        if needs_copy {
            let place = path.clone();
            // `%view{…}` лише показує вивід: копію не повертають (EN-4.4).
            let view = self.with_macro_context(|ctx| mc_ext::ext_ini::expand(&value, file, ctx)).view.is_some();
            // Програма над файлом, куди не пишуть (архів), — людина знає
            // заздалегідь, що правки не збережуться, як на Enter (I-21.17,
            // R-269); відповідь «так» запускає те саме.
            if !view && !mc_vfs::caps(path).write && !std::mem::take(&mut self.ext_unsaved_ok) {
                let (path, file, value) = (path.clone(), file.to_string(), value.clone());
                let name = path.display();
                self.modals.show(crate::query::QueryDialog::new("Open", format!("File \"{name}\" is inside an archive.\nChanges to it will not be saved.\nOpen it?"), &["&Yes", "&No"], 0, false, move |this, answer, window, cx| {
                    if answer == Some(0) {
                        this.ext_unsaved_ok = true;
                        this.run_ext_value(&path, &file, value, window, cx);
                    }
                }).boxed());
                cx.notify();
                return;
            }
            let policy = if view { mc_session::CopyPolicy::Never } else { mc_session::CopyPolicy::AtEnd };
            let source = place.clone();
            self.call_result_in(self.link_target(), crate::call::Call::action().wait(),
                move |session| session.local_copy(&source, policy),
                move |this, copied, window, cx| {
                    let copied = copied.or(|err| {
                        this.modals.error(format!("Cannot fetch a local copy of {}\n{err}", place.display()));
                        crate::call::Handled::Shown
                    });
                    if let Some(copy) = copied {
                        let shown = copy.path().to_string_lossy().into_owned();
                        this.run_ext_with(place.clone(), &shown, value, Some(std::rc::Rc::new(std::cell::RefCell::new(Some(copy)))), window, cx);
                    }
                },
                window,
                cx,
            );
            return;
        }
        self.run_ext_with(path.clone(), file, value, None, window, cx);
    }

    fn run_ext_with(
        &mut self,
        path: VfsPath,
        file: &str,
        value: String,
        copy: Option<mc_session::SharedCopy>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = self.with_macro_context(|ctx| mc_ext::ext_ini::expand(&value, file, ctx));
        let pending = PendingScript {
            script: command.script,
            answers: Vec::new(),
            ext: Box::new(ExtRun {
                cd: command.cd,
                view: command.view,
                written_nonspace: command.written_nonspace,
                path,
                copy,
            }),
        };
        self.ext_next(pending, window, cx);
    }

    fn macro_panel_info(&self, side: Side) -> mc_ext::macros::PanelInfo {
        let list = self.list(side);
        let entry = list.selected();
        mc_ext::macros::PanelInfo {
            // `%d` на VFS — шлях у нотації MC.
            cwd: list.cwd.display(),
            name: entry.map(|e| e.display_name()),
            mode: entry.map(|e| e.mode),
            marked: list
                .entries()
                .iter()
                .enumerate()
                .filter(|(i, _)| list.is_marked(*i))
                .map(|(_, e)| e.display_name())
                .collect(),
        }
    }

    /// Панелі для макросів `%f`, `%D`…: сусідня — лише в режимі списку.
    pub(crate) fn with_macro_context<R>(&self, f: impl FnOnce(&mc_ext::macros::MacroContext) -> R) -> R {
        let current = self.macro_panel_info(self.active);
        let other = (self.mode(self.active.other()) == PanelMode::Listing)
            .then(|| self.macro_panel_info(self.active.other()));
        f(&mc_ext::macros::MacroContext {
            current: &current,
            other: other.as_ref(),
        })
    }

    /// Наступний запит «Parameter» або запуск.
    pub(crate) fn ext_next(&mut self, pending: PendingScript, window: &mut Window, cx: &mut Context<Self>) {
        let prompts = pending.script.prompts();
        if let Some(label) = prompts.get(pending.answers.len()) {
            self.modals.show(crate::input_dialog::InputDialog::new("Parameter", label.clone(), self.history_input("", 40, "mc.ext.parameter"), {
                let pending = Box::new(pending);
                move |this, value, window, cx| {
                    if value.is_empty() { return; }
                    let mut pending = pending;
                    pending.answers.push(value);
                    this.ext_next(*pending, window, cx);
                }
            }).boxed());
            cx.notify();
            return;
        }
        let text = pending.script.text(&pending.answers);
        self.ext_run(*pending.ext, text, window, cx);
    }

    /// Кінець `exec_extension`, коли всі параметри відомі.
    pub(crate) fn ext_run(&mut self, run: ExtRun, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = run.cd {
            self.ext_cd(&target, &run.path, window, cx);
            return;
        }
        if let Some(flags) = run.view
            && !run.written_nonspace
        {
            // `%view` без команди — сам файл: без прапорців тим самим вибором
            // показу, що F3, без дії `mc.ext.ini` (FO-5.1, R-136); HEX чи
            // nroff — простим переглядачем (FO-4.8).
            if flags.hex != Some(true) && flags.nroff != Some(true) {
                self.open_file(crate::open::OpenRequest::new(run.path.clone(), crate::open::Open::Raw), window, cx);
                return;
            }
            let setup = move |viewer: &mut mc_viewer::Viewer| {
                if flags.hex == Some(true) {
                    viewer.mode = mc_viewer::Mode::Hex;
                }
                viewer.nroff = flags.nroff == Some(true);
            };
            self.open_file(crate::open::OpenRequest::new(run.path.clone(), crate::open::Open::Text(Box::new(setup))), window, cx);
            return;
        }
        // Звідки запущено — те саме визначення, що для будь-якого Run
        // (OP-6.8, ST-6.6): дію шукає й відкриття з Runs чи з Run (`zmc-cmd
        // View`), і команда видна там, де людина (codeReview261011 R-11).
        let back = self.here();
        // Контекст — і дії за типом файлу (CI-4.4). Скрипт — на хості
        // shell (Opsbox): там його виконує `/bin/sh`.
        let text = format!("{}{text}", crate::usermenu::env_exports(&self.context_env(cx)));
        self.call_result_in(self.link_target(), crate::call::Call::action().wait(),
            move |session| session.temp_copy(std::ffi::OsStr::new("mcext"), text.as_bytes(), false),
            move |this, script, window, cx| {
                let Some(script) = script.or(|err| {
                    this.modals.error(format!("Cannot create temporary command file\n{err}"));
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                let command = format!("/bin/sh {}", mc_ext::escape(&script.path().to_string_lossy()));
                // Каталог Run — каталог копії на хості (OP-5.4).
                let copy = run.copy.as_ref().and_then(|copy| copy.borrow_mut().take());
                let dir = copy.as_ref().and_then(|copy| copy.path().parent().map(std::path::Path::to_path_buf));
                // Скрипт і копія файла переходять до Run чи команди
                // фільтрованого перегляду: зникають з ними, а змінену
                // програмою копію Opsbox перед тим пише на місце (EN-4.4).
                let copies: Vec<mc_session::CopyGuard> = std::iter::once(script).chain(copy).collect();
                match run.view {
                    // `%view{…}` — режими переглядача виводу (`mcview_viewer`).
                    Some(flags) => {
                        let label = run.path.display();
                        this.run_filtered(
                            command,
                            Some(label),
                            copies,
                            move |viewer| {
                                if flags.hex == Some(true) {
                                    viewer.mode = mc_viewer::Mode::Hex;
                                }
                                viewer.nroff = flags.nroff == Some(true);
                            },
                            window,
                            cx,
                        );
                    }
                    // Файл не на хості — програма працює з копією (OP-5.4), і
                    // каталог її Run — каталог копії на хості, а не каталог
                    // панелі на сервері, де команд не виконати.
                    None => {
                        let dir = match dir {
                            Some(dir) => Some(dir),
                            None => this.here_dir(),
                        };
                        // Не запущено — копії відпускає запобіжник (codeReview261011 R-12).
                        if let Some(dir) = dir {
                            // Скрипт — першим у копіях; решта — копія файла.
                            let mut copies = copies;
                            let script = (!copies.is_empty()).then(|| copies.remove(0));
                            let launch = crate::runs::Launch {
                                cmd: command,
                                name: None,
                                started: None,
                                dir,
                                origin: mc_session::run::Origin::FileAction,
                                back,
                                chat: None,
                                script,
                                copies,
                                quiet: false,
                                block: None,
                            };
                            this.launch(launch, cx);
                        }
                    }
                }
            },
            window,
            cx,
        );
    }

    /// `exec_extension_cd`: `шлях` або `архів/префікс://` — VFS MC; архів
    /// відкриваємо своїм VFS.
    /// VFS, якого в нас нема (`torrent://`, `deb://` тощо), — дія View того
    /// самого файла: Enter показує вміст, а не «Cannot change directory».
    fn ext_cd(&mut self, target: &str, file: &VfsPath, window: &mut Window, cx: &mut Context<Self>) {
        let (base, vfs) = match target.strip_suffix("://").and_then(|t| t.rsplit_once('/')) {
            Some((base, _prefix)) => (base, true),
            None => (target, false),
        };
        // Відносна ціль — від каталогу панелі, і на сервері чи в архіві теж
        // (PF-5.2, R-418); абсолютна — шлях табору, як `vfs_path_from_str`.
        let path = if std::path::Path::new(base).is_absolute() {
            VfsPath::Local(base.into())
        } else {
            self.list(self.active).cwd.join(base)
        };
        let archive = path.file_name().is_some_and(|name| mc_vfs::is_archive(std::path::Path::new(&name)));
        if vfs && archive {
            self.open_archive(path, cx);
        } else if !vfs {
            // Чи це каталог, скаже Opsbox, читаючи його.
            let failure = format!("Cannot change directory to\n{target}");
            self.navigate(self.active, crate::panelload::Nav::Cd(path, failure), cx);
        } else {
            let retry = (target.to_string(), file.clone());
            // Файл архіву з панелі: розмір і час — із запису панелі (R-71).
            let facts = self.entry_facts(file);
            let found = match self.ext_action(file, facts, mc_ext::Action::View, window, cx, move |this, window, cx| {
                this.ext_cd(&retry.0, &retry.1, window, cx)
            }) {
                // `file` ще працює — відповідь прийде в `retry`.
                None => return,
                Some(found) => found,
            };
            match found {
                Some(value) => {
                    self.run_ext_value(file, &file.display(), value, window, cx);
                    return;
                }
                None => {
                    self.modals.error(format!("Cannot change directory to\n{target}"));
                }
            }
        }
        cx.notify();
    }
}

impl McShell {
    /// Що Opsbox сказав про файл `path` у записі активної панелі (розмір, час,
    /// каталог); запису нема — нічого (R-71).
    pub(crate) fn entry_facts(&self, path: &VfsPath) -> mc_ext::ext_ini::FileFacts {
        let list = self.list(self.active);
        list.entries()
            .iter()
            .find(|entry| entry.path() == *path)
            .map(|entry| mc_ext::ext_ini::FileFacts { is_dir: entry.is_dir(), size: entry.size, mtime: entry.mtime })
            .unwrap_or_default()
    }
}
