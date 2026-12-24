//! Прокрутка Run screen і screen Shell назад (SPEC §37 SH-10.6): буфер логічних
//! рядків довкола видимого місця — близько трьох екранів, — що підвантажується у
//! фоні з Opsbox (`Run.lines`) у той бік, куди гортають: колесо не чекає мережі, бо
//! сусідні рядки вже тут. Рух — спільний (SPEC GL-5.2).

use mc_scroll::Glide;

use crate::scrolling::{DRAG_EVERY, Shift, above, drag_rows, paces};
use std::collections::VecDeque;

use super::*;

/// Підкачка рядків бекенда: `Run.lines` чи `Shell.lines`.
type Fetch = Box<dyn Fn(u64, u32) -> futures::future::LocalBoxFuture<'static, mc_vfs::VfsResult<mc_session::run::DocLines>>>;

/// Що прокручуємо: Run screen чи screen Shell (shell-layer SL-5). Буфер і
/// кадри — спільні; різниця лише в тому, звідки брати рядки й стан.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Scroller {
    Run(u64),
    Shell(u64),
}

/// Прокрутка Run screen.
#[derive(Default)]
pub(crate) struct RunScroll {
    /// Буфер: логічний рядок `start` — перший. Номери — документа: наскрізні,
    /// поки Run працює, і рядки файла виводу скінченого (DR-431).
    pub start: usize,
    pub lines: VecDeque<Vec<u8>>,
    /// Висота кожного рядка буфера в екранних рядках (перенос на ширину вікна).
    heights: VecDeque<usize>,
    /// Номери, що є, — `first..end` з останньої відповіді Opsbox.
    pub first: usize,
    pub end: usize,
    /// Місце: рядок буфера, що згори, і екранний рядок у ньому — довгий рядок із
    /// переносом буває вищий за екран.
    top: (usize, usize),
    /// Місце — живий екран; показане доїжджає до нього рядками буфера.
    live: bool,
    glide: Glide,
    /// Зсув, для якого буфер ще не прийшов.
    owed: Option<Shift>,
    /// Буфер ще не прийшов уперше.
    pub ready: bool,
    loading: bool,
    /// Ширина, на яку пораховано висоти.
    columns: usize,
}

impl RunScroll {
    fn height(&self, line: usize) -> usize {
        self.heights.get(line - self.start).copied().unwrap_or(1)
    }

    /// Номер за останнім рядком буфера.
    fn buffer_end(&self) -> usize {
        self.start + self.lines.len()
    }

    /// Висоти рядків — на ширину `columns`.
    fn measure(&mut self, columns: usize) {
        self.columns = columns.max(1);
        let columns = self.columns;
        self.heights = self.lines.iter().map(|line| wrapped_height(line, columns)).collect();
    }

    /// Місце на `by` екранних рядків далі (мінус — назад) у межах буфера й скільки
    /// рядків пройдено.
    fn walked(&self, (mut line, mut row): (usize, usize), by: i64) -> ((usize, usize), i64) {
        let mut left = by.unsigned_abs() as usize;
        if by < 0 {
            while left > row && line > self.start {
                left -= row + 1;
                line -= 1;
                row = self.height(line) - 1;
            }
            let step = left.min(row);
            return ((line, row - step), by + (left - step) as i64);
        }
        while line < self.buffer_end() && left >= self.height(line) - row {
            left -= self.height(line) - row;
            (line, row) = (line + 1, 0);
        }
        if line < self.buffer_end() {
            (row, left) = (row + left, 0);
        }
        ((line, row), by - left as i64)
    }

    /// Місце живого екрана: до кінця буфера — `filled` зайнятих рядків
    /// (`Canvas::filled`).
    fn bottom(&self, filled: usize) -> (usize, usize) {
        self.walked((self.buffer_end(), 0), -(filled as i64)).0
    }

