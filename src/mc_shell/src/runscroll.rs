//! Прокрутка Run screen назад (SPEC §37 SH-10.6): буфер логічних
//! рядків довкола видимого місця — близько трьох екранів, — що підвантажується у
//! фоні з Opsbox (`Run.lines`) у той бік, куди гортають. Гортання — пікселями і
//! плавно, як у gnome-terminal: колесо не чекає мережі, бо сусідні рядки вже тут.

use std::collections::VecDeque;

use super::*;

/// Частка лишку прокрутки, яку проходить один кадр.
const EASE: f32 = 0.35;

/// Що прокручуємо: Run screen чи screen Shell (shell-layer SL-5). Буфер і
/// кадри — спільні; різниця лише в тому, звідки брати рядки й стан.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Scroller {
    Run(u64),
    Shell(u64),
}

/// Прокрутка Run screen.
#[derive(Default)]
pub(crate) struct RunScroll {
    /// Буфер: логічний рядок `start` — перший.
    pub start: usize,
    pub lines: VecDeque<Vec<u8>>,
    /// Висота кожного рядка буфера в екранних рядках (перенос на ширину вікна).
    heights: VecDeque<usize>,
    /// Скільки логічних рядків усього — з останньої відповіді Opsbox.
    pub total: usize,
    /// Верх видимого: рядок буфера і зсув у пікселях від його верху.
    pub top: usize,
    pub offset: f32,
    /// Ще не пройдене гортання, пікселі; плюс — назад.
    pending: f32,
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

    fn end(&self) -> usize {
        self.start + self.lines.len()
    }

    /// Висоти рядків — на ширину `columns`.
    fn measure(&mut self, columns: usize) {
        self.columns = columns.max(1);
        let columns = self.columns;
        self.heights = self.lines.iter().map(|line| wrapped_height(line, columns)).collect();
    }

    /// Екранних рядків від верху видимого до кінця буфера.
    fn rows_below(&self, line_height: f32) -> f32 {
        let rows: usize = (self.top..self.end()).map(|line| self.height(line)).sum();
        rows as f32 - self.offset / line_height
    }

    /// Пройти `delta` пікселів (плюс — назад). `true` — дійшли до живого екрана.
    fn step(&mut self, delta: f32, rows: usize, line_height: f32) -> bool {
        self.offset -= delta;
        while self.offset < 0. {
            if self.top > self.start {
                self.top -= 1;
                self.offset += self.height(self.top) as f32 * line_height;
            } else {
                self.offset = 0.;
                self.pending = self.pending.min(0.);
                break;
            }
        }
        while self.top + 1 < self.end() && self.offset >= self.height(self.top) as f32 * line_height {
            self.offset -= self.height(self.top) as f32 * line_height;
            self.top += 1;
        }
        // Низ буфера — низ виводу: гортати далі нема куди, далі живий екран.
        self.end() >= self.total && self.rows_below(line_height) <= rows as f32
    }
}

/// Скільки екранних рядків займе логічний рядок на ширині `columns`.
fn wrapped_height(line: &[u8], columns: usize) -> usize {
    mc_text::display_width(&mc_text::sgr::strip(line)).div_ceil(columns.max(1)).max(1)
}

impl McShell {
    /// Колесо на Run screen (SH-10.6). Плюс — назад.
    pub(crate) fn run_scroll_wheel(&mut self, id: u64, delta: gpui::ScrollDelta, cx: &mut Context<Self>) {
        self.scroll_wheel(Scroller::Run(id), delta, cx);
    }

    /// Колесо на screen Shell (shell-layer SL-5): прокрутка буфера, як у Run.
    pub(crate) fn shell_scroll_wheel(&mut self, id: u64, delta: gpui::ScrollDelta, cx: &mut Context<Self>) {
        self.scroll_wheel(Scroller::Shell(id), delta, cx);
    }

