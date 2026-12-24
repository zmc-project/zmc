//! Запис екрана файла (SPEC save-end SE-1…SE-3, DR-482): F2, Save As у те
//! саме чи нове місце, «Save before close?» → Yes. Один запит — `ScreenWrite`
//! з номером екрана, узятим у мить, коли людина почала запис; одна функція
//! шле його в Opsbox (`write_screen`) і один кінець приймає відповідь
//! (`screen_written`). Вдалий запис будь-якого виду кінчається тим самим
//! переліком (`write_end`).

use futures::FutureExt as _;

use super::*;

/// Куди пише запис екрана.
#[derive(Clone, Debug)]
pub(crate) enum WriteTo {
    /// На своє місце документа (F2).
    Own,
    /// Під іменем (Save As) з переносами `lb` (0 — як є).
    Named { path: mc_vfs::VfsPath, lb: usize },
}

/// Один запис екрана файла: номер екрана й куди пишеться. Номер несе кожне
/// продовження запису — питання, діалог, відповідь Opsbox; активний екран
/// у мить відповіді нічого не вирішує (SE-1.1, R-475).
#[derive(Clone, Debug)]
pub(crate) struct ScreenWrite {
    pub(crate) screen: u64,
    pub(crate) to: WriteTo,
}

impl McShell {
    /// `edit_save_file` екрана `screen` (F2, «Save before close?» → Yes).
    /// Перевірки — до запиту й один раз (SE-1.2): місце, що не дає запису, —
    /// одразу Save As з тим самим ім'ям (SPEC §45.4); файл без переводу рядка
    /// в кінці — питання (`newline_ok` — людина вже відповіла Continue).
    pub(crate) fn save_screen(&mut self, screen: u64, newline_ok: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(screen) else {
            return;
        };
        if file.doc().is_some_and(|doc| !doc.writable) {
            self.save_elsewhere(screen, newline_ok, window, cx);
            return;
        }
        if !newline_ok && self.ask_newline(screen, Self::save_screen, cx) {
            return;
        }
        self.write_screen(ScreenWrite { screen, to: WriteTo::Own }, window, cx);
    }

    /// Ctl-F2 (`edit_save_as_cmd`) для екрана `screen`: перевірка переводу
    /// рядка першим ділом (`editcmd.c:967`, R-27), далі діалог, який несе
    /// номер екрана. Документ — у будь-якому режимі: «Save before close?» →
    /// Yes з перегляду теж веде сюди (FL-4.2).
    pub(crate) fn save_as_screen(&mut self, screen: u64, newline_ok: bool, _: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.file_by_id(screen).and_then(|file| file.editor()).map(|state| state.path.to_string_lossy().into_owned()) else {
            // Діалогу не буде: закриття, що чекало запису, не чекає марно.
            self.stay_open(screen);
            return;
        };
        if !newline_ok && self.ask_newline(screen, Self::save_as_screen, cx) {
            return;
        }
        let input = self.history_input(name, crate::editfile::SAVE_AS_COLS - 6, "save-as");
        self.show_dialog(crate::editfile::SaveAsDialog::new(screen, input, self.editor_save_as_lb));
        cx.notify();
    }

    /// Save As екрана `screen` не дійшов до запису (Cancel, порожнє ім'я,
    /// відмова перевірки, «Overwrite» → Cancel): закриття, що чекало його,
    /// скасовано — екран лишається (QD-2.3, R-71).
    pub(crate) fn save_as_abandoned(&mut self, screen: u64) {
        self.stay_open(screen);
    }

    /// «Check POSIX new line» (`edit_check_newline`, `editcmd.c:363`): файл
    /// екрана `screen` без переводу рядка в кінці — питання; Continue —
    /// `then` з перевіркою пройденою, Cancel — екран лишається. `true` —
    /// питання поставлено. Спільне для F2 і Save As (R-27).
    fn ask_newline(&mut self, screen: u64, then: fn(&mut Self, u64, bool, &mut Window, &mut Context<Self>), cx: &mut Context<Self>) -> bool {
        if !self.conf.config().editor.check_posix_newline {
            return false;
        }
        let text = self.file_by_id(screen).and_then(|file| file.doc_editor()).map(|state| state.text(cx)).unwrap_or_default();
        if text.is_empty() || text.ends_with('\n') {
            return false;
        }
        self.modals.show(crate::query::QueryDialog::new("Warning", "The file you are saving does not end with a newline.".into(), &["C&ontinue", "&Cancel"], 0, true, move |this, answer, window, cx| {
            if answer == Some(0) && this.active_screen() == screen {
                then(this, screen, true, window, cx);
            } else {
                this.stay_open(screen);
            }
        }).boxed());
        cx.notify();
        true
    }

    /// Записати не вдалось чи місце запису не дає: Save As з тим самим
    /// ім'ям. Буфер і чернетка цілі, правки не губляться (SPEC §45.4);
    /// закриття, що чекало запису, чекає вже Save As (SE-3.2, R-342).
    fn save_elsewhere(&mut self, screen: u64, newline_ok: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.save_as_screen(screen, newline_ok, window, cx);
    }

