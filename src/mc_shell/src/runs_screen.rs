//! Main log (SPEC §37.8): перший екран Shell layer — усі Runs
//! сесії підряд у вигляді термінала: запрошення з командою, під ним вивід,
//! довгий — згорнутий, крім останнього Run, що скінчився: його видно повністю,
//! рядки підвантажуються там, куди гортають. Унизу — Prompt. Повний вивід — у
//! Viewer.

use gpui::{MouseMoveEvent, MouseUpEvent};
use mc_session::run::RunState;
use mc_termview::canvas::{grid_cell, sgr_cells};
use mc_text::sgr;

use super::*;
use crate::runs::{FOLD, ShellScreen};

/// Стан Main log вікна.
#[derive(Default)]
pub(crate) struct MainLog {
    /// Прокрутка: на скільки рядків угору від кінця.
    pub scroll: usize,
    /// Позначений запис (Alt+[ / Alt+]).
    pub mark: Option<u64>,
    /// Пошук: останній текст і де знайдено.
    pub search: Option<(String, u64, u32)>,
    /// Повний вивід останнього Run, що скінчився: шматок рядків довкола видимого.
    full: Option<Full>,
}

impl MainLog {
    /// Новий Run (SH-9.6): журнал — на кінці, позначка — геть, як позиція
    /// історії Prompt після команди. Alt+[ знову починає з найновішого
    /// запису, F3 без позначки — останній довгий вивід.
    pub(crate) fn follow(&mut self) {
        self.scroll = 0;
        self.mark = None;
    }
}

/// Підвантажений шматок повного виводу Run.
struct Full {
    id: u64,
    /// Рядок виводу `start` — перший у `lines`.
    start: usize,
    lines: Vec<Vec<u8>>,
    loading: bool,
}

/// Буфер повного виводу — не більше стількох екранів рядків.
const FULL_SCREENS: usize = 3;

