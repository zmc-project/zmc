//! Редагування файлів правил із меню Command (`cmd.c`): меню користувача
//! (`edit_mc_menu_cmd`), підсвітка (`edit_fhl_cmd`), типи файлів (`ext_cmd`).
//!
//! Під час роботи — лише свої файли (PRD §1.4): відсутній свій файл
//! засівається вшитими в бінарник правилами, а не системними файлами MC.
//! Тому варіанта «System Wide» (для root) нема.

use std::path::Path;

use super::*;

/// `check_for_default`: відсутній файл засівається вшитим текстом.
/// Новий файл меню користувача (`user-menu-commands.md`).
const MENU_TEMPLATE: &str = "\
# ZMC user menu: one item per line, \"<key> <command>\".
# \"-\" instead of a key makes an item without a hotkey; \"#\" starts a comment.
# Commands are executable files in ~/.local/share/zmc/commands/ (and the
# system and built-in ones). This menu is merged with the built-in menu: the same
# command or key here wins.
";

/// Файл Pult, який людина правує редактором (редактор — репліка документа
/// Opsbox, P-6.3).
#[derive(Clone)]
pub(crate) enum PultFile {
    /// Меню валізи.
    ValiseMenu,
    /// Файл конфігу машини Pult.
    Config(mc_paths::PultPath),
}


