//! Пошук і горизонтальна прокрутка переглядача (`viewer/search.c`,
//! `actions_cmd.c`).

use std::ops::Range;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::*;
use crate::open::FileScreen;
use crate::editsearch::{NOT_FOUND, SearchDialog, SearchOptions, compile, find};

/// Фоновий пошук переглядача екрана (SO-4.6): задача і її скасування —
/// свої в кожного екрана.
#[derive(Default)]
pub(crate) struct ViewerHunt {
    /// Задача цього пошуку: кинута — кидає й запит до Opsbox.
    task: Option<gpui::Task<()>>,
    /// Пошук, що йде: прапорець його скасування.
    cancel: Option<Arc<AtomicBool>>,
}

/// Де шукає фоновий пошук: у тексті вікна файла чи документа Markdown або у
/// файлі простого переглядача.
enum Searched {
    Window(crate::open::WinText),
    Markdown(crate::open::WinText),
    Viewer(crate::viewerlink::ViewOrigin, mc_session::ViewFile),
}

impl Searched {
    /// Що назвати в повідомленні про помилку.
    fn shown(&self, shell: &McShell) -> String {
        match self {
            Searched::Window(_) | Searched::Markdown(_) => shell.file().map(|file| file.shown_name()).unwrap_or_default(),
            Searched::Viewer(origin, _) => origin.shown(),
        }
    }
}

/// Що робити, коли збігу нема (`mcview_do_search`).
#[derive(Clone, Copy)]
enum Miss {
    /// «Search done / Continue from beginning?» від цього місця.
    Wrap(u64),
    NotFound,
}

impl McShell {
    fn viewer_mut(&mut self) -> Option<&mut mc_viewer::Viewer> {
        self.active_text_viewer_mut()
    }

    /// Переглядач: `mc_viewer` або редактор read-only — пошук у них один,
    /// `mcview` (позиція пошуку, а не каретка).
    fn is_viewer(&self) -> bool {
        // Перший етап F4 шукає, як вигляд вікна: по всьому файлу (FS-4.2,
        // R-120).
        self.file().and_then(FileScreen::shown).is_some_and(|shown| shown.is_viewer()) || self.first_stage_window()
    }

    /// Активний екран — перший етап F4 над вікном файла.
    pub(crate) fn first_stage_window(&self) -> bool {
        self.file().is_some_and(|file| matches!(file.shown(), Some(crate::open::Shown::Editor(_, Some(_)))))
    }

    /// Звідки шукати далі (`search_start`). Вигляд вікна файла — зміщенням
    /// у файлі (FO-4.2). Місце пошуку, яке прокрутка лишила поза видимим
    /// (дії редактора першого етапу, миша), — верх видимого, як
    /// `mcview_movement_fixups` (FS-4.3, SS-2.3, R-48, R-407): правило одне
    /// для кожного тіла над вікном, а не рух у кожному місці прокрутки.
    fn viewer_search_start(&mut self, window: &Window, cx: &mut Context<Self>) -> u64 {
        let Some(file) = self.file() else { return 0 };
        let Some(win) = file.win() else {
            return file.shown().and_then(|shown| shown.view_search_start(window, cx)).unwrap_or(0);
        };
        let Some(state) = file.window_editor() else { return win.search_from };
        let ((top_row, top_col), (bottom_row, bottom_col)) = state.visible_points(cx);
        let (top, bottom) = (win.offset_of(top_row, top_col as usize), win.offset_of(bottom_row, bottom_col as usize));
        // Кінець файла (End, Ctl-End) — місце пошуку саме.
        if win.search_from >= win.size || (top..=bottom).contains(&win.search_from) {
            win.search_from
        } else {
            top
        }
    }

    fn open_viewer_search(&mut self, backwards: Option<bool>, cx: &mut Context<Self>) {
        if !self.is_viewer() {
            return;
        }
        let mut options = self.viewer_search.options;
        if let Some(b) = backwards {
            options.checks[1] = b;
        }
        let last = self.viewer_search.last.clone().unwrap_or_default();
        self.show_dialog(SearchDialog::for_viewer(&last, options, self.field_history(crate::editsearch::SHARED_SEARCH)));
        cx.notify();
    }

    /// F7 (`CK_Search`).
    pub(crate) fn viewer_search(&mut self, _: &ViewerSearchDialog, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_viewer_search(None, cx);
    }

    /// `/` (`CK_SearchForward`).
    pub(crate) fn viewer_search_forward(&mut self, _: &ViewerSearchForward, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_viewer_search(Some(false), cx);
    }