    /// Запит запису в Opsbox — один для F2 і Save As (SE-1.2): документ
    /// екрана за номером пише Opsbox з основної копії (P-6.3). Збережено буде
    /// рівно те, що є зараз: правки йдуть тим самим об'єктом документа раніше
    /// за запис.
    pub(crate) fn write_screen(&mut self, write: ScreenWrite, window: &mut Window, cx: &mut Context<Self>) {
        let screen = write.screen;
        let Some(file) = self.file_by_id(screen) else {
            return;
        };
        // Вигляд над реплікою теж пишеться через документ пункту (R-07).
        let (Some(state), Some(doc)) = (file.doc_editor(), file.doc()) else {
            // Запису не буде: продовження не чекає його марно.
            self.stay_open(screen);
            return;
        };
        // Файл змінив хтось інший, відколи його прочитано, — «Save anyway?»:
        // для запису на своє місце, і Save As під тим самим ім'ям теж
        // (`editcmd.c:1015` → `:194`, R-41).
        let same = match &write.to {
            WriteTo::Own => true,
            WriteTo::Named { path, .. } => file.named() == Some(path),
        };
        let options = mc_session::document::SaveOptions { check_modified: same && !doc.skip_mtime_check };
        let version = state.version(cx);
        let save = match &write.to {
            WriteTo::Own => doc.mirror.save(&options).boxed_local(),
            WriteTo::Named { path, lb } => doc.mirror.save_as(path, *lb as u8, &options).boxed_local(),
        };
        if let Some(file) = self.file_by_id_mut(screen) {
            file.saving = Some(version.clone());
        }
        cx.spawn_in(window, async move |this, cx| {
            let saved = save.await;
            this.update_in(cx, |this, window, cx| this.screen_written(write, version, saved, window, cx)).ok();
        })
        .detach();
    }

    /// Кінець запису екрана — один для F2 і Save As (SE-1.3, OP-4.4): екран
    /// за номером, і його продовження завершується в усіх гілках, активний він
    /// чи ні.
    fn screen_written(&mut self, write: ScreenWrite, version: clock::Global, saved: Result<mc_session::document::Saved, mc_vfs::VfsError>, window: &mut Window, cx: &mut Context<Self>) {
        use mc_session::document::Saved;
        let screen = write.screen;
        let is_active = self.active_screen() == screen;
        let Some(file) = self.file_by_id_mut(screen) else {
            return;
        };
        file.saving = None;
        let closing = file.closing();
        match saved {
            Ok(Saved::Modified) => {
                // Файл змінив хтось інший: питання — над самим екраном.
                // Закриття показує екран; звичайний запис неактивного — питання,
                // коли людина на нього повернеться.
                if closing && !is_active {
                    self.activate_screen(screen);
                    self.focus_active(window, cx);
                }
                if closing || is_active {
                    self.ask_save_modified(write);
                } else if let Some(file) = self.file_by_id_mut(screen) {
                    file.pending_question = Some(write.to);
                }
            }
            Ok(saved) => {
                // Пункти, які Opsbox зняв цим записом (EK-1.3, SE-4.1): їхні
                // екрани — геть без закриття пункту, його вже нема.
                self.drop_entry_screens(saved.dropped(), screen, cx);
                if let WriteTo::Named { path, lb } = &write.to
                    && let Some(file) = self.file_by_id_mut(screen)
                {
                    // Екран відтепер про новий файл: за його шляхом шукаються
                    // відкриті екрани, будується заголовок, пишеться позиція;
                    // файл Pult він більше не править (PS-2.1).
                    file.set_key(path.clone());
                    // Переноси «Save As» — і для наступних F2.
                    for editor in file.zed_editors_mut() {
                        editor.set_line_breaks(*lb, cx);
                    }
                }
                let joined = match saved {
                    Saved::Joined(joined) => Some(joined),
                    _ => None,
                };
                self.write_end(screen, version, joined, window, cx);
            }
            // Не вдалось: причина; F2 активного екрана при живому з'єднанні —
            // далі Save As, і закриття чекає вже його (SE-3.2, SPEC §45.4).
            Err(err) => match write.to {
                // З'єднання з Opsbox нема (DJ-3.6): Save As теж відмовить.
                // Інакше Save As — продовженням повідомлення: причину людина
                // читає першою, а не з-під Save As (R-175).
                WriteTo::Own if is_active && !matches!(err, mc_vfs::VfsError::Lost(_)) => {
                    self.modals.show(crate::query::QueryDialog::new("Save", format!("Cannot save file\n{err}"), &["&OK"], 0, false, move |this, _, window, cx| {
                        if this.active_screen() == screen {
                            this.save_elsewhere(screen, true, window, cx);
                        } else {
                            this.stay_open(screen);
                        }
                    }).boxed());
                }
                WriteTo::Own => {
                    self.stay_open(screen);
                    self.modals.message("Save", format!("Cannot save file\n{err}"));
                }
                // Причина відмови — від Opsbox (немає прав, файл у іншому
                // редакторі), а не голе «Cannot save file».
                WriteTo::Named { .. } => {
                    self.stay_open(screen);
                    self.modals.error(format!("Cannot save file\n{err}"));
                }
            },
        }
        cx.notify();
    }