fn check_for_default(file: &Path, default: &str) -> std::io::Result<()> {
    if file.exists() {
        return Ok(());
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    mc_paths::atomic::write_atomic(file, default.as_bytes())
}

impl McShell {
    /// Перечитує правила, які міг змінити редактор (`flush_extension_file`,
    /// `mc_fhl_new`).
    pub(crate) fn reload_rules(&mut self) {
        let dir = Self::config_dir();
        self.highlight = mc_panel::Highlight::load(dir.fs_path());
        self.ext = mc_ext::ExtIni::load(dir.fs_path());
    }

    fn edit_rules_file(&mut self, file: &mc_paths::PultPath, default: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Файл Pult — місцем табору лише на таборі цієї машини; на іншому
        // хості правиться його копія (EN-6.3).
        let Some(place) = self.camp.pult_as_camp(file) else {
            let text = std::fs::read_to_string(file.fs_path()).unwrap_or_else(|_| default.to_string());
            self.edit_pult_file(PultFile::Config(file.clone()), text, window, cx);
            return;
        };
        if let Err(err) = check_for_default(file.fs_path(), default) {
            self.modals.error(format!(
                    "Cannot create target file \"{}\"\n{}",
                    file.display(),
                    mc_fileops::unix_error_string(&err)
                ));
            cx.notify();
            return;
        }
        self.open_file(crate::open::OpenRequest::edit(place), window, cx);
    }

    /// `edit_mc_menu_cmd`: меню користувача. Локального меню каталогу нема
    /// (P-13.3), тож і питання «Local / User» теж.
    pub(crate) fn edit_menu_file(&mut self, _: &EditUserMenu, window: &mut Window, cx: &mut Context<Self>) {
        // Меню валізи (P-10.2) зливається з вшитим: нове — лише пояснення
        // формату, а не копія вшитого меню. Без валізи меню нема куди писати.
        let Some(store) = self.binding.valise().map(|valise| valise.store.clone()) else {
            self.modals.message("Menu", "There is no valise in this window: the user menu lives in a valise");
            cx.notify();
            return;
        };
        // Меню — свіже з валізи: його могли змінити інші сесії, а запис
        // іде цілим файлом (P-12.2).
        cx.spawn_in(window, async move |this, cx| {
            let fresh = store.read(mc_valise::files::MENU);
            this.update_in(cx, |this, window, cx| {
                let text = match fresh {
                    Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
                    Ok(None) => MENU_TEMPLATE.to_string(),
                    Err(err) => {
                        this.notice(format!("valise menu: {err}"), cx);
                        return;
                    }
                };
                this.edit_pult_file(PultFile::ValiseMenu, text, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Файл Pult — у редактор через копію на хості Opsbox: збережена копія
    /// вертається туди, де файл живе, поки її Code screen відкритий.
    pub(crate) fn edit_pult_file(&mut self, target: PultFile, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = match &target {
            PultFile::ValiseMenu => std::ffi::OsString::from(mc_valise::files::MENU),
            PultFile::Config(path) => path.file_name().map(|name| name.to_os_string()).unwrap_or_else(|| "config".into()),
        };
        self.call_in(self.link_target(), crate::call::Call::action().context("Cannot create a copy to edit"),
            move |session| session.temp_copy(&name, text.as_bytes(), false),
            // Копія — копія вікна в полі свого екрана (OP-5.6, EN-4.4):
            // збереження ловить `file_saved` (`pult_copy_write`), і текст іде
            // на місце тієї ж миті; закриття екрана відпускає копію.
            move |this, copy, window, cx| {
                let place = mc_vfs::VfsPath::Local(copy.path().to_path_buf());
                let request = crate::open::OpenRequest::edit(place).then(move |this, id, _, _| {
                    if let Some(file) = this.file_by_id_mut(id) {
                        file.set_pult_file(target, copy);
                    }
                });
                this.open_file(request, window, cx);
            },
            window,
            cx,
        );
    }

    /// Екран `screen` записано на хості: якщо це копія файла Pult — її текст
    /// на місце. Запис на місце — частина запису екрана (PS-3.4, quit-debts
    /// QD-1.5, R-24): майбутнє з його результатом, `None` — екран не копія
    /// файла Pult.
    pub(crate) fn pult_copy_write(&mut self, screen: u64, cx: &mut Context<Self>) -> Option<futures::future::LocalBoxFuture<'static, Result<(), String>>> {
        let file = self.file_by_id(screen)?;
        let target = file.pult_target().cloned()?;
        let bytes = file.editor().map(|editor| editor.file_bytes(cx))?;
        Some(match target {
            PultFile::ValiseMenu => {
                let menu = String::from_utf8_lossy(&bytes).into_owned();
                let Some(write) = self.valise_file_write(mc_valise::files::MENU, bytes, cx) else {
                    return Some(Box::pin(async { Err("There is no valise in this window".to_string()) }));
                };
                // Меню вікна — те, що записано: лише після запису.
                let this = cx.weak_entity();
                let mut cx = cx.to_async();
                Box::pin(async move {
                    write.await?;
                    this.update(&mut cx, |this, _| {
                        if let Some(valise) = this.binding.valise_mut() {
                            valise.menu = Some(menu);
                        }
                    })
                    .ok();
                    Ok(())
                })
            }
            PultFile::Config(path) => {
                let written = mc_valise::write_atomic(path.fs_path(), &bytes).map_err(|err| format!("{}: {err}", path.display()));
                if written.is_ok() {
                    self.reload_rules();
                }
                Box::pin(async move { written })
            }
        })
    }

    /// `edit_fhl_cmd`: свій `filehighlight.ini`.
    pub(crate) fn edit_highlight_file(
        &mut self,
        _: &EditFileHighlightFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = Self::config_dir().join(mc_panel::highlight::FILE_NAME);
        self.edit_rules_file(&file, mc_panel::Highlight::builtin_text(), window, cx);
    }

    /// `ext_cmd`: свій `mc.ext.ini`.
    pub(crate) fn edit_extension_file(
        &mut self,
        _: &EditExtensionsFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = Self::config_dir().join(mc_ext::FILE_NAME);
        self.edit_rules_file(&file, &mc_ext::ExtIni::builtin_text(), window, cx);
    }

    /// Своя шпаргалка клавіш (KH-3.5): нема її — копія файла пакета, як
    /// `check_for_default` у MC.
    pub(crate) fn edit_key_hints_file(&mut self, _: &EditKeyHintsFile, window: &mut Window, cx: &mut Context<Self>) {
        let file = Self::config_dir().join(crate::keyhints::FILE_NAME);
        let package = crate::keyhints::package_file();
        match std::fs::read_to_string(&package) {
            Ok(text) => self.edit_rules_file(&file, &text, window, cx),
            // Своя копія вже є — файл пакета не потрібен.
            Err(_) if file.fs_path().exists() => self.edit_rules_file(&file, "", window, cx),
            Err(err) => {
                self.modals.error(format!("Cannot read \"{}\"\n{}", package.display(), mc_fileops::unix_error_string(&err)));
                cx.notify();
            }
        }
    }
}