    /// `?` (`CK_SearchBackward`).
    pub(crate) fn viewer_search_backward(&mut self, _: &ViewerSearchBackward, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_viewer_search(Some(true), cx);
    }

    /// `n`, Sht-F7 (`mcview_continue_search_cmd`): без рядка — діалог.
    /// `backwards` — напрям для цього й подальших пошуків; `once` — лише
    /// для цього.
    fn viewer_continue(&mut self, backwards: Option<bool>, once: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_viewer() {
            return;
        }
        let Some(last) = self.viewer_search.last.clone() else {
            self.open_viewer_search(backwards, cx);
            return;
        };
        let saved = self.viewer_search.options;
        if let Some(b) = backwards {
            self.viewer_search.options.checks[1] = b;
        }
        let start = self.viewer_search_start(window, cx);
        self.viewer_do_search(&last, start, window, cx);
        if once {
            self.viewer_search.options = saved;
        }
    }

    pub(crate) fn viewer_search_continue(&mut self, _: &ViewerSearchContinue, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer_continue(None, false, window, cx);
    }

    /// Ctl-s (`CK_SearchForwardContinue`).
    pub(crate) fn viewer_search_forward_continue(
        &mut self,
        _: &ViewerSearchForwardContinue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.viewer_continue(Some(false), false, window, cx);
    }

    /// Ctl-r (`CK_SearchBackwardContinue`).
    pub(crate) fn viewer_search_backward_continue(
        &mut self,
        _: &ViewerSearchBackwardContinue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.viewer_continue(Some(true), false, window, cx);
    }

    /// N (`CK_SearchOppositeContinue`): протилежний напрям разово.
    pub(crate) fn viewer_search_opposite_continue(
        &mut self,
        _: &ViewerSearchOppositeContinue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opposite = !self.viewer_search.options.backwards();
        self.viewer_continue(Some(opposite), true, window, cx);
    }