    /// Екранних рядків між двома місцями буфера.
    fn rows_between(&self, from: (usize, usize), to: (usize, usize)) -> i64 {
        let above = |place: (usize, usize)| (self.start..place.0.min(self.buffer_end())).map(|line| self.height(line)).sum::<usize>() + place.1;
        above(to) as i64 - above(from) as i64
    }

    /// Веде місце на `by` рядків. Повертає пройдене й чи є далі рядки, яких буфер
    /// ще не має.
    fn lead(&mut self, by: i64, filled: usize) -> (i64, bool) {
        let bottom = self.bottom(filled);
        let room = if by > 0 { self.rows_between(self.top, bottom).max(0) } else { i64::MAX };
        let (top, moved) = self.walked(self.top, by.min(room));
        self.top = top;
        let more = if by < 0 { self.start > self.first } else { self.buffer_end() < self.end };
        // Низ буфера — низ виводу: далі живий екран.
        self.live = self.buffer_end() >= self.end && self.rows_between(self.top, bottom) <= 0;
        (moved, more)
    }

    /// Зсув людини: рядки, яких буфер ще не має, чекають, поки прийдуть (GL-4.4).
    /// Рука передумала — недогорнуте забуто.
    fn shift(&mut self, shift: Shift, filled: usize) {
        let owed = self.owed.take().map(Shift::rows).filter(|owed| owed * shift.rows() >= 0.);
        if !self.ready || owed.is_some() {
            self.owed = Some(shift.of(owed.unwrap_or_default() + shift.rows()));
            return;
        }
        let mut glide = std::mem::take(&mut self.glide);
        shift.apply(&mut glide, |by| {
            let (moved, more) = self.lead(by, filled);
            self.owed = (more && by != moved).then(|| shift.of((by - moved) as f64));
            moved
        });
        self.glide = glide;
        self.keep(filled);
    }

    /// Показане — у межах буфера (GL-4.4).
    fn keep(&mut self, filled: usize) {
        let back = self.rows_between((self.start, 0), self.top);
        let ahead = self.rows_between(self.top, self.bottom(filled));
        self.glide.limit(back as f64, ahead.max(0) as f64);
    }

    /// Показане: екранний рядок, що згори, і скільки пікселів його вже за краєм.
    pub fn view(&self, metrics: &mc_text::TextMetrics) -> ((usize, usize), gpui::Pixels) {
        let (up, over) = above(&self.glide, metrics);
        (self.walked(self.top, -up).0, over)
    }

    /// Рядки буфера від видимого верху; перший — з екранним рядком, з якого він
    /// починає екран.
    fn shown_lines(&self, metrics: &mc_text::TextMetrics) -> impl Iterator<Item = (usize, &Vec<u8>, i64)> {
        let ((line, row), _) = self.view(metrics);
        let mut at = -(row as i64);
        self.lines.iter().enumerate().skip(line - self.start).map(move |(index, text)| {
            let number = self.start + index;
            let top = at;
            at += self.height(number) as i64;
            (number, text, top)
        })
    }
}

/// Скільки екранних рядків займе логічний рядок на ширині `columns`.
fn wrapped_height(line: &[u8], columns: usize) -> usize {
    mc_text::display_width(&mc_text::sgr::strip(line)).div_ceil(columns.max(1)).max(1)
}

impl McShell {
    /// Прокрутити бекенд `who` колесом чи тачпадом (SH-10.6, shell-layer SL-5).
    pub(crate) fn scroll_wheel(&mut self, who: Scroller, delta: gpui::ScrollDelta, cx: &mut Context<Self>) {
        if let Some(shift) = self.hand.wheel(delta, 3., &self.metrics, &paces(cx)) {
            self.scroll_shift(who, shift, cx);
        }
    }

