//! Виділення тексту на екрані мишею з Shift (SPEC §4.8, DR-021).
//!
//! Як у терміналі, де MC дозволяє Shift+миша, але виділення не виходить за
//! бокс, у якому почалося: протягнув по колонці Name — отримав лише імена.

use super::*;
use gpui::{
    ClipboardItem, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    canvas,
};
use mc_widget::screen::{Cell, CellRect, Grid, ScreenRecorder, selection_rows};

/// Знаки слова, крім літер і цифр, — `word-char-exceptions` gnome-terminal:
/// Shift+подвійний клік бере шлях чи адресу цілком.
const WORD_CHARS: &str = "-,./?%&#:_=+@~";

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || WORD_CHARS.contains(ch)
}

/// Межі слова в рядку `row` навколо `col`, не за краями бокса `rect`
/// (включно). Клітинка не зі слова — `None`.
fn word_at(grid: &Grid, rect: CellRect, row: usize, col: usize) -> Option<(usize, usize)> {
    // Друга половина широкого знака належить знаку ліворуч.
    let in_word = |col: usize| match grid.get(row, col) {
        Cell::Char(ch) => is_word_char(ch),
        Cell::Wide => col > 0 && matches!(grid.get(row, col - 1), Cell::Char(ch) if is_word_char(ch)),
        _ => false,
    };
    if !in_word(col) {
        return None;
    }
    let mut first = col;
    while first > rect.left && in_word(first - 1) {
        first -= 1;
    }
    let mut last = col;
    while last < rect.right && in_word(last + 1) {
        last += 1;
    }
    Some((first, last))
}

pub(crate) struct ScreenSelection {
    rect: CellRect,
    anchor: (usize, usize),
    head: (usize, usize),
    dragging: bool,
    /// Слово з Shift+подвійного кліку: протягування його не міняє, а
    /// відпускання не скидає, хоч би слово було й з одного знака.
    word: bool,
}

impl ScreenSelection {
    /// Початок і кінець у порядку читання.
    fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

impl McShell {
    /// Підсвітка виділення і перехоплення миші. Ставиться поверх усього.
    pub(crate) fn render_selection(&self, cx: &mut Context<Self>) -> AnyElement {
        let m = &self.metrics;
        let mut layer = div().absolute().top_0().left_0().size_full();
        // Підсвітка — інверсія, як у gnome-terminal: кожен знак кольором свого
        // тла на кольорі свого тексту (B-082). Кольори клітинок пише сітка
        // екрана; клітинка без них (порожнє між боксами) бере кольори початку
        // виділення, а там нема — панелі. Текст не записується в сітку
        // екрана: сітка — те, що під виділенням.
        if let Some(selection) = &self.selection {
            let grid = ScreenRecorder::grid(cx);
            let (start, end) = selection.ordered();
            let fallback = grid
                .colors(selection.anchor.0, selection.anchor.1)
                .unwrap_or((self.theme.panel.fg, self.theme.panel.bg));
            for (row, first, last) in selection_rows(selection.rect, start, end) {
                let mut col = first;
                while col <= last {
                    let colors = grid.colors(row, col).unwrap_or(fallback);
                    let mut run_end = col;
                    while run_end < last && grid.colors(row, run_end + 1).unwrap_or(fallback) == colors {
                        run_end += 1;
                    }
                    layer = layer.child(
                        div()
                            .absolute()
                            .left(m.width_of(col))
                            .top(m.line_height * row as f32)
                            .w(m.width_of(run_end - col + 1))
                            .h(m.line_height)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .font(m.font.clone())
                            .text_size(m.font_size)
                            .line_height(m.line_height)
                            .text_color(colors.1)
                            .bg(colors.0)
                            .child(grid.row_text(row, col, run_end)),
                    );
                    col = run_end + 1;
                }
            }
        }
        let this = cx.entity().downgrade();
        layer
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        // Фаза захоплення: Shift+миша забирається до того, як
                        // клік дійде до панелі чи діалогу.
                        let down = this.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture
                                && down
                                    .update(cx, |shell, cx| shell.selection_down(event, cx))
                                    .unwrap_or(false)
                            {
                                cx.stop_propagation();
                            }
                        });
                        let moved = this.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture
                                && moved
                                    .update(cx, |shell, cx| shell.selection_move(event, cx))
                                    .unwrap_or(false)
                            {
                                cx.stop_propagation();
                            }
                        });
                        let up = this.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture
                                && up
                                    .update(cx, |shell, cx| shell.selection_up(event, cx))
                                    .unwrap_or(false)
                            {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .into_any_element()
    }

    fn selection_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        // Виділення постійне (DR-022): звичайний клік і рух курсора його не
        // знімають — лише нове виділення або Shift+клік без протягування.
        if event.button != MouseButton::Left || !event.modifiers.shift {
            return false;
        }
        let Some((row, col)) = ScreenRecorder::cell_at(cx, event.position) else {
            return false;
        };
        let grid = ScreenRecorder::grid(cx);
        // Shift+подвійний клік (B-088): слово під курсором, у межах бокса.
        if event.click_count == 2 {
            self.selection = grid.box_at(row, col).and_then(|rect| {
                let (first, last) = word_at(&grid, rect, row, col)?;
                Some(ScreenSelection {
                    rect,
                    anchor: (row, first),
                    head: (row, last),
                    dragging: true,
                    word: true,
                })
            });
            cx.notify();
            return true;
        }
        // Shift+потрійний клік — рядок бокса, а не зняте виділення
        // (codeReview260929 WGF #89).
        if event.click_count >= 3 {
            self.selection = grid.box_at(row, col).map(|rect| ScreenSelection {
                rect,
                anchor: (row, rect.left),
                head: (row, rect.right),
                dragging: true,
                word: true,
            });
            cx.notify();
            return true;
        }
        self.selection = grid.box_at(row, col).map(|rect| ScreenSelection {
            rect,
            anchor: (row, col),
            head: (row, col),
            dragging: true,
            word: false,
        });
        cx.notify();
        true
    }

    fn selection_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some(selection) = self.selection.as_mut().filter(|s| s.dragging) else {
            return false;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            return false;
        }
        if selection.word {
            return true;
        }
        if let Some((row, col)) = ScreenRecorder::cell_near(cx, event.position) {
            let r = selection.rect;
            let head = (row.clamp(r.top, r.bottom), col.clamp(r.left, r.right));
            if head != selection.head {
                selection.head = head;
                cx.notify();
            }
        }
        true
    }

    fn selection_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) -> bool {
        let Some(selection) = self.selection.as_mut().filter(|s| s.dragging) else {
            return false;
        };
        if event.button != MouseButton::Left {
            return false;
        }
        selection.dragging = false;
        if selection.anchor == selection.head && !selection.word {
            // Shift+клік без протягування — явне скидання виділення.
            self.selection = None;
        } else {
            let (start, end) = selection.ordered();
            let text = ScreenRecorder::grid(cx).selected_text(selection.rect, start, end);
            // Лише в PRIMARY — вставка середньою кнопкою. Буфер обміну
            // міняє тільки явна команда (B-071).
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
        cx.notify();
        true
    }
}
