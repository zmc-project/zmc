//! Мови з розширень Zed (B-036): список установлених, пошук у реєстрі Zed,
//! установка й видалення. Саме розширення читає й реєструє
//! `mc_editor::extensions`; тут — діалоги.

use super::*;

pub(crate) const EXTENSIONS_TITLE: &str = "Language extensions";
pub(crate) const FOUND_TITLE: &str = "Zed extensions";
const INSTALL: &str = "<Install...>";

impl McShell {
    /// `LanguageExtensions`: установлені розширення з мовами й `<Install...>`.
    pub(crate) fn language_extensions(&mut self, _: &LanguageExtensions, window: &mut Window, cx: &mut Context<Self>) {
        let installed = mc_editor::extensions::installed();
        let width = (self.window_columns(window) * 2 / 3).clamp(30, 90);
        let mut items: Vec<String> = installed
            .iter()
            .map(|ext| {
                let languages = ext.language_names().join(", ");
                mc_text::truncate_right(&format!("{}  {}  ({languages})", ext.name, ext.version), width.saturating_sub(4))
            })
            .collect();
        items.push(INSTALL.to_string());
        let rows = items.len().min(self.screen_rows(window).saturating_sub(6)).max(1);
        let installed = std::rc::Rc::new(installed);
        let keys = installed.clone();
        self.modals.show(
            crate::chooser::ChooserDialog::new(EXTENSIONS_TITLE, items, move |this, end, _, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end {
                    this.extension_chosen((*installed).clone(), index, cx);
                }
            })
            .keys(crate::chooser::ChooserKeys::Rows("extensions"))
            .on_key(move |this, command, index, list, _, cx| {
                this.extension_key(command, index, &keys, list, cx);
            })
            .window(rows, width)
            .boxed(),
        );
        cx.notify();
    }

    /// Enter у списку установлених: `<Install...>` — пошук у реєстрі.
    pub(crate) fn extension_chosen(&mut self, installed: Vec<mc_editor::extensions::Installed>, index: usize, cx: &mut Context<Self>) {
        if index < installed.len() {
            return;
        }
        self.modals.show(crate::input_dialog::InputDialog::new("Language extensions", "Search Zed extensions with languages:".into(), self.history_input("", 40, "mc.zmc.extension-search"), |this, value, window, cx| {
            this.extension_search(value, window, cx);
        }).boxed());
        cx.notify();
    }

    /// Пошук у реєстрі Zed — у фоні.
    pub(crate) fn extension_search(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let search = crate::blocking(move || mc_editor::extensions::search(query.trim()));
        let searching = async move { search.await.unwrap_or_else(|| Err(anyhow::anyhow!("the search thread failed"))) };
        // Реєстр — справа вікна, а не сесії: адресат — лише сама заглушка.
        self.wait_for_in(None, "Searching Zed extensions", searching, |_, _| {}, |this, found, window, cx| match found {
            Ok(found) if !found.is_empty() => this.show_found(found, window, cx),
            Ok(_) => {
                this.modals.message("Language extensions", "Nothing found");
            }
            Err(err) => {
                this.modals.error(format!("Cannot reach the Zed extension registry\n{err:#}"));
            }
        }, window, cx);
    }

    fn show_found(&mut self, found: Vec<mc_editor::extensions::Found>, window: &mut Window, cx: &mut Context<Self>) {
        let installed: Vec<String> = mc_editor::extensions::installed().into_iter().map(|ext| ext.id).collect();
        let width = (self.window_columns(window) * 4 / 5).clamp(40, 120);
        let items: Vec<String> = found
            .iter()
            .map(|ext| {
                let mark = if installed.contains(&ext.id) { '*' } else { ' ' };
                let line = format!("{mark} {}  {}  {}", ext.name, ext.version, ext.description.replace('\n', " "));
                mc_text::truncate_right(&line, width.saturating_sub(4))
            })
            .collect();
        let rows = items.len().min(self.screen_rows(window).saturating_sub(6)).max(1);
        self.modals.show(
            crate::chooser::ChooserDialog::new(FOUND_TITLE, items, move |this, end, _, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end {
                    this.extension_install(found, index, cx);
                }
            })
            .window(rows, width)
            .boxed(),
        );
        cx.notify();
    }

    /// Enter у знайдених — установити (поверх наявного) і зареєструвати мови.
    pub(crate) fn extension_install(&mut self, found: Vec<mc_editor::extensions::Found>, index: usize, cx: &mut Context<Self>) {
        let Some(ext) = found.get(index).cloned() else {
            return;
        };
        let id = ext.id.clone();
        let install = crate::blocking(move || mc_editor::extensions::install(&id));
        // Мови реєструються, хоч би заглушку зняли Esc: розширення вже
        // поставлено; Esc відкидає лише повідомлення про результат.
        let (reply, result) = futures::channel::oneshot::channel();
        let text = format!("Installing {}", ext.name);
        cx.spawn(async move |this, cx| {
            let installed = install.await.unwrap_or_else(|| Err(anyhow::anyhow!("the install thread failed")));
            this.update(cx, |_, cx| {
                let result = match installed {
                    Ok(installed) => {
                        let languages = mc_editor::register_extension(&installed, cx);
                        let body = if languages.is_empty() {
                            format!("{} {} is installed.\nIts languages were already known.", installed.name, installed.version)
                        } else {
                            format!("{} {} is installed.\nLanguages: {}", installed.name, installed.version, languages.join(", "))
                        };
                        crate::messages::message("Language extensions", body)
                    }
                    Err(err) => crate::messages::error(format!("Cannot install {}\n{err:#}", ext.name)),
                };
                let _ = reply.send(result);
            })
            .ok();
        })
        .detach();
        self.wait_for(None, text, result, |_, _| {}, |this, result, cx| {
            if let Ok(result) = result {
                this.modals.show(result);
                cx.notify();
            }
        }, cx);
    }

    /// `Delete` у списку установлених — видалити, з питанням.
    pub(crate) fn extension_key(&mut self, command: crate::chooser::RowCommand, index: usize, installed: &[mc_editor::extensions::Installed], list: crate::modals::Ticket, cx: &mut Context<Self>) -> bool {
        if command != crate::chooser::RowCommand::Delete {
            return false;
        }
        let Some(ext) = installed.get(index).cloned() else {
            return true;
        };
        self.dismiss(list, cx);
        self.modals.show(crate::query::QueryDialog::new("Language extensions", format!("Remove extension \"{}\"?\nIts languages stay until ZMC is restarted.", ext.name), &["&Yes", "&No"], 1, true, {
            let id = ext.id;
            move |this, answer, _, cx| {
                if answer == Some(0) { this.extension_remove(id, cx); }
            }
        }).boxed());
        cx.notify();
        true
    }

    pub(crate) fn extension_remove(&mut self, id: String, cx: &mut Context<Self>) {
        if let Err(err) = mc_editor::extensions::remove(&id) {
            self.modals.error(format!("Cannot remove {id}\n{err}"));
            cx.notify();
        }
    }
}
