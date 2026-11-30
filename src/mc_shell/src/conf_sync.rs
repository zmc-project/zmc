//! Налаштування як конф-файли (PRD §6.13, SPEC §22, DR-055): файли з меню
//! Options відкриваються в редакторі; збережений у редакторі чи змінений
//! ззовні файл перечитується й застосовується; змінене з інтерфейсу (Alt+.,
//! Ctrl+W, пошук…) пишеться у файли в ту ж мить. Помилки в рядках —
//! сповіщення. Без таймерів: зміни на диску приходять подіями inotify.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use mc_config::conf;

use super::*;

/// Скільки висить сповіщення.
const NOTICE_TIME: Duration = Duration::from_secs(10);
/// Затримка подій стеження: серія записів одного збереження — одна подія.
const WATCH_LATENCY: Duration = Duration::from_millis(100);

pub(crate) struct ConfSync {
    /// Налаштування (SO-3.1): поза цим модулем — лише читання.
    config: mc_config::Config,
    dir: mc_paths::PultPath,
    /// Час зміни кожного файла, яким ми його бачили востаннє: свій запис чи
    /// прочитаний чужий. Подія з тим самим часом — наш власний запис.
    mtimes: HashMap<&'static str, Option<SystemTime>>,
    /// Файли з помилками: їх не переписуємо, щоб набране не зникло, доки
    /// його не виправлять. Значення — вміст, який файл мав би з поточних
    /// налаштувань: інша зміна з інтерфейсу — не збережена, про це треба
    /// сказати, а не мовчки втратити її при виході.
    broken: HashMap<String, String>,
}

pub(crate) struct Notice {
    pub text: String,
    pub id: usize,
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Вміст conf-файла `name` із налаштувань `config`.
fn rendered(name: &str, config: &mc_config::Config) -> String {
    conf::files()
        .iter()
        .find(|file| file.name == name)
        .map(|file| conf::render(file, config))
        .unwrap_or_default()
}

impl ConfSync {
    pub(crate) fn new(dir: mc_paths::PultPath, errors: &[conf::ConfError], config: mc_config::Config) -> Self {
        let mtimes = conf::files()
            .iter()
            .map(|f| (f.name, mtime(dir.join(f.name).fs_path())))
            .collect();
        Self {
            dir,
            mtimes,
            broken: errors
                .iter()
                .map(|e| (e.file.clone(), rendered(&e.file, &config)))
                .collect(),
            config,
        }
    }