    /// Прокрутити бекенд `who` колесом чи клавішею: плюс — назад. Клацання
    /// колеса GPUI дає трьома рядками, як gnome-terminal; тачпад — пікселями.
    pub(crate) fn scroll_wheel(&mut self, who: Scroller, delta: gpui::ScrollDelta, cx: &mut Context<Self>) {
        let line_height = f32::from(self.metrics.line_height);
        let pixels = match delta {
            gpui::ScrollDelta::Lines(lines) => lines.y * line_height,
            gpui::ScrollDelta::Pixels(pixels) => f32::from(pixels.y),
        };
        let (columns, rows) = self.scroll_size(who);
        let Some(slot) = self.scroll_slot(who) else { return };
        match slot.as_mut() {
            Some(scroll) => scroll.pending += pixels,
            // Униз з живого екрана — нікуди.
            None if pixels <= 0. => return,
            None => {
                *slot = Some(RunScroll { pending: pixels, columns, ..RunScroll::default() });
                self.load_scroll(who, rows, None, cx);
            }
        }
        cx.notify();
    }

    /// Де прокручуємо: Run чи Shell.
    fn scroll_size(&self, who: Scroller) -> (usize, usize) {
        let (c, r) = match who {
            Scroller::Run(_) => self.session.shell.runs.size,
            Scroller::Shell(_) => self.session.shell.shells.size,
        };
        (c as usize, r as usize)
    }

    fn scroll_slot(&mut self, who: Scroller) -> Option<&mut Option<RunScroll>> {
        match who {
            Scroller::Run(id) => self.session.shell.runs.get_mut(id).map(crate::runs::RunView::scroll_mut),
            Scroller::Shell(id) => self.session.shell.shells.get_mut(id).map(crate::shells::ShellView::scroll_mut),
        }
    }

