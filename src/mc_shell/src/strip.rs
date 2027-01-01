//! Strip (bigjob shell-layer-strip, ST-2, ST-3): нижні рядки вікна в Code
//! layer. Вікно ділиться, а не накладається: екран Code layer (Panels, Viewer,
//! Editor, Diff) згори, strip знизу, а висоту strip замовляє Shell layer
//! (`ShellLayer::strip_rows`). Strip у спокої — рядок Prompt під Panels і
//! рядок-повідомлення про питання Run (ST-3.3); з командою — її рядки з
//! полотна terminal, а в Run ще й рядок команди згори (ST-3.4); у паузі —
//! рядки скінченої команди й рядок спокою під ними (ST-5.2). Тут же вікно
//! виконує переходи Shell layer (`Go`) і повертає з паузи першою клавішею
//! (ST-3.7, ST-5.3).

use gpui::{MouseMoveEvent, MouseUpEvent};
use mc_termview::canvas::Canvas;

use super::*;
use crate::runs::ShellScreen;
use crate::shelllayer::{Go, Key, Room, StripState};

impl McShell {
    /// Strip заввишки `rows` під екраном Code layer; нуль рядків — нічого
    /// (ST-2.2). Рядки команди притиснуті донизу, рядок спокою — нижній.
    pub(crate) fn render_strip(&self, columns: usize, rows: usize, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if rows == 0 {
            return None;
        }
        let room = self.strip_room_in(window);
        let state = self.session.shell.strip_state();
        // Рядок спокою: у спокої й у паузі (ST-3.5); поки команда працює,
        // його нема — Prompt схований (ST-7.3).
        let rest = match state {
            StripState::Command(_) => 0,
            StripState::Rest | StripState::Pause(_) => room.rest(self.session.shell.question_notice().is_some()).min(rows),
        };
        let terminal = match state {
            StripState::Rest => None,
            StripState::Command(screen) => self.render_command_rows(screen, rows, room.rows.saturating_sub(rows), window, cx),
            StripState::Pause(screen) => {
                // Для Shell рядок спокою під Panels — його нове запрошення
                // (ST-3.5): рядки полотна — без нього, бо його місце займає
                // Prompt.
                let new_prompt = matches!(screen, ShellScreen::Shell(_)) && room.code.prompt_row();
                self.render_pause_rows(screen, rows - rest, new_prompt, cx)
            }
        };
        let rest = (rest > 0).then(|| self.render_rest_line(columns, room, window));
        Some(
            div()
                .w_full()
                .h(self.metrics.line_height * rows as f32)
                .flex()
                .flex_col()
                .justify_end()
                .overflow_hidden()
                .children(terminal)
                .children(rest)
                .into_any_element(),
        )
    }

    /// Рядок спокою (ST-3.3): під Panels — рядок Prompt; під Viewer, Editor
    /// і без Command prompt — рядок-повідомлення про питання Run.
    fn render_rest_line(&self, columns: usize, room: Room, window: &Window) -> AnyElement {
        if room.code.prompt_row() {
            return self.render_prompt_line(columns, window);
        }
        self.render_question_notice(columns).unwrap_or_else(|| div().into_any_element())
    }

    /// Рядок-повідомлення про питання Run (ST-3.3): текст питання і `? waits`
    /// (SH-8.5a), без поля відповіді — набір належить екрану над strip, а
    /// відповідають у terminal (Ctl-o, F2).
    fn render_question_notice(&self, columns: usize) -> Option<AnyElement> {
        let run = self.session.shell.runs.get(self.session.shell.question_notice()?)?;
        let question = run.facts().asking()?.to_string();
        let style = self.theme.commandline;
        let mark = " ? waits ";
        let mark_width = mc_text::display_width(mark);
        let width = mc_text::display_width(&question).min(columns.saturating_sub(mark_width));
        let shown = mc_text::truncate_left(&question, width);
        Some(
            div()
                .flex()
                .h(self.metrics.line_height)
                .bg(style.bg)
                .child(self.text(shown, mc_theme::Style::new(self.theme.palette.black, self.theme.palette.yellow), Some(width)))
                .child(div().flex_1())
                .child(self.text(mark.to_string(), mc_theme::Style::new(self.theme.palette.gray, style.bg), Some(mark_width)))
                .into_any_element(),
        )
    }