    /// OK діалогу пошуку переглядача.
    pub(crate) fn viewer_search_dialog_done(
        &mut self,
        text: String,
        options: SearchOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            return;
        }
        self.viewer_search.options = options;
        self.viewer_search.last = Some(text.clone());
        let start = self.viewer_search_start(window, cx);
        self.viewer_do_search(&text, start, window, cx);
    }

    /// `mcview_do_search`.
    fn viewer_do_search(&mut self, pattern: &str, want: u64, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.viewer_search.options;
        let regex = match compile(pattern, &options) {
            Ok(regex) => regex,
            Err(err) => return self.search_error(&err, cx),
        };
        // Щоб не знайти те саме вдруге: назад — на два байти раніше.
        let start = if want != 0 && options.backwards() {
            want.saturating_sub(2)
        } else {
            want
        };
        let miss = if want != 0 && !options.backwards() {
            Miss::Wrap(want)
        } else {
            Miss::NotFound
        };
        // Вигляд вікна файла: шукає Opsbox по всьому файлу (FO-4.2).
        if let Some(size) = self.file().and_then(FileScreen::win).map(|win| win.size) {
            self.viewer_search_background(options, start, size, pattern, miss, window, cx);
            return;
        }
        // Відрендерений Markdown шукає в тексті документа (B-192, MR-7.5) — теж
        // в Opsbox, до теперішнього кінця файла: документ могли дописати.
        if self.active_markdown().is_some() {
            self.viewer_search_background(options, start, u64::MAX, pattern, miss, window, cx);
            return;
        }
        // Дані переглядача — файл екрана, а не підпис (B-123); вивід фільтра
        // знаходиться своїм об'єктом, хоч і без імені (PT-6.24, R-09).
        if let Some(size) = self.active_text_viewer().filter(|_| self.file().is_some_and(|file| file.view_origin().is_some())).map(|viewer| viewer.size) {
            self.viewer_search_background(options, start, size, pattern, miss, window, cx);
            return;
        }
        // Місця нема (`zmc-cmd ViewData`), але вміст цілком у пам'яті —
        // шукаємо тут, як `viewer_top_line`.
        let text = match (self.active_text_viewer().filter(|viewer| viewer.is_whole()), self.active_source()) {
            (Some(viewer), _) => viewer.read_whole(),
            (None, Some(state)) => state.text(cx).into_bytes(),
            (None, None) => return,
        };
        let hit = find(&regex, &text, &options, start as usize, 0, text.len())
            .map(|r| r.start as u64..r.end as u64);
        self.viewer_search_done(hit, miss, window, cx);
    }

    /// Збіг — показати; нема — «Continue from beginning?» чи «not found».
    fn viewer_search_done(&mut self, hit: Option<Range<u64>>, miss: Miss, window: &mut Window, cx: &mut Context<Self>) {
        match (hit, miss) {
            (Some(hit), _) => self.viewer_show_hit(hit, window, cx),
            // `Search done` / `Continue from beginning?`.
            (None, Miss::Wrap(want)) => {
                self.modals.show(crate::query::QueryDialog::new("Search done", "Continue from beginning?".into(), &["&Yes", "&No"], 0, false, {
                    let orig = want;
                    move |this, answer, window, cx| {
                        if answer == Some(0) { this.viewer_search_wrap(orig, window, cx); }
                    }
                }).boxed());
            }
            (None, Miss::NotFound) => {
                self.modals.message("Search", NOT_FOUND);
            }
        }
        cx.notify();
    }

    /// Пошук у файлі простого переглядача шукає Opsbox на своєму файлі (P-6.2):
    /// файл може бути на гігабайти (I-18.6). Довше секунди — вікно
    /// «Searching …» з Abort, як `status_msg_init (…, 1.0, …)` MC; Abort
    /// кидає запит, і Opsbox зупиняє пошук.
    #[allow(clippy::too_many_arguments)]
    fn viewer_search_background(
        &mut self,
        options: SearchOptions,
        from: u64,
        to: u64,
        pattern: &str,
        miss: Miss,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Пошук має своє вікно «Searching …», тож замітки очікування йому не
        // треба: сесію перевірено тут, запит — фоновим викликом нижче.
        if !self.session_ready(cx) {
            return;
        }
        // Шукає Opsbox на файлі переглядача (PT-6.23); вигляд вікна — на файлі
        // вікна, сторінкою вікна (FO-3.4).
        let asker = self.win_asker(cx);
        let windowed = self.file().and_then(FileScreen::win).map(|win| (win.text.clone(), win.charset.as_ref().map(|c| c.name.clone()).unwrap_or_default()));
        // Markdown — на файлі свого документа; фраза в ньому буває розірвана
        // переносом рядка (MR-7.5).
        let markdown = self.active_markdown().map(|view| view.read(cx).text().clone());
        let (wanted, options) = if markdown.is_some() { crate::markdown::across_lines(pattern, options) } else { (pattern.to_string(), options) };
        let cancel = Arc::new(AtomicBool::new(false));
        let (id, searched, generation, codepage) = match (windowed, markdown) {
            (Some((text, codepage)), _) => (None, Searched::Window(text), 0, codepage),
            (None, Some(text)) => (None, Searched::Markdown(text), 0, String::new()),
            (None, None) => {
                let Some((id, origin, file, generation)) = self.active_view_file() else {
                    return;
                };
                // Сторінка переглядача (Alt-e): шаблон перекладається в неї,
                // як `mc_search_new (…, cp_source)` (`search.c:386`, R-73).
                let codepage = self.active_text_viewer().and_then(|viewer| viewer.codepage).and_then(|index| mc_viewer::CODEPAGES.get(index)).map(|(name, _)| name.to_string()).unwrap_or_default();
                (Some(id), Searched::Viewer(origin, file), generation, codepage)
            }
        };
        let screen = self.active_screen();
        if let Some(old) = self.file_mut().and_then(|file| file.hunt.cancel.replace(cancel.clone())) {
            old.store(true, Ordering::Relaxed);
        }
        let shown = searched.shown(self);
        let label = format!("Searching {pattern}");
        // Квиток вікна «Searching …»: ставить його таймер, а знімає — кінець
        // пошуку, і лише його.
        let waiting: std::rc::Rc<std::cell::Cell<Option<crate::modals::Ticket>>> = Default::default();
        cx.spawn_in(window, {
            let cancel = cancel.clone();
            let waiting = waiting.clone();
            async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                this.update(cx, |this, cx| {
                    let running = this.hunt_running(screen, &cancel);
                    if running && this.can_show_modal() {
                        waiting.set(Some(this.modals.show(crate::query::QueryDialog::new("Search", label, &["&Abort"], 0, false, move |this, _, _, _| {
                            this.viewer_search_abort(screen);
                        }).boxed())));
                        cx.notify();
                    }
                })
                .ok();
            }
        })
        .detach();
        // Збіг — переглядачеві, у якому шукали. Показує його `viewer_step`
        // на активному екрані, тож застосовується, лише поки цей переглядач
        // згори; пішли на інший екран — пошук кинуто.
        let target = self.active_screen_target();
        // Відповідь — вікну: вікно «Searching …» знімається, хоч би екран уже
        // був не згори; збіг застосовується лише на ньому.
        let task = self.call_owned_in(crate::targets::Target::Window, crate::call::Call::background(),
            {
                let cancel = cancel.clone();
                move |host| -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<_, std::convert::Infallible>>>> {
                    let asked: crate::open::Asked<Option<Range<u64>>> = match searched {
                        // Документ шукає в теперішньому тексті (MR-7.6).
                        Searched::Markdown(text) => {
                            let found = text.live(|text| text.search(&asker, wanted, options, from, to, codepage, cancel));
                            return Box::pin(crate::call::in_reply(async move {
                                let (hit, text) = found.await;
                                ((hit, None), Some(text))
                            }));
                        }
                        // Вікно шукає своїм джерелом: файл Opsbox чи текст репліки (FO-3.4).
                        Searched::Window(text) => text.search(&asker, wanted, options, from, to, codepage, cancel),
                        Searched::Viewer(origin, file) => Box::pin(crate::viewerlink::on_view_file(Some(host), origin, file, move |file| file.search(&wanted, &options, from, to, &codepage))),
                    };
                    // Збій пошуку — частина відповіді: розбір нижче.
                    Box::pin(crate::call::in_reply(async move { (asked.await, None) }))
                }
            },
            move |this, asked, window, cx| {
                let ((hit, refound), text) = asked.value();
                if !this.hunt_running(screen, &cancel) || cancel.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(file) = this.file_by_id_mut(screen) {
                    file.hunt.cancel = None;
                }
                if let Some(ticket) = waiting.take() {
                    this.dismiss(ticket, cx);
                }
                let current = match id {
                    Some(id) => this.viewer_current(id, generation, refound),
                    // Файл вікна знайдено наново — знахідка з нового файла стає
                    // новим вікном (PT-6.24, FO-4.5).
                    None => {
                        let markdown = this.file_by_id(screen).and_then(FileScreen::shown_view).and_then(crate::views::FileView::markdown).cloned();
                        match (markdown, text) {
                            (Some(view), Some(text)) => view.update(cx, |view, _| view.renew(text)),
                            _ => {
                                this.window_refound(screen, refound, false, cx);
                            }
                        }
                        true
                    }
                };
                if !this.still(&target) || !current {
                    return;
                }
                // Помилка читання — помилка, а не «не знайдено» (OP-2.3).
                match hit {
                    Ok(hit) => this.viewer_search_done(hit, miss, window, cx),
                    Err(err) => this.viewer_read_error("Search", &shown, err, cx),
                }
            },
            window,
            cx,
        );
        if let Some(file) = self.file_mut() {
            file.hunt.task = task;
        }
    }

    /// Знахідка в простому переглядачі (`mcview_moveto_match`).
    pub(crate) fn viewer_show_found(&mut self, hit: Range<u64>, cx: &mut Context<Self>) {
        self.viewer_step(
            move |viewer| {
                // Верх у hex — рядок hex зі збігом (`mcview_moveto_match`):
                // початок текстового рядка у двійковому файлі буває на
                // мегабайти вище, і збігу на екрані нема (R-91).
                let top = if viewer.mode == mc_viewer::Mode::Hex { hit.start } else { viewer.line_start_of(hit.start) };
                viewer.goto_offset(top);
                viewer.reveal_column(hit.start);
                viewer.search_start = hit.start + 1;
                viewer.found = Some(hit.clone());
            },
            cx,
        );
    }

    /// Пошук `cancel` — досі той, що йде на екрані `screen`.
    fn hunt_running(&self, screen: u64, cancel: &Arc<AtomicBool>) -> bool {
        self.file_by_id(screen).and_then(|file| file.hunt.cancel.as_ref()).is_some_and(|current| Arc::ptr_eq(current, cancel))
    }

    /// Abort (чи Esc) у вікні «Searching …»: пошук екрана `screen`.
    pub(crate) fn viewer_search_abort(&mut self, screen: u64) {
        let Some(file) = self.file_by_id_mut(screen) else { return };
        if let Some(cancel) = file.hunt.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        // Кинута задача кидає й запит.
        file.hunt.task = None;
    }

    /// `mcview_search_show_result` + `mcview_moveto_match`: далі — від збігу
    /// + 1, рядок збігу — першим на екрані, збіг підсвічено.
    fn viewer_show_hit(&mut self, hit: Range<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let pattern = self.viewer_search.last.clone().unwrap_or_default();
        self.trail_search(&pattern, hit.start, window, cx);
        let found = crate::editsearch::found_style(&self.theme);
        // Пошук по файлу вікна — ціль екрана (FQ-1.4): у вікно, переходом, а
        // на першому етапі — і в репліку, що стала, поки Opsbox шукав (R-16).
        if self.file().is_some_and(|file| file.win().is_some() || file.mode() == crate::views::FileMode::Edit) {
            let id = self.active_screen();
            self.aim_screen(id, crate::open::Aim::Hit(hit), false, window, cx);
        } else if self.active_text_viewer().is_some() {
            self.viewer_show_found(hit, cx);
        } else if let Some(view) = self.active_markdown().cloned() {
            view.update(cx, |view, cx| view.show_found(hit, window, cx));
        } else if let Some(state) = self.active_source_mut() {
            let range = hit.start as usize..hit.end as usize;
            state.view_search_start = range.start + 1;
            let line = mc_editor::marks::row_of(&state.text(cx), range.start) as u32;
            state.show_line_at_top(line, window, cx);
            state.show_found(Some(range), found, cx);
        }
    }

    /// «Continue from beginning?»: Yes — від початку до старого місця.
    pub(crate) fn viewer_search_wrap(&mut self, orig: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.viewer_search.last.clone() else {
            return;
        };
        let options = self.viewer_search.options;
        let regex = match compile(&last, &options) {
            Ok(regex) => regex,
            Err(err) => return self.search_error(&err, cx),
        };
        let windowed = self.file().is_some_and(|file| file.win().is_some());
        if windowed || self.active_markdown().is_some() || self.active_text_viewer().is_some() && self.file().is_some_and(|file| file.view_origin().is_some()) {
            self.viewer_search_background(options, 0, orig, &last, Miss::NotFound, window, cx);
            return;
        }
        let text = match (self.active_text_viewer().filter(|viewer| viewer.is_whole()), self.active_source()) {
            (Some(viewer), _) => viewer.read_whole(),
            (None, Some(state)) => state.text(cx).into_bytes(),
            (None, None) => return,
        };
        let hit = find(&regex, &text, &options, 0, 0, (orig as usize).min(text.len()))
            .map(|r| r.start as u64..r.end as u64);
        self.viewer_search_done(hit, Miss::NotFound, window, cx);
    }

    /// Горизонтальна прокрутка без переносу (`mcview_move_left/right`).
    fn viewer_shift(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(viewer) = self.viewer_mut()
            && !viewer.wrap
            && viewer.mode == mc_viewer::Mode::Ascii
        {
            viewer.left = (viewer.left as isize + delta).max(0) as usize;
            cx.notify();
        }
    }

    pub(crate) fn viewer_left(&mut self, _: &ViewerLeft, _w: &mut Window, cx: &mut Context<Self>) {
        if self.source_shift(Some(-1), _w, cx) {
            return;
        }
        self.viewer_shift(-1, cx);
    }

    pub(crate) fn viewer_right(&mut self, _: &ViewerRight, _w: &mut Window, cx: &mut Context<Self>) {
        if self.source_shift(Some(1), _w, cx) {
            return;
        }
        self.viewer_shift(1, cx);
    }

    /// Ctl-←/→: на десять колонок.
    pub(crate) fn viewer_left_quick(&mut self, _: &ViewerLeftQuick, _w: &mut Window, cx: &mut Context<Self>) {
        if self.source_shift(Some(-10), _w, cx) {
            return;
        }
        self.viewer_shift(-10, cx);
    }

    pub(crate) fn viewer_right_quick(&mut self, _: &ViewerRightQuick, _w: &mut Window, cx: &mut Context<Self>) {
        if self.source_shift(Some(10), _w, cx) {
            return;
        }
        self.viewer_shift(10, cx);
    }

    /// Ctl-a (`mcview_moveto_bol`): до першої колонки.
    pub(crate) fn viewer_line_start(&mut self, _: &ViewerLineStart, _w: &mut Window, cx: &mut Context<Self>) {
        if self.source_shift(None, _w, cx) {
            return;
        }
        if let Some(viewer) = self.viewer_mut() {
            viewer.left = 0;
            cx.notify();
        }
    }

    /// Ctl-e (`mcview_moveto_eol`): до кінця верхнього рядка.
    pub(crate) fn viewer_line_end(&mut self, _: &ViewerLineEnd, window: &mut Window, cx: &mut Context<Self>) {
        if self.source_shift(Some(isize::MAX / 4), window, cx) {
            return;
        }
        if let Some(viewer) = self.viewer_mut() {
            viewer.line_end();
            cx.notify();
        }
    }

    pub(crate) fn viewer_file_next(&mut self, _: &ViewerFileNext, window: &mut Window, cx: &mut Context<Self>) {
        self.view_next_prev(1, window, cx);
    }

    pub(crate) fn viewer_file_prev(&mut self, _: &ViewerFilePrev, window: &mut Window, cx: &mut Context<Self>) {
        self.view_next_prev(-1, window, cx);
    }
}
