//! Prompt у кілька рядків (SPEC SH-7.13, DR-563, DR-565): поки в набраному є
//! перевід рядка чи воно не влазить в один, поле росте вгору — до половини
//! вікна, далі гортається. Розкладка — у
//! полі (`mc_widget::input_rows`), тут — місце блоку на екрані, малюнок і миша.
//! Розмір terminal від нього не залежить: блок закриває рядки, а не забирає їх у
//! bash чи програми.

use super::*;
use mc_widget::input_rows::Place;
use crate::runscroll::Scroller;
use crate::selection::SelectTarget;
use crate::shelllayer::{Backend, PromptAt, Room};

/// Блок Prompt на екрані: рядки вікна `top..top + rows` на всю ширину.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PromptBlock {
    pub top: usize,
    pub rows: usize,
    /// Видно весь текст.
    all: bool,
    /// Перший видимий рядок тексту.
    first: usize,
    /// Запрошення перед першим рядком.
    indent: usize,
    /// Ширина рядків: праворуч від них — позначка `? waits`.
    width: usize,
}

/// Позначка в кінці рядка: Run чекає відповіді (SH-8.5a).
pub(crate) const WAITS: &str = " ? waits ";

/// Найвужчий перший рядок: для тіснішого позначка поступається місцем.
const FIRST_ROW: usize = 8;

/// Ширина кнопки історії `[^]` (`HISTORY_BUTTON_WIDTH`, `input.c`).
const HISTORY_BUTTON: usize = 3;

/// Де починається блок на screen Shell: на рядку запрошення `row`, а коли донизу
/// не влазить — вище, і сітка їде вгору разом із запрошенням.
fn shell_top(row: usize, height: usize, rows: usize) -> usize {
    row.min(rows.saturating_sub(height))
}

impl McShell {
    /// Розкладка набраного у вікні на `columns`: відступ, ширина рядків і
    /// скільки їх; `None` — Prompt у один рядок. Рядками показується лише саме
    /// набране: питання програми, пошук Ctl-r і зайнятий бекенд стоять в одному
    /// (SH-8.8, SL-7.1).
    fn prompt_laid(&self, columns: usize) -> Option<(usize, usize, usize)> {
        if self.prompt.line().value().is_empty() || self.prompt_at().is_none() || !self.session.shell.prompt_free() || self.question().is_some() || self.prompt.search_line().is_some() {
            return None;
        }
        let indent = match self.session.shell.holder() {
            Some(Backend::Shell(id)) => usize::from(self.session.shell.shells.get(id)?.prompt_place().col),
            _ => mc_text::display_width(&self.displayed_prompt(columns)),
        };
        let indent = indent.min(columns.saturating_sub(1));
        let mark = self.prompt_mark().map_or(0, mc_text::display_width);
        // Влазить поруч із кнопкою історії — звичайне поле. Довшому кнопка
        // поступається місцем першою, і лише потім рядок переноситься.
        let button = if self.prompt.history_button().is_some() { HISTORY_BUTTON } else { 0 };
        if !self.prompt.line().multiline() && self.prompt.line().fits(columns.saturating_sub(indent + mark + button)) {
            return None;
        }
        let width = if indent + FIRST_ROW + mark <= columns { columns - mark } else { columns };
        Some((indent, width, self.prompt.line().rows_laid(indent, width)))
    }

    /// Скільки рядків просить Prompt; один — як завжди.
    pub(crate) fn prompt_wants(&self, columns: usize) -> usize {
        self.prompt_laid(columns).map_or(1, |(_, _, count)| count)
    }

    /// Рядки Prompt унизу Runs.
    pub(crate) fn runs_prompt_rows(&self, window: &Window) -> usize {
        self.prompt_block(window).map_or(1, |block| block.rows)
    }

    pub(crate) fn prompt_block(&self, window: &Window) -> Option<PromptBlock> {
        self.prompt_block_in(self.window_columns(window), self.screen_rows(window))
    }

    /// Рядок вікна, над яким стоїть список доповнення чи історії, коли Prompt на
    /// кілька рядків. `None` — низ вікна, як завжди: Prompt на один рядок чи під
    /// ним місця більше, ніж над ним (screen Shell).
    pub(crate) fn prompt_list_row(&self, window: &Window) -> Option<usize> {
        let below = |block: &PromptBlock| self.screen_rows(window).saturating_sub(block.top + block.rows);
        self.prompt_block(window).filter(|block| block.top >= below(block)).map(|block| block.top)
    }

