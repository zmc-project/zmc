//! Позначене у вікні й три команди буфера обміну (SPEC I-4.20…I-4.22,
//! bigjob marked-copy MK-1, MK-2). Що зараз позначено — одне питання вікна
//! (`marked`) з однією відповіддю; копіювати, вирізати й вставити — по одному
//! обробнику на вікно, хоч би якою назвою MC (`Store`, `Copy`, `Paste`)
//! команду прив'язано в розділі keymap. Файли з інших програм вставляються на
//! панель копіюванням чи переміщенням (B-071), решта — текстом у Prompt (DR-540).

use super::*;
use crate::runs::ShellScreen;
use mc_clipboard as clipboard;

/// Що зараз позначено у вікні для явної команди (MK-1.1). Порядок варіантів
/// — порядок вибору (MK-1.2): найсвіжіше спершу; тимчасових виділень, що їх
/// поставила миша, на екрані щонайбільше одне (`fresh_selection`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Marked {
    /// Позначене в полі, куди йде ввід (`input_field`).
    Field,
    /// ClipSel — протягнуте без Sht по вікну.
    Window,
    /// Виділення термінала: на весь екран чи в strip.
    Terminal(ShellScreen),
    /// Виділення у відрендереному Markdown.
    Markdown,
    /// Блок редактора (`edit`) чи переглядача.
    Block { edit: bool },
    /// Файли панелі: позначені, без них — під курсором.
    Files,
    Nothing,
}

/// Ознаки, з яких `Marked::pick` вибирає відповідь: що є у вікні зараз.
#[derive(Clone, Copy, Default)]
pub(crate) struct MarkSigns {
    /// Згори меню: команда не бере нічого, крім ClipSel.
    pub menu: bool,
    /// Згори діалог: команда не бере нічого під ним.
    pub modal: bool,
    pub field: bool,
    pub window: bool,
    pub terminal: Option<ShellScreen>,
    pub markdown: bool,
    /// Екран редактора (`Some(true)`) чи переглядача з текстом (`Some(false)`).
    pub block: Option<bool>,
    pub files: bool,
}

impl Marked {
    /// Одне правило вибору (MK-1.2): `Field`, `Window`, `Terminal`, далі
    /// постійні позначки екрана; над меню й діалогом — нічого під ними.
    pub(crate) fn pick(signs: MarkSigns) -> Self {
        if signs.field && !signs.menu {
            return Self::Field;
        }
        if signs.window {
            return Self::Window;
        }
        if signs.menu || signs.modal {
            return Self::Nothing;
        }
        if let Some(screen) = signs.terminal {
            return Self::Terminal(screen);
        }
        if signs.markdown {
            return Self::Markdown;
        }
        if let Some(edit) = signs.block {
            return Self::Block { edit };
        }
        if signs.files {
            return Self::Files;
        }
        Self::Nothing
    }
}

/// Куди йде вставка (MK-2.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PasteTarget {
    /// Поле, куди йде ввід: поле діалогу, відповідь на питання, Prompt у
    /// Runs і на screen вільного Shell.
    Field,
    /// Програма термінала: Run чи Shell без Prompt, на весь екран чи в strip.
    Terminal(ShellScreen),
    Editor,
    /// Панелі: файли з інших програм — операцією F5/F6, решта — у Prompt.
    Panels,
    Nothing,
}

impl McShell {
    /// Ctl-Ins, Ctl-c (`Store`, `Copy` за назвами MC): позначене — у буфер
    /// обміну (MK-2.2).
    pub(crate) fn clipboard_copy(&mut self, _: &ClipboardCopy, window: &mut Window, cx: &mut Context<Self>) {
        self.clipboard_take(false, window, cx);
    }

    /// Sht-Del (`Cut`): те саме, але вирізане — з поля, блоку редактора,
    /// файли — вирізаними; з екрана вирізати нема звідки, тож там копіює.
    pub(crate) fn clipboard_cut(&mut self, _: &ClipboardCut, window: &mut Window, cx: &mut Context<Self>) {
        self.clipboard_take(true, window, cx);
    }

