//! F4 у два етапи (SPEC instant-open розділ 7): перший етап — вікно файла в
//! редакторі лише для читання з переносником редактора; другий — паралельно,
//! репліка документа поза екраном. Готова репліка стає на місце першого етапу
//! на першій дії людини, одним кадром із наслідком цієї дії (PRD FO-6).
//! Дія над буфером до готовності відкриває чергу правок: вона й усі наступні
//! клавіші виконуються в репліці по порядку (FO-7.2).

use mc_session::ViewFile;
use mc_vfs::VfsPath;

use super::*;
use crate::doclink::LoadedDoc;

/// Номер відкриття у два етапи: готова репліка стає на екран свого
/// першого етапу, а не на інший екран того самого файла (перше F4 закрили,
/// друге вже відкрите).
static STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Новий номер відкриття у два етапи.
pub(super) fn next_stage() -> u64 {
    STAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Перший етап F4 на екрані.
#[derive(Default)]
pub(crate) struct EditStage {
    /// Номер відкриття (`next_stage`).
    token: u64,
    /// Закладки з `filepos` (рядки файла): репліці — з підміною, як
    /// `place_editor` звичайному редакторові.
    bookmarks: Vec<u32>,
    /// Черга правок (FO-7.2).
    queue: Vec<gpui::Keystroke>,
    /// Репліка готова: редактор поза екраном і документ.
    ready: Option<(Box<mc_editor::McEditor>, crate::doclink::DocParts)>,
    /// Черга чекає репліки — очікування на обліку вікна: понад секунду воно
    /// видне блоком O-1.4 (FO-7.2).
    waiting: Option<crate::waits::WaitGuard>,
    /// «Yes» на закриття з чергою: заглушка очікування до підміни, далі
    /// черга, запис і закриття (FO-7.2).
    closing: Option<crate::modals::Ticket>,
    /// Питання про закриття з чергою відкрите: підміна чекає відповіді.
    asking: bool,
}

impl EditStage {
    pub(crate) fn queued(&self) -> bool {
        !self.queue.is_empty()
    }
}

/// Що зробити з клавішею на екрані з першим етапом.
pub(crate) enum StageKey {
    /// Діє як звичайно.
    Pass,
    /// Стала в чергу правок.
    Queued,
    /// Репліка стала на місце першого етапу: клавішу — їй, наступним кадром.
    Swapped,
}

/// Дії, які перший етап виконує сам, поки черги правок нема (FO-7.2), —
/// імена команд keymap редактора: рух каретки, виділення, прокрутка, пошук і
/// перехід на рядок. З чергою вони стають у неї: їхній порядок із правками
/// важить. Решта, крім `STAGE_ALWAYS`, — дія над буфером і файлом: вона
/// відкриває чергу. Клавіші — з поточних прив'язок (`stage_action`), тож
/// переприв'язка таблиці не ламає.
pub(crate) const STAGE_ACTIONS: &[&str] = &[
    // Рух каретки й прокрутка.
    "Up", "Down", "Left", "Right", "WordLeft", "WordRight", "PageUp", "PageDown", "TopOnScreen", "BottomOnScreen", "Home",
    "End", "Top", "Bottom", "ScrollUp", "ScrollDown", "MatchBracket", "BlockOpenBracket", "BlockCloseBracket",
    "BookmarkNext", "BookmarkPrev",
    // Виділення.
    "Mark", "MarkColumn", "MarkPageUp", "MarkPageDown", "MarkLeft", "MarkRight", "MarkToWordBegin", "MarkToWordEnd",
    "MarkUp", "MarkDown", "MarkToHome", "MarkToEnd", "MarkToFileBegin", "MarkToFileEnd", "MarkToPageBegin",
    "MarkToPageEnd", "MarkScrollUp", "MarkScrollDown", "MarkColumnLeft", "MarkColumnRight", "MarkColumnUp",
    "MarkColumnDown", "MarkColumnPageUp", "MarkColumnPageDown",
    // Пошук і перехід на рядок.
    "Search", "SearchContinue", "Goto",
];

/// Дії екрана й вікна і налаштування вигляду (FO-7.2, FO-9.5): у чергу не
/// стають і виконуються одразу, і тоді, коли черга вже є, — з першого етапу
/// завжди можна піти. Esc і F10 (`ScreenClose`) із чергою — питання.
pub(crate) const STAGE_ALWAYS: &[&str] = &[
    "View", "ShowPanels", "Shell", "ScreenPrev", "ScreenNext", "ScreenList", "ShowMenu", "FilePrev", "FileNext",
    "FreshPrompt", "ScreenClose", "WrapMode", "ShowNumbers", "SyntaxOnOff", "Refresh",
];

impl ViewStage {
    /// Рядок репліки, з якого почався текст вигляду з репліки (FO-8.2):
    /// рядок стану рахує номери файла від нього.
    pub(crate) fn replica_row(&self) -> Option<u32> {
        self.from_row
    }
}

impl McShell {
    /// Клавіша `key` прив'язана в контексті редактора до однієї з дій `names`.
    fn stage_action(&self, names: &[&str], key: &gpui::Keystroke, window: &Window) -> bool {
        let Some(resolve) = self.screen_resolver else { return false };
        names.iter().filter_map(|name| resolve("editor", name)).any(|action| {
            window
                .bindings_for_action(action.as_ref())
                .iter()
                .any(|binding| matches!(binding.keystrokes(), [only] if key.should_match(only)))
        })
    }
}

impl McShell {
    /// F4 файла без буфера в таборі (FO-7.1): пункт, вікно для першого етапу
    /// й документ — одним конвеєром.
    pub(super) fn open_edit_staged(&mut self, request: OpenRequest, host: mc_session::Session, window: &mut Window, cx: &mut Context<Self>) {
        let limit = if request.confirmed { 0 } else { self.edit_threshold() };
        let (first, second) = host.add_view_and_open(&request.path, &self.fallback_codepage(), limit);
        let replica = Self::load_opened_as(&request.path, second, true, cx);
        cx.spawn_in(window, async move |this, cx| {
            let first = first.await;
            this.update_in(cx, |this, window, cx| {
                let mut request = request;
                // Запит, кинутий будь-де тут, кидає й набір наперед (FO-6.3).
                match first {
                    Ok((added, viewed)) => {
                        if !this.take_added(&mut request, added) {
                            return;
                        }
                        match viewed {
                            Ok((file, viewed)) => this.edit_stage_one(request, file, viewed, replica, window, cx),
                            Err(err) => {
                                this.modals.message("Edit", err.to_string());
                            }
                        }
                    }
                    Err(err) => {
                        this.modals.message("Edit", err.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Перший етап: питання про розмір, позиція, вікно в редакторі (FO-7.1).
    #[allow(clippy::too_many_arguments)]
    fn edit_stage_one(&mut self, request: OpenRequest, file: ViewFile, viewed: mc_session::document::Viewed, replica: gpui::Task<anyhow::Result<LoadedDoc>>, window: &mut Window, cx: &mut Context<Self>) {
        let probe = viewed.probe;
        // Поріг (розділ 10) — до будь-якого показу; кинута репліка кидає й
        // відкриття.
        if !request.confirmed && probe.size > self.edit_threshold() {
            drop(replica);
            self.ask_too_large(request, cx);
            return;
        }
        // У шматку весь файл — малий, порожній, без розміру, новий чи без
        // імені (`missing`): першому етапу нема чого прискорювати, редактор —
        // одразу реплікою. Набір наперед їде з запитом до редактора на
        // екрані (FO-6.1).
        if probe.complete() {
            self.editor_loading(request, replica, true, window, cx);
            return;
        }
        let mc_vfs::DocPlace::Path(path) = request.path.clone() else { return };
        // Позиція: рядком — `lineOffset` до першого вікна; зміщенням — як є.
        enum Where {
            Line(u64),
            Offset(u64),
        }
        let at = match &request.at {
            Some(At::Caret(pos)) => Where::Line(u64::from(pos.line())),
            Some(At::Top(Top::Line(line))) => Where::Line(u64::from(*line) + 1),
            Some(At::Top(Top::Offset(offset))) => Where::Offset(*offset as u64),
            None => match &viewed.pos {
                Some(pos) if pos.offset > 0 => Where::Offset(pos.offset),
                Some(pos) if pos.line > 1 => Where::Line(pos.line as u64),
                _ => Where::Offset(0),
            },
        };
        let bookmarks = match (&request.at, &viewed.pos) {
            (None, Some(pos)) => pos.bookmarks.clone(),
            _ => Vec::new(),
        };
        // Каретка `filepos` (`edit_load_position`): верх — зі зміщення, а
        // каретка — зі свого рядка й знакомісця, як `place_editor`. Рядок у
        // зміщення переводить `lineOffset`, конвеєром із вікном: `base` вікна
        // ще невідомий.
        let caret = match (&request.at, &viewed.pos) {
            (None, Some(pos)) if pos.line >= 1 && (pos.line > 1 || pos.column > 0 || pos.offset > 0) => Some((file.line_offset(pos.line as u64), pos.column)),
            _ => None,
        };
        if let Some((asked, column)) = caret {
            let top = match at {
                Where::Offset(offset) => Some(offset),
                Where::Line(_) => None,
            };
            let top_asked = match at {
                Where::Line(line) => Some(file.line_offset(line)),
                Where::Offset(_) => None,
            };
            cx.spawn_in(window, async move |this, cx| {
                let caret = asked.await.ok().map(|offset| (offset, column));
                let top = match (top, top_asked) {
                    (Some(top), _) => top,
                    (None, Some(asked)) => asked.await.unwrap_or(0),
                    (None, None) => 0,
                };
                this.update_in(cx, |this, window, cx| this.edit_stage_window(request, path, file, probe, top, caret, bookmarks, replica, window, cx)).ok();
            })
            .detach();
            return;
        }
        let line = match at {
            Where::Offset(offset) => return self.edit_stage_window(request, path, file, probe, offset, None, bookmarks, replica, window, cx),
            Where::Line(line) => Some(line),
        };
        let Some(line) = line else {
            return self.edit_stage_window(request, path, file, probe, 0, None, bookmarks, replica, window, cx);
        };
        let asked = file.line_offset(line);
        cx.spawn_in(window, async move |this, cx| {
            let offset = asked.await.unwrap_or(0);
            this.update_in(cx, |this, window, cx| this.edit_stage_window(request, path, file, probe, offset, None, bookmarks, replica, window, cx)).ok();
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn edit_stage_window(&mut self, request: OpenRequest, path: VfsPath, file: ViewFile, probe: mc_session::Probe, pos: u64, caret: Option<(u64, i64)>, bookmarks: Vec<u32>, replica: gpui::Task<anyhow::Result<LoadedDoc>>, window: &mut Window, cx: &mut Context<Self>) {
        let OpenRequest { path: place, then, claim, reply, screen, typeahead, .. } = request;
        let token = next_stage();
        let place_fn: view::Place = Box::new(move |this, view, _, window, cx| {
            let FileView::Source(state) = view else { return None };
            if !typeahead.is_none_or(|hold| hold.place(window)) {
                return None;
            }
            let screen = screen.filter(|id| this.screen_open(*id));
            let id = this.attach_stage_editor(screen, &place, *state, token, window, cx);
            if let Some(stage) = this.file_by_id_mut(id).and_then(|file| file.stage.as_deref_mut()) {
                stage.bookmarks = bookmarks;
            }
            if let Some(key) = claim.and_then(EntryClaim::take) {
                this.bind_entry(id, key, cx);
            }
            this.opened(id, then, reply, window, cx);
            Some(id)
        });
        self.open_window(path, file, probe, pos, Some(caret), place_fn, window, cx);
        self.edit_stage_two(replica, token, window, cx);
    }

    /// Редактор першого етапу — на екран у режимі редагування, з етапом.
    pub(super) fn attach_stage_editor(&mut self, screen: Option<u64>, path: &mc_vfs::DocPlace, editor: mc_editor::McEditor, token: u64, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        cx.observe(&editor.editor, |this, _, cx| this.window_tick(cx)).detach();
        let id = self.attach_editor(screen, path, editor, window, cx);
        if let Some(file) = self.file_by_id_mut(id) {
            file.stage = Some(Box::new(EditStage { token, ..Default::default() }));
        }
        id
    }

    /// Другий етап: репліка поза екраном (FO-7.4). Готова — чекає дії людини,
    /// а з чергою правок стає на місце одразу.
    pub(super) fn edit_stage_two(&mut self, replica: gpui::Task<anyhow::Result<LoadedDoc>>, token: u64, window: &mut Window, cx: &mut Context<Self>) {
        // Екран першого етапу ще не став: шукається за номером відкриття.
        cx.spawn_in(window, async move |this, cx| {
            let loaded = replica.await;
            let built = this.update_in(cx, |this, window, cx| {
                let LoadedDoc { loaded, mirror, opened, events } = match loaded {
                    Ok(loaded) => loaded,
                    Err(err) => {
                        this.modals.message("Edit", format!("{err}"));
                        return None;
                    }
                };
                let mut editor = mc_editor::McEditor::open_loaded(loaded, window, cx);
                this.setup_editor(&mut editor, window, cx);
                cx.observe(&editor.editor, |this, _, cx| this.editor_observed(cx)).detach();
                let wait = editor.wrap_done(cx);
                Some(((Box::new(editor), crate::doclink::DocParts { mirror, opened, events }), wait))
            });
            let Ok(Some((built, wait))) = built else { return };
            // Перенос готовий — поза екраном (розділ 9).
            wait.await;
            this.update_in(cx, |this, window, cx| this.stage_ready(built, token, window, cx)).ok();
        })
        .detach();
    }

    /// Репліка готова. Екрана її етапу вже нема (закрили до готовності) —
    /// вона кидається, і документ закривається разом із нею.
    fn stage_ready(&mut self, built: (Box<mc_editor::McEditor>, crate::doclink::DocParts), token: u64, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.screens_with_stage().into_iter().find(|id| self.file_by_id(*id).and_then(|file| file.stage.as_deref()).is_some_and(|stage| stage.token == token));
        let Some(id) = id else { return };
        let Some(stage) = self.file_by_id_mut(id).and_then(|file| file.stage.as_deref_mut()) else { return };
        stage.ready = Some(built);
        // Черга правок — підміна одразу (FO-7.3), щойно відомий `base`.
        self.stage_settle(id, window, cx);
    }

    fn screens_with_stage(&self) -> Vec<u64> {
        self.screens_with_ids().filter_map(|(id, screen)| matches!(screen, Screen::File(file) if file.stage.is_some()).then_some(id)).collect()
    }

    /// Клавіша на активному екрані з першим етапом (FO-7.2, FO-7.3).
    pub(crate) fn stage_keystroke(&mut self, key: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) -> StageKey {
        // Поверх екрана діалог — клавіші його, а не редактора (питання про
        // закриття, заглушка очікування).
        if self.modals.top_ticket().is_some() {
            return StageKey::Pass;
        }
        let id = self.active_screen();
        let Some(file) = self.file_by_id_mut(id) else { return StageKey::Pass };
        if file.mode() != crate::views::FileMode::Edit {
            return StageKey::Pass;
        }
        let Some(stage) = file.stage.as_deref_mut() else { return StageKey::Pass };
        let base_known = file.window.as_deref().is_none_or(|win| win.base.is_some());
        // Готова репліка — текст, перенос і `base`; повного розбору не
        // чекають: кольори дає шматок (FO-7.3, FO-7.5).
        if stage.ready.is_some() && base_known && !stage.queued() {
            self.stage_swap(id, window, cx);
            return StageKey::Swapped;
        }
        // Esc і F10 з чергою — питання про незбережене, як у редакторі.
        let bare = !key.modifiers.control && !key.modifiers.alt && !key.modifiers.shift && !key.modifiers.platform;
        if stage.queued() && bare && matches!(key.key.as_str(), "escape" | "f10") {
            self.ask_stage_close(id, cx);
            return StageKey::Queued;
        }
        let queued = stage.queued();
        if self.stage_action(STAGE_ALWAYS, key, window) {
            return StageKey::Pass;
        }
        if queued || !self.stage_action(STAGE_ACTIONS, key, window) {
            let Some(stage) = self.file_by_id_mut(id).and_then(|file| file.stage.as_deref_mut()) else { return StageKey::Pass };
            let first = !stage.queued();
            stage.queue.push(key.clone());
            if first {
                let waiting = self.wait_notice("Opening file", cx);
                if let Some(stage) = self.file_by_id_mut(id).and_then(|file| file.stage.as_deref_mut()) {
                    stage.waiting = Some(waiting);
                }
            }
            return StageKey::Queued;
        }
        StageKey::Pass
    }

    /// «Save before close?» першого етапу з чергою правок (FO-7.2).
    fn ask_stage_close(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id_mut(id) else { return };
        if let Some(stage) = file.stage.as_deref_mut() {
            stage.asking = true;
        }
        let prompt = format!("File {} was modified.\nSave before close?", file.path().title());
        self.modals.show(
            crate::query::QueryDialog::new("Close file", prompt, &crate::modal::QUERY_YES_NO_CANCEL, 2, false, move |this, answer, window, cx| {
                this.answer_stage_close(id, answer.unwrap_or(2), window, cx)
            })
            .boxed(),
        );
        cx.notify();
    }

    /// «Yes» — чекати репліку із заглушкою, виконати чергу, записати й
    /// закрити; «No» — кинути чергу й закрити; «Cancel» — лишитися.
    fn answer_stage_close(&mut self, id: u64, answer: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(stage) = self.file_by_id_mut(id).and_then(|file| file.stage.as_deref_mut()) {
            stage.asking = false;
        }
        match answer {
            0 => {
                let notice = self.wait_notice("Opening file", cx);
                let ticket = self.modals.wait(Some(notice), None);
                let Some(stage) = self.file_by_id_mut(id).and_then(|file| file.stage.as_deref_mut()) else {
                    self.dismiss(ticket, cx);
                    return;
                };
                stage.closing = Some(ticket);
                // Репліка могла дійти, поки людина відповідала.
                self.stage_settle(id, window, cx);
            }
            1 => {
                if let Some(file) = self.file_by_id_mut(id) {
                    file.stage = None;
                }
                self.answer_close_file(id, 1, window, cx);
            }
            // Лишитися: репліка, що дійшла під час питання, стає на місце.
            _ => self.stage_settle(id, window, cx),
        }
        cx.notify();
    }

    /// Готова репліка з чергою (чи з «Yes» на закриття) стає на місце, щойно
    /// відомий `base`: він міг прийти після репліки.
    pub(crate) fn stage_settle(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(id) else { return };
        let Some(stage) = file.stage.as_deref() else { return };
        let base_known = file.window.as_deref().is_none_or(|win| win.base.is_some());
        if stage.ready.is_some() && base_known && !stage.asking && (stage.queued() || stage.closing.is_some()) {
            self.stage_swap(id, window, cx);
        }
    }

    /// Репліка — на місце першого етапу (FO-7.3, FO-7.4): той самий перший
    /// показаний рядок екрана й каретка, переведені через `base`; черга
    /// правок — у репліці.
    pub(crate) fn stage_swap(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id_mut(id) else { return };
        let Some(win) = file.window.as_deref() else { return };
        let Some(base) = win.base else { return };
        let cut_chars = win.cut.map_or(0, |(chars, _)| chars);
        let Some(stage) = file.stage.take() else { return };
        let EditStage { token, bookmarks, queue, ready, waiting, closing, asking } = *stage;
        let Some((replica, parts)) = ready else {
            file.stage = Some(Box::new(EditStage { token, bookmarks, queue, ready: None, waiting, closing, asking }));
            return;
        };
        drop(waiting);
        if let Some(ticket) = closing {
            self.dismiss(ticket, cx);
        }
        let Some(file) = self.file_by_id_mut(id) else { return };
        let Some(old) = file.editor.take() else { return };
        // Позиції першого етапу — у рядках і знаках буфера вікна.
        let caret = old.caret_pos(cx);
        let ((top_row, top_col), _) = old.visible_points(cx);
        let top_line = old.line_text(top_row, cx);
        let top_char = top_line.char_indices().take_while(|(i, _)| *i < top_col as usize).count();
        let to_replica = |row: u32, column: usize| {
            let shift = if row == 0 { cut_chars as usize } else { 0 };
            mc_textfile::column::TextPos { row: (base + u64::from(row)) as u32, column: mc_textfile::column::CharCol::new(column + shift) }
        };
        let caret = to_replica(caret.row, caret.column.get());
        let top = to_replica(top_row, top_char);
        file.window = None;
        file.editor = Some(replica);
        let crate::doclink::DocParts { mirror, opened, events } = parts;
        self.link_document(id, mirror, opened, events, cx);
        if let Some(editor) = self.file_by_id_mut(id).and_then(|file| file.editor.as_deref_mut()) {
            editor.goto_pos(caret, window, cx);
            editor.show_point_at_top(top, window, cx);
            editor.restore_bookmarks(&bookmarks, cx);
        }
        drop(old);
        self.focus_active(window, cx);
        self.editor_observed(cx);
        if !queue.is_empty() || closing.is_some() {
            let this = cx.entity().downgrade();
            window.on_next_frame(move |window, cx| {
                for key in queue {
                    window.dispatch_keystroke(key, cx);
                }
                // «Yes» на закриття з чергою: черга вже в репліці — запис і
                // закриття, як «Yes» редактора.
                if closing.is_some() {
                    this.update(cx, |this, cx| this.answer_close_file(id, 0, window, cx)).ok();
                }
            });
        }
        cx.notify();
    }

    /// Перше F3 після F4 на великому буфері (FO-8.2): вікно з тексту репліки
    /// навколо верхнього рядка, без читання; двійник готується поза екраном
    /// і стає на місце вікна на дію людини (`view_stage_keystroke`).
    /// Показ файла, що має буфер у таборі (FO-8.3): перший кадр — вигляд
    /// вікна над знімком буфера; паралельно — репліка документа, вигляд над
    /// нею готується поза екраном і стає на місце вікна на дію людини.
    pub(super) fn view_replica(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(id) else { return };
        if file.window.is_none() || file.mode() != FileMode::View {
            return;
        }
        let Some(path) = file.named().cloned() else { return };
        let key = file.entry_key();
        let load = self.load_document_unparsed(&mc_vfs::DocPlace::Path(path), key, &self.fallback_codepage(), 0, cx);
        // `base` — для переведення позиції у рядок репліки.
        self.window_base(id, cx);
        let wrap = self.conf.config().editor.wrap;
        let (width, rows) = (window.viewport_size().width, self.editor_rows(window));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(LoadedDoc { loaded, mirror, opened, events }) = load.await else { return };
            let Ok((state, wait)) = this.update_in(cx, |this, window, cx| {
                let mut state = mc_editor::McEditor::open_loaded(loaded, window, cx);
                this.make_source(&mut state, wrap, cx);
                state.prepare(width, rows, window, cx);
                let wait = state.wrap_done(cx);
                (state, wait)
            }) else {
                return;
            };
            wait.await;
            this.update(cx, |this, _| {
                if let Some(file) = this.file_by_id_mut(id)
                    && file.window.is_some()
                    && file.view_stage.is_none()
                {
                    file.view_stage = Some(ViewStage { twin: Some(Box::new(state)), from_row: None, parts: Some(crate::doclink::DocParts { mirror, opened, events }) });
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn view_from_replica(&mut self, top: u32, wrap: bool, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_screen();
        let (width, rows) = (window.viewport_size().width, self.editor_rows(window));
        let Some(file) = self.file() else { return };
        let Some(editor) = file.editor.as_deref() else { return };
        let path = editor.path.clone();
        // Шматок тексту від рядка, що на 64 КіБ вище верху, до рядка за
        // 256 КіБ нижче (FO-2.4), — цілими рядками.
        let from_row = {
            let at = editor.line_offset(top, cx).saturating_sub(64 << 10);
            editor.line_of_offset(at, cx)
        };
        let to_row = {
            let at = editor.line_offset(top, cx) + (256 << 10);
            editor.line_of_offset(at, cx) + 1
        };
        let start = editor.line_offset(from_row, cx);
        let end = editor.line_offset(to_row, cx);
        let text = editor.text_range(start..end, cx);
        let first_line = editor.line_text(0, cx);
        let Some(twin) = editor.twin(true, window, cx) else { return };
        let mut twin = Box::new(twin);
        self.make_source(&mut twin, wrap, cx);
        twin.prepare(width, rows, window, cx);
        let load = mc_editor::McEditor::load_window(&path, text, first_line, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(loaded) = load.await else { return };
            // Вигляд — на екран лише перенесеним (FO-9.2): доти лишається
            // редактор.
            let Ok((state, wait)) = this.update_in(cx, |this, window, cx| {
                let mut state = mc_editor::McEditor::open_loaded(loaded, window, cx);
                this.make_source(&mut state, wrap, cx);
                state.prepare(width, rows, window, cx);
                let wait = state.wrap_done(cx);
                (state, wait)
            }) else {
                return;
            };
            wait.await;
            let placed = this.update_in(cx, |this, window, cx| {
                state.show_line_at_top(top - from_row, window, cx);
                let Some(file) = this.file_by_id_mut(id) else { return false };
                if file.mode() != FileMode::Edit {
                    return false;
                }
                file.view = Some(FileView::Source(Box::new(state)));
                file.mode = FileMode::View;
                file.view_stage = Some(ViewStage { twin: None, from_row: Some(from_row), parts: None });
                this.note_entry_how(id, mc_session::document::EntryHow::View, cx);
                this.focus_active(window, cx);
                this.editor_observed(cx);
                true
            });
            if !matches!(placed, Ok(true)) {
                return;
            }
            // Двійник переносить увесь файл поза екраном (розділ 9).
            let Ok(wait) = this.update(cx, |_, cx| twin.wrap_done(cx)) else { return };
            wait.await;
            this.update(cx, |this, _| {
                if let Some(stage) = this.file_by_id_mut(id).and_then(|file| file.view_stage.as_mut()) {
                    stage.twin = Some(twin);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Клавіша на вигляді з тексту репліки: готовий двійник стає на його
    /// місце з того самого першого рядка екрана, одним кадром із наслідком
    /// клавіші (FO-8.2, FO-6).
    pub(crate) fn view_stage_keystroke(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let id = self.active_screen();
        let Some(file) = self.file_by_id_mut(id) else { return false };
        if file.mode() != FileMode::View || file.view_stage.as_ref().is_none_or(|stage| stage.twin.is_none()) {
            return false;
        }
        // Вигляд над вікном файла — лише з відомим `base` (FO-7.3).
        let (from_row, shift) = match file.view_stage.as_ref().and_then(|stage| stage.from_row) {
            Some(from_row) => (from_row, 0),
            None => match file.window.as_deref() {
                Some(win) => match win.base {
                    Some(base) => (base as u32, win.cut.map_or(0, |(chars, _)| chars as usize)),
                    None => return false,
                },
                None => (0, 0),
            },
        };
        let Some(ViewStage { twin: Some(twin), parts, .. }) = file.view_stage.take() else { return false };
        let Some(FileView::Source(local)) = file.view.as_ref() else { return false };
        let ((row, col), _) = local.visible_points(cx);
        let line = local.line_text(row, cx);
        let chars = line.char_indices().take_while(|(i, _)| *i < col as usize).count();
        let column = mc_textfile::column::CharCol::new(chars + if row == 0 { shift } else { 0 });
        let top = mc_textfile::column::TextPos { row: row + from_row, column };
        file.view = Some(FileView::Source(twin));
        // Вікно файла більше не потрібне: вигляд — над реплікою.
        file.window = None;
        if let Some(FileView::Source(twin)) = file.view.as_ref() {
            twin.show_point_at_top(top, window, cx);
            let offset = twin.line_offset(top.row, cx);
            if let Some(FileView::Source(twin)) = self.file_by_id_mut(id).and_then(|file| file.view.as_mut()) {
                twin.view_search_start = offset;
            }
        }
        if let Some(crate::doclink::DocParts { mirror, opened, events }) = parts {
            self.link_document(id, mirror, opened, events, cx);
        }
        self.focus_active(window, cx);
        self.editor_observed(cx);
        true
    }
}

/// Вигляд F3 з тексту репліки, що чекає двійника (FO-8.2): двійник, коли
/// готовий, і рядок репліки, з якого почався шматок.
pub(crate) struct ViewStage {
    twin: Option<Box<mc_editor::McEditor>>,
    /// Рядок репліки, з якого почався текст вигляду; `None` — вигляд над
    /// вікном файла: рядок — його `base`, а перший рядок посеред рядка файла
    /// зсунутий на відрізаний початок (FO-8.3).
    from_row: Option<u32>,
    /// Документ репліки: зв'язок — з підміною (FO-8.3).
    parts: Option<crate::doclink::DocParts>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Команди розділів `default.keymap`, що діють у редакторі: `[editor]`,
    /// розділи з ним у переліку й переходи Code layer (`[code || shell]`).
    fn editor_commands() -> Vec<String> {
        let keymap = include_str!("../../../zmc/assets/default.keymap");
        let mut applies = false;
        let mut names = Vec::new();
        for line in keymap.lines().map(str::trim) {
            if let Some(header) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
                applies = header.split("||").map(str::trim).any(|context| context == "editor" || context == "code");
                continue;
            }
            if applies && !line.starts_with('#') && let Some((name, _)) = line.split_once('=') {
                names.push(name.trim().to_string());
            }
        }
        names
    }

    /// FO-7.2, FO-13.1: таблиця дій першого етапу — проти keymap редактора.
    #[test]
    fn таблиця_першого_етапу_проти_keymap() {
        let commands = editor_commands();
        for name in STAGE_ACTIONS.iter().chain(STAGE_ALWAYS) {
            assert!(commands.iter().any(|command| command == name), "{name} нема в keymap редактора");
        }
        for name in STAGE_ACTIONS {
            assert!(!STAGE_ALWAYS.contains(name), "{name} в обох таблицях");
        }
        // Правки, запис і блок — не в таблицях: вони відкривають чергу.
        for name in ["Store", "Paste", "Cut", "Undo", "Redo", "Delete", "BackSpace", "Enter", "Tab", "SaveAs", "Copy", "Move", "Remove", "DeleteBlock", "Replace"] {
            assert!(!STAGE_ACTIONS.contains(&name) && !STAGE_ALWAYS.contains(&name), "{name} — дія над буфером");
        }
    }
}