    /// Низ current screen у рядку спокою, поки бекенд Prompt зайнятий
    /// (ST-3.3, SL-7.1): один рядок полотна — рядок курсора, а на
    /// альтернативному екрані останній, — не ширший за `width`. Для screen
    /// Shell і Run screen код один; Runs полотна не має — лише підказка.
    fn current_screen_row(&self, width: usize) -> Option<AnyElement> {
        let canvas = match self.session.shell.last()? {
            ShellScreen::Shell(id) => self.session.shell.shells.get(id)?.canvas(),
            ShellScreen::Run(id) => self.session.shell.runs.get(id)?.canvas(),
            ShellScreen::Runs => return None,
        };
        let row = rest_row(canvas);
        let (cells, _) = canvas.cells(&self.theme.palette, false, None);
        let cells: Vec<mc_termview::GridCell> = cells
            .into_iter()
            .filter(|cell| cell.row == row && cell.column < width)
            .map(|mut cell| {
                cell.row = 0;
                cell
            })
            .collect();
        Some(
            div()
                .w(self.metrics.cell_width * width as f32)
                .h(self.metrics.line_height)
                .bg(self.theme.palette.default_bg)
                .child(term_grid(cells, None, &self.metrics, &self.theme.palette))
                .into_any_element(),
        )
    }

    /// Рядки команди, поки людина в terminal у strip (ST-3.4, ST-4.2): низ
    /// полотна заввишки `rows`, з курсором програми; миша — як на полотні
    /// screen (ST-7.4). `top` — рядок вікна, з якого strip починається.
    fn render_command_rows(&self, screen: ShellScreen, rows: usize, top: usize, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let focused = self.focus.is_focused(window) && !self.input_layer().blocked();
        let id = match screen {
            ShellScreen::Shell(id) => id,
            ShellScreen::Run(id) => return self.render_run_rows(id, rows, Some(top), focused, cx),
            ShellScreen::Runs => return None,
        };
        let shell = self.session.shell.shells.get(id)?;
        let range = shell.command_rows().rows;
        let (grid, first) = self.canvas_rows(&shell.drawn(), range, rows, focused, shell.selection());
        // Клітинка полотна під мишею: рядок strip — рядок полотна від
        // першого показаного.
        let shift = self.metrics.line_height * (top as f32 - first as f32);
        let canvas_point = move |position: gpui::Point<Pixels>| gpui::point(position.x, position.y - shift);
        Some(
            grid.on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                if lines == 0. {
                    return;
                }
                // Прокрутки буфера strip не показує: колесо — лише програмі,
                // що просила звіти миші.
                let at = this.screen_cell_at(canvas_point(event.position));
                let asked = this.session.shell.shells.get(id).is_some_and(|shell| shell.canvas().mouse_report(at, 64, true, false).is_some());
                if asked {
                    this.shell_wheel(id, at, event.delta, lines > 0., cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.shell_mouse(id, canvas_point(event.position), Some(event.click_count), event.modifiers.shift, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                    this.shell_mouse(id, canvas_point(event.position), None, event.modifiers.shift, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.shell_drag(id, canvas_point(event.position), event.modifiers.shift, cx);
                }
            }))
            .into_any_element(),
        )
    }

