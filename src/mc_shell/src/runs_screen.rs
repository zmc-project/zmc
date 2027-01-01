//! Main log (SPEC §37.8): перший екран Shell layer — усі Runs
//! сесії підряд у вигляді термінала: запрошення з командою, під ним вивід,
//! довгий — згорнутий, крім останнього Run, що скінчився: його видно повністю,
//! рядки підвантажуються там, куди гортають. Унизу — Prompt. Повний вивід — у
//! Viewer.

use std::ops::Range;

use gpui::{MouseMoveEvent, MouseUpEvent};
use mc_scroll::Glide;
use mc_session::run::RunState;
use mc_termview::canvas::{grid_cell, sgr_cells};
use mc_text::sgr;

use super::*;
use crate::runs::{FOLD, ShellScreen};
use crate::runscroll::Scroller;
use crate::scrolling::{Shift, above, paces};

/// Стан Main log вікна.
#[derive(Default)]
pub(crate) struct MainLog {
    /// Місце: на скільки рядків угору від кінця. Новий вивід зсуває вигляд: це
    /// не жест.
    scroll: usize,
    glide: Glide,
    /// Позначений запис (Alt-[ / Alt-]).
    pub mark: Option<u64>,
    /// Пошук: останній текст і де знайдено.
    pub search: Option<(String, u64, u32)>,
    /// Повний вивід останнього Run, що скінчився: шматок рядків довкола видимого.
    full: Option<Full>,
}

impl MainLog {
    /// Новий Run (SH-9.6): журнал — на кінці, позначка — геть, як позиція
    /// історії Prompt після команди. Alt-[ знову починає з найновішого
    /// запису, F3 без позначки — останній довгий вивід.
    pub(crate) fn follow(&mut self) {
        self.stand(0);
        self.mark = None;
    }

    /// Стати на назване місце (GL-2.6).
    fn stand(&mut self, scroll: usize) {
        self.scroll = scroll;
        self.glide.stop();
    }

    /// Зсув людини; `max` — найбільша прокрутка.
    fn shift(&mut self, shift: Shift, max: usize) {
        let scroll = &mut self.scroll;
        shift.apply(&mut self.glide, |by| {
            let from = (*scroll).min(max) as i64;
            let to = (from - by).clamp(0, max as i64);
            *scroll = to as usize;
            from - to
        });
        let (back, ahead) = (max - self.scroll, self.scroll);
        self.glide.limit(back as f64, ahead as f64);
    }

    pub(crate) fn glide(&mut self) -> &mut Glide {
        &mut self.glide
    }
}

/// Підвантажений шматок повного виводу Run.
struct Full {
    id: u64,
    /// Рядки виводу, по які ходили; перший — `lines[0]`.
    asked: Range<usize>,
    lines: Vec<Vec<u8>>,
    loading: bool,
}

/// Рядки Main log. Повний вивід Run лише лічиться: рядків у ньому буває мільйон, а
/// кадрові потрібен екран.
struct LogRows {
    /// Усе, крім повного виводу.
    rows: Vec<Row>,
    /// Run з повним виводом і рядки журналу, які він займає.
    full: Option<(u64, Range<usize>)>,
}

/// Що стоїть у рядку журналу.
#[derive(Debug, PartialEq)]
enum At<'a> {
    Row(&'a Row),
    /// Рядок повного виводу.
    Line(usize),
}

impl LogRows {
    fn len(&self) -> usize {
        self.rows.len() + self.full.as_ref().map_or(0, |(_, lines)| lines.len())
    }

    fn at(&self, index: usize) -> Option<At<'_>> {
        match &self.full {
            Some((_, lines)) if lines.contains(&index) => Some(At::Line(index - lines.start)),
            Some((_, lines)) if index >= lines.end => self.rows.get(index - lines.len()).map(At::Row),
            _ => self.rows.get(index).map(At::Row),
        }
    }

    /// Рядок журналу, у якому стоїть `rows[index]`.
    fn place(&self, index: usize) -> usize {
        match &self.full {
            Some((_, lines)) if index >= lines.start => index + lines.len(),
            _ => index,
        }
    }
}

/// Рядки повного виводу, що мають бути під рукою: місце й показане, як воно на
/// `up` рядків вище, з екраном по обидва боки.
fn log_needs(lines: &Range<usize>, start: usize, up: i64, room: usize) -> Range<usize> {
    let shown = start.saturating_add_signed(-up as isize);
    let from = start.min(shown).saturating_sub(room).clamp(lines.start, lines.end);
    let to = (start.max(shown) + room * 2).clamp(lines.start, lines.end);
    from - lines.start..to - lines.start
}

/// Рядок Main log.
#[derive(Debug, PartialEq)]
enum Row {
    /// Запрошення й команда; `true` — позначений запис.
    Header(u64, String, String, bool),
    /// Рядок виводу з SGR; `true` — знайдений F7 (SH-9.7).
    Output(Vec<u8>, bool),
    /// Крапки згорнутого виводу: Run, скільки рядків сховано.
    Fold(u64, u32),
    /// Тьмяна примітка: `exit N`, `running`.
    Note(String),
}