    fn scroll_shift(&mut self, who: Scroller, shift: Shift, cx: &mut Context<Self>) {
        let (columns, rows) = self.scroll_size(who);
        let filled = self.filled_rows(who);
        let Some(slot) = self.scroll_slot(who) else { return };
        let fresh = slot.is_none();
        // Униз з живого екрана — нікуди.
        if fresh && shift.rows() >= 0. {
            return;
        }
        slot.get_or_insert_with(|| RunScroll { columns, ..RunScroll::default() }).shift(shift, filled);
        if fresh {
            self.load_scroll(who, rows, None, cx);
        }
        cx.notify();
    }

    pub(crate) fn terminal_glide(&mut self, who: Scroller) -> Option<&mut Glide> {
        self.scroll_slot(who)?.as_mut().map(|scroll| &mut scroll.glide)
    }

    /// Де прокручуємо: Run чи Shell.
    fn scroll_size(&self, who: Scroller) -> (usize, usize) {
        let (c, r) = match who {
            Scroller::Run(_) => self.session.shell.runs.size,
            Scroller::Shell(_) => self.session.shell.shells.size,
        };
        (c as usize, r as usize)
    }

    /// Скільки рядків займає живий екран.
    fn filled_rows(&self, who: Scroller) -> usize {
        match who {
            Scroller::Run(id) => self.session.shell.runs.get(id).map(|run| run.canvas().filled()),
            Scroller::Shell(id) => self.session.shell.shells.get(id).map(|shell| shell.canvas().filled()),
        }
        .unwrap_or_default()
    }

    fn scroll_slot(&mut self, who: Scroller) -> Option<&mut Option<RunScroll>> {
        match who {
            Scroller::Run(id) => self.session.shell.runs.get_mut(id).map(crate::runs::RunView::scroll_mut),
            Scroller::Shell(id) => self.session.shell.shells.get_mut(id).map(crate::shells::ShellView::scroll_mut),
        }
    }

    /// Підкачка рядків бекенда: `Run.lines` чи `Shell.lines`, боксовано.
    fn scroll_fetch(&self, who: Scroller) -> Option<Fetch> {
        match who {
            Scroller::Run(id) => {
                let handle = self.session.shell.runs.get(id)?.handle().clone();
                Some(Box::new(move |from, count| Box::pin(handle.lines(from, count))))
            }
            Scroller::Shell(id) => {
                let handle = self.session.shell.shells.get(id)?.handle().clone();
                Some(Box::new(move |from, count| Box::pin(handle.lines(from, count))))
            }
        }
    }