    /// Рядки скінченої команди в паузі (ST-5.2, ST-5.5): низ, що влазить у
    /// `rows`. `new_prompt` — без рядка нового запрошення Shell: його місце
    /// займає рядок спокою з Prompt.
    fn render_pause_rows(&self, screen: ShellScreen, rows: usize, new_prompt: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        if rows == 0 {
            return None;
        }
        let id = match screen {
            ShellScreen::Shell(id) => id,
            ShellScreen::Run(id) => return self.render_run_rows(id, rows, None, false, cx),
            ShellScreen::Runs => return None,
        };
        let shell = self.session.shell.shells.get(id)?;
        let range = shell.command_rows().rows;
        let range = range.start..range.end.saturating_sub(usize::from(new_prompt)).max(range.start);
        let (grid, _) = self.canvas_rows(shell.canvas(), range, rows, false, shell.selection());
        Some(grid.into_any_element())
    }

    /// Run у strip (ST-3.4, ST-12.6): рядок команди — верхній рядок полотна,
    /// його пише в terminal Opsbox (B-167), — і під ним нижні рядки полотна,
    /// разом `rows` рядків; рядок команди лишається першим, хоч би що не
    /// влазило (ST-3.5). Полотна без кадру чи з рядком команди, що виїхав
    /// (`escaped`), рядок команди — з даних запуску (`run_header`), а під
    /// ним — полотно від верху (R-134, R-135).
    /// `top` — рядок вікна, з якого strip починається, поки людина в
    /// terminal: тоді миша — як на полотні Run screen (ST-7.4).
    fn render_run_rows(&self, id: u64, rows: usize, top: Option<usize>, focused: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let run = self.session.shell.runs.get(id)?;
        let command = run.command_rows();
        let range = command.rows;
        let own = range.is_empty() || command.escaped;
        let header = if own {
            let columns = if run.canvas().cols > 0 { run.canvas().cols } else { usize::from(self.session.shell.runs.size.0) };
            let cells = crate::runs_screen::run_header_cells(run.prompt(), run.shown_cmd(), columns, &self.theme.palette);
            div().w_full().h(self.metrics.line_height).bg(self.theme.palette.default_bg).child(term_grid(cells, None, &self.metrics, &self.theme.palette)).into_any_element()
        } else {
            let (header, _) = self.canvas_rows(run.canvas(), range.start..(range.start + 1).min(range.end), 1, false, None);
            div().w_full().h(self.metrics.line_height).child(header).into_any_element()
        };
        let body = rows.saturating_sub(1);
        let range = if own { range } else { (range.start + 1).min(range.end)..range.end };
        if body == 0 || range.is_empty() {
            return Some(header);
        }
        let (grid, first) = self.canvas_rows(run.canvas(), range, body, focused, run.selection());
        let grid = match top {
            Some(top) => {
                // Клітинка полотна під мишею: під рядком команди — рядок
                // полотна від першого показаного.
                let shift = self.metrics.line_height * (top as f32 + 1. - first as f32);
                let canvas_point = move |position: gpui::Point<Pixels>| gpui::point(position.x, (position.y - shift).max(px(0.)));
                grid.on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                    let lines = event.delta.pixel_delta(px(20.)).y / px(20.);
                    if lines == 0. {
                        return;
                    }
                    // Прокрутки буфера strip не показує: колесо — лише програмі,
                    // що просила звіти миші.
                    let at = this.screen_cell_at(canvas_point(event.position));
                    let asked = this.session.shell.runs.get(id).is_some_and(|run| run.canvas().mouse_report(at, 64, true, false).is_some());
                    if asked {
                        this.run_wheel(id, at, event.delta, lines > 0., cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.run_mouse(id, canvas_point(event.position), Some(event.click_count), event.modifiers.shift, cx);
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                        this.run_mouse(id, canvas_point(event.position), None, event.modifiers.shift, cx);
                    }),
                )
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.run_drag(id, canvas_point(event.position), event.modifiers.shift, cx);
                    }
                }))
                .into_any_element()
            }
            None => grid.into_any_element(),
        };
        Some(div().w_full().flex().flex_col().child(header).child(grid).into_any_element())
    }

    /// Рядки полотна `range` — нижні `rows` з них — елементом сітки і
    /// перший показаний рядок полотна.
    fn canvas_rows(&self, canvas: &Canvas, range: std::ops::Range<usize>, rows: usize, focused: bool, selection: Option<mc_termview::canvas::Selection>) -> (gpui::Stateful<Div>, usize) {
        let first = range.end.saturating_sub(rows).max(range.start);
        let (cells, cursor) = canvas.cells(&self.theme.palette, focused, selection);
        let mut shown = Vec::new();
        let mut shown_cursor = None;
        for (index, mut cell) in cells.into_iter().enumerate() {
            if cell.row < first || cell.row >= range.end {
                continue;
            }
            if cursor.is_some_and(|(_, at)| at == index) {
                shown_cursor = cursor.map(|(shape, _)| (shape, shown.len()));
            }
            cell.row -= first;
            shown.push(cell);
        }
        let height = range.end - first;
        let grid = div()
            .id("strip-terminal")
            .w_full()
            .h(self.metrics.line_height * height as f32)
            .bg(self.theme.palette.default_bg)
            .child(term_grid(shown, shown_cursor, &self.metrics, &self.theme.palette))
            // Протягування без Sht — виділення термінала чи звіт програмі
            // (B-189).
            .child(mc_widget::screen::record_own_drag());
        (grid, first)
    }

    /// Клітинка вікна під точкою: рядок і колонка.
    fn screen_cell_at(&self, position: gpui::Point<Pixels>) -> (usize, usize) {
        let (line_height, cell_width) = (f32::from(self.metrics.line_height), f32::from(self.metrics.cell_width));
        ((f32::from(position.y).max(0.) / line_height) as usize, (f32::from(position.x).max(0.) / cell_width) as usize)
    }

    /// Рядок Prompt: під Panels і внизу Main log; питання програми — на його
    /// місці (SH-8.8). Набране в кілька рядків — блоком (SH-7.13).
    pub(crate) fn render_prompt_line(&self, columns: usize, window: &Window) -> AnyElement {
        let style = self.theme.commandline;
        // Курсор один — там, куди йде набір (SH-7.10): над діалогом, меню чи
        // швидким пошуком курсора Prompt нема.
        let focused = match self.input_layer().top() {
            crate::input::InputLayer::Panels | crate::input::InputLayer::Question | crate::input::InputLayer::Runs => true,
            crate::input::InputLayer::Modal => self.modals.top_dialog().is_some_and(|dialog| dialog.types_into_prompt()),
            _ => false,
        };
        if let Some(block) = self.prompt_block(window) {
            return self.render_prompt_block(block, columns, focused);
        }
        if let Some(question) = self.question_text() {
            let width = mc_text::display_width(&question).min(columns.saturating_sub(8));
            let shown = mc_text::truncate_left(&question, width);
            return div()
                .flex()
                .h(self.metrics.line_height)
                .bg(style.bg)
                .child(self.text(shown, mc_theme::Style::new(self.theme.palette.black, self.theme.palette.yellow), Some(width)))
                .child(self.prompt.answer().render_field(style, &self.metrics, columns.saturating_sub(width), focused))
                .into_any_element();
        }
        // Ctl-r (B-120): підпис пошуку на місці запрошення, знайдене — в полі.
        if let Some((label, found)) = self.prompt.search_line() {
            let width = mc_text::display_width(&label).min(columns.saturating_sub(8));
            let shown = mc_text::truncate_left(&label, width);
            return div()
                .flex()
                .h(self.metrics.line_height)
                .bg(style.bg)
                .child(self.text(shown, style, Some(width)))
                .child(Input::new(found, 200).render_field(style, &self.metrics, columns.saturating_sub(width), focused))
                .into_any_element();
        }
        // Бекенд Prompt зайнятий (Shell виконує команду) чи holder порожній:
        // Prompt схований, у рядку — низ current screen і тьмяна підказка
        // FreshPrompt з клавішею з keymap (SL-7.1, ST-3.3, SPEC key-place
        // KP-2.7). Та сама умова, що й шар Prompt у стеку вводу (R-19).
        if !self.session.shell.prompt_free() {
            let hint = match crate::keyplace::key(&FreshPrompt, &self.screen_place()) {
                Some(key) => format!(" {key} fresh prompt "),
                None => " FreshPrompt ".to_string(),
            };
            let hint_width = mc_text::display_width(&hint);
            // `? waits` — і тут, ліворуч від підказки: зайнятий бекенд Prompt
            // не робить Run, що чекає, менш помітним (SH-8.5a, R-202).
            let mark = self.prompt_mark();
            let mark_width = mark.map_or(0, mc_text::display_width);
            return div()
                .flex()
                .h(self.metrics.line_height)
                .bg(style.bg)
                .children(self.current_screen_row(columns.saturating_sub(hint_width + mark_width)))
                .child(div().flex_1())
                .children(mark.map(|mark| self.waits_text(mark)))
                .child(self.text(hint, mc_theme::Style::new(self.theme.palette.gray, style.bg), Some(hint_width)))
                .into_any_element();
        }
        let mark = self.prompt_mark();
        let mark_width = mark.map_or(0, mc_text::display_width);
        // Бекенд — Shell: рядок мітки `B` його screen, запрошення намалював
        // bash, Prompt — після нього (SL-3.5, SL-7.1, DR-293). Parent shell —
        // запрошення, складене локально (SL-5.3, §26.1).
        let (prefix, prefix_width) = match self.session.shell.holder() {
            Some(crate::shelllayer::Backend::Shell(id)) => match self.shell_prompt_prefix(id, columns) {
                Some(prefix) => prefix,
                None => (div().into_any_element(), 0),
            },
            _ => {
                let prompt = self.displayed_prompt(columns);
                let width = mc_text::display_width(&prompt);
                (self.text(prompt, style, None), width)
            }
        };
        let width = columns.saturating_sub(prefix_width + mark_width);
        div()
            .flex()
            .h(self.metrics.line_height)
            .bg(style.bg)
            .child(prefix)
            .child(self.prompt_field(width, focused))
            .children(mark.map(|mark| self.waits_text(mark)))
            .into_any_element()
    }

    /// Запрошення bash у рядку мітки `B` Shell (SL-3.5): клітинки сітки до
    /// стовпця мітки — елемент і його ширина.
    pub(crate) fn shell_prompt_prefix(&self, id: u64, columns: usize) -> Option<(AnyElement, usize)> {
        let shell = self.session.shell.shells.get(id)?;
        let place = shell.prompt_place();
        let (row, col) = (usize::from(place.row), usize::from(place.col).min(columns));
        let (cells, _) = shell.canvas().cells(&self.theme.palette, false, None);
        let cells: Vec<mc_termview::GridCell> = cells
            .into_iter()
            .filter(|cell| cell.row == row && cell.column < col)
            .map(|mut cell| {
                cell.row = 0;
                cell
            })
            .collect();
        let element = div()
            .w(self.metrics.cell_width * col as f32)
            .h(self.metrics.line_height)
            .bg(self.theme.palette.default_bg)
            .child(term_grid(cells, None, &self.metrics, &self.theme.palette))
            .into_any_element();
        Some((element, col))
    }

    /// Скільки рядків від низу вікна до написів, що стоять унизу (дзвінок
    /// Run, повідомлення синхронізації конфігу, диктування): у Code layer —
    /// до верху strip, щоб не закривати його рядків (ST-2.3). У Shell layer
    /// strip нема (ST-2.5), і написи стоять над нижнім рядком screen, як і
    /// досі: там Prompt Runs, а коли він на кілька рядків — над ним усім.
    pub(crate) fn notice_rows(&self, window: &Window) -> usize {
        if self.session.shell.shown().is_some() {
            let rows = self.screen_rows(window);
            self.prompt_block(window).filter(|block| block.top + block.rows == rows).map_or(1, |block| block.rows)
        } else {
            self.strip_rows(window)
        }
    }

    /// Вікно виконує перехід Shell layer (ST-3.7): screen на весь екран,
    /// повернення в Code layer — разом із фокусом; висоту strip бере кадр.
    pub(crate) fn apply_go(&mut self, go: Go, cx: &mut Context<Self>) {
        match go {
            Go::Stay => return,
            // Людина в terminal у strip: клавіатура — йому (ST-7.1).
            Go::Strip | Go::Trail => {}
            Go::Show(screen) => self.show_shell_screen(screen),
            // Code layer сам пам'ятає свій екран (ST-3.2).
            Go::Code => {
                self.session.shell.hide();
            }
        }
        // Фокус іде за показаним сам (`settle`, RH-2.1).
        cx.notify();
    }

    /// Перша клавіша чи клік у паузі (ST-5.3, ST-5.4). Пауза в strip —
    /// strip у спокої, а клавіша діє вже над ним (`false`: не з'їдена).
    /// Пауза на весь екран — людина в `back`, а клавіша — новому кадру з
    /// новим контекстом keymap (`true`).
    pub(crate) fn release_pause(&mut self, cx: &mut Context<Self>) -> bool {
        if self.input_layer().blocked() {
            return false;
        }
        // Run screen зникає разом із паузою, запис лягає в Runs (ST-5.4), а
        // Run, якого більше не тримає ніхто, відпускається — `settle_runs`
        // (RH-1.2); screen Shell лишається.
        let go = match self.session.shell.first_key() {
            Key::Pass => return false,
            Key::Released { go, .. } => go,
        };
        if go == Go::Stay {
            cx.notify();
            return false;
        }
        self.apply_go(go, cx);
        true
    }

    /// Клік по екрану Code layer над strip з командою (ST-7.4): людина —
    /// туди, як Ctl-o, і клік діє там.
    pub(crate) fn leave_strip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.session.shell.strip_state(), StripState::Command(_)) {
            self.leave_terminal(window, cx);
        }
    }
}