impl McShell {
    /// Кадр Main log: рядки повного виводу, що видно чи от-от буде видно, а їх
    /// ще нема, — підвантажити у фоні.
    pub(crate) fn main_log_prefetch(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.session.shell.shown() != Some(ShellScreen::Runs) {
            return;
        }
        let Some(id) = self.main_log_full() else {
            self.session.shell.main_log_mut().full = None;
            return;
        };
        if self.session.shell.main_log_mut().full.as_ref().is_some_and(|full| full.id != id) {
            self.session.shell.main_log_mut().full = None;
        }
        if self.session.shell.main_log_mut().full.as_ref().is_some_and(|full| full.loading) {
            return;
        }
        let room = self.main_log_room(window);
        let rows = self.main_log_rows();
        let (start, _) = main_log_window(rows.len(), room, self.session.shell.main_log().scroll);
        let (up, _) = above(&self.session.shell.main_log().glide, &self.metrics);
        let Some((_, lines)) = &rows.full else { return };
        let needs = log_needs(lines, start, up, room);
        let has = self.session.shell.main_log().full.as_ref().map_or(0..0, |full| full.asked.clone());
        if needs.is_empty() || (has.start <= needs.start && needs.end <= has.end) {
            return;
        }
        // Ще екран запасу: інакше кожен рядок руху ходив би по новий шматок.
        let asked = needs.start.saturating_sub(room)..(needs.end + room).min(lines.len());
        let Some(run) = self.session.shell.runs.get(id) else { return };
        let handle = run.handle().clone();
        match self.session.shell.main_log_mut().full.as_mut() {
            Some(full) => full.loading = true,
            None => self.session.shell.main_log_mut().full = Some(Full { id, asked: 0..0, lines: Vec::new(), loading: true }),
        }
        cx.spawn(async move |this, cx| {
            let lines = handle.lines(asked.start as u64, asked.len() as u32).await;
            this.update(cx, |this, cx| {
                let lines = match lines {
                    Ok(found) => found.lines,
                    Err(err) => {
                        log::warn!("output of run {id}: {err}");
                        if let Some(full) = this.session.shell.main_log_mut().full.as_mut() {
                            full.loading = false;
                        }
                        return;
                    }
                };
                if let Some(full) = this.session.shell.main_log_mut().full.as_mut().filter(|full| full.id == id) {
                    full.asked = asked;
                    full.lines = lines;
                    full.loading = false;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Новий Run — Main log показує кінець, позначку знято.
    pub(crate) fn main_log_follow(&mut self) {
        self.session.shell.main_log_mut().follow();
    }

    /// Останній Run, що скінчився, — за часом кінця, а не старту: Run'и йдуть
    /// паралельно (SH-9.5 з PRD 0.31, shown SH-4.1, R-125). Його вивід —
    /// повністю.
    fn main_log_full(&self) -> Option<u64> {
        self.session.shell.runs.list.iter().rev().filter_map(|run| run.finished().map(|end| (end.ended_at, run))).max_by_key(|(ended_at, _)| *ended_at).map(|(_, run)| run).filter(|run| run.lines() > FOLD && run.has_output()).map(|run| run.id())
    }

    fn main_log_rows(&self) -> LogRows {
        let last = self.main_log_full();
        let mut full = None;
        let found = |run: u64, index: usize| self.session.shell.main_log().search.as_ref().is_some_and(|(_, r, l)| *r == run && *l as usize == index);
        let mut rows = Vec::new();
        for run in &self.session.shell.runs.list {
            let marked = self.session.shell.main_log().mark == Some(run.id());
            rows.push(Row::Header(run.id(), run.prompt().to_string(), run.cmd().replace('\n', " ↵ "), marked));
            match run.state() {
                RunState::Running => {
                    rows.push(Row::Note("running".into()));
                    continue;
                }
                RunState::Waiting | RunState::Reading => {
                    rows.push(Row::Note("waits for input".into()));
                    continue;
                }
                _ => {}
            }
            if Some(run.id()) == last {
                full = Some((run.id(), rows.len()..rows.len() + run.lines() as usize));
            } else if run.has_output() {
                rows.extend(run.head().iter().enumerate().map(|(index, line)| Row::Output(line.clone(), found(run.id(), index))));
                if run.lines() > FOLD {
                    let hidden = run.lines().saturating_sub(run.head().len() as u32 + run.tail().len() as u32);
                    rows.push(Row::Fold(run.id(), hidden));
                    let first = (run.lines() as usize).saturating_sub(run.tail().len());
                    rows.extend(run.tail().iter().enumerate().map(|(k, line)| Row::Output(line.clone(), found(run.id(), first + k))));
                }
            }
            match run.finished() {
                Some(finished) if finished.exit.failed() => rows.push(Row::Note(crate::runs::exit_text(&finished.exit, "exit"))),
                _ => {}
            }
        }
        LogRows { rows, full }
    }

    /// Рядки журналу над Prompt, що буває й на кілька рядків (SH-7.13).
    fn main_log_room(&self, window: &Window) -> usize {
        self.screen_rows(window).saturating_sub(self.runs_prompt_rows(window)).max(1)
    }

    /// Main log на весь екран: записи й Prompt унизу.
    pub(crate) fn render_main_log(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let columns = self.window_columns(window);
        let room = self.main_log_room(window);
        let rows = self.main_log_rows();
        let (start, _) = main_log_window(rows.len(), room, self.session.shell.main_log().scroll);
        // Малюється показане: воно відстає від місця (GL-5.3).
        let (up, over) = above(&self.session.shell.main_log().glide, &self.metrics);
        let start = start.saturating_add_signed(-up as isize);
        let found = |index: usize| {
            let search = self.session.shell.main_log().search.as_ref();
            search.zip(rows.full.as_ref()).is_some_and(|((_, run, line), (id, _))| run == id && *line as usize == index)
        };
        let buffer = self.session.shell.main_log().full.as_ref();
        let buffer = buffer.filter(|buffer| rows.full.as_ref().is_some_and(|(id, _)| *id == buffer.id));
        let palette = &self.theme.palette;
        let mut cells = Vec::new();
        let dim = sgr::Style { flags: sgr::DIM, ..sgr::Style::default() };
        let plain = |text: &str, row: usize, style: sgr::Style, inverse: bool, cells: &mut Vec<mc_termview::GridCell>| {
            let mut column = 0;
            for c in text.chars() {
                let width = mc_text::char_width(c).max(1);
                if column + width > columns {
                    break;
                }
                cells.push(grid_cell(row, column, &c.to_string(), width == 2, style, inverse, palette));
                column += width;
            }
        };
        let mut folds = Vec::new();
        // Клавіша підказок — з keymap (SPEC key-place KP-2.7).
        let view = crate::keyplace::key(&RunsView, &self.screen_place());
        let with_view = |text: &str| match &view {
            Some(key) => format!(" {key} {text} "),
            None => format!(" {text} "),
        };
        for row in 0..=room {
            let line;
            let item = match rows.at(start + row) {
                Some(At::Row(item)) => item,
                Some(At::Line(index)) => {
                    // Ще не підвантажений — порожній.
                    let Some(text) = buffer.and_then(|buffer| buffer.lines.get(index.checked_sub(buffer.asked.start)?)) else { continue };
                    line = Row::Output(text.clone(), found(index));
                    &line
                }
                None => break,
            };
            match item {
                Row::Header(id, prompt, cmd, marked) => {
                    // Позначений запис — підказка F3 праворуч (B-164): Run,
                    // що працює, F3 показує його Run screen, скінчений — вивід
                    // у Viewer (SH-9.6).
                    let hint = marked.then(|| with_view(if self.session.shell.run_screen(*id) { "screen" } else { "output" }));
                    let hint_width = hint.as_deref().map_or(0, mc_text::display_width);
                    let room = if columns > hint_width + 16 { columns - hint_width } else { columns };
                    plain(&run_header(prompt, cmd, room), row, sgr::Style { flags: sgr::BOLD, ..sgr::Style::default() }, *marked, &mut cells);
                    if let Some(hint) = hint.filter(|_| room < columns) {
                        for (k, c) in hint.chars().enumerate() {
                            cells.push(grid_cell(row, room + k, &c.to_string(), false, dim, false, palette));
                        }
                    }
                }
                Row::Output(line, true) => plain(&sgr::strip(line), row, sgr::Style::default(), true, &mut cells),
                Row::Output(line, false) => {
                    sgr_cells(line, row, 0, palette, &mut cells);
                    cells.retain(|cell| cell.row != row || cell.column < columns);
                }
                Row::Fold(id, hidden) => {
                    let fold = match &view {
                        Some(key) => format!("… {hidden} lines — {key}"),
                        None => format!("… {hidden} lines"),
                    };
                    plain(&fold, row, dim, false, &mut cells);
                    folds.push((row, *id));
                }
                Row::Note(text) => plain(text, row, dim, false, &mut cells),
            }
        }
        let grid = crate::strip::term_grid(cells, None, &self.metrics, &self.theme.palette);
        let line_height = self.metrics.line_height;
        let fold_targets = folds.clone();
        let log = div()
            .relative()
            .w_full()
            .h(line_height * room as f32)
            .overflow_hidden()
            .bg(palette.default_bg)
            .child(div().absolute().left_0().top(-over).w_full().h(line_height * (room + 1) as f32).child(grid.size_full()))
            // Рядок згорнутого виводу — кнопка: подвійний клік слова не бере.
            .children(folds.iter().map(|(row, _)| {
                div().absolute().left_0().top(line_height * *row as f32 - over).w_full().h(line_height).child(mc_widget::screen::record_click())
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let row = ((event.position.y + over) / line_height) as usize;
                    if let Some((_, id)) = fold_targets.iter().find(|(r, _)| *r == row) {
                        this.view_run_output(*id, window, cx);
                    }
                }),
            )
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, cx| {
                if let Some(shift) = this.hand.wheel(crate::scrolling::wheel_delta(event), 3., &this.metrics, &paces(cx)) {
                    let max = this.main_log_max_scroll(window);
                    this.session.shell.main_log_mut().shift(shift, max);
                }
                cx.notify();
            }));
        div().size_full().flex().flex_col().bg(palette.default_bg).child(log).child(self.render_prompt_line(columns, window)).into_any_element()
    }

    /// Поле Prompt шириною `width`: набраний рядок, кнопка історії, миша
    /// (`input_mouse_callback`); посеред Ctl-r — підпис пошуку й знайдене.
    pub(crate) fn prompt_field(&self, width: usize, focused: bool) -> AnyElement {
        let style = self.theme.commandline;
        if let Some((label, found)) = self.prompt.search_line() {
            let label_width = mc_text::display_width(&label).min(width.saturating_sub(8));
            let shown = mc_text::truncate_left(&label, label_width);
            return div()
                .flex()
                .h(self.metrics.line_height)
                .child(self.text(shown, style, Some(label_width)))
                .child(Input::new(found, 200).render_field(style, &self.metrics, width.saturating_sub(label_width), focused))
                .into_any_element();
        }
        let line_style = self.prompt_style();
        let history = self.prompt.history_button().is_some();
        let field = self.prompt.line().render_field_with_history(line_style, &self.metrics, width, self.prompt.history_button(), focused);
        // `input_mouse_callback`: клік ставить курсор на знак під мишею, клік
        // по кнопці `[^]` — список історії.
        let this = self.this.clone();
        // Протягування — позначене в рядку; жест розпізнає вікно (I-4.17e).
        mc_widget::on_cell_select(
            field,
            &self.metrics,
            move |column, _, event, window, cx| {
                let clicks = event.click_count;
                // Слово в Prompt узяв він, а не сітка Shell під ним.
                if clicks >= 2 {
                    cx.stop_propagation();
                }
                this.update(cx, |shell, cx| {
                    if history && column + 3 >= width {
                        shell.command_history_list(&CommandHistory, window, cx);
                    } else {
                        shell.prompt_clicked(mc_widget::input_rows::Place::Line(column), clicks, cx);
                    }
                    cx.notify();
                })
                .ok();
            },
            Some(crate::selection::SelectTarget::Prompt.tag()),
        )
    }

    /// Alt-[ / Alt-] (SH-9.6): позначка на попередній чи наступний запис.
    pub(crate) fn main_log_mark(&mut self, delta: isize, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self.session.shell.runs.list.iter().map(|run| run.id()).collect();
        if ids.is_empty() {
            return;
        }
        let at = self.session.shell.main_log_mut().mark.and_then(|mark| ids.iter().position(|id| *id == mark));
        let next = match at {
            Some(at) => (at as isize + delta).clamp(0, ids.len() as isize - 1) as usize,
            None if delta < 0 => ids.len() - 1,
            None => 0,
        };
        self.session.shell.main_log_mut().mark = Some(ids[next]);
        // Позначений запис — на екран: прокрутка до його рядка.
        let rows = self.main_log_rows();
        if let Some(row) = rows.rows.iter().position(|row| matches!(row, Row::Header(id, _, _, _) if *id == ids[next])).map(|index| rows.place(index)) {
            self.session.shell.main_log_mut().stand(rows.len().saturating_sub(row + 1).saturating_sub(5));
        }
        cx.notify();
    }

    /// F3 у Main log: вивід позначеного запису, без позначки — останнього
    /// згорнутого (SH-9.6).
    pub(crate) fn main_log_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self
            .session.shell
            .main_log()
            .mark
            .or_else(|| self.session.shell.runs.list.iter().rev().find(|run| run.lines() > FOLD).map(|run| run.id()))
            .or_else(|| self.session.shell.runs.list.last().map(|run| run.id()));
        let Some(id) = id else { return };
        // Run, що працює, — його Run screen (ST-4.8): живий вивід, де можна
        // відповісти програмі й натиснути Ctl-c; файл виводу ще не повний
        // (B-165). Скінчений — Viewer з виводом.
        if self.session.shell.run_screen(id) {
            self.session.shell.main_log_mut().mark = Some(id);
            self.show_shell_screen(ShellScreen::Run(id));
            cx.notify();
            return;
        }
        self.view_run_output(id, window, cx);
    }

    /// Viewer з виводом Run (SH-9.8).
    pub(crate) fn view_run_output(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.view_run_output_back(id, true, window, cx);
    }

    /// Те саме; `back` — закриття Viewer веде в Runs (SH-9.8), інакше Run
    /// відпускається разом із Viewer (SL-10.3). Viewer тримає Run від
    /// запиту (RH-1.3): екран, що став, — його номер; запит, кинутий без
    /// екрана, — тримача нема.
    pub(crate) fn view_run_output_back(&mut self, id: u64, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, command)) = self.run_log(id) else { return };
        if back {
            self.session.shell.main_log_mut().mark = Some(id);
        }
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        run.set_viewer(Some(crate::runs::OutputView { screen: None, back }));
        self.leave_terminal(window, cx);
        let (reply, shown) = crate::open::OpenReply::new();
        let mut request = run_output_request(path, command).then(move |this, screen, _, cx| {
            if let Some(run) = this.session.shell.runs.get_mut(id) {
                run.set_viewer(Some(crate::runs::OutputView { screen: Some(screen), back }));
            }
            cx.notify();
        });
        request.reply = Some(reply);
        cx.spawn(async move |this, cx| {
            if shown.await.is_err() {
                this.update(cx, |this, cx| {
                    if let Some(run) = this.session.shell.runs.get_mut(id).filter(|run| run.viewer().is_some_and(|view| view.screen.is_none())) {
                        run.set_viewer(None);
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        self.open_file(request, window, cx);
    }

    /// Run, чий вивід показує активний екран (SH-9.8, RH-1.3).
    pub(crate) fn viewed_run(&self) -> Option<u64> {
        if self.session.shell.shown().is_some() {
            return None;
        }
        let active = self.active_screen();
        self.session.shell.runs.list.iter().find(|run| run.viewer().is_some_and(|view| view.screen == Some(active))).map(|run| run.id())
    }

    /// Файл виводу Run і його команда.
    fn run_log(&self, id: u64) -> Option<(std::path::PathBuf, String)> {
        let run = self.session.shell.runs.get(id)?;
        Some((run.log()?.clone(), run.cmd().replace('\n', " ↵ ")))
    }

    /// Alt-[ / Alt-] у Viewer з виводом: вивід попереднього чи наступного
    /// Run. Лише коли активний екран — Viewer виводу (SH-9.8, R-117); інакше
    /// `false`, і клавіша йде далі. Закриття веде туди ж, куди вело б
    /// закриття поточного.
    pub(crate) fn view_run_step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(current) = self.viewed_run() else { return false };
        let ids: Vec<u64> = self.session.shell.runs.list.iter().filter(|run| run.log().is_some()).map(|run| run.id()).collect();
        let Some(at) = ids.iter().position(|id| *id == current) else { return false };
        let next = at as isize + delta;
        if next < 0 || next as usize >= ids.len() {
            return true;
        }
        let id = ids[next as usize];
        if self.run_log(id).is_none() {
            return true;
        }
        let back = self.session.shell.runs.get(current).and_then(|run| run.viewer()).is_some_and(|view| view.back);
        // Поточний Viewer закривається не в Runs, а в сусідній вивід.
        if let Some(run) = self.session.shell.runs.get_mut(current) {
            run.set_viewer(None);
        }
        self.close_active(window, cx);
        self.view_run_output_back(id, back, window, cx);
        true
    }

    /// Прокрутка Main log клавішами.
    pub(crate) fn main_log_key(&mut self, keystroke: &gpui::Keystroke, window: &Window, cx: &mut Context<Self>) -> bool {
        let page = self.main_log_room(window).saturating_sub(1).max(1);
        let max = self.main_log_max_scroll(window);
        let m = &keystroke.modifiers;
        match keystroke.key.as_str() {
            key @ ("pageup" | "pagedown") if !m.control && !m.alt => {
                let shift = self.hand.page(key == "pagedown", page, page + 1, &paces(cx));
                self.session.shell.main_log_mut().shift(shift, max);
            }
            "home" if m.control => self.session.shell.main_log_mut().stand(max),
            "end" if m.control => self.session.shell.main_log_mut().stand(0),
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Найбільша прокрутка Main log: перший рядок журналу вгорі екрана.
    /// Інакше Ctl-Home і колесо за верх давали «мертву зону», з якої PgDn
    /// не виводив.
    fn main_log_max_scroll(&self, window: &Window) -> usize {
        let room = self.main_log_room(window);
        self.main_log_rows().len().saturating_sub(room)
    }

    /// F7 у Main log (SH-9.7): пошук у виводі всіх Runs.
    pub(crate) fn main_log_search(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let (from_run, from_line) = match &self.session.shell.main_log_mut().search {
            Some((last, run, line)) if *last == text => (*run, line + 1),
            _ => (0, 0),
        };
        let wanted = text.clone();
        // Без Runner (сесія ще не готова до запусків) шукати нема в чому.
        let work = move |session: mc_session::Session| async move {
            match session.runner() {
                Some(runner) => runner.search(&wanted, from_run, from_line).await.map(Some),
                None => Ok(None),
            }
        };
        // Знайдене — у Main log тієї самої сесії.
        let main_log = self.shell_target(ShellScreen::Runs);
        self.call_result_in(main_log, crate::call::Call::action(), work, move |this, found, window, cx| {
                let found = found.or(|err| {
                    this.modals.error(format!("Cannot search the output\n{err}"));
                    crate::call::Handled::Shown
                });
                let Some(Some(found)) = found else { return };
                match found {
                    Some((run, line)) => {
                        this.session.shell.main_log_mut().search = Some((text, run, line));
                        this.session.shell.main_log_mut().mark = Some(run);
                        let full = this.main_log_full() == Some(run);
                        let folded = !full && this.session.shell.runs.get(run).is_some_and(|r| r.lines() > FOLD && line >= 2 && line < r.lines().saturating_sub(3));
                        if folded {
                            this.view_run_output(run, window, cx);
                        } else {
                            this.main_log_mark(0, cx);
                            // На екран — сам знайдений рядок, а не заголовок запису.
                            // У повному виводі — за номером рядка (R-173):
                            // підвантаження довкола видимого дотягне й сам рядок.
                            let rows = this.main_log_rows();
                            let at = match &rows.full {
                                Some((id, lines)) if *id == run => Some(lines.start + line as usize),
                                _ => rows.rows.iter().position(|row| matches!(row, Row::Output(_, true))).map(|index| rows.place(index)),
                            };
                            if let Some(row) = at {
                                let room = this.main_log_room(window);
                                this.session.shell.main_log_mut().stand(rows.len().saturating_sub(row + 1).saturating_sub(room / 2));
                            }
                        }
                    }
                    None => {
                        this.session.shell.main_log_mut().search = None;
                        this.modals.message("Search", crate::editsearch::NOT_FOUND);
                    }
                }
            },
            window,
            cx,
        );
    }

    /// Показ на екрані: Main log чи Run screen.
    pub(crate) fn render_shell_layer(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        match self.session.shell.shown() {
            Some(ShellScreen::Run(id)) => self.render_run_screen(id, window, cx),
            Some(ShellScreen::Shell(id)) => self.render_shell_screen(id, window, cx),
            _ => self.render_main_log(window, cx),
        }
    }

    /// Screen Shell (SL-5): полотно bash. Prompt над вільним Shell, що його
    /// тримає, стоїть поверх сітки на місці readline — з рядка й стовпця
    /// мітки `B` до кінця рядка (SL-3.5, SL-5.3, DR-293).
    fn render_shell_screen(&self, id: u64, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(shell) = self.session.shell.shells.get(id) else {
            return div().into_any_element();
        };
        let focused = self.focus.is_focused(window) && !self.input_layer().blocked();
        let scrolled = shell.scroll().filter(|scroll| scroll.ready);
        let shift = scrolled.map_or(px(0.), |scroll| scroll.view(&self.metrics).1);
        // Prompt на screen: курсор — його, а не програми.
        let prompt = (scrolled.is_none() && self.prompt_at() == Some(crate::shelllayer::PromptAt::Shell(id))).then(|| shell.prompt_place());
        let (cells, cursor) = match scrolled {
            Some(scroll) => (self.scroll_cells(scroll, self.window_columns(window), self.screen_rows(window), shell.selection()).into_iter().map(|(cell, _)| cell).collect(), None),
            None => shell.drawn().cells(&self.theme.palette, focused && prompt.is_none(), shell.selection()),
        };
        let columns = self.window_columns(window);
        let prompt = prompt.map(|place| {
            // Набране в кілька рядків — блок на всю ширину, із запрошенням на
            // першому (SH-7.13).
            if let Some(block) = self.prompt_block(window) {
                return div()
                    .absolute()
                    .top(self.metrics.line_height * block.top as f32)
                    .left_0()
                    .w_full()
                    .child(self.render_prompt_block(block, columns, focused));
            }
            let col = usize::from(place.col).min(columns.saturating_sub(1));
            div()
                .absolute()
                .top(self.metrics.line_height * f32::from(place.row))
                .left(self.metrics.cell_width * col as f32)
                .w(self.metrics.cell_width * (columns - col) as f32)
                .h(self.metrics.line_height)
                .bg(self.theme.palette.default_bg)
                .child(self.prompt_field(columns - col, focused))
        });
        let line_height = self.metrics.line_height;
        // Блок Prompt під запрошенням не вліз — сітка їде вгору разом із ним.
        let lift = line_height * self.shell_lift(Scroller::Shell(id)) as f32;
        let rows = self.screen_rows(window) + 2;
        let height = line_height * (rows - 2) as f32;
        let grid = div()
            .flex_1()
            .w_full()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(-shift - lift)
                    .w_full()
                    .h(line_height * rows as f32)
                    .child(crate::strip::term_grid(cells, cursor, &self.metrics, &self.theme.palette))
                    // Протягування без Sht — виділення термінала чи звіт
                    // програмі (B-189).
                    .child(mc_widget::screen::record_own_drag()),
            )
            .child(self.terminal_drag_listener(cx))
            .children(prompt)
            .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                if lines != 0. {
                    let at = this.screen_cell(event.position);
                    this.shell_wheel(id, at, crate::scrolling::wheel_delta(event), lines > 0., cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.shell_mouse(id, event.position, Some(event.click_count), event.modifiers.shift, cx);
                    this.terminal_press(Scroller::Shell(id), event.position, height);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                    this.shell_mouse(id, event.position, None, event.modifiers.shift, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) && this.terminal_drag.is_none() {
                    this.shell_drag(id, event.position, event.modifiers.shift, cx);
                }
            }));
        div().size_full().flex().flex_col().bg(self.theme.palette.default_bg).child(grid).into_any_element()
    }

    /// Run screen: полотно.
    fn render_run_screen(&self, id: u64, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(run) = self.session.shell.runs.get(id) else {
            return div().into_any_element();
        };
        let focused = self.focus.is_focused(window) && !self.input_layer().blocked();
        // Прокрутка назад (SH-10.6): рядки буфера, зсунуті на піксель.
        let scrolled = run.scroll().filter(|scroll| scroll.ready);
        let shift = scrolled.map_or(px(0.), |scroll| scroll.view(&self.metrics).1);
        let (cells, cursor) = match scrolled {
            Some(scroll) => (self.scroll_cells(scroll, self.window_columns(window), self.screen_rows(window), run.selection()).into_iter().map(|(cell, _)| cell).collect(), None),
            None => run.canvas().cells(&self.theme.palette, focused, run.selection()),
        };
        let line_height = self.metrics.line_height;
        let rows = self.screen_rows(window) + 2;
        let height = line_height * (rows - 2) as f32;
        let grid = div()
            .flex_1()
            .w_full()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(-shift)
                    .w_full()
                    .h(line_height * rows as f32)
                    .child(crate::strip::term_grid(cells, cursor, &self.metrics, &self.theme.palette))
                    // Протягування без Sht — виділення термінала чи звіт
                    // програмі (B-189).
                    .child(mc_widget::screen::record_own_drag()),
            )
            .child(self.terminal_drag_listener(cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.run_mouse(id, event.position, Some(event.click_count), event.modifiers.shift, cx);
                    this.terminal_press(Scroller::Run(id), event.position, height);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                    this.run_mouse(id, event.position, None, event.modifiers.shift, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) && this.terminal_drag.is_none() {
                    this.run_drag(id, event.position, event.modifiers.shift, cx);
                }
            }))
            .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                if lines != 0. {
                    let at = this.screen_cell(event.position);
                    this.run_wheel(id, at, crate::scrolling::wheel_delta(event), lines > 0., cx);
                }
            }));
        div().size_full().flex().flex_col().bg(self.theme.palette.default_bg).child(grid).into_any_element()
    }

    /// Клітинка екрана під мишею: рядок і колонка.
    pub(crate) fn screen_cell(&self, position: gpui::Point<Pixels>) -> (usize, usize) {
        let (line_height, cell_width) = (f32::from(self.metrics.line_height), f32::from(self.metrics.cell_width));
        ((f32::from(position.y).max(0.) / line_height) as usize, (f32::from(position.x).max(0.) / cell_width) as usize)
    }

    /// Миша на Run screen: звіт програмі, якщо вона просила (на живому екрані й
    /// без Sht), інакше виділення. `clicks` — натиснули й котрий це клік поспіль,
    /// `None` — відпустили.
    pub(crate) fn run_mouse(&mut self, id: u64, position: gpui::Point<Pixels>, clicks: Option<usize>, shift: bool, cx: &mut Context<Self>) {
        let at = self.screen_cell(position);
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        if !shift
            && run.scroll().is_none()
            && let Some(bytes) = run.canvas().mouse_report(at, 0, clicks.is_some(), false)
        {
            run.handle().input(&bytes);
            return;
        }
        self.terminal_select(Scroller::Run(id), position, clicks, cx);
    }

    /// Протягування: виділення до точки під мишею.
    pub(crate) fn run_drag(&mut self, id: u64, position: gpui::Point<Pixels>, shift: bool, cx: &mut Context<Self>) {
        let at = self.screen_cell(position);
        let live_report = self.session.shell.runs.get(id).is_some_and(|run| run.scroll().is_none()) && !shift;
        if live_report
            && let Some(run) = self.session.shell.runs.get(id)
            && let Some(bytes) = run.canvas().mouse_report(at, 0, true, true)
        {
            run.handle().input(&bytes);
            return;
        }
        self.terminal_select_to(Scroller::Run(id), position, cx);
    }

    pub(crate) fn run_wheel(&mut self, id: u64, at: (usize, usize), delta: gpui::ScrollDelta, up: bool, cx: &mut Context<Self>) {
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        let modes = run.canvas().modes;
        let bytes = if let Some(bytes) = run.canvas().mouse_report(at, if up { 64 } else { 65 }, true, false) {
            bytes
        } else if modes.contains(mc_termview::canvas::Modes::ALT_SCREEN) && modes.contains(mc_termview::canvas::Modes::ALTERNATE_SCROLL) {
            let arrow: &[u8] = if modes.contains(mc_termview::canvas::Modes::APP_CURSOR) {
                if up { b"\x1bOA" } else { b"\x1bOB" }
            } else if up {
                b"\x1b[A"
            } else {
                b"\x1b[B"
            };
            arrow.repeat(3)
        } else if !modes.contains(mc_termview::canvas::Modes::ALT_SCREEN) {
            self.scroll_wheel(Scroller::Run(id), delta, cx);
            return;
        } else {
            return;
        };
        run.handle().input(&bytes);
    }
}

/// Видимі рядки Main log: `room` рядків, прокручених на `scroll` угору від кінця.
fn main_log_window(len: usize, room: usize, scroll: usize) -> (usize, usize) {
    let end = len.saturating_sub(scroll.min(len.saturating_sub(room.min(len))));
    (end.saturating_sub(room), end)
}

impl ShellScreen {
    /// Заголовок вікна на екрані Shell layer (SH-11.2).
    pub(crate) fn title(self, shell: &McShell) -> String {
        match self {
            ShellScreen::Runs => "[Runs]".to_string(),
            ShellScreen::Shell(id) => match shell.session.shell.shells.get(id) {
                Some(s) => s.label(&shell.host_facts()),
                None => String::new(),
            },
            // Як у списку екранів (SH-11.2): команда з каталогом, для chat —
            // назва chat і проєкт; в один рядок.
            ShellScreen::Run(id) => match shell.session.shell.runs.get(id) {
                Some(run) => run.chat_label().unwrap_or_else(|| run.label(&shell.host_facts())),
                None => String::new(),
            },
        }
    }
}

/// Вивід Run у Viewer: кольори SGR, а в рядку стану — команда, а не шлях
/// файла виводу в каталозі Opsbox.
fn run_output_request(path: std::path::PathBuf, command: String) -> crate::open::OpenRequest {
    crate::open::OpenRequest::new(
        mc_vfs::VfsPath::Local(path),
        crate::open::Open::Text(Box::new(move |viewer: &mut mc_viewer::Viewer| {
            viewer.ansi = true;
            viewer.command = Some(command);
        })),
    )
}

/// Рядок запрошення з командою на `columns` знакомісць: задовге запрошення
/// (глибокий каталог) скорочується посередині, щоб команду було видно цілою;
/// команду, що й сама не влазить, обрізає кінець рядка. Той самий рядок —
/// рядок команди Run у strip (shell-layer-strip ST-3.4).
pub(crate) fn run_header(prompt: &str, cmd: &str, columns: usize) -> String {
    mc_textfile::column::command_line(prompt, cmd, columns)
}

/// Рядок команди Run клітинками сітки, жирним, як його пише в terminal
/// Opsbox (ST-3.4, DR-436): strip малює ним рядок команди, поки полотно
/// його не має — до першого кадру чи після того, як рядок виїхав (R-134,
/// R-135).
pub(crate) fn run_header_cells(prompt: &str, cmd: &str, columns: usize, palette: &mc_theme::Palette) -> Vec<mc_termview::GridCell> {
    let bold = sgr::Style { flags: sgr::BOLD, ..sgr::Style::default() };
    let mut cells = Vec::new();
    let mut column = 0;
    for c in run_header(prompt, cmd, columns).chars() {
        let width = mc_text::char_width(c).max(1);
        if column + width > columns {
            break;
        }
        cells.push(grid_cell(0, column, &c.to_string(), width == 2, bold, false, palette));
        column += width;
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn заголовок_скорочує_запрошення_а_не_команду() {
        let prompt = "user@host:/very/long/path/to/some/deep/directory$ ";
        assert_eq!(run_header(prompt, "ls", 80), format!("{prompt}ls"));
        let short = run_header(prompt, "echo hello", 40);
        assert!(short.ends_with("echo hello"), "{short}");
        assert_eq!(mc_text::display_width(&short), 40);
    }

    /// ST-10.2, ST-3.4: рядок команди Run у strip — той самий заголовок, що
    /// в записі Runs: довге запрошення скорочується посередині, тож видно і
    /// його початок, і кінець із командою.
    #[test]
    fn рядок_команди_run_як_заголовок_запису() {
        let prompt = "user@host:/very/long/path/to/some/deep/directory$ ";
        let row = run_header(prompt, "ls -l", 30);
        assert!(row.starts_with("user@ho") && row.ends_with("y$ ls -l"), "{row}");
        assert!(row.contains('~'), "{row}");
        assert_eq!(mc_text::display_width(&row), 30);
    }

    #[test]
    fn рядки_журналу_з_повним_виводом() {
        let note = |text: &str| Row::Note(text.into());
        // Дві примітки, вивід на п'ять рядків, ще примітка.
        let log = LogRows { rows: vec![note("a"), note("b"), note("c")], full: Some((7, 2..7)) };
        assert_eq!(log.len(), 8);
        assert_eq!(log.at(1), Some(At::Row(&note("b"))));
        assert_eq!(log.at(2), Some(At::Line(0)));
        assert_eq!(log.at(6), Some(At::Line(4)));
        assert_eq!(log.at(7), Some(At::Row(&note("c"))));
        assert_eq!(log.at(8), None);
        assert_eq!((log.place(1), log.place(2)), (1, 7));
    }

    /// Під рукою і місце, і показане, де б воно не було, з екраном по обидва
    /// боки.
    #[test]
    fn під_рукою_і_місце_і_показане() {
        let lines = 10..1010;
        assert_eq!(log_needs(&lines, 500, 0, 20), 470..530);
        assert_eq!(log_needs(&lines, 500, 60, 20), 410..530, "показане вище за місце");
        assert_eq!(log_needs(&lines, 500, -60, 20), 470..590, "показане нижче за місце");
        assert_eq!(log_needs(&lines, 0, 0, 20), 0..30);
        assert_eq!(log_needs(&lines, 1005, 0, 20), 975..1000);
        assert!(log_needs(&lines, 1100, 0, 20).is_empty());
    }

    /// Позначка Alt-[ не переживає нової команди: новий Run знімає її і
    /// повертає журнал на кінець.
    #[test]
    fn новий_run_знімає_позначку() {
        let mut log = MainLog { scroll: 12, mark: Some(3), ..MainLog::default() };
        log.follow();
        assert_eq!((log.scroll, log.mark), (0, None));
    }
}