    pub(crate) fn config(&self) -> &mc_config::Config {
        &self.config
    }
}

/// Наслідки налаштувань у глобалях (панелі, редактор): однаково на старті й
/// після зміни (SO-3.6).
pub(crate) fn apply_globals(config: &mc_config::Config, cx: &mut App) {
    mc_panel::set_kilobyte_si(config.panel.kilobyte_si);
    mc_panel::set_cd_follows_links(config.options.cd_symlinks);
    // Поріг один (FO-10.3): файл понад нього повного розбору не має (FO-10.4).
    mc_editor::set_syntax_size_limit(config.editor.filesize_threshold(), cx);
}

impl McShell {
    /// Стеження за каталогом конфігу: подія на наш файл — перечитати його.
    pub(crate) fn start_conf_sync(&mut self, cx: &mut Context<Self>) {
        let dir = self.conf.dir.fs_path().to_path_buf();
        // Каталог має існувати, інакше стежити нема за чим.
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.notice(format!("{}: {err}", dir.display()), cx);
            return;
        }
        let fs = fs::RealFs::new(None, cx.background_executor().clone());
        cx.spawn(async move |this, cx| {
            let (events, _watcher) = fs::Fs::watch(fs.as_ref(), &dir, WATCH_LATENCY).await;
            futures::pin_mut!(events);
            while let Some(batch) = events.next().await {
                // Keymap людини — без перезапуску (B-050).
                if batch.iter().any(|e| e.path.file_name().is_some_and(|n| n == "keymap"))
                    && this.update(cx, |this, cx| this.keymap_reload(cx)).is_err()
                {
                    break;
                }
                let names: Vec<&'static str> = conf::files()
                    .iter()
                    .map(|f| f.name)
                    .filter(|name| batch.iter().any(|e| e.path.file_name().is_some_and(|n| n == *name)))
                    .collect();
                if names.is_empty() {
                    continue;
                }
                if this.update(cx, |this, cx| this.conf_changed_on_disk(&names, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Keymap людини змінився: усі клавіші — наново, попередження — сповіщеннями.
    fn keymap_reload(&mut self, cx: &mut Context<Self>) {
        let Some(reload) = cx.try_global::<crate::KeymapReload>().map(|r| r.0) else {
            return;
        };
        let warnings = reload(cx);
        if let Some(shortcuts) = cx.try_global::<crate::MenuShortcuts>().map(|s| s.0) {
            let [files, editor] = shortcuts();
            self.set_menu_shortcuts(files);
            self.set_editor_menu_shortcuts(editor);
        }
        if warnings.is_empty() {
            self.notice("keymap: applied".into(), cx);
        }
        for warning in warnings {
            self.notice(warning, cx);
        }
    }

    /// Файли, про які прийшла подія: чужі зміни (інший час зміни, ніж наш
    /// останній запис) перечитуються.
    fn conf_changed_on_disk(&mut self, names: &[&'static str], cx: &mut Context<Self>) {
        for &name in names {
            let now = mtime(self.conf.dir.join(name).fs_path());
            if self.conf.mtimes.get(name).copied().flatten() != now {
                self.conf_reload(name, cx);
            }
        }
    }

    /// Файл перечитується; помилки — сповіщеннями; потім застосування і
    /// запис у своєму форматі.
    fn conf_reload(&mut self, name: &'static str, cx: &mut Context<Self>) {
        let old = self.conf.config.clone();
        let errors = conf::reload_one(self.conf.dir.fs_path(), name, &mut self.conf.config);
        self.conf
            .mtimes
            .insert(name, mtime(self.conf.dir.join(name).fs_path()));
        if errors.is_empty() {
            self.conf.broken.remove(name);
        } else {
            self.conf.broken.insert(name.to_string(), rendered(name, &self.conf.config));
        }
        for error in errors {
            self.notice(error.to_string(), cx);
        }
        self.apply_config(&old, cx);
        self.conf_save(cx);
        // Файл переписано у своєму форматі — відкритий у редакторі бере новий
        // текст, інакше буфер і диск розійдуться. Екран відкриває файл Pult
        // напряму лише на таборі цієї машини: на віддаленому той самий шлях
        // екрана — файл хоста (archReview261011 §9.3).
        let path = self.conf.dir.join(name);
        if let Some(place) = self.camp.pult_as_camp(&path)
            && let Ok(text) = std::fs::read_to_string(path.fs_path())
        {
            for screen in self.all_screens_mut() {
                if let Screen::File(file) = screen
                    && file.named() == Some(&place)
                    && let Some(state) = file.editor_mut()
                {
                    state.take_disk_text(&text, cx);
                }
            }
        }
        cx.notify();
    }

    /// Пише файли, що відрізняються від написаного (`conf::save_all`), крім
    /// файлів із помилками. Викликається там, де інтерфейс міняє опцію.
    pub(crate) fn conf_save(&mut self, cx: &mut Context<Self>) {
        // Зламаний файл не переписується; зміна, що мала б у нього лягти, —
        // повідомленням, раз на зміну.
        let mut unsaved = Vec::new();
        for (name, before) in &mut self.conf.broken {
            let now = rendered(name, &self.conf.config);
            if *before != now {
                *before = now;
                unsaved.push(name.clone());
            }
        }
        for name in unsaved {
            self.notice(
                format!("{name} has errors: the change is not saved until the file is fixed"),
                cx,
            );
        }
        let skip: Vec<&str> = self.conf.broken.keys().map(String::as_str).collect();
        match conf::save_all(self.conf.dir.fs_path(), &self.conf.config, &skip) {
            Ok(written) => {
                for name in written {
                    self.conf
                        .mtimes
                        .insert(name, mtime(self.conf.dir.join(name).fs_path()));
                }
            }
            Err(err) => self.notice(format!("cannot save settings: {err}"), cx),
        }
    }

    /// Збережено в редакторі: якщо це наш конф-файл — застосувати одразу, не
    /// чекаючи події стеження (вона потім прийде з тим самим часом зміни).
    pub(crate) fn conf_saved_in_editor(&mut self, path: &Path, cx: &mut Context<Self>) {
        // Шлях екрана — на хості табору (B-123): на віддаленому таборі той
        // самий шлях — файл хоста, а не конфіг Pult; конфіг Pult там
        // правиться копією, і її запис веде `pult_copy_saved`
        // (archReview261011 §9.3).
        let pult = self.camp.camp_as_pult(&mc_vfs::VfsPath::Local(path.to_path_buf()));
        if pult.and_then(|pult| pult.parent()).as_ref() != Some(&self.conf.dir) {
            return;
        }
        let Some(name) = conf::files()
            .into_iter()
            .map(|f| f.name)
            .find(|name| path.file_name().is_some_and(|n| n == *name))
        else {
            return;
        };
        self.conf_reload(name, cx);
    }

    /// Пункт меню Options: файл у редакторі. Якщо файла ще нема — спершу
    /// записати поточні значення.
    pub(crate) fn open_conf(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.conf_save(cx);
        let path = self.conf.dir.join(name);
        // Конф-файли — на машині Pult (B-123): місцем табору вони є лише на
        // таборі цієї машини; на іншому хості правиться їхня копія, як і
        // правила (`edit_pult_file`).
        match self.camp.pult_as_camp(&path) {
            Some(place) => self.open_file(crate::open::OpenRequest::edit(place), window, cx),
            None => {
                let text = std::fs::read_to_string(path.fs_path()).unwrap_or_default();
                self.edit_pult_file(crate::config_files::PultFile::Config(path), text, window, cx);
            }
        }
    }

    /// Сповіщення на `NOTICE_TIME`: таймер — лише на його час.
    pub(crate) fn notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice_id += 1;
        let id = self.notice_id;
        self.notices.push(Notice { text, id });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TIME).await;
            this.update(cx, |this, cx| {
                this.notices.retain(|n| n.id != id);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Зміна налаштувань з інтерфейсу (SO-3.2) — єдиний шлях: формати
    /// панелей — з боків у конфіг (інакше `apply_config` затер би зміну,
    /// зроблену панеллю), зміна, усі наслідки (`apply_config`) і запис.
    pub(crate) fn conf_update(&mut self, change: impl FnOnce(&mut mc_config::Config), cx: &mut Context<Self>) {
        self.formats_to_config();
        let old = self.conf.config.clone();
        change(&mut self.conf.config);
        self.apply_config(&old, cx);
        self.conf_save(cx);
        cx.notify();
    }

    /// Що змінилося в налаштуваннях — застосувати до живого стану, як це
    /// робили діалоги MC при OK.
    /// Конфіг → боки (TS-15): формати панелей читаються на старті й при
    /// зміні файла; решта коду бере їх із боку.
    pub(crate) fn formats_from_config(&mut self) {
        crate::panel::formats_from(&mut self.panels, &self.conf.config);
    }

    /// Боки → конфіг: зміна з інтерфейсу (Listing format, Ctrl+U).
    fn formats_to_config(&mut self) {
        crate::panel::formats_to(&self.panels, &mut self.conf.config);
    }

    fn apply_config(&mut self, old: &mc_config::Config, cx: &mut Context<Self>) {
        let new = self.conf.config.clone();
        self.formats_from_config();
        apply_globals(&new, cx);
        let dirs_first = !new.panel.mix_all_files;
        for list in self.panels.iter_mut().map(|panel| &mut panel.list) {
            if list.show_hidden != new.panel.show_hidden {
                list.toggle_hidden();
            }
            list.set_show_backup(new.panel.show_backup);
            if list.sort.dirs_first != dirs_first {
                list.sort.dirs_first = dirs_first;
                list.resort();
            }
        }
        if old.appearance.theme != new.appearance.theme || old.appearance.shadows != new.appearance.shadows {
            self.apply_theme(&new.appearance.theme, new.appearance.shadows, cx);
        }
        if old.appearance.markdown_theme != new.appearance.markdown_theme {
            self.reload_markdown_theme(cx);
        }
        if old.appearance.font_family != new.appearance.font_family
            || old.appearance.font_size != new.appearance.font_size
        {
            self.notice("appearance.conf: the new font applies after restart".into(), cx);
        }
        for screen in self.all_screens_mut() {
            if let Screen::File(file) = screen
                && let Some(state) = file.editor_mut()
            {
                state.fake_half_tabs = new.editor.fake_half_tabs;
            }
        }
        if old.editor.syntax_highlighting != new.editor.syntax_highlighting {
            mc_theme::apply_to_zed(&self.theme, &self.markdown_theme.colors, new.editor.syntax_highlighting, cx);
            mc_editor::syntax_theme_changed(cx);
        }
        // Перенос — і в редакторах, і в сирцях переглядачів, як вони беруть
        // його при створенні (SO-3.4).
        if old.editor.wrap != new.editor.wrap {
            for screen in self.all_screens_mut() {
                let Screen::File(file) = screen else { continue };
                if let Some(state) = file.editor() {
                    state.set_wrap(new.editor.wrap, cx);
                }
                if let Some(crate::views::FileView::Source(state)) = file.view_mut() {
                    state.view_wrap = new.editor.wrap;
                    state.set_wrap(new.editor.wrap, cx);
                }
            }
        }
        if old.editor.line_numbers != new.editor.line_numbers {
            for screen in self.all_screens() {
                if let Screen::File(file) = screen
                    && let Some(state) = file.editor()
                {
                    state.set_line_numbers(new.editor.line_numbers, cx);
                }
            }
        }
        if old.keyboard.swap_ctrl_alt != new.keyboard.swap_ctrl_alt || old.keyboard.swap_fresh_prompt != new.keyboard.swap_fresh_prompt {
            if let Some(wh) = self.window_handle {
                wh.update(cx, |_, window, _| {
                    Self::apply_keystroke_transformer(new.keyboard.swap_ctrl_alt, new.keyboard.swap_fresh_prompt, window);
                }).ok();
            }
        }
    }

    /// Сповіщення — у правому нижньому куті, рядком вище за `base` рядків від
    /// низу вікна — над strip (`notice_rows`) і над дзвінком Run.
    pub(crate) fn render_notices(&self, base: usize) -> Option<AnyElement> {
        if self.notices.is_empty() {
            return None;
        }
        let mut column = div().absolute().right_0().bottom(self.metrics.line_height * (base + 1) as f32).flex().flex_col();
        // Рядок повідомлення — окремим рядком екрана (хвіст stderr мовного
        // сервера, помилки з кількох рядків); надто довгий — обрізаний.
        for notice in &self.notices {
            for line in notice.text.lines().filter(|line| !line.trim().is_empty()) {
                let text = format!(" {} ", mc_text::truncate_right(line, 120));
                let width = mc_text::display_width(&text);
                column = column.child(div().flex().justify_end().child(self.text(text, self.theme.error, Some(width))));
            }
        }
        Some(column.into_any_element())
    }
}
