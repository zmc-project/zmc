//! Налаштування як конф-файли (PRD §6.13, SPEC §22, DR-055): збережений у
//! редакторі чи змінений ззовні файл перечитується, застосовується й
//! переписується у своєму форматі; змінене з інтерфейсу (діалоги меню
//! Options, Alt-., Ctl-w, пошук…) пишеться у файли в ту ж мить. Помилки в рядках —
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
    /// «<команда>: exit code N» Run'а не з Prompt при закритому Runs
    /// (SL-10.3): поки повідомлення видно, F3 відкриває вивід цього Run, а
    /// відпускається Run разом із повідомленням (R-53).
    pub run: Option<u64>,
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
    mc_editor::indent::set_tab_spacing(config.editor.tab_spacing, cx);
    crate::scrolling::set(config.appearance.scrolling, cx);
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
        let themes = dir.join("themes");
        let fs = fs::RealFs::new(None, cx.background_executor().clone());
        cx.spawn(async move |this, cx| {
            let (events, _watcher) = fs::Fs::watch(fs.as_ref(), &dir, WATCH_LATENCY).await;
            futures::pin_mut!(events);
            let keymap = dir.join("keymap");
            while let Some(batch) = events.next().await {
                // Робочий keymap — без перезапуску (B-050): і сам symlink, і
                // файл у цьому каталозі, на який він показує (I-6.8a).
                if batch.iter().any(|e| keymap_event(&e.path, &keymap))
                    && this.update(cx, |this, cx| this.keymap_reload(cx)).is_err()
                {
                    break;
                }
                // Шпаргалка клавіш — так само (KH-3.4).
                if batch.iter().any(|e| e.path.file_name().is_some_and(|n| n == crate::keyhints::FILE_NAME))
                    && this.update(cx, |this, cx| this.key_hints_reload(cx)).is_err()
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
        // Файли тем (`themes/<ім'я>.toml`) — окремим стеженням: inotify
        // бачить лише один каталог. Правка теми діє без перезапуску (I-22.4,
        // R-166).
        if std::fs::create_dir_all(&themes).is_ok() {
            let fs = fs::RealFs::new(None, cx.background_executor().clone());
            cx.spawn(async move |this, cx| {
                let (events, _watcher) = fs::Fs::watch(fs.as_ref(), &themes, WATCH_LATENCY).await;
                futures::pin_mut!(events);
                while let Some(batch) = events.next().await {
                    if !batch.iter().any(|e| e.path.extension().is_some_and(|ext| ext == "toml")) {
                        continue;
                    }
                    let applied = this.update(cx, |this, cx| {
                        let appearance = &this.conf.config().appearance;
                        let (theme, shadows) = (appearance.theme.clone(), appearance.shadows);
                        this.apply_theme(&theme, shadows, cx);
                    });
                    if applied.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// Робочий keymap змінився: усі клавіші — наново, попередження — сповіщеннями.
    fn keymap_reload(&mut self, cx: &mut Context<Self>) {
        let Some(reload) = cx.try_global::<crate::KeymapReload>().map(|r| r.0) else {
            return;
        };
        let warnings = reload(cx);
        // Меню, оверлей і `zmc-cmd` питають keymap самі (SPEC key-place
        // KP-1.5); пояснення у файлах налаштувань на диску — з новими
        // клавішами (KP-2.5).
        self.conf_save(cx);
        cx.notify();
        if warnings.is_empty() {
            self.notice("keymap: applied".into(), cx);
        }
        for warning in warnings {
            self.notice(warning, cx);
        }
    }

    /// Файли, про які прийшла подія: чужі зміни (інший час зміни, ніж наш
    /// останній запис) перечитуються — спершу всі файли пачки, а вже потім
    /// одне застосування й один запис: запис після першого затер би решту
    /// старими значеннями з пам'яті (R-14, R-30).
    fn conf_changed_on_disk(&mut self, names: &[&'static str], cx: &mut Context<Self>) {
        let changed: Vec<&'static str> = names.iter().copied().filter(|&name| self.conf_external(name)).collect();
        if changed.is_empty() {
            return;
        }
        let old = self.conf.config.clone();
        for &name in &changed {
            self.conf_read(name, cx);
        }
        self.apply_config(&old, cx);
        self.conf_save(cx);
        for &name in &changed {
            self.conf_refresh_editors(name, cx);
        }
        cx.notify();
    }

    /// Файл змінено не нами: час зміни на диску — не той, що ми записали чи
    /// прочитали востаннє.
    fn conf_external(&self, name: &'static str) -> bool {
        self.conf.mtimes.get(name).copied().flatten() != mtime(self.conf.dir.join(name).fs_path())
    }

    /// Файл перечитується; помилки — сповіщеннями; потім застосування і
    /// запис у своєму форматі.
    fn conf_reload(&mut self, name: &'static str, cx: &mut Context<Self>) {
        let old = self.conf.config.clone();
        self.conf_read(name, cx);
        self.apply_config(&old, cx);
        self.conf_save(cx);
        self.conf_refresh_editors(name, cx);
        cx.notify();
    }

    /// Прочитати файл у налаштування в пам'яті, без застосування й запису.
    fn conf_read(&mut self, name: &'static str, cx: &mut Context<Self>) {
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
    }

    /// Файл переписано у своєму форматі: відкритий у редакторі бере новий текст.
    fn conf_refresh_editors(&mut self, name: &'static str, cx: &mut Context<Self>) {
        // Файл переписано у своєму форматі — відкритий у редакторі бере новий
        // текст, інакше буфер і диск розійдуться. Екран відкриває файл Pult
        // напряму лише на таборі цієї машини: на віддаленому той самий шлях
        // екрана — файл хоста (archReview261011 §9.3).
        let path = self.conf.dir.join(name);
        if let Some(place) = self.camp.pult_as_camp(&path)
            && let Ok(text) = std::fs::read_to_string(path.fs_path())
        {
            for screen in self.all_screens_mut() {
                // Документ із табору перечитує змінений файл сам (стеження
                // документа, OP-3.3): текст правкою тут зробив би його
                // зміненим у Opsbox (R-59). Підставляємо лише в редактор без
                // документа.
                if let Screen::File(file) = screen
                    && file.named() == Some(&place)
                    && file.doc().is_none()
                    && let Some(state) = file.editor_mut()
                {
                    state.take_disk_text(&text, cx);
                }
            }
        }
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
        // Чужа зміна, якої ще не прочитали, не переписується: її перечитає
        // подія стеження, що вже в дорозі (R-30).
        let external: Vec<&'static str> = conf::files().iter().map(|file| file.name).filter(|&name| self.conf_external(name)).collect();
        let skip: Vec<&str> = self.conf.broken.keys().map(String::as_str).chain(external).collect();
        let saved = conf::save_all(self.conf.dir.fs_path(), &self.conf.config, &skip);
        for name in saved.written {
            self.conf
                .mtimes
                .insert(name, mtime(self.conf.dir.join(name).fs_path()));
        }
        for failed in saved.failed {
            self.notice(format!("cannot save settings: {failed}"), cx);
        }
    }

    /// Збережено в редакторі: якщо це наш конф-файл — застосувати одразу, не
    /// чекаючи події стеження (вона потім прийде з тим самим часом зміни).
    pub(crate) fn conf_saved_in_editor(&mut self, path: &Path, cx: &mut Context<Self>) {
        // Шлях екрана — на хості табору (B-123): на віддаленому таборі той
        // самий шлях — файл хоста, а не конфіг Pult; конфіг Pult там
        // правиться копією, і її запис веде `pult_copy_write`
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

    /// Сповіщення на `NOTICE_TIME`: таймер — лише на його час.
    pub(crate) fn notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.push_notice(text, None, cx);
    }

    /// Повідомлення про Run `run`, що тримає його до кінця показу (R-53).
    pub(crate) fn notice_run(&mut self, text: String, run: u64, cx: &mut Context<Self>) {
        self.push_notice(text, Some(run), cx);
    }

    fn push_notice(&mut self, text: String, run: Option<u64>, cx: &mut Context<Self>) {
        self.notice_id += 1;
        let id = self.notice_id;
        self.notices.push(Notice { text, id, run });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TIME).await;
            this.update(cx, |this, cx| {
                this.drop_notice(id, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Повідомлення `id` зникло — будь-яким шляхом. Run, якого воно тримало,
    /// відпускає `settle_runs`, якщо його не тримає ніхто інший (RH-1.2).
    pub(crate) fn drop_notice(&mut self, id: usize, cx: &mut Context<Self>) {
        self.notices.retain(|n| n.id != id);
        cx.notify();
    }

    /// F3, поки видно повідомлення про Run (SL-10.3): вивід Run у Viewer, а
    /// повідомлення — геть. `false` — такого повідомлення нема.
    pub(crate) fn view_noticed_run(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> bool {
        let Some((id, run)) = self.notices.iter().rev().find_map(|n| n.run.map(|run| (n.id, run))) else {
            return false;
        };
        // Вивід — без повернення в Runs: такий Run Runs не відкриває
        // (SL-10.3, R-27).
        self.view_run_output_back(run, false, window, cx);
        self.drop_notice(id, cx);
        cx.notify();
        true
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

    /// Боки → конфіг: зміна з інтерфейсу (Listing format, Ctl-u).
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
        // Бюджет виводу Runs — Opsbox одразу, а не з наступною сесією
        // (SH-4.8, R-87).
        if old.shell.log_size != new.shell.log_size
            && let Some(set) = self.quiet().and_then(|session| session.set_log_limit((new.shell.log_size as u64) << 20))
        {
            cx.spawn(async move |_, _| set.await).detach();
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
            mc_theme::apply_to_zed(&self.theme, new.editor.syntax_highlighting, cx);
            self.rehighlight_text_views(cx);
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
                if let Some(state) = file.view_mut().and_then(crate::views::FileView::source_mut) {
                    state.view_wrap = new.editor.wrap;
                    state.set_wrap(new.editor.wrap, cx);
                }
                // Репліка першого етапу, що вже готова, — разом з ним (FS-3.7).
                if let Some(state) = file.stage_replica() {
                    state.set_wrap(new.editor.wrap, cx);
                }
            }
            self.wrapping_notice(cx);
        }
        // Номери рядків — і репліці першого етапу, як перенос (FS-3.7, R-67);
        // смуга міняє ширину переносу — блок «Wrapping lines» (FO-9.3, R-68).
        if old.editor.line_numbers != new.editor.line_numbers {
            for screen in self.all_screens() {
                let Screen::File(file) = screen else { continue };
                if let Some(state) = file.editor() {
                    state.set_line_numbers(new.editor.line_numbers, cx);
                }
                if let Some(state) = file.stage_replica() {
                    state.set_line_numbers(new.editor.line_numbers, cx);
                }
            }
            self.wrapping_notice_next_frame(cx);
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

/// Подія стосується робочого keymap: сам `keymap` (зокрема новий symlink) чи
/// файл, на який він показує (I-6.8a).
fn keymap_event(path: &std::path::Path, keymap: &std::path::Path) -> bool {
    path.file_name().is_some_and(|n| n == "keymap")
        || std::fs::canonicalize(keymap).is_ok_and(|target| std::fs::canonicalize(path).is_ok_and(|p| p == target))
}
