//! Refresh (Ctl-l) у переглядачі: файл перечитується, а місце лишається
//! (B-225, SPEC I-18.14). У MC Ctl-l перемальовує екран; у вікні ZMC
//! перемальовувати нема чого.
//!
//! Файл завжди відкривається наново, а не читається з уже відкритого: індекс
//! рядків відкритого файла порахований зі старого тексту, і переписаний на місці
//! файл дав би за ним чужі номери рядків.

use super::view::{open_entry_viewed, set_place};
use super::window::WinText;
use super::*;
use crate::views::{IMAGE_MAX, image_format, name_of};
use mc_session::{Found, ViewFile};

impl McShell {
    pub(crate) fn refresh(&mut self, _: &crate::Refresh, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.active_text_viewer().is_some() {
            self.refresh_text(window, cx);
            return;
        }
        if let Some(view) = self.active_markdown().cloned() {
            view.update(cx, |view, cx| view.reread(window, cx));
            return;
        }
        match self.active_view() {
            Some(FileView::Window { .. }) => self.refresh_window(window, cx),
            Some(FileView::Image(_)) => self.refresh_image(window, cx),
            // Вигляд над буфером документа: буфер змінюється разом із файлом
            // сам (A-10.1), а незбереженого перечитування не чіпає.
            _ => {}
        }
    }

    /// Простий переглядач: новий файл на місце старого, з того самого
    /// зміщення (рядків він не лічить, PT-6.24). Дані без файла перечитувати
    /// нізвідки.
    fn refresh_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((viewer, origin, _, generation)) = self.active_view_file() else { return };
        let Some(screen) = self.file() else { return };
        let id = self.active_screen();
        let shown = origin.shown();
        let path = screen.named().cloned();
        let filter = screen.filter.clone();
        let entry = screen.entry_key().filter(|_| filter.is_none()).and_then(mc_session::document::EntryKey::view);
        let place = path.clone();
        self.call_result_in(self.active_screen_target(), crate::call::Call::action().wait(),
            move |host| async move {
                match (filter, place) {
                    (Some(mirror), _) => {
                        let Found { object, reply } = mirror.output();
                        reply.await.map(|probe| (object, probe, None))
                    }
                    (None, Some(path)) => {
                        let (file, viewed) = found_viewed(open_entry_viewed(entry, host, path).await)?;
                        Ok((file, viewed.probe.clone(), Some(viewed)))
                    }
                    (None, None) => Err(mc_vfs::VfsError::NotFound),
                }
            },
            move |this, opened, _, cx| {
                let Some((file, probe, viewed)) = opened.or(|err| {
                    this.viewer_read_error("View", &shown, err, cx);
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                // Вигляд вікна, що чекає за HEX чи Format, показував той самий
                // старий файл (FO-4.8).
                let page = this.fallback_codepage();
                if let (Some(path), Some(viewed)) = (&path, &viewed)
                    && let Some(FileView::Text { back: Some(back), .. }) = this.file_by_id_mut(id).and_then(FileScreen::shown_view_mut)
                    && let FileView::Window { win, .. } = &mut **back
                {
                    win.reread(WinText::viewed(file.clone(), path, viewed, &page), probe.size);
                }
                // Файл став коротшим за показане місце — остання сторінка:
                // `reload` сам став би на початок.
                let beyond = this.active_text_viewer().is_some_and(|shown| shown.id == viewer && shown.top > 0 && shown.top >= probe.size);
                if this.viewer_current(viewer, generation, Some((file, probe))) && beyond {
                    this.viewer_step(|viewer| viewer.goto_percent(100), cx);
                }
                this.viewer_fetch(cx);
                cx.notify();
            }, window, cx);
    }

    /// Вигляд вікна: нове вікно з новопрочитаного файла, верхом на той самий
    /// рядок; номера рядка ще не пораховано — на те саме зміщення.
    fn refresh_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_screen();
        let asker = self.win_asker(cx);
        let Some(screen) = self.file() else { return };
        let (Some(win), Some(state)) = (screen.win(), screen.window_editor()) else { return };
        // Текст репліки — буфер редактора цього ж екрана, а не файл.
        if win.text.view_file().is_none() {
            return;
        }
        let Some(path) = screen.named().cloned() else { return };
        let ((row, col), _) = state.visible_points(cx);
        let (offset, line) = (win.offset_of(row, col as usize), win.line_at(row, col as usize));
        let key = screen.entry_key();
        let (entry, viewer) = (key.and_then(mc_session::document::EntryKey::view), key.map(mc_session::document::EntryKey::viewer));
        let (place, page) = (path.clone(), self.fallback_codepage());
        self.call_result_in(self.active_screen_target(), crate::call::Call::action().wait(),
            move |host| async move {
                let (file, viewed) = found_viewed(open_entry_viewed(entry, host, place.clone()).await)?;
                let text = WinText::viewed(file, &place, &viewed, &page).of_entry(viewer, &place, &page);
                let top = match line {
                    Some((line, within)) => text.line_offset(&asker, line).await.0? + within,
                    None => offset,
                };
                Ok::<_, mc_vfs::VfsError>((text, viewed.probe.size, top))
            },
            move |this, opened, window, cx| {
                let Some((text, size, top)) = opened.or(|err| {
                    this.view_open_error(&path, err, cx);
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                this.window_reread(id, text, size, top, window, cx);
            }, window, cx);
    }

    fn refresh_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.file().and_then(FileScreen::named).cloned() else { return };
        let target = self.active_screen_target();
        let place = path.clone();
        self.call_result_in(target.clone(), crate::call::Call::action().wait(),
            // Без пункту: картинку показує файл з диска, а не буфер (R-226).
            move |host| async move { found_viewed(open_entry_viewed(None, host, place).await) },
            move |this, opened, window, cx| {
                let Some((file, viewed)) = opened.or(|err| {
                    this.view_open_error(&path, err, cx);
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                match image_format(&name_of(&path)) {
                    Some(format) if viewed.probe.size <= IMAGE_MAX => this.open_image(path, file, viewed.probe, format, set_place(target), window, cx),
                    // Виросла понад межу картинок — як із F3 (I-18.10).
                    _ => {
                        this.place_text_view(path, file, viewed.probe, 0, set_place(target), window, cx);
                    }
                }
            }, window, cx);
    }
}

/// Файла вже нема — помилка: показане лишається на екрані.
fn found_viewed(opened: mc_vfs::VfsResult<(ViewFile, mc_session::document::Viewed)>) -> mc_vfs::VfsResult<(ViewFile, mc_session::document::Viewed)> {
    opened.and_then(|(file, viewed)| if viewed.probe.missing { Err(mc_vfs::VfsError::NotFound) } else { Ok((file, viewed)) })
}
