//! Буфер обміну на панелях (B-071): позначені файли йдуть у буфер як файли,
//! а файли з буфера вставляються на панель копіюванням чи переміщенням.
//! Текст, виділений Shift і мишею, сюди не потрапляє — він лише в PRIMARY.

use super::*;
use mc_clipboard::{self as clipboard, Contents};

impl McShell {
    /// Ctrl+Insert, Ctrl+C: позначені файли в буфер обміну; без позначених —
    /// файл під курсором, як F5.
    pub(crate) fn clipboard_copy(&mut self, _: &ClipboardCopy, _w: &mut Window, cx: &mut Context<Self>) {
        self.clipboard_store(false, cx);
    }

    /// Shift+Delete: те саме, але вирізані — вставка їх перемістить.
    pub(crate) fn clipboard_cut(&mut self, _: &ClipboardCut, _w: &mut Window, cx: &mut Context<Self>) {
        self.clipboard_store(true, cx);
    }

    fn clipboard_store(&mut self, cut: bool, cx: &mut Context<Self>) {
        if self.input_layer().blocked() {
            return;
        }
        if self.list(self.active).in_archive() {
            self.modals.message("Archive", "Files inside an archive can't be put to the clipboard");
            cx.notify();
            return;
        }
        // Що бачать програми машини Pult і які точні місця бере вставка в
        // ZMC того самого табору — відповідь табору (EN-6.4).
        let places: Vec<mc_vfs::VfsPath> = self.operation_targets(false).into_iter().map(|target| target.path).collect();
        let clip = self.camp.to_clipboard(&places);
        if clip.files.is_empty() {
            return;
        }
        // Програми машини Pult хоста не бачать — для них лише текст шляхів.
        let extra = vec![(crate::camp::PLACES_MIME.to_string(), clip.exact)];
        if clip.text_only {
            let text: Vec<String> = clip.files.into_iter().map(|(text, _)| text).collect();
            clipboard::write_text_with(text.join("\n"), extra, cx);
            return;
        }
        clipboard::write_file_uris_with(&clip.files, cut, extra, cx);
    }

    /// Shift+Insert, Ctrl+V: файли з буфера — у каталог панелі звичайною
    /// операцією F5 чи F6 (вирізані — переміщенням), з її запитаннями й
    /// прогресом, але без запиту цілі. Текст — у командний рядок.
    pub(crate) fn clipboard_paste(&mut self, _: &ClipboardPaste, _w: &mut Window, cx: &mut Context<Self>) {
        if self.input_layer().top() == crate::input::InputLayer::Menu {
            return;
        }
        // Файли копіюються лише на самі панелі. У діалозі, у Main log і у
        // відповідь на питання програми — лише текст: файли з буфера —
        // їхніми шляхами (PS-5.2, codeReview261011 R-01).
        let layer = self.input_layer();
        if layer.screen() != Some(crate::input::InputLayer::Panels) || layer.question() {
            // Лапки — лише коли текст іде в рядок команди shell.
            let shell = layer.prompt() && !layer.question();
            self.paste_clipboard_text(shell, cx);
            return;
        }
        let (uris, cut) = match clipboard::read_for_panel(cx) {
            Contents::Files { uris, cut } => (uris, cut),
            Contents::Text(text) => {
                self.paste_text(&text, cx);
                return;
            }
            Contents::Empty => return,
        };
        if !self.fs_allowed(crate::fsop::FsCommand::Write, None, cx) {
            return;
        }
        let sources: Vec<crate::operations::Target> = match self.clipboard_files(&uris, cx) {
            Ok(paths) => paths.into_iter().map(|path| crate::operations::Target { path, is_dir: false }).collect(),
            Err(message) => {
                self.modals.message("Paste", message);
                cx.notify();
                return;
            }
        };
        let mode = if cut { mc_fileops::Mode::Move } else { mc_fileops::Mode::Copy };
        let target = self.list(self.active).cwd.clone();
        let options = self.copy_options();
        let origin = self.fs_origin(&sources, false);
        // Вирізане вставляється один раз, як у Dolphin: далі буфер порожній.
        if cut {
            clipboard::write_text(String::new(), cx);
        }
        // Чи джерело — каталог, буфер обміну не каже, а від цього залежить
        // вікно прогресу (рядки Total, як на F5): одне джерело — `stat`.
        let [single] = sources.as_slice() else {
            self.start_copy(mode, sources, target, mc_fileops::Masks::default(), options, false, origin, cx);
            return;
        };
        let probe = single.path.clone();
        self.call_result(self.link_target(), crate::call::Call::action(),
            move |host| async move { host.files().metadata(&probe, false).await.is_ok_and(|meta| meta.is_dir()) },
            move |this, is_dir, cx| {
                let sources = sources.into_iter().map(|source| crate::operations::Target { is_dir, ..source }).collect();
                this.start_copy(mode, sources, target, mc_fileops::Masks::default(), options, false, origin, cx);
            },
            cx,
        );
    }

    /// Файли з буфера обміну — місця цього табору (P-8.4, EN-6.4): свій
    /// запис того самого табору — точні місця як є, чужий — за правилами
    /// табору. Одне для вставки на панель, у Main log і в діалог
    /// (codeReview261011 R-03, друге коло).
    fn clipboard_files(&self, uris: &[String], cx: &mut App) -> Result<Vec<mc_vfs::VfsPath>, String> {
        if let Some(exact) = clipboard::read_extra(crate::camp::PLACES_MIME, cx).and_then(|text| self.camp.exact_places(text.as_bytes())) {
            return Ok(exact);
        }
        self.camp.places_of_uris(uris)
    }

    /// Вставка з буфера обміну текстом (Main log, відповідь на питання,
    /// поле діалогу): файли — шляхами цього табору через пропуск, як
    /// Ctrl+Shift+Enter MC кладе імена в рядок команди. `shell` — текст іде
    /// в рядок команди: шлях зі знаками shell — у лапках; в інше поле —
    /// як є, по шляху на рядок.
    pub(crate) fn paste_clipboard_text(&mut self, shell: bool, cx: &mut Context<Self>) {
        let text = match clipboard::read_for_panel(cx) {
            Contents::Files { uris, .. } => match self.clipboard_files(&uris, cx) {
                Ok(paths) => {
                    let texts = paths.iter().map(|path| match path.as_local() {
                        Some(local) => local.to_string_lossy().into_owned(),
                        None => path.display(),
                    });
                    if shell {
                        texts
                            .map(|text| {
                                let plain = text.chars().all(|c| c.is_alphanumeric() || "/._-+,:@%=~".contains(c));
                                if plain { text } else { mc_ext::escape(&text) }
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        texts.collect::<Vec<_>>().join("\n")
                    }
                }
                Err(message) => {
                    self.modals.message("Paste", message);
                    cx.notify();
                    return;
                }
            },
            Contents::Text(text) => text,
            Contents::Empty => return,
        };
        self.paste_text(&text, cx);
    }
}