    /// Блок у вікні `columns`×`rows`; `None` — Prompt у один рядок.
    fn prompt_block_in(&self, columns: usize, rows: usize) -> Option<PromptBlock> {
        let (indent, width, count) = self.prompt_laid(columns)?;
        let at = self.prompt_at()?;
        let code = match at {
            PromptAt::Panels => self.code_screen(),
            // У Runs і на Shell мінімуму Panels нема.
            _ => crate::shelllayer::CodeScreen::File,
        };
        let height = Room { code, rows, prompt: count }.prompt_rows();
        let top = match at {
            PromptAt::Shell(id) => shell_top(usize::from(self.session.shell.shells.get(id)?.prompt_place().row), height, rows),
            _ => rows.saturating_sub(height),
        };
        Some(PromptBlock { top, rows: height, all: count <= height, first: self.prompt.line().rows_view(height), indent, width })
    }

    /// На скільки рядків сітка screen Shell піднята, щоб блок під запрошенням
    /// уліз. Розмір вікна — той, що має terminal: вікна під рукою в миші нема.
    pub(crate) fn shell_lift(&self, who: Scroller) -> usize {
        let Scroller::Shell(id) = who else { return 0 };
        if self.prompt_at() != Some(PromptAt::Shell(id)) {
            return 0;
        }
        let Some(shell) = self.session.shell.shells.get(id).filter(|shell| shell.scroll().is_none_or(|scroll| !scroll.ready)) else { return 0 };
        let (columns, rows) = self.session.shell.shells.size;
        let row = usize::from(shell.prompt_place().row);
        self.prompt_block_in(usize::from(columns).max(8), usize::from(rows)).map_or(0, |block| row.saturating_sub(block.top))
    }