    /// Поле, куди зараз іде ввід: поле з фокусом верхнього діалогу,
    /// відповідь на питання програми, рядок Prompt; над меню й екраном без
    /// Prompt — нема.
    pub(crate) fn input_field(&mut self) -> Option<&mut Input> {
        let layer = self.input_layer();
        match layer.top() {
            crate::input::InputLayer::Menu => None,
            crate::input::InputLayer::Modal => {
                let ticket = self.modals.top_ticket()?;
                self.dialog_field(ticket)
            }
            _ if layer.question() => Some(self.prompt.answer_mut()),
            _ if layer.prompt() => Some(self.prompt.line_mut()),
            _ => None,
        }
    }

    /// Що зараз позначено у вікні (MK-1.1): ознаки з їхніх хазяїв і одне
    /// правило вибору.
    pub(crate) fn marked(&mut self, cx: &App) -> Marked {
        let layer = self.input_layer();
        let screen = layer.screen();
        let signs = MarkSigns {
            menu: layer.top() == crate::input::InputLayer::Menu,
            modal: layer.top() == crate::input::InputLayer::Modal,
            field: self.input_field().is_some_and(|input| input.marked().is_some()),
            window: self.clip_selection_text(cx).is_some(),
            terminal: self.selected_terminal(),
            markdown: screen == Some(crate::input::InputLayer::Viewer) && self.active_markdown().is_some_and(|view| view.read(cx).has_selection()),
            block: match screen {
                Some(crate::input::InputLayer::Editor) if self.active_editor().is_some() => Some(true),
                Some(crate::input::InputLayer::Viewer) if self.active_source().is_some() => Some(false),
                _ => None,
            },
            files: screen == Some(crate::input::InputLayer::Panels),
        };
        Marked::pick(signs)
    }

    /// Копіювати чи вирізати позначене (MK-2.2); нічого — команда
    /// відмовляється від клавіші (§35.2).
    /// Одне натискання — одне копіювання (I-4.21): повтор утриманої клавіші взяв
    /// би вже інше — файл під курсором замість щойно скопійованого виділення.
    fn clipboard_take(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        if crate::keypress::is_repeat() {
            return;
        }
        match self.marked(cx) {
            Marked::Nothing => cx.propagate(),
            Marked::Field => {
                if let Some(input) = self.input_field() {
                    let text = if cut { input.cut_marked() } else { input.marked_text() };
                    if let Some(text) = text {
                        clipboard::write_text(text, cx);
                    }
                }
                cx.notify();
            }
            Marked::Window => {
                if let Some(text) = self.clip_selection_text(cx) {
                    clipboard::write_text(text, cx);
                }
            }
            Marked::Terminal(screen) => self.copy_terminal_selection(screen, cx),
            Marked::Markdown => {
                if let Some(view) = self.active_markdown().cloned() {
                    view.update(cx, |view, cx| view.copy(window, cx));
                }
            }
            Marked::Block { edit } => {
                // Вигляд вікна: виділення — зміщеннями у файлі (FO-4.3).
                if self.window_store(cx) {
                    return;
                }
                self.with_editor(window, cx, |e, w, cx| e.store(cut && edit, w, cx));
            }
            Marked::Files => self.files_to_clipboard(cut, cx),
        }
    }