    /// Підкачка рядків бекенда: `Run.lines` чи `Shell.lines`, боксовано.
    #[allow(clippy::type_complexity)]
    fn scroll_fetch(&self, who: Scroller) -> Option<Box<dyn Fn(u32, u32) -> futures::future::LocalBoxFuture<'static, mc_vfs::VfsResult<(Vec<Vec<u8>>, u32)>>>> {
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
        scroll.loading = true;
        let chunk = (rows * 2).max(1) as u32;
        let (start, end) = (scroll.start as u32, scroll.end() as u32);
        let Some(fetch) = self.scroll_fetch(who) else { return };
        cx.spawn(async move |this, cx| {
            let loaded = async {
                anyhow::Ok(match before {
                    None => {
                        let (_, total) = fetch(0, 0).await?;
                        let from = total.saturating_sub(chunk * 3 / 2);
                        let (lines, total) = fetch(from, total - from).await?;
                        (lines, total, from)
                    }
                    Some(true) => {
                        let from = start.saturating_sub(chunk);
                        let (lines, total) = fetch(from, start - from).await?;
                        (lines, total, from)
                    }
                    Some(false) => {
                        let (lines, total) = fetch(end, chunk).await?;
                        (lines, total, end)
                    }
                })
            }
            .await;
            this.update(cx, |this, cx| {
                let line_height = f32::from(this.metrics.line_height);
                let (columns, _) = this.scroll_size(who);
                let Some(scroll) = this.scroll_slot(who).and_then(Option::as_mut) else { return };
                scroll.loading = false;
                let (lines, total, from) = match loaded {
                    Ok(loaded) => loaded,
                    Err(err) => {
                        log::warn!("scrollback {who:?}: {err}");
                        return;
                    }
                };
                scroll.total = total as usize;
                match before {
                    None => {
                        scroll.start = from as usize;
                        scroll.lines = lines.into();
                        scroll.measure(columns);
                        // Низ останнього рядка — на низу вікна.
                        let mut below = 0usize;
                        scroll.top = scroll.end().saturating_sub(1).max(scroll.start);
                        while scroll.top > scroll.start {
                            below += scroll.height(scroll.top);
                            if below >= rows {
                                break;
                            }
                            scroll.top -= 1;
                        }
                        let filled: usize = (scroll.top..scroll.end()).map(|line| scroll.height(line)).sum();
                        scroll.offset = filled.saturating_sub(rows) as f32 * line_height;
                        scroll.ready = true;
                    }
                    Some(true) => {
                        for line in lines.into_iter().rev() {
                            scroll.heights.push_front(wrapped_height(&line, columns));
                            scroll.lines.push_front(line);
                        }
                        scroll.start = from as usize;
                    }
                    Some(false) => {
                        for line in lines {
                            scroll.heights.push_back(wrapped_height(&line, columns));
                            scroll.lines.push_back(line);
                        }
                    }
                }
                // Буфер — не більше чотирьох екранів рядків: дальній бік геть.
                let limit = (rows * 4).max(8);
                while scroll.lines.len() > limit && scroll.top - scroll.start > rows * 2 {
                    scroll.lines.pop_front();
                    scroll.heights.pop_front();
                    scroll.start += 1;
                }
                while scroll.lines.len() > limit && scroll.end() > scroll.top + rows * 3 {
                    scroll.lines.pop_back();
                    scroll.heights.pop_back();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Shift+PageUp / Shift+PageDown: прокрутка показаного термінала (Run чи
    /// Shell) на сторінку назад / вперед.
    pub(crate) fn terminal_page_up(&mut self, _: &TerminalPageUp, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_page(true, window, cx);
    }

    pub(crate) fn terminal_page_down(&mut self, _: &TerminalPageDown, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_page(false, window, cx);
    }

    fn terminal_page(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let who = match self.session.shell.input_terminal() {
            Some(runs::ShellScreen::Run(id)) => Scroller::Run(id),
            Some(runs::ShellScreen::Shell(id)) => Scroller::Shell(id),
            _ => {
                cx.propagate();
                return;
            }
        };
        // Плюс — назад (SH-10.6); сторінка — на екран, лишивши рядок запасу.
        let page = self.screen_rows(window).saturating_sub(1).max(1) as f32 * f32::from(self.metrics.line_height);
        let delta = gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(if up { page } else { -page })));
        self.scroll_wheel(who, delta, cx);
    }

    /// Кадр гортання: частина лишку — плавно; край буфера близько — підвантажити;
    /// дійшли донизу — живий екран.
    pub(crate) fn step_run_scroll(&mut self, window: &Window, cx: &mut Context<Self>) {
        let who = match self.session.shell.input_terminal() {
            Some(runs::ShellScreen::Run(id)) => Scroller::Run(id),
            Some(runs::ShellScreen::Shell(id)) => Scroller::Shell(id),
            _ => return,
        };
        let line_height = f32::from(self.metrics.line_height);
        let (columns, rows) = self.scroll_size(who);
        let Some(scroll) = self.scroll_slot(who).and_then(Option::as_mut) else { return };
        if !scroll.ready {
            return;
        }
        if scroll.columns != columns {
            scroll.measure(columns);
        }
        let step = if scroll.pending.abs() < 1. { scroll.pending } else { scroll.pending * EASE };
        scroll.pending -= step;
        let live = scroll.step(step, rows, line_height) && step < 0.;
        if live {
            if let Some(slot) = self.scroll_slot(who) {
                *slot = None;
            }
            cx.notify();
            return;
        }
        let near_top = scroll.top < scroll.start + rows && scroll.start > 0;
        let near_end = scroll.end() < scroll.total && scroll.end() < scroll.top + rows * 2;
        // Анімація — кадр за кадром, поки є лишок (OP-4.2: не з `render`);
        // кадр замовлено — `settle` кроку не повторює. Перемальовка — `notify`
        // з колбека: `request_animation_frame` бере view, що малюється, а поза
        // `render` його нема — паніка в `Window::current_view`.
        if scroll.pending.abs() > 0.5 && !self.run_scroll_frame {
            self.run_scroll_frame = true;
            let this = cx.entity().downgrade();
            window.on_next_frame(move |window, cx| {
                this.update(cx, |this, cx| {
                    this.run_scroll_frame = false;
                    this.step_run_scroll(window, cx);
                    cx.notify();
                })
                .ok();
            });
        }
        if near_top {
            self.load_scroll(who, rows, Some(true), cx);
        } else if near_end {
            self.load_scroll(who, rows, Some(false), cx);
        }
    }

    /// Комірки видимого при прокрутці й точка документа кожної: рядки буфера від
    /// верху видимого, перенесені на ширину вікна. Виділене — інверсією.
    pub(crate) fn scroll_cells(&self, scroll: &RunScroll, columns: usize, rows: usize, selection: Option<mc_termview::canvas::Selection>) -> Vec<(mc_termview::GridCell, mc_termview::canvas::DocPoint)> {
        let columns = columns.max(1);
        let mut cells = Vec::new();
        let mut row = 0;
        for (index, line) in scroll.lines.iter().enumerate().skip(scroll.top - scroll.start) {
            if row > rows + 1 {
                break;
            }
            let mut wide = Vec::new();
            mc_termview::canvas::sgr_cells(line, 0, 0, &self.theme.palette, &mut wide);
            let mut ch = 0;
            for mut cell in wide {
                let point = mc_termview::canvas::DocPoint { line: scroll.start + index, ch };
                ch += cell.text.chars().count();
                if mc_termview::canvas::selected(selection, point) {
                    std::mem::swap(&mut cell.fg, &mut cell.bg);
                }
                cell.row = row + cell.column / columns;
                cell.column %= columns;
                cells.push((cell, point));
            }
            row += wrapped_height(line, columns);
        }
        cells
    }

    /// Точка документа під рядком і колонкою видимого при прокрутці; за кінцем
    /// рядка — його кінець.
    pub(crate) fn scroll_point(&self, scroll: &RunScroll, columns: usize, (row, column): (usize, usize)) -> Option<mc_termview::canvas::DocPoint> {
        let columns = columns.max(1);
        let mut top = 0;
        for (index, line) in scroll.lines.iter().enumerate().skip(scroll.top - scroll.start) {
            let height = wrapped_height(line, columns);
            if row < top + height {
                let mut wide = Vec::new();
                mc_termview::canvas::sgr_cells(line, 0, 0, &self.theme.palette, &mut wide);
                let target = (row - top) * columns + column;
                // Знак, що вкриває клітинку (і праву половину широкого), — сам
                // він, а не наступний (codeReview261008 WGF #47).
                let ch = wide
                    .iter()
                    .take_while(|cell| cell.column + if cell.wide { 2 } else { 1 } <= target)
                    .map(|cell| cell.text.chars().count())
                    .sum();
                return Some(mc_termview::canvas::DocPoint { line: scroll.start + index, ch });
            }
            top += height;
        }
        let line = scroll.end().checked_sub(1)?;
        let ch = scroll.lines.back().map_or(0, |l| mc_text::sgr::strip(l).chars().count());
        Some(mc_termview::canvas::DocPoint { line, ch })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll(lines: &[&str], total: usize) -> RunScroll {
        let mut scroll = RunScroll { start: total - lines.len(), total, ready: true, ..RunScroll::default() };
        scroll.lines = lines.iter().map(|l| l.as_bytes().to_vec()).collect();
        scroll.measure(10);
        scroll.top = scroll.start;
        scroll
    }

    #[test]
    fn перенос_рахує_висоту() {
        assert_eq!(wrapped_height(b"abc", 10), 1);
        assert_eq!(wrapped_height(b"\x1b[31m0123456789ab\x1b[0m", 10), 2);
        assert_eq!(wrapped_height(b"", 10), 1);
    }

    #[test]
    fn гортання_пікселями_через_рядки() {
        let mut s = scroll(&["a", "b", "0123456789xy", "c"], 4);
        // Униз на півтора рядка: з `a` на `b`, пів рядка зсуву.
        assert!(!s.step(-15., 2, 10.));
        assert_eq!((s.top, s.offset), (1, 5.));
        // Угору далі за початок — стоїмо на початку.
        s.step(100., 2, 10.);
        assert_eq!((s.top, s.offset), (0, 0.));
        // Донизу до кінця виводу — живий екран.
        assert!(s.step(-1000., 2, 10.));
    }
}
