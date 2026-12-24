//! Файлові команди редактора (`editcmd.c`): «Save As» з переносами рядків,
//! «Insert file» і «Save block» через файл обміну.

use std::path::PathBuf;

use super::*;
use crate::dialog_base::{Widget, WidgetId};

/// `lb_names`.
const LINE_BREAKS: [&str; 4] = [
    "&Do not change",
    "&Unix format (LF)",
    "&Windows/DOS format (CR LF)",
    "&Macintosh format (CR)",
];
/// `WRect r = { -1, -1, 0, 64 }`.
pub(crate) const SAVE_AS_COLS: usize = 64;

/// Віджети «Save As»: поле, радіо переносів, OK, Cancel.
const SA_NAME: WidgetId = 0;
const SA_BREAKS: WidgetId = 1;
const SA_OK: WidgetId = 2;
const SA_CANCEL: WidgetId = 3;

pub(crate) struct SaveAsDialog {
    /// Екран, з якого почали Save As: його документ і пишеться (SPEC save-end
    /// SE-1.1, R-475).
    screen: u64,
    pub(crate) input: Input,
    /// `cur_lb`: вибір пам'ятається між викликами.
    lb: usize,
}

impl SaveAsDialog {
    pub(crate) fn new(screen: u64, input: Input, lb: usize) -> Self {
        Self { screen, input, lb }
    }
}

impl McShell {
    /// Файл обміну блоками (`EDIT_HOME_CLIP_FILE`). Пише й читає його Opsbox
    /// на своєму хості, тож на віддаленому таборі — у стані ZMC там
    /// (`~/.local/state/zmc`), а не в шляху конфігу машини Pult, якого на
    /// сервері нема.
    fn clip_file(&self) -> Option<PathBuf> {
        self.camp.clip_file(&self.host_facts())
    }

    /// Ctl-F2 (`edit_save_as_cmd`; F12 MC — `FreshPrompt`, SL-12.1): Save As
    /// активного екрана (`save_as_screen`).
    pub(crate) fn editor_save_as(&mut self, _: &EditorSaveAs, window: &mut Window, cx: &mut Context<Self>) {
        if self.file().and_then(|file| file.editor()).is_none() {
            return;
        }
        let screen = self.active_screen();
        self.save_as_screen(screen, false, window, cx);
    }

    /// Ім'я з діалогу Save As екрана `dialog.screen`: наявний файл — лише з
    /// дозволу, далі запис екрана (`write_screen`).
    fn save_as_done(&mut self, dialog: SaveAsDialog, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_save_as_lb = dialog.lb;
        let screen = dialog.screen;
        let raw = dialog.input.value().trim().to_string();
        if raw.is_empty() {
            self.save_as_abandoned(screen);
            return;
        }
        // Ім'я — від каталогу самого документа, і для файла з сервера теж
        // (`sftp://…` — адреса, а не локальне ім'я, codeReview261006 #26):
        // шлях екрана — уже шлях VFS (B-123).
        let Some(document) = self.file_by_id(screen).filter(|file| file.editor().is_some()).map(|file| file.path().clone()) else {
            return;
        };
        // Файл без імені — від каталогу активної панелі, як MC
        // (codeReview261009 #8): у нього каталогу нема.
        let base = document.parent().unwrap_or_else(|| self.list(self.active).cwd.clone());
        let path = match self.resolve_user_path(&raw, &base, crate::paths::Absolute::SameHost) {
            Ok(path) => path,
            Err(bad) => {
                self.save_as_abandoned(screen);
                self.modals.error(bad.to_string());
                cx.notify();
                return;
            }
        };
        let lb = dialog.lb;
        let write = crate::screen_write::ScreenWrite { screen, to: crate::screen_write::WriteTo::Named { path: path.clone(), lb } };
        if document.path() == Some(&path) {
            self.write_screen(write, window, cx);
            return;
        }
        // Чи є такий файл, знає хост (Opsbox).
        let probe = path.clone();
        self.call_result_in(crate::targets::Target::Screen(screen), crate::call::Call::action().wait(),
            // Файла нема — ім'я вільне; збій перевірки — не «нема» (CE-3.1).
            move |host| async move { mc_vfs::FoundOr::found(host.files().metadata(&probe, true).await) },
            move |this, meta, window, cx| {
                let meta = meta.or(|err| {
                    this.save_as_abandoned(screen);
                    this.modals.error(format!("Cannot save\n{}\n{err}", path.display()));
                    crate::call::Handled::Shown
                });
                let Some(meta) = meta else { return };
                match meta {
                    Some(meta) if meta.file_type != mc_vfs::FileType::File => {
                        this.save_as_abandoned(screen);
                        this.modals.error(format!("Cannot save\n{}:\nnot a regular file", path.display()));
                    }
                    // `edit_query_dialog2`: наявний файл — лише з дозволу.
                    Some(_) => {
                        this.modals.show(crate::query::QueryDialog::new("Warning", "A file already exists with this name".into(), &["&Overwrite", "&Cancel"], 0, false, move |this, answer, window, cx| {
                            if answer == Some(0) {
                                this.write_screen(write, window, cx);
                            } else {
                                this.save_as_abandoned(screen);
                            }
                        }).boxed());
                    }
                    None => this.write_screen(write, window, cx),
                }
            },
            window,
            cx,
        );
    }