/// Рядок Main log.
enum Row {
    /// Запрошення й команда; `true` — позначений запис.
    Header(u64, String, String, bool),
    /// Рядок виводу з SGR; `true` — знайдений F7 (SH-9.7).
    Output(Vec<u8>, bool),
    /// Рядок повного виводу, ще не підвантажений: Run і номер рядка.
    Pending(u64, usize),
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
        let room = self.screen_rows(window).saturating_sub(1).max(1);
        let rows = self.main_log_rows();
        let (start, end) = main_log_window(rows.len(), room, self.session.shell.main_log_mut().scroll);
        // Видиме разом з екраном над і під ним.
        let near = start.saturating_sub(room)..(end + room).min(rows.len());
        let missing: Vec<usize> = rows[near].iter().filter_map(|row| match row {
            Row::Pending(run, index) if *run == id => Some(*index),
            _ => None,
        }).collect();
        let (Some(&first), Some(&last)) = (missing.first(), missing.last()) else { return };
        let Some(run) = self.session.shell.runs.get(id) else { return };
        let total = run.lines() as usize;
        let want = room * FULL_SCREENS;
        let middle = (first + last) / 2;
        let from = middle.saturating_sub(want / 2).min(total.saturating_sub(want));
        let count = want.min(total - from);
        let handle = run.handle().clone();
        match self.session.shell.main_log_mut().full.as_mut() {
            Some(full) => full.loading = true,
            None => self.session.shell.main_log_mut().full = Some(Full { id, start: 0, lines: Vec::new(), loading: true }),
        }
        cx.spawn(async move |this, cx| {
            let lines = handle.lines(from as u32, count as u32).await;
            this.update(cx, |this, cx| {
                let lines = match lines {
                    Ok((lines, _)) => lines,
                    Err(err) => {
                        log::warn!("output of run {id}: {err}");
                        if let Some(full) = this.session.shell.main_log_mut().full.as_mut() {
                            full.loading = false;
                        }
                        return;
                    }
                };
                if let Some(full) = this.session.shell.main_log_mut().full.as_mut().filter(|full| full.id == id) {
                    full.start = from;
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

    /// Останній Run, що скінчився, — його вивід повністю (SH-9.5 з PRD 0.31).
    fn main_log_full(&self) -> Option<u64> {
        self.session.shell.runs.list.iter().rev().find(|run| run.finished().is_some()).filter(|run| run.lines() > FOLD && run.has_output()).map(|run| run.id())
    }

    fn main_log_rows(&self) -> Vec<Row> {
        let full = self.main_log_full();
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
            if Some(run.id()) == full {
                let buffer = self.session.shell.main_log().full.as_ref().filter(|f| f.id == run.id());
                for index in 0..run.lines() as usize {
                    let line = buffer.and_then(|f| index.checked_sub(f.start).and_then(|at| f.lines.get(at)));
                    rows.push(match line {
                        Some(line) => Row::Output(line.clone(), found(run.id(), index)),
                        None => Row::Pending(run.id(), index),
                    });
                }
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
                Some(finished) if finished.exit != 0 => rows.push(Row::Note(format!("exit {}", finished.exit))),
                _ => {}
            }
        }
        rows
    }

    /// Main log на весь екран: записи й Prompt унизу.
    pub(crate) fn render_main_log(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let screen_rows = self.screen_rows(window);
        let columns = self.window_columns(window);
        let room = screen_rows.saturating_sub(1);
        let rows = self.main_log_rows();
        let (start, end) = main_log_window(rows.len(), room, self.session.shell.main_log().scroll);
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
        for (row, item) in rows[start..end].iter().enumerate() {
            match item {
                Row::Header(_, prompt, cmd, marked) => plain(&run_header(prompt, cmd, columns), row, sgr::Style { flags: sgr::BOLD, ..sgr::Style::default() }, *marked, &mut cells),
                Row::Output(line, true) => plain(&sgr::strip(line), row, sgr::Style::default(), true, &mut cells),
                Row::Output(line, false) => {
                    sgr_cells(line, row, 0, palette, &mut cells);
                    cells.retain(|cell| cell.row != row || cell.column < columns);
                }
                Row::Fold(id, hidden) => {
                    plain(&format!("… {hidden} lines — F3"), row, dim, false, &mut cells);
                    folds.push((row, *id));
                }
                Row::Note(text) => plain(text, row, dim, false, &mut cells),
                Row::Pending(..) => {}
            }
        }
        let grid = mc_termview::grid_element(cells, None, &self.metrics);
        let line_height = self.metrics.line_height;
        let fold_targets = folds.clone();
        let log = div()
            .relative()
            .w_full()
            .h(line_height * room as f32)
            .bg(palette.default_bg)
            .child(grid.size_full())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let row = (f32::from(event.position.y) / f32::from(line_height)) as usize;
                    if let Some((_, id)) = fold_targets.iter().find(|(r, _)| *r == row) {
                        this.view_run_output(*id, window, cx);
                    }
                }),
            )
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, cx| {
                let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                if lines > 0. {
                    this.session.shell.main_log_mut().scroll = (this.session.shell.main_log_mut().scroll + 3).min(this.main_log_max_scroll(window));
                } else if lines < 0. {
                    this.session.shell.main_log_mut().scroll = this.session.shell.main_log_mut().scroll.saturating_sub(3);
                }
                cx.notify();
            }));
        div().size_full().flex().flex_col().bg(palette.default_bg).child(log).child(self.render_prompt_line(columns)).into_any_element()
    }

    /// Поле Prompt шириною `width`: набраний рядок, кнопка історії, миша
    /// (`input_mouse_callback`); посеред Ctrl+R — підпис пошуку й знайдене.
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
        // Вставка кількох рядків видна цілою й підсвіченою, поки її не
        // виконали чи не прибрали Esc (SH-7.8).
        let line_style = if self.prompt.line().value().contains('\n') { self.theme.input } else { style };
        let history = self.prompt.history_button().is_some();
        let field = self.prompt.line().render_field_with_history(line_style, &self.metrics, width, self.prompt.history_button(), focused);
        // `input_mouse_callback`: клік ставить курсор на знак під мишею, клік
        // по кнопці `[^]` — список історії.
        let this = self.this.clone();
        mc_widget::on_cell_down(field, &self.metrics, move |column, _, _, window, cx| {
            this.update(cx, |shell, cx| {
                if history && column + 3 >= width {
                    shell.command_history_list(&CommandHistory, window, cx);
                } else {
                    shell.prompt.line_mut().click(column);
                }
                cx.notify();
            })
            .ok();
        })
    }

    /// Alt+[ / Alt+] (SH-9.6): позначка на попередній чи наступний запис.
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
        if let Some(row) = rows.iter().position(|row| matches!(row, Row::Header(id, _, _, _) if *id == ids[next])) {
            self.session.shell.main_log_mut().scroll = rows.len().saturating_sub(row + 1).saturating_sub(5);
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
        if let Some(id) = id {
            self.view_run_output(id, window, cx);
        }
    }

    /// Viewer з виводом Run (SH-9.8).
    pub(crate) fn view_run_output(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, command)) = self.run_log(id) else { return };
        self.session.shell.main_log_mut().mark = Some(id);
        self.session.shell.set_viewing(Some(id), false);
        self.leave_terminal(window, cx);
        self.open_file(run_output_request(path, command), window, cx);
        self.session.shell.set_viewing(Some(id), true);
    }

    /// Файл виводу Run і його команда.
    fn run_log(&self, id: u64) -> Option<(std::path::PathBuf, String)> {
        let run = self.session.shell.runs.get(id)?;
        Some((run.log()?.clone(), run.cmd().replace('\n', " ↵ ")))
    }

    /// Alt+[ / Alt+] у Viewer з виводом: вивід попереднього чи наступного Run.
    pub(crate) fn view_run_step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(current) = self.session.shell.viewing_run() else { return false };
        let ids: Vec<u64> = self.session.shell.runs.list.iter().filter(|run| run.log().is_some()).map(|run| run.id()).collect();
        let Some(at) = ids.iter().position(|id| *id == current) else { return false };
        let next = at as isize + delta;
        if next < 0 || next as usize >= ids.len() {
            return true;
        }
        let id = ids[next as usize];
        let Some((path, command)) = self.run_log(id) else { return true };
        self.session.shell.set_viewing(Some(current), false);
        self.close_active(window, cx);
        self.session.shell.set_viewing(Some(id), false);
        self.session.shell.main_log_mut().mark = Some(id);
        self.open_file(run_output_request(path, command), window, cx);
        self.session.shell.set_viewing(Some(id), true);
        true
    }

    /// Прокрутка Main log клавішами.
    pub(crate) fn main_log_key(&mut self, keystroke: &gpui::Keystroke, window: &Window, cx: &mut Context<Self>) -> bool {
        let page = self.screen_rows(window).saturating_sub(2).max(1);
        let max = self.main_log_max_scroll(window);
        let m = &keystroke.modifiers;
        match keystroke.key.as_str() {
            "pageup" if !m.control && !m.alt => self.session.shell.main_log_mut().scroll = (self.session.shell.main_log_mut().scroll + page).min(max),
            "pagedown" if !m.control && !m.alt => self.session.shell.main_log_mut().scroll = self.session.shell.main_log_mut().scroll.min(max).saturating_sub(page),
            "home" if m.control => self.session.shell.main_log_mut().scroll = max,
            "end" if m.control => self.session.shell.main_log_mut().scroll = 0,
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Найбільша прокрутка Main log: перший рядок журналу вгорі екрана.
    /// Інакше Ctrl+Home і колесо за верх давали «мертву зону», з якої PgDn
    /// не виводив.
    fn main_log_max_scroll(&self, window: &Window) -> usize {
        let room = self.screen_rows(window).saturating_sub(1).max(1);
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
                Some(runner) => Some(runner.search(&wanted, from_run, from_line).await),
                None => None,
            }
        };
        // Знайдене — у Main log тієї самої сесії.
        let main_log = self.shell_target(ShellScreen::Runs);
        self.call_result_in(main_log, crate::call::Call::action(), work, move |this, found, window, cx| {
                let Some(found) = found else { return };
                match found {
                    Err(err) => {
                        this.modals.error(format!("Cannot search the output\n{err}"));
                    }
                    Ok(Some((run, line))) => {
                        this.session.shell.main_log_mut().search = Some((text, run, line));
                        this.session.shell.main_log_mut().mark = Some(run);
                        let full = this.main_log_full() == Some(run);
                        let folded = !full && this.session.shell.runs.get(run).is_some_and(|r| r.lines() > FOLD && line >= 2 && line < r.lines().saturating_sub(3));
                        if folded {
                            this.view_run_output(run, window, cx);
                        } else {
                            this.main_log_mark(0, cx);
                            // На екран — сам знайдений рядок, а не заголовок запису.
                            let rows = this.main_log_rows();
                            if let Some(row) = rows.iter().position(|row| matches!(row, Row::Output(_, true))) {
                                let room = this.screen_rows(window).saturating_sub(1).max(1);
                                this.session.shell.main_log_mut().scroll = rows.len().saturating_sub(row + 1).saturating_sub(room / 2);
                            }
                        }
                    }
                    Ok(None) => {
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
        let shift = scrolled.map_or(0., |scroll| scroll.offset);
        // Prompt на screen: курсор — його, а не програми.
        let prompt = (scrolled.is_none() && self.prompt_at() == Some(crate::shelllayer::PromptAt::Shell(id))).then(|| shell.prompt_place());
        let (cells, cursor) = match scrolled {
            Some(scroll) => (self.scroll_cells(scroll, self.window_columns(window), self.screen_rows(window), shell.selection()).into_iter().map(|(cell, _)| cell).collect(), None),
            None => shell.drawn().cells(&self.theme.palette, focused && prompt.is_none(), shell.selection()),
        };
        let columns = self.window_columns(window);
        let prompt = prompt.map(|place| {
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
                    .top(px(-shift))
                    .w_full()
                    .h(line_height * rows as f32)
                    .child(mc_termview::grid_element(cells, cursor, &self.metrics).size_full()),
            )
            .children(prompt)
            .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                if lines != 0. {
                    let at = this.screen_cell(event.position);
                    this.shell_wheel(id, at, event.delta, lines > 0., cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.shell_mouse(id, event.position, true, event.modifiers.shift, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                    this.shell_mouse(id, event.position, false, event.modifiers.shift, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.shell_drag(id, event.position, height, event.modifiers.shift, cx);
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
        let shift = scrolled.map_or(0., |scroll| scroll.offset);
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
                    .top(px(-shift))
                    .w_full()
                    .h(line_height * rows as f32)
                    .child(mc_termview::grid_element(cells, cursor, &self.metrics).size_full()),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.run_mouse(id, event.position, true, event.modifiers.shift, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                    this.run_mouse(id, event.position, false, event.modifiers.shift, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.run_drag(id, event.position, height, event.modifiers.shift, cx);
                }
            }))
            .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                if lines != 0. {
                    let at = this.screen_cell(event.position);
                    this.run_wheel(id, at, event.delta, lines > 0., cx);
                }
            }));
        div().size_full().flex().flex_col().bg(self.theme.palette.default_bg).child(grid).into_any_element()
    }

    /// Клітинка екрана під мишею: рядок і колонка.
    fn screen_cell(&self, position: gpui::Point<Pixels>) -> (usize, usize) {
        let (line_height, cell_width) = (f32::from(self.metrics.line_height), f32::from(self.metrics.cell_width));
        ((f32::from(position.y).max(0.) / line_height) as usize, (f32::from(position.x).max(0.) / cell_width) as usize)
    }

    /// Точка документа під мишею (SH-10.7): у прокрутці — з урахуванням зсуву й
    /// переносів, на живому екрані — з місць рядків кадру.
    fn run_doc_point(&self, id: u64, position: gpui::Point<Pixels>) -> Option<mc_termview::canvas::DocPoint> {
        let run = self.session.shell.runs.get(id)?;
        match run.scroll().filter(|scroll| scroll.ready) {
            Some(scroll) => {
                let shifted = gpui::point(position.x, position.y + px(scroll.offset));
                self.scroll_point(scroll, self.session.shell.runs.size.0 as usize, self.screen_cell(shifted))
            }
            None => run.canvas().point_at(self.screen_cell(position)),
        }
    }

    /// Миша на Run screen: звіт програмі, якщо вона просила (на живому екрані й
    /// без Shift), інакше виділення.
    pub(crate) fn run_mouse(&mut self, id: u64, position: gpui::Point<Pixels>, pressed: bool, shift: bool, cx: &mut Context<Self>) {
        let at = self.screen_cell(position);
        let point = self.run_doc_point(id, position);
        let Some(run) = self.session.shell.runs.get_mut(id) else { return };
        if !shift
            && run.scroll().is_none()
            && let Some(bytes) = run.canvas().mouse_report(at, 0, pressed, false)
        {
            let handle = run.handle().clone();
            cx.spawn(async move |_, _| handle.input(&bytes).await).detach();
            return;
        }
        if pressed {
            run.set_selection(point.map(|p| (p, p)));
        } else if run.selection().is_some_and(|(a, b)| a != b) {
            // Протягування — у PRIMARY, як термінал (I-4.20, B-071); у буфер
            // обміну — лише явна команда копіювання.
            self.copy_selection(id, true, cx);
        } else {
            run.set_selection(None);
        }
        cx.notify();
    }

    /// Протягування: виділення до точки під мишею; за краєм вікна — гортання.
    pub(crate) fn run_drag(&mut self, id: u64, position: gpui::Point<Pixels>, height: Pixels, shift: bool, cx: &mut Context<Self>) {
        let at = self.screen_cell(position);
        let live_report = self.session.shell.runs.get(id).is_some_and(|run| run.scroll().is_none()) && !shift;
        if live_report
            && let Some(run) = self.session.shell.runs.get(id)
            && let Some(bytes) = run.canvas().mouse_report(at, 0, true, true)
        {
            let handle = run.handle().clone();
            cx.spawn(async move |_, _| handle.input(&bytes).await).detach();
            return;
        }
        if position.y < px(0.) {
            self.run_scroll_wheel(id, gpui::ScrollDelta::Pixels(gpui::point(px(0.), self.metrics.line_height)), cx);
        } else if position.y > height {
            self.run_scroll_wheel(id, gpui::ScrollDelta::Pixels(gpui::point(px(0.), -self.metrics.line_height)), cx);
        }
        let point = self.run_doc_point(id, position);
        if let Some(run) = self.session.shell.runs.get_mut(id)
            && let (Some((start, _)), Some(point)) = (run.selection(), point)
        {
            run.set_selection(Some((start, point)));
            cx.notify();
        }
    }

    /// Виділене — у буфер обміну (SH-10.7): текст береться з документа. Рядки,
    /// що цілком на полотні чи в буфері прокрутки, — звідти, решта — `Run.lines`.
    /// Логічний рядок — без `\n` усередині, пробіли в кінці — геть.
    pub(crate) fn copy_selection(&mut self, id: u64, primary: bool, cx: &mut Context<Self>) {
        let Some(run) = self.session.shell.runs.get(id) else { return };
        let Some((a, b)) = run.selection() else { return };
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let mut known = run.canvas().line_texts();
        if let Some(scroll) = run.scroll() {
            for (index, line) in scroll.lines.iter().enumerate() {
                known.entry(scroll.start + index).or_insert_with(|| mc_text::sgr::strip(line));
            }
        }
        let missing = (start.line..=end.line).any(|line| !known.contains_key(&line));
        let handle = run.handle().clone();
        cx.spawn(async move |_, cx| {
            if missing {
                let (lines, _) = handle.lines(start.line as u32, (end.line - start.line + 1) as u32).await.unwrap_or_else(|err| {
                    log::warn!("run lines for copy: {err}");
                    Default::default()
                });
                for (index, line) in lines.iter().enumerate() {
                    known.entry(start.line + index).or_insert_with(|| mc_text::sgr::strip(line));
                }
            }
            let mut out = Vec::new();
            for line in start.line..=end.line {
                let text = known.get(&line).cloned().unwrap_or_default();
                let chars: Vec<char> = text.chars().collect();
                let from = if line == start.line { start.ch.min(chars.len()) } else { 0 };
                let to = if line == end.line { (end.ch + 1).min(chars.len()) } else { chars.len() };
                let piece: String = chars[from..to.max(from)].iter().collect();
                out.push(piece.trim_end().to_string());
            }
            let text = out.join("\n");
            if !text.is_empty() {
                cx.update(|cx| {
                    if primary {
                        cx.write_to_primary(gpui::ClipboardItem::new_string(text));
                    } else {
                        mc_clipboard::write_text(text, cx);
                    }
                });
            }
        })
        .detach();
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
            self.run_scroll_wheel(id, delta, cx);
            return;
        } else {
            return;
        };
        let handle = run.handle().clone();
        cx.spawn(async move |_, _| handle.input(&bytes).await).detach();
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
    let (prompt_width, cmd_width) = (mc_text::display_width(prompt), mc_text::display_width(cmd));
    if prompt_width + cmd_width <= columns {
        return format!("{prompt}{cmd}");
    }
    // Запрошенню лишається хоч трохи: `user@host:…dir$ ` має бути впізнаваним.
    let room = columns.saturating_sub(cmd_width).max(PROMPT_MIN.min(prompt_width));
    format!("{}{cmd}", mc_text::truncate_middle(prompt, room))
}

/// Найменше знакомісць запрошення в заголовку запису.
const PROMPT_MIN: usize = 16;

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

    /// Позначка Alt+[ не переживає нової команди: новий Run знімає її і
    /// повертає журнал на кінець.
    #[test]
    fn новий_run_знімає_позначку() {
        let mut log = MainLog { scroll: 12, mark: Some(3), ..MainLog::default() };
        log.follow();
        assert_eq!((log.scroll, log.mark), (0, None));
    }
}