/// Рядок полотна, що визирає в рядку спокою (SL-7.1, ST-3.3): рядок
/// курсора, а на альтернативному екрані — останній.
pub(crate) fn rest_row(canvas: &Canvas) -> usize {
    if canvas.modes.contains(mc_termview::canvas::Modes::ALT_SCREEN) {
        canvas.rows.saturating_sub(1)
    } else {
        canvas.cursor.0
    }
}

/// Рядки термінала поза його екраном (strip, Runs): малюнок і ті самі
/// клітинки в сітці екрана, щоб Sht-виділення брало видимий текст
/// (I-4.25, grid-twin GT-1.1).
pub(crate) fn term_grid(cells: Vec<mc_termview::GridCell>, cursor: Option<(mc_termview::CursorShape, usize)>, metrics: &mc_text::TextMetrics, palette: &mc_theme::Palette) -> Div {
    let recorded = cells
        .iter()
        .map(|cell| mc_widget::screen::RecordedCell {
            row: cell.row,
            column: cell.column,
            text: cell.text.clone(),
            width: if cell.wide { 2 } else { 1 },
            colors: (cell.fg, cell.bg),
        })
        .collect();
    div()
        .relative()
        .size_full()
        .child(mc_widget::screen::record_cells(recorded, (palette.default_fg, palette.default_bg)))
        .child(mc_termview::grid_element(cells, cursor, metrics).size_full())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shells::tests::canvas;

    /// ST-10.1, «рядок спокою при зайнятому бекенді»: один рядок — рядок
    /// курсора current screen, а на альтернативному екрані — останній; для
    /// screen Shell і Run screen однаково — це одне полотно і одна функція.
    #[test]
    fn рядок_спокою_при_зайнятому_бекенді() {
        let rows = [(1, 0, "$ make"), (2, 0, "cc a.c"), (3, 0, "cc b.c"), (4, 0, ""), (5, 0, "")];
        assert_eq!(rest_row(&canvas(&rows, 2, false)), 2, "рядок курсора");
        assert_eq!(rest_row(&canvas(&rows, 2, true)), 4, "альтернативний екран — останній рядок");
    }
}