    /// Позначка `? waits` на рядку Prompt, коли вона потрібна.
    pub(crate) fn prompt_mark(&self) -> Option<&'static str> {
        self.session.shell.waits_unseen().then_some(WAITS)
    }

    /// Колір набраного: вставка кількох рядків підсвічена, поки її не виконали
    /// чи не прибрали Esc (SH-7.8).
    pub(crate) fn prompt_style(&self) -> mc_theme::Style {
        if self.prompt.line().value().contains('\n') { self.theme.input } else { self.theme.commandline }
    }

    /// Клік у Prompt: курсор на знак під мишею; подвійний — слово, потрійний —
    /// рядок (I-4.17f).
    pub(crate) fn prompt_clicked(&mut self, place: Place, clicks: usize, cx: &mut Context<Self>) {
        // Виділення на екрані одне (I-4.17b).
        if clicks >= 2 {
            self.fresh_selection(cx);
        }
        let line = self.prompt.line_mut();
        if clicks < 2 || !line.mark_clicked(place, clicks, crate::selection::is_word_char) {
            line.click_at(place);
        }
        cx.notify();
    }

    /// Протягування в Prompt між клітинками вікна `from` і `to`; `span` — краї
    /// поля в один рядок.
    pub(crate) fn prompt_dragged(&mut self, from: (usize, usize), to: (usize, usize), span: (usize, usize), window: &Window) {
        let Some(block) = self.prompt_block(window) else {
            let column = |(_, column): (usize, usize)| column.clamp(span.0, span.1 + 1) - span.0;
            self.prompt.line_mut().mark_columns(column(from), column(to));
            return;
        };
        // Над блоком — його початок, під ним — кінець.
        let place = |(row, column): (usize, usize)| match row.checked_sub(block.top) {
            None => (0, 0),
            Some(row) if row >= block.rows => (block.rows - 1, usize::MAX),
            Some(row) => (row, column),
        };
        self.prompt.line_mut().rows_mark(place(from), place(to));
    }

    /// Блок рядками: запрошення перед першим, праворуч угорі — позначка. Перший
    /// рядок, що виїхав угору, забирає із собою запрошення, як у readline. Кнопки
    /// історії нема: місце — набраному, а список відкриває Alt-h.
    pub(crate) fn render_prompt_block(&self, block: PromptBlock, columns: usize, focused: bool) -> AnyElement {
        let style = self.theme.commandline;
        let line_height = self.metrics.line_height;
        let row = |n: usize| self.prompt.line().render_row(block.first + n, self.prompt_style(), &self.metrics, focused);
        // Текст приймає мишу без запрошення: те — не його.
        let text = |rows: Vec<AnyElement>, top: usize, left: usize| {
            let this = self.this.clone();
            mc_widget::on_cell_select(
                div().flex().flex_col().children(rows),
                &self.metrics,
                move |column, row, event, _, cx| {
                    // Під блоком буває сітка Shell: клік у Prompt — не її.
                    cx.stop_propagation();
                    let clicks = event.click_count;
                    this.update(cx, |shell, cx| shell.prompt_clicked(Place::Rows(top + row, left + column), clicks, cx)).ok();
                },
                Some(SelectTarget::Prompt.tag()),
            )
        };
        let mut lines = Vec::new();
        let prefixed = usize::from(block.first == 0);
        if prefixed == 1 {
            lines.push(div().flex().h(line_height).child(self.prompt_prefix(columns, block.indent)).child(text(vec![row(0)], 0, block.indent)).into_any_element());
        }
        lines.push(text((prefixed..block.rows).map(row).collect(), prefixed, 0));
        let this = self.this.clone();
        let all_shown = block.all;
        div()
            .relative()
            .w_full()
            .h(line_height * block.rows as f32)
            .flex()
            .flex_col()
            .items_start()
            .bg(style.bg)
            .children(lines)
            .children(self.prompt_mark().filter(|_| block.width < columns).map(|mark| div().absolute().top_0().left(self.metrics.width_of(block.width)).child(self.waits_text(mark))))
            .on_scroll_wheel(move |event, _, cx| {
                // Видно все — колесо гортає screen під блоком.
                if all_shown {
                    return;
                }
                cx.stop_propagation();
                this.update(cx, |shell, cx| {
                    if let Some(shift) = shell.hand.wheel(crate::scrolling::wheel_delta(event), 3., &shell.metrics, &crate::scrolling::paces(cx))
                        && shell.prompt.line().rows_scroll(shift.rows().round() as i64)
                    {
                        cx.notify();
                    }
                })
                .ok();
            })
            .into_any_element()
    }

    /// Запрошення перед набраним завширшки `width`: під Shell — те, що намалював
    /// bash у рядку мітки `B` (SL-3.5, SL-7.1, DR-293), під Parent — складене
    /// локально (SL-5.3, §26.1).
    fn prompt_prefix(&self, columns: usize, width: usize) -> AnyElement {
        match self.session.shell.holder() {
            Some(Backend::Shell(id)) => self.shell_prompt_prefix(id, width).map_or_else(|| div().into_any_element(), |(prefix, _)| prefix),
            _ => self.text(self.displayed_prompt(columns), self.theme.commandline, Some(width)),
        }
    }

    pub(crate) fn waits_text(&self, mark: &'static str) -> AnyElement {
        self.text(mark.to_string(), mc_theme::Style::new(self.theme.palette.gray, self.theme.commandline.bg), Some(mc_text::display_width(mark))).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shelllayer::CodeScreen;

    /// Межа — пів вікна, а під Panels ще й мінімум панелей; один рядок — як був.
    #[test]
    fn висота_блоку() {
        let panels = CodeScreen::Panels { command_prompt: true, horizontal: false };
        let both = CodeScreen::Panels { command_prompt: true, horizontal: true };
        let height = |code, rows, prompt| Room { code, rows, prompt }.prompt_rows();
        assert_eq!(height(panels, 38, 1), 1);
        assert_eq!(height(panels, 38, 4), 4);
        assert_eq!(height(panels, 38, 5000), 19);
        assert_eq!(height(CodeScreen::File, 39, 5000), 19);
        assert_eq!(height(both, 16, 5000), 6, "двом панелям — по п'ять рядків");
        assert_eq!(height(panels, 3, 5000), 1);
        // Strip у спокої — рівно Prompt; під файлом рядка Prompt нема.
        assert_eq!(Room { code: panels, rows: 38, prompt: 4 }.rest(false), 4);
        assert_eq!(Room { code: CodeScreen::File, rows: 38, prompt: 4 }.rest(false), 0);
    }

    /// На screen Shell блок стоїть на рядку запрошення, а біля низу — вище.
    #[test]
    fn блок_на_screen_shell() {
        assert_eq!(shell_top(5, 4, 38), 5);
        assert_eq!(shell_top(34, 4, 38), 34);
        assert_eq!(shell_top(37, 4, 38), 34);
        assert_eq!(shell_top(37, 19, 38), 19);
    }
}