    /// Вдалий кінець запису екрана `screen` будь-якого виду (SE-2.1): спершу
    /// копія файла Pult — на місце (PS-3.4): не вдалось — екран не записано,
    /// закриття скасовано, буфер лишається зміненим (quit-debts QD-1.5, R-24).
    fn write_end(&mut self, screen: u64, version: clock::Global, joined: Option<mc_session::document::Joined>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(write) = self.pult_copy_write(screen, cx) else {
            self.write_settled(screen, version, joined, window, cx);
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let written = write.await;
            this.update_in(cx, |this, window, cx| {
                match written {
                    Ok(()) => this.write_settled(screen, version, joined, window, cx),
                    Err(err) => {
                        this.stay_open(screen);
                        this.modals.message("Save", format!("Cannot save file\n{err}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Записане — на місці: буфер збережено, записане місце діє (конф-файл,
    /// розділ Markdown), далі закриття, що чекало, чи перехід на документ,
    /// у який влився Save As (SE-2.1, п. 4–6).
    fn write_settled(&mut self, screen: u64, version: clock::Global, joined: Option<mc_session::document::Joined>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id_mut(screen) else {
            return;
        };
        if let Some(doc) = file.doc_mut() {
            doc.skip_mtime_check = false;
        }
        if joined.is_none() {
            for editor in file.zed_editors_mut() {
                editor.mark_saved_at(version.clone());
            }
        }
        let closing = file.closing();
        let place = file.named().cloned();
        if let Some(path) = place.as_ref().and_then(mc_vfs::VfsPath::as_local).map(std::path::Path::to_path_buf) {
            // Збережений конф-файл діє одразу (DR-055).
            self.conf_saved_in_editor(&path, cx);
        }
        // Розділ Markdown записано — індекс документа інший: панелі, що
        // стоять у ньому, перечитуються (MD-9.3, R-83).
        if let Some(mc_vfs::VfsPath::Markdown { file: document, .. }) = &place {
            for side in [Side::Left, Side::Right] {
                let cwd = self.list(side).cwd.clone();
                if matches!(&cwd, mc_vfs::VfsPath::Markdown { file, .. } if file == document) {
                    self.reload_panel(side, cx);
                }
            }
        }
        // «Save before close?» → Yes: записано — закрити, і сусідній файл,
        // якщо його чекали (`editcmd.c:1550`, R-71). Інакше Save As, що
        // влився в документ, відкритий іншим екраном, переводить екран на
        // нього; записане вже там (SPEC §45.4, PT-5.12).
        match (closing, joined, place) {
            (true, ..) => self.finish_close(screen, window, cx),
            (false, Some(joined), Some(path)) => self.join_document(screen, path, joined.document(), window, cx),
            _ => {}
        }
    }

    /// Екрани пунктів `dropped`, які Opsbox зняв записом екрана `keep` (SE-4.3):
    /// закрити без закриття пункту — у списку його вже нема.
    fn drop_entry_screens(&mut self, dropped: &[u64], keep: u64, cx: &mut Context<Self>) {
        for entry in dropped {
            let Some(id) = self.screen_of_entry(*entry).filter(|id| *id != keep) else { continue };
            if let Some(file) = self.file_by_id_mut(id) {
                file.forget_entry();
            }
            self.close_screen_id(id, cx);
        }
    }

    /// «The file has been modified in the meantime. Save anyway?» про запис
    /// `write`.
    pub(crate) fn ask_save_modified(&mut self, write: ScreenWrite) {
        self.modals.show(crate::query::QueryDialog::new("Warning", "The file has been modified in the meantime. Save anyway?".into(), &["&Yes", "&Cancel"], 1, false, move |this, answer, window, cx| {
            this.answer_save_modified(answer == Some(0), write, window, cx);
        }).boxed());
    }

    /// Відповідь на «modified in the meantime»: Yes — той самий запис без
    /// перевірки зміни ззовні й без перевірок до запиту (SE-1.2, R-97);
    /// Cancel — ні, і закриття скасовано.
    fn answer_save_modified(&mut self, yes: bool, write: ScreenWrite, window: &mut Window, cx: &mut Context<Self>) {
        if !yes {
            self.stay_open(write.screen);
            return;
        }
        // Прапорець — документа, з якого пише `write_screen`, яке б тіло його
        // не показувало (SS-2.1, R-10).
        let Some(doc) = self.file_by_id_mut(write.screen).and_then(|file| file.doc_mut()) else {
            return;
        };
        doc.skip_mtime_check = true;
        self.write_screen(write, window, cx);
    }
}