    /// Підвантажити рядки: `None` — кінець виводу (перший раз), `Some(true)` —
    /// перед буфером, `Some(false)` — після.
    fn load_scroll(&mut self, who: Scroller, rows: usize, before: Option<bool>, cx: &mut Context<Self>) {
        let Some(slot) = self.scroll_slot(who) else { return };
        let Some(scroll) = slot.as_mut() else { return };
        if scroll.loading {
            return;
        }
        let chunk = (rows * 2).max(1) as u64;
        let (start, end, first) = (scroll.start as u64, scroll.buffer_end() as u64, scroll.first as u64);
        let Some(fetch) = self.scroll_fetch(who) else { return };
        if let Some(scroll) = self.scroll_slot(who).and_then(Option::as_mut) {
            scroll.loading = true;
        }
        cx.spawn(async move |this, cx| {
            let loaded = async {
                anyhow::Ok(match before {
                    None => {
                        let bounds = fetch(0, 0).await?;
                        let from = bounds.end.saturating_sub(chunk * 3 / 2).max(bounds.first);
                        fetch(from, (bounds.end - from) as u32).await?
                    }
                    Some(true) => {
                        let from = start.saturating_sub(chunk).max(first);
                        fetch(from, start.saturating_sub(from) as u32).await?
                    }
                    Some(false) => fetch(end, chunk as u32).await?,
                })
            }
            .await;
            this.update(cx, |this, cx| {
                let metrics = this.metrics.clone();
                let (columns, _) = this.scroll_size(who);
                let filled = this.filled_rows(who);
                let Some(slot) = this.scroll_slot(who) else { return };
                let Some(scroll) = slot.as_mut() else { return };
                scroll.loading = false;
                let found = match loaded {
                    Ok(found) => found,
                    Err(err) => {
                        log::warn!("scrollback {who:?}: {err}");
                        // Без жодного рядка гортати нема чого: екран — живий.
                        scroll.owed = None;
                        if !scroll.ready {
                            *slot = None;
                        }
                        return;
                    }
                };
                (scroll.first, scroll.end) = (found.first as usize, found.end as usize);
                let (from, lines) = (found.at as usize, found.lines);
                match before {
                    None => {
                        scroll.start = from;
                        scroll.lines = lines.into();
                        scroll.measure(columns);
                        scroll.top = scroll.bottom(filled);
                        scroll.ready = true;
                    }
                    // Рядки, що випали з емулятора, поки гортали, не
                    // приходять: буфер стикується лише з сусідніми.
                    Some(true) if from + lines.len() == scroll.start => {
                        for line in lines.into_iter().rev() {
                            scroll.heights.push_front(wrapped_height(&line, columns));
                            scroll.lines.push_front(line);
                        }
                        scroll.start = from;
                    }
                    Some(true) => {}
                    Some(false) if from == scroll.buffer_end() => {
                        for line in lines {
                            scroll.heights.push_back(wrapped_height(&line, columns));
                            scroll.lines.push_back(line);
                        }
                    }
                    Some(false) => {}
                }
                // Дія чекала цих рядків (GL-4.4).
                if let Some(owed) = scroll.owed.take() {
                    scroll.shift(owed, filled);
                }
                // Буфер — не більше чотирьох екранів рядків: дальній бік геть.
                let shown = scroll.view(&metrics).0.0;
                let (first, last) = (scroll.top.0.min(shown), scroll.top.0.max(shown));
                let limit = (rows * 4).max(8);
                while scroll.lines.len() > limit && first - scroll.start > rows * 2 {
                    scroll.lines.pop_front();
                    scroll.heights.pop_front();
                    scroll.start += 1;
                }
                while scroll.lines.len() > limit && scroll.buffer_end() > last + rows * 3 {
                    scroll.lines.pop_back();
                    scroll.heights.pop_back();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Sht-PgUp / Sht-PgDn: прокрутка показаного термінала (Run чи
    /// Shell) на сторінку назад / вперед.
    pub(crate) fn terminal_page_up(&mut self, _: &TerminalPageUp, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_page(true, window, cx);
    }

    pub(crate) fn terminal_page_down(&mut self, _: &TerminalPageDown, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_page(false, window, cx);
    }

    /// PageUp / PageDown на Prompt (B-188): screen вільного Shell гортає
    /// назад, як Sht-PgUp, — програми, якій клавіша потрібна, там нема.
    /// Під Panels і в Runs клавіша йде господареві місця.
    pub(crate) fn prompt_page_up(&mut self, _: &PromptPageUp, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_page(true, window, cx);
    }

    pub(crate) fn prompt_page_down(&mut self, _: &PromptPageDown, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_page(false, window, cx);
    }

    fn prompt_page(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.session.shell.shown(), Some(runs::ShellScreen::Shell(_))) && self.session.shell.prompt_free() {
            self.terminal_page(up, window, cx);
        } else {
            cx.propagate();
        }
    }

    fn terminal_page(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Terminal у strip з командою гортання не показує: клавіша
        // поглинається, а не гортає непомітно й не йде панелям (R-267).
        if matches!(self.session.shell.strip_state(), crate::shelllayer::StripState::Command(_)) {
            return;
        }
        let who = match self.session.shell.input_terminal() {
            Some(runs::ShellScreen::Run(id)) => Scroller::Run(id),
            Some(runs::ShellScreen::Shell(id)) => Scroller::Shell(id),
            _ => {
                cx.propagate();
                return;
            }
        };
        // Альтернативний екран у Pult не гортається — те саме правило, що
        // в колеса (SH-10.6, R-53): буфера в нього нема, і гортання
        // погасило б картинку програми. Клавіша поглинається.
        let modes = match who {
            Scroller::Run(id) => self.session.shell.runs.get(id).map(|run| run.canvas().modes),
            Scroller::Shell(id) => self.session.shell.shells.get(id).map(|shell| shell.canvas().modes),
        };
        if modes.is_some_and(|modes| modes.contains(mc_termview::canvas::Modes::ALT_SCREEN)) {
            return;
        }
        // Сторінка — на екран, лишивши рядок запасу (SH-10.6).
        let rows = self.screen_rows(window);
        let shift = self.hand.page(!up, rows.saturating_sub(1).max(1), rows, &paces(cx));
        self.scroll_shift(who, shift, cx);
    }

    /// Прокрутка показаного термінала після будь-якої зміни: край буфера близько
    /// — підвантажити; аркуш доїхав до живого екрана — показати його.
    pub(crate) fn step_run_scroll(&mut self, cx: &mut Context<Self>) {
        let Some(who) = self.shown_scroller() else { return };
        let (columns, rows) = self.scroll_size(who);
        let filled = self.filled_rows(who);
        let Some(slot) = self.scroll_slot(who) else { return };
        let Some(scroll) = slot.as_mut().filter(|scroll| scroll.ready) else { return };
        if scroll.columns != columns {
            scroll.measure(columns);
            let height = scroll.heights.get(scroll.top.0 - scroll.start).copied().unwrap_or(1);
            scroll.top.1 = scroll.top.1.min(height - 1);
            scroll.keep(filled);
        }
        if scroll.live && !scroll.glide.is_moving() {
            *slot = None;
            cx.notify();
            return;
        }
        let near_top = scroll.top.0 < scroll.start + rows && scroll.start > scroll.first;
        let near_end = scroll.buffer_end() < scroll.end && scroll.buffer_end() < scroll.top.0 + rows * 2;
        if near_top {
            self.load_scroll(who, rows, Some(true), cx);
        } else if near_end {
            self.load_scroll(who, rows, Some(false), cx);
        }
    }

    /// Термінал на весь екран, що його гортають.
    fn shown_scroller(&self) -> Option<Scroller> {
        match self.session.shell.input_terminal()? {
            runs::ShellScreen::Run(id) => Some(Scroller::Run(id)),
            runs::ShellScreen::Shell(id) => Some(Scroller::Shell(id)),
            runs::ShellScreen::Runs => None,
        }
    }

    /// Комірки видимого при прокрутці й точка документа кожної: рядки буфера від
    /// верху видимого, перенесені на ширину вікна. Виділене — інверсією.
    pub(crate) fn scroll_cells(&self, scroll: &RunScroll, columns: usize, rows: usize, selection: Option<mc_termview::canvas::Selection>) -> Vec<(mc_termview::GridCell, mc_termview::canvas::DocPoint)> {
        let columns = columns.max(1);
        let mut cells = Vec::new();
        // На рядок більше, ніж уміщує вікно: згори видно лише частину (GL-4.3).
        for (line, text, top) in scroll.shown_lines(&self.metrics).take_while(|(.., top)| *top <= rows as i64) {
            let mut wide = Vec::new();
            mc_termview::canvas::sgr_cells(text, 0, 0, &self.theme.palette, &mut wide);
            let mut ch = 0;
            for mut cell in wide {
                let point = mc_termview::canvas::DocPoint { line, ch };
                ch += cell.text.chars().count();
                let row = top + (cell.column / columns) as i64;
                if row < 0 || row > rows as i64 {
                    continue;
                }
                if mc_termview::canvas::selected(selection, point) {
                    std::mem::swap(&mut cell.fg, &mut cell.bg);
                }
                (cell.row, cell.column) = (row as usize, cell.column % columns);
                cells.push((cell, point));
            }
        }
        cells
    }

    /// Точка документа під мишею (SH-10.7): у прокрутці — та, що намальована під
    /// нею, на живому екрані — з місць рядків кадру.
    pub(crate) fn terminal_point(&self, who: Scroller, position: gpui::Point<gpui::Pixels>) -> Option<mc_termview::canvas::DocPoint> {
        let (canvas, scroll) = match who {
            Scroller::Run(id) => self.session.shell.runs.get(id).map(|run| (run.canvas(), run.scroll()))?,
            Scroller::Shell(id) => self.session.shell.shells.get(id).map(|shell| (shell.canvas(), shell.scroll()))?,
        };
        match scroll.filter(|scroll| scroll.ready) {
            Some(scroll) => {
                let shifted = gpui::point(position.x, position.y + scroll.view(&self.metrics).1);
                self.scroll_point(scroll, self.scroll_size(who).0, self.screen_cell(shifted))
            }
            None => canvas.point_at(self.screen_cell(position)),
        }
    }

    /// Точка документа під рядком і колонкою видимого при прокрутці; за кінцем
    /// рядка — його кінець.
    fn scroll_point(&self, scroll: &RunScroll, columns: usize, (row, column): (usize, usize)) -> Option<mc_termview::canvas::DocPoint> {
        let columns = columns.max(1);
        for (line, text, top) in scroll.shown_lines(&self.metrics) {
            let inside = (row as i64 - top) as usize;
            if inside < scroll.height(line) {
                let mut wide = Vec::new();
                mc_termview::canvas::sgr_cells(text, 0, 0, &self.theme.palette, &mut wide);
                let target = inside * columns + column;
                // Знак, що вкриває клітинку (і праву половину широкого), — сам
                // він, а не наступний (codeReview261008 WGF #47).
                let ch = wide
                    .iter()
                    .take_while(|cell| cell.column + if cell.wide { 2 } else { 1 } <= target)
                    .map(|cell| cell.text.chars().count())
                    .sum();
                return Some(mc_termview::canvas::DocPoint { line, ch });
            }
        }
        let line = scroll.buffer_end().checked_sub(1)?;
        let ch = scroll.lines.back().map_or(0, |l| mc_text::sgr::strip(l).chars().count());
        Some(mc_termview::canvas::DocPoint { line, ch })
    }

    // --- Протягування ---------------------------------------------------------

    /// Ліва кнопка натиснута на екрані термінала й почала виділення.
    pub(crate) fn terminal_press(&mut self, who: Scroller, at: gpui::Point<gpui::Pixels>, height: gpui::Pixels) {
        // Натискання, що пішло програмі звітом, виділення не починає.
        let begun = self.terminal_selection(who).is_some_and(|(a, b)| a == b);
        self.terminal_drag = begun.then_some(TerminalDrag { who, at, height, scroll: None });
    }

    /// Миша тягне виділення: до точки під нею, а за краєм екран гортається, поки
    /// вона там (GL-5.2).
    fn terminal_pull(&mut self, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.terminal_drag.as_mut() else { return };
        drag.at = at;
        match (drag.over() != 0., drag.scroll.is_some()) {
            (true, false) => {
                drag.scroll = Some(cx.spawn_in(window, async move |this, cx| {
                    loop {
                        cx.background_executor().timer(DRAG_EVERY).await;
                        if !this.update(cx, |this, cx| this.terminal_drag_scroll(cx)).unwrap_or(false) {
                            return;
                        }
                    }
                }));
            }
            (false, true) => drag.scroll = None,
            _ => {}
        }
        self.terminal_stretch(cx);
    }

    /// Крок прокрутки, поки мишу тримають за краєм; `false` — вже ні.
    fn terminal_drag_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = &self.terminal_drag else { return false };
        let (who, rows) = (drag.who, drag_rows(drag.over(), self.metrics.line_height.into()));
        if rows != 0 {
            self.scroll_shift(who, Shift::Rows(rows, paces(cx).line), cx);
        }
        self.terminal_stretch(cx);
        rows != 0
    }

    fn terminal_stretch(&mut self, cx: &mut Context<Self>) {
        let Some(TerminalDrag { who, at, height, .. }) = &self.terminal_drag else { return };
        let who = *who;
        let last = (*height - gpui::px(1.)).max(gpui::px(0.));
        let point = self.terminal_point(who, gpui::point(at.x, at.y.clamp(gpui::px(0.), last)));
        if let (Some((start, _)), Some(point)) = (self.terminal_selection(who), point) {
            match who {
                Scroller::Run(id) => self.session.shell.runs.get_mut(id).map(|run| run.set_selection(Some((start, point)))),
                Scroller::Shell(id) => self.session.shell.shells.get_mut(id).map(|shell| shell.set_selection(Some((start, point)))),
            };
            cx.notify();
        }
    }

    fn terminal_selection(&self, who: Scroller) -> Option<mc_termview::canvas::Selection> {
        match who {
            Scroller::Run(id) => self.session.shell.runs.get(id)?.selection(),
            Scroller::Shell(id) => self.session.shell.shells.get(id)?.selection(),
        }
    }

    /// Миша протягування — на все вікно й за його край: елемент чує лише те, що
    /// над ним.
    pub(crate) fn terminal_drag_listener(&self, cx: &Context<Self>) -> impl gpui::IntoElement + use<> {
        let this = cx.entity().downgrade();
        gpui::canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let moved = this.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Bubble && event.pressed_button == Some(gpui::MouseButton::Left) {
                        moved.update(cx, |this, cx| this.terminal_pull(event.position, window, cx)).ok();
                    }
                });
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Bubble && event.button == gpui::MouseButton::Left {
                        this.update(cx, |this, _| this.terminal_drag = None).ok();
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }
}

/// Виділення термінала, поки його тягнуть.
pub(crate) struct TerminalDrag {
    who: Scroller,
    at: gpui::Point<gpui::Pixels>,
    /// Висота екрана термінала.
    height: gpui::Pixels,
    /// Прокрутка, поки миша за краєм.
    scroll: Option<gpui::Task<()>>,
}

impl TerminalDrag {
    /// На скільки пікселів миша за краєм; мінус — над верхнім. Рядок біля самого
    /// краю вікна — вже край: далі за вікно на весь екран миші нема куди.
    fn over(&self) -> f32 {
        let (at, height) = (f32::from(self.at.y), f32::from(self.height));
        if at < 1. {
            at - 1.
        } else {
            (at - height + 1.).max(0.)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACE: mc_scroll::Pace = mc_scroll::Pace { start: 0., fade: 40. };

    fn rows(by: i64) -> Shift {
        Shift::Rows(by, PACE)
    }

    /// Буфер на вікно завширшки 10 знаків; місце — на його початку.
    fn scroll(lines: &[&str], end: usize) -> RunScroll {
        let mut scroll = RunScroll { start: end - lines.len(), end, ready: true, ..RunScroll::default() };
        scroll.lines = lines.iter().map(|l| l.as_bytes().to_vec()).collect();
        scroll.measure(10);
        scroll.top = (scroll.start, 0);
        scroll
    }

    fn owed(scroll: &RunScroll) -> f64 {
        scroll.owed.map_or(0., Shift::rows)
    }

    #[test]
    fn перенос_рахує_висоту() {
        assert_eq!(wrapped_height(b"abc", 10), 1);
        assert_eq!(wrapped_height(b"\x1b[31m0123456789ab\x1b[0m", 10), 2);
        assert_eq!(wrapped_height(b"", 10), 1);
    }

    #[test]
    fn місце_йде_екранними_рядками() {
        // Другий рядок — на три екранні: вищий за вікно з двох.
        let long = "0123456789".repeat(3);
        let mut s = scroll(&["a", &long, "b", "c", "d"], 5);
        s.shift(rows(2), 2);
        assert_eq!((s.top, s.live, s.glide.rest()), ((1, 1), false, 2.));
        // Далі, ніж є: живий екран, і він — місце.
        s.shift(rows(100), 2);
        assert_eq!((s.top, s.live, s.glide.rest()), ((3, 0), true, 5.));
        // Назад посеред руху: місце знову не живий екран.
        s.shift(rows(-3), 2);
        assert_eq!((s.top, s.live, s.glide.rest()), ((1, 1), false, 2.));
        s.shift(rows(-100), 2);
        assert_eq!((s.top, s.glide.rest()), ((0, 0), 0.), "далі за початок показувати нема чого");
    }

    #[test]
    fn порожні_рядки_внизу_живого_екрана_не_документ() {
        // Вікно на три рядки, а зайнято два: внизу лише курсор.
        let mut s = scroll(&["a", "b", "c", "d", "e"], 5);
        s.top = s.bottom(2);
        assert_eq!(s.top, (3, 0));
        // Сторінка вгору лишає верхній рядок живого екрана.
        s.shift(rows(-2), 2);
        assert_eq!((s.top, s.live), ((1, 0), false));
        s.shift(rows(2), 2);
        assert_eq!((s.top, s.live), ((3, 0), true));
        // На чистому екрані місце — за кінцем документа.
        assert_eq!(s.bottom(0), (5, 0));
    }

    #[test]
    fn рядки_яких_ще_нема_чекають() {
        // Буфер — рядки 10..14 із 0..14.
        let mut s = scroll(&["a", "b", "c", "d"], 14);
        s.shift(rows(-3), 2);
        assert_eq!((s.top, owed(&s)), ((10, 0), -3.));
        // Утримана клавіша, що рядка ще не набрала, боргу не стирає.
        s.shift(rows(0), 2);
        assert_eq!(owed(&s), -3.);
        for line in ["z", "y"] {
            s.lines.push_front(line.into());
            s.heights.push_front(1);
        }
        s.start = 8;
        let waited = s.owed.take().unwrap();
        s.shift(waited, 2);
        assert_eq!((s.top, owed(&s)), ((8, 0), -1.));
        // Рука передумала: недогорнуте забуто.
        s.shift(rows(1), 2);
        assert_eq!((s.top, owed(&s)), ((9, 0), 0.));
    }

    #[test]
    fn рух_пальців_чекає_першого_буфера_частками() {
        let mut s = scroll(&["a", "b", "c", "d"], 4);
        (s.ready, s.top) = (false, (2, 0));
        for _ in 0..5 {
            s.shift(Shift::Fingers(-0.3, PACE), 2);
        }
        assert!((owed(&s) + 1.5).abs() < 1e-9);
        s.ready = true;
        let waited = s.owed.take().unwrap();
        s.shift(waited, 2);
        // Показане — рівно там, куди привели пальці.
        assert!((s.top.0 as f64 - s.glide.rest() - 0.5).abs() < 1e-9, "{:?} {}", s.top, s.glide.rest());
    }

    #[test]
    fn пальці_ведуть_показане_а_місце_найближчий_рядок() {
        let mut s = scroll(&["a", "b", "c", "d", "e"], 5);
        s.shift(Shift::Fingers(1.25, PACE), 2);
        assert_eq!((s.top, s.glide.rest()), ((1, 0), -0.25));
        s.shift(Shift::Fingers(0.5, PACE), 2);
        assert_eq!((s.top, s.glide.rest()), ((2, 0), 0.25));
        // За нижній край показане не йде.
        s.shift(Shift::Fingers(5., PACE), 2);
        assert_eq!((s.top, s.live, s.glide.rest()), ((3, 0), true, 0.));
    }
}