    /// Sht-F5 (`edit_insert_file_cmd`): «Insert file», типово — файл обміну.
    pub(crate) fn editor_insert_file(&mut self, _: &EditorInsertFile, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.active_editor().is_some() {
            return;
        }
        self.modals.show(crate::input_dialog::InputDialog::new("Insert file", "Enter file name:".into(), self.history_input(self.clip_file().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default(), 40, "mc.edit.insert-file"), |this, value, window, cx| {
            this.editor_insert_file_done(value, window, cx);
        }).boxed());
        cx.notify();
    }

    /// Ctl-f (`edit_save_block_cmd`): лише коли є блок.
    pub(crate) fn editor_block_save(&mut self, _: &EditorBlockSave, _w: &mut Window, cx: &mut Context<Self>) {
        let has_block = match self.active_editor() {
            Some(state) => state.block_range(cx).is_some(),
            None => false,
        };
        if !has_block {
            return;
        }
        self.modals.show(crate::input_dialog::InputDialog::new("Save block", "Enter file name:".into(), self.history_input(self.clip_file().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default(), 40, "mc.edit.save-block"), |this, value, _, cx| {
            this.editor_block_save_done(value, cx);
        }).boxed());
        cx.notify();
    }

    /// Ім'я з діалогу — шлях; хибна адреса — помилка людині й `None`.
    fn resolve_path(&mut self, raw: &str) -> Option<mc_vfs::VfsPath> {
        match self.resolve_screen_path(raw) {
            Ok(path) => Some(path),
            Err(bad) => {
                self.modals.error(bad.to_string());
                None
            }
        }
    }