    /// Файли панелі — у буфер обміну (I-4.21): позначені, без позначених —
    /// файл під курсором, як F5.
    fn files_to_clipboard(&mut self, cut: bool, cx: &mut Context<Self>) {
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

    /// Виділення термінала — у буфер обміну (SH-10.7), одне для Run і Shell:
    /// текст береться з документа — рядки полотна й буфера прокрутки, решта
    /// — з Opsbox. Логічний рядок — без `\n` усередині, пробіли в кінці —
    /// геть.
    pub(crate) fn copy_terminal_selection(&mut self, screen: ShellScreen, cx: &mut Context<Self>) {
        let shell = &self.session.shell;
        type Lines = futures::future::LocalBoxFuture<'static, mc_vfs::VfsResult<mc_session::run::DocLines>>;
        let (selection, canvas, scroll, lines): (_, _, _, Box<dyn FnOnce(u64, u32) -> Lines>) = match screen {
            ShellScreen::Run(id) => {
                let Some(run) = shell.runs.get(id) else { return };
                let handle = run.handle().clone();
                (run.selection(), run.canvas(), run.scroll(), Box::new(move |from, count| Box::pin(handle.lines(from, count))))
            }
            ShellScreen::Shell(id) => {
                let Some(term) = shell.shells.get(id) else { return };
                let handle = term.handle().clone();
                (term.selection(), term.canvas(), term.scroll(), Box::new(move |from, count| Box::pin(handle.lines(from, count))))
            }
            ShellScreen::Runs => return,
        };
        let Some((a, b)) = selection else { return };
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        // Полотно, буфер і рядки Opsbox — в одних номерах документа: знімок
        // скінченого Run Opsbox переводить у рядки файла виводу (DR-431).
        let mut known = canvas.line_texts();
        if let Some(scroll) = scroll {
            for (index, line) in scroll.lines.iter().enumerate() {
                known.entry(scroll.start + index).or_insert_with(|| mc_text::sgr::strip(line));
            }
        }
        let missing = (start.line..=end.line).any(|line| !known.contains_key(&line));
        let asked = missing.then(|| lines(start.line as u64, (end.line - start.line + 1) as u32));
        cx.spawn(async move |_, cx| {
            // Рядки, що випали з емулятора, не копіюються (TM-3.6).
            let mut first = 0;
            if let Some(asked) = asked {
                let found = asked.await.unwrap_or_else(|err| {
                    log::warn!("рядки термінала для копіювання: {err}");
                    Default::default()
                });
                first = found.first as usize;
                for (index, line) in found.lines.iter().enumerate() {
                    known.entry(found.at as usize + index).or_insert_with(|| mc_text::sgr::strip(line));
                }
            }
            let mut out = Vec::new();
            for line in start.line.max(first)..=end.line {
                let text = known.get(&line).cloned().unwrap_or_default();
                let chars: Vec<char> = text.chars().collect();
                let from = if line == start.line { start.ch.min(chars.len()) } else { 0 };
                let to = if line == end.line { (end.ch + 1).min(chars.len()) } else { chars.len() };
                let piece: String = chars[from..to.max(from)].iter().collect();
                out.push(piece.trim_end().to_string());
            }
            let text = out.join("\n");
            if !text.is_empty() {
                cx.update(|cx| mc_clipboard::write_text(text, cx));
            }
        })
        .detach();
    }

    /// Куди йде вставка (MK-2.3): шар вводу, а не своя перевірка екранів
    /// (OP-6.6).
    pub(crate) fn paste_target(&mut self) -> PasteTarget {
        let layer = self.input_layer();
        match layer.top() {
            crate::input::InputLayer::Menu => PasteTarget::Nothing,
            crate::input::InputLayer::Modal if self.input_field().is_some() => PasteTarget::Field,
            crate::input::InputLayer::Modal => PasteTarget::Nothing,
            crate::input::InputLayer::Run(id) => PasteTarget::Terminal(ShellScreen::Run(id)),
            crate::input::InputLayer::Shell(id) => PasteTarget::Terminal(ShellScreen::Shell(id)),
            // Питання програми на місці Prompt — вставка у відповідь, а не в
            // Prompt, звідки Enter виконав би пароль як команду
            // (codeReview261009 #4).
            _ if layer.question() => PasteTarget::Field,
            _ if layer.screen() == Some(crate::input::InputLayer::Panels) => PasteTarget::Panels,
            _ if layer.prompt() => PasteTarget::Field,
            _ if layer.screen() == Some(crate::input::InputLayer::Editor) => PasteTarget::Editor,
            _ => PasteTarget::Nothing,
        }
    }

    /// Sht-Ins, Ctl-v (`Paste` за назвою MC): вставка в ціль (MK-2.3). На
    /// панелях файли з іншої програми — у каталог панелі звичайною операцією
    /// F5 чи F6 (вирізані — переміщенням), з її запитаннями й прогресом, але
    /// без запиту цілі; текст і файли, скопійовані в ZMC, — у Prompt: між
    /// панелями копіюють F5 і F6 (DR-540).
    pub(crate) fn clipboard_paste(&mut self, _: &ClipboardPaste, window: &mut Window, cx: &mut Context<Self>) {
        match self.paste_target() {
            PasteTarget::Nothing => {
                cx.propagate();
                return;
            }
            // Файли копіюються лише на самі панелі. У діалозі, у Main log і у
            // відповідь на питання програми — лише текст: файли з буфера —
            // їхніми шляхами (PS-5.2, codeReview261011 R-01). Лапки — лише
            // коли текст іде в рядок команди shell.
            PasteTarget::Field => {
                let layer = self.input_layer();
                let shell = layer.prompt() && !layer.question();
                self.paste_clipboard_text(shell, cx);
                return;
            }
            PasteTarget::Terminal(_) => {
                if let Some(text) = clipboard::read_text(cx) {
                    self.paste_text(&text, cx);
                }
                return;
            }
            PasteTarget::Editor => {
                let after = self.conf.config().editor.cursor_after_inserted_block;
                self.with_editor(window, cx, |e, w, cx| e.paste(after, w, cx));
                return;
            }
            PasteTarget::Panels => {}
        }
        let own = clipboard::read_extra(crate::camp::PLACES_MIME, cx).is_some();
        let Some(clipboard::Files { uris, cut }) = (if own { None } else { clipboard::read_files(cx) }) else {
            self.paste_clipboard_text(true, cx);
            return;
        };
        let places = self.camp.places_of_uris(&uris);
        if !self.fs_allowed(crate::fsop::FsCommand::Write, None, cx) {
            return;
        }
        let sources: Vec<crate::operations::Target> = match places {
            Ok(paths) => paths.into_iter().map(|path| crate::operations::Target { path, is_dir: false }).collect(),
            Err(message) => {
                self.modals.message("Paste", message);
                cx.notify();
                return;
            }
        };
        let mode = if cut { mc_fileops::Mode::Move } else { mc_fileops::Mode::Copy };
        let target = self.list(self.active).cwd.clone();
        // Маски тут не людини, а типові (`*`): шаблони shell — завжди, бо `*`
        // як регулярний вираз не розбирається, і вставка тихо не копіювала б
        // нічого (R-282).
        let options = mc_fileops::Options { shell_patterns: true, ..self.copy_options() };
        let origin = self.fs_origin(&sources, false);
        // Вирізане вставляється один раз, як у Dolphin: далі буфер порожній.
        if cut {
            clipboard::write_text(String::new(), cx);
        }
        // Чи джерело — каталог, буфер обміну не каже, а від цього залежить
        // вікно прогресу (рядки Total, як на F5): одне джерело — `stat`.
        let [single] = sources.as_slice() else {
            // Не стартувала — `zmc-cmd`, що її почав, чує причину (AO-3.3).
            if let Err(text) = self.start_copy(mode, sources, target, mc_fileops::Masks::default(), options, false, origin, cx)
                && let Some(part) = self.command_part()
            {
                part.fail(text);
            }
            return;
        };
        let probe = single.path.clone();
        // Виклик `zmc-cmd` чекає кінця операції, що стартує вже після
        // відповіді Opsbox (R-141).
        let part = self.command_part();
        self.call_result(self.link_target(), crate::call::Call::action(),
            move |host| async move { host.files().metadata(&probe, false).await.map(|meta| meta.is_dir()) },
            move |this, is_dir, cx| {
                let is_dir = is_dir.or(|_| crate::call::Handled::Quiet("джерело, що не читається, назве сама копія")).unwrap_or(false);
                let sources = sources.into_iter().map(|source| crate::operations::Target { is_dir, ..source }).collect();
                this.within_command(part, |this| this.start_copy(mode, sources, target, mc_fileops::Masks::default(), options, false, origin, cx));
            },
            cx,
        );
    }

    /// Файли з буфера обміну — місця цього табору (EN-6.4): свій запис того
    /// самого табору — точні місця як є, решта — за правилами табору. `None` —
    /// у буфері не файли.
    fn clipboard_files(&self, cx: &mut App) -> Option<Result<Vec<mc_vfs::VfsPath>, String>> {
        let own = clipboard::read_extra(crate::camp::PLACES_MIME, cx);
        if let Some(exact) = own.as_ref().and_then(|text| self.camp.exact_places(text.as_bytes())) {
            return Some(Ok(exact));
        }
        match self.camp.places_of_uris(&clipboard::read_files(cx)?.uris) {
            // Скопійоване у вікні іншого табору тут не відкрити, але просили
            // лише текст шляху.
            Err(_) if own.is_some() => None,
            places => Some(places),
        }
    }

    /// Вставка з буфера обміну текстом (Prompt, відповідь на питання, поле
    /// діалогу): файли — шляхами цього табору через пропуск, як Ctl-Sht-Enter
    /// MC кладе імена в рядок команди. `shell` — текст іде в рядок команди:
    /// шлях зі знаками shell — у лапках; в інше поле — як є, по шляху на рядок.
    pub(crate) fn paste_clipboard_text(&mut self, shell: bool, cx: &mut Context<Self>) {
        let text = match self.clipboard_files(cx) {
            Some(Ok(paths)) => {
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
            Some(Err(message)) => {
                self.modals.message("Paste", message);
                cx.notify();
                return;
            }
            None => match clipboard::read_text(cx) {
                Some(text) => text,
                None => return,
            },
        };
        self.paste_text(&text, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MK-1.2: одне правило вибору — найсвіжіше; над меню й діалогом —
    /// нічого під ними.
    #[test]
    fn позначене_одним_правилом() {
        let term = Some(ShellScreen::Shell(1));
        let all = MarkSigns { field: true, window: true, terminal: term, markdown: true, block: Some(true), files: true, ..Default::default() };
        assert_eq!(Marked::pick(all), Marked::Field);
        assert_eq!(Marked::pick(MarkSigns { field: false, ..all }), Marked::Window);
        assert_eq!(Marked::pick(MarkSigns { field: false, window: false, ..all }), Marked::Terminal(ShellScreen::Shell(1)));
        assert_eq!(Marked::pick(MarkSigns { files: true, ..Default::default() }), Marked::Files);
        assert_eq!(Marked::pick(MarkSigns { block: Some(false), files: false, ..Default::default() }), Marked::Block { edit: false });
        assert_eq!(Marked::pick(MarkSigns::default()), Marked::Nothing);
        // Діалог: поле чи ClipSel, файлів і термінала під ним — ні.
        assert_eq!(Marked::pick(MarkSigns { modal: true, field: false, window: false, ..all }), Marked::Nothing);
        assert_eq!(Marked::pick(MarkSigns { modal: true, ..all }), Marked::Field);
        // Меню: поля в ньому нема, лише ClipSel.
        assert_eq!(Marked::pick(MarkSigns { menu: true, ..all }), Marked::Window);
        assert_eq!(Marked::pick(MarkSigns { menu: true, window: false, ..all }), Marked::Nothing);
    }
}