    pub(crate) fn editor_insert_file_done(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if value.trim().is_empty() {
            return;
        }
        let Some(path) = self.resolve_path(&value) else {
            return;
        };
        let file = path.clone();
        // Файл читає Opsbox на своєму хості.
        self.call_result_in(self.screen_target(), crate::call::Call::action().wait(),
            move |host| async move { host.files().read_all(&file).await },
            move |this, bytes, window, cx| {
                let Some(bytes) = bytes.or(|err| {
                    this.file_message("Cannot insert file", &path, &err.to_string());
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                let after = this.conf.config().editor.cursor_after_inserted_block;
                let Some(state) = this.active_editor_mut() else {
                    return;
                };
                // Байти файла — текстом сторінкою й переносами документа
                // (OP-3.1): не UTF-8 у документі UTF-8 — відмова, а не знаки
                // заміни.
                match mc_textfile::decode(bytes, mc_textfile::Reading::As(&state.format(cx))) {
                    Ok(decoded) => state.insert_file_text(&decoded, after, window, cx),
                    Err(err) => this.file_message("Cannot insert file", &path, &err),
                }
            },
            window,
            cx,
        );
    }

    pub(crate) fn editor_block_save_done(&mut self, value: String, cx: &mut Context<Self>) {
        if value.trim().is_empty() {
            return;
        }
        let Some(path) = self.resolve_path(&value) else {
            return;
        };
        // Блок — байтами файла: сторінкою й переносами документа, як пише
        // MC (буфер MC — байти файла).
        let bytes = self.active_editor().and_then(|state| state.block_bytes(cx));
        let Some(bytes) = bytes else {
            return;
        };
        // Пише Opsbox; каталог — разом із батьками, як `mkdir -p`, і запис
        // конвеєром на його вузлі — одне очікування (bigjob opsbox-protocol
        // PT-6.17). Наявний каталог — `AlreadyExists`, але вузол — його.
        let file = path.clone();
        self.call_result(self.link_target(), crate::call::Call::action().wait(),
            move |host| async move {
                let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
                    return host.files().write_all(&file, &bytes).await;
                };
                let made = host.files().create_dir(&dir, true);
                let mc_session::Found { object: writer, reply } = made.object.write(&name, mc_vfs::WriteMode::Replace, true, false, None);
                futures::join!(made.reply, writer.send_all(bytes, reply)).1
            },
            move |this, written, _cx| {
                let _ = written.or(|err| {
                    this.file_message("Cannot save block", &path, &err.to_string());
                    crate::call::Handled::Shown
                });
            },
            cx,
        );
    }

    fn file_message(&mut self, format: &str, path: &mc_vfs::VfsPath, err: &str) {
        self.modals.error(format!("{format}\n{}\n{err}", path.display()));
    }
}

impl crate::dialog::Dialog for SaveAsDialog {
    fn context(&self) -> &'static str {
        "saveas"
    }

    fn widgets(&self) -> Vec<Widget> {
        vec![
            Widget::field(SA_NAME),
            Widget::radio(SA_BREAKS, LINE_BREAKS, self.lb),
            Widget::button(SA_OK, "&OK").default(),
            Widget::button(SA_CANCEL, "&Cancel").cancel(),
        ]
    }

    fn field(&mut self, id: WidgetId) -> Option<&mut Input> {
        (id == SA_NAME).then_some(&mut self.input)
    }

    fn chosen(&mut self, _: WidgetId, item: usize, _: &mut crate::dialog::DialogCx) {
        self.lb = item;
    }

    fn fields(&self) -> Vec<&Input> {
        vec![&self.input]
    }

    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = (SAVE_AS_COLS - 6).min(rcx.columns.saturating_sub(6)).max(20);
        let mut radio = div().flex().flex_col();
        for i in 0..LINE_BREAKS.len() {
            radio = radio.child(rcx.radio_item(SA_BREAKS, i, width, &theme));
        }
        let body = div()
            .flex()
            .flex_col()
            .child(rcx.text(pad_right("Enter file name:", width), theme.dialog, Some(width)))
            .child(rcx.field(SA_NAME, &self.input, width, &theme))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.text(pad_right("Change line breaks to:", width), theme.dialog, Some(width)))
            .child(radio)
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(rcx.button_row(&[SA_OK, SA_CANCEL], width, &theme))
            .into_any_element();
        crate::dialog::DialogView::new("Save As", width, body)
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, window: &mut Window, cx: &mut Context<McShell>) {
        if end == crate::dialog::DialogEnd::Done {
            shell.save_as_done(*self, window, cx);
        } else {
            shell.save_as_abandoned(self.screen);
        }
    }

    crate::dialog::dialog_any!();
}
