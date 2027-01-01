//! Виділення тексту на екрані мишею (SPEC §4.8, DR-021, B-189) — один
//! господар на вікно. Sht-протягування — будь-де, і на терміналі: текст
//! одразу в PRIMARY, підсвітка гасне за секунду (PriSel, DR-454).
//! Протягування без Sht (ClipSel) — там, де в елемента нема власного
//! виділення (`Grid::drag_owner`): редактор, переглядач, поле вводу й
//! Prompt позначають своє (`DragOwner::Select`), термінал і Markdown мають
//! власний жест (`DragOwner::Gesture`). ClipSel — лише для явного
//! копіювання в буфер обміну, тимчасовий: клік чи клавіша його знімають.
//! Клік — лише без протягування: натискання притримується до відпускання
//! (I-4.17e). Нове виділення знімає попереднє (`fresh_selection`).
//!
//! Як у терміналі, де MC дозволяє Sht-миша, але виділення не виходить за
//! бокс, у якому почалося: протягнув по колонці Name — отримав лише імена.

use super::*;
use gpui::{
    ClipboardItem, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    canvas,
};
use mc_widget::screen::{Cell, CellRect, Grid, ScreenRecorder, selection_rows};

/// Знаки слова, крім літер і цифр, — `word-char-exceptions` gnome-terminal:
/// подвійний клік бере шлях чи адресу цілком.
const WORD_CHARS: &str = "-,./?%&#:_=+@~";

pub(crate) fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || WORD_CHARS.contains(ch)
}

/// Межі слова навколо знака `at` (включно) — для термінала, чий текст лежить
/// у документі, а не в сітці. Не слово — `None`.
pub(crate) fn word_in(chars: &[char], at: usize) -> Option<(usize, usize)> {
    // Знак нульової ширини належить знаку ліворуч, як у клітинці сітки.
    let in_word = |ch: &char| is_word_char(*ch) || mc_text::display_width(ch.encode_utf8(&mut [0; 4])) == 0;
    chars.get(at).filter(|ch| in_word(ch))?;
    let first = at - chars[..at].iter().rev().take_while(|ch| in_word(ch)).count();
    let last = at + chars[at + 1..].iter().take_while(|ch| in_word(ch)).count();
    Some((first, last))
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

/// Узяте кліком поспіль: подвійний — слово під курсором, потрійний — рядок
/// бокса. Не слово чи клітинка рамки — `None`.
fn clicked(grid: &Grid, (row, col): (usize, usize), clicks: usize, kind: SelectionKind) -> Option<ScreenSelection> {
    let rect = grid.box_at(row, col)?;
    let (first, last) = if clicks >= 3 { (rect.left, rect.right) } else { word_at(grid, rect, row, col)? };
    Some(ScreenSelection { kind, rect, anchor: (row, first), head: (row, last), dragging: true, word: true })
}

/// Частка відтінку теми в тлі виділення Sht (I-4.17).
pub(crate) const PRIMARY_TINT: f32 = 0.4;

/// Скільки PriSel лишається на екрані після відпускання: текст уже в
/// PRIMARY, далі підсвітка лише смітила б екран (DR-454).
pub(crate) const PRIMARY_FADE: std::time::Duration = std::time::Duration::from_secs(1);

/// Sht-ліва кнопка — виділення на екрані (I-4.17), а не клік: його не
/// бачать ні панелі, ні діалоги, ні пауза strip (ST-5.3) — людина читає
/// показане, а не діє.
pub(crate) fn is_selection_press(event: &MouseDownEvent) -> bool {
    event.button == MouseButton::Left && event.modifiers.shift
}

/// Чиє виділення (SPEC I-4.20, DR-454): PriSel — Unix old school
/// copy-paste, Shift drag → PRIMARY, гасне за секунду; ClipSel — mainstream
/// copy-paste, Drag w/o Shift → Ctl-Ins → Clipboard, тимчасове. Не
/// змішуються: явна команда копіювання PriSel не бере.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionKind {
    Primary,
    Clip,
}

pub(crate) struct ScreenSelection {
    kind: SelectionKind,
    rect: CellRect,
    anchor: (usize, usize),
    head: (usize, usize),
    dragging: bool,
    /// Слово чи рядок із кліків поспіль: протягування його не міняє, а
    /// відпускання не скидає, хоч би слово було й з одного знака.
    word: bool,
}

/// Натиснута без Sht ліва кнопка, притримана до відпускання (I-4.17e):
/// відпустили на тій самій клітинці — клік, і натискання з відпусканням
/// ідуть елементам; зрушили — протягування, і натискання елементи не
/// бачать зовсім.
pub(crate) struct Press {
    down: MouseDownEvent,
    cell: (usize, usize),
    /// Колонки власника в рядку натискання: поле вводу — від краю до краю.
    span: (usize, usize),
    target: PressTarget,
    dragging: bool,
    /// Остання точка миші протягування: прокрутка за краєм повторює її.
    head: gpui::Point<gpui::Pixels>,
    /// Шар вводу й верхня модалка в мить натискання (RH-2.3): відпускання
    /// на іншому шарі кліком не стає.
    layer: (crate::input::InputLayer, Option<crate::input::modals::Ticket>),
}

/// Що стане з протягування.
#[derive(Clone, Copy)]
enum PressTarget {
    /// Виділення вікна в боксі; `None` — поза боксами, протягування нічого.
    Window(Option<CellRect>),
    /// Виділення елемента з міткою `screen::DragOwner::Select`.
    Select(SelectTarget),
}

/// Елементи з власним виділенням (`record_drag_select`): мітка в сітці
/// екрана — `tag`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SelectTarget {
    Editor,
    Viewer,
    Prompt,
    /// Поле діалогу: квиток модалки й віджет.
    Field(crate::input::modals::Ticket, crate::dialog_base::WidgetId),
}

impl SelectTarget {
    /// Вид — у старших восьми бітах; поле — квиток і віджет нижче.
    pub(crate) fn tag(self) -> u64 {
        match self {
            Self::Editor => 1 << 56,
            Self::Viewer => 2 << 56,
            Self::Prompt => 3 << 56,
            Self::Field(ticket, id) => 4 << 56 | (ticket.tag() & 0xff_ffff_ffff) << 16 | (id as u64 & 0xffff),
        }
    }

    fn from_tag(tag: u64) -> Option<Self> {
        Some(match tag >> 56 {
            1 => Self::Editor,
            2 => Self::Viewer,
            3 => Self::Prompt,
            4 => Self::Field(crate::input::modals::Ticket::from_tag(tag >> 16 & 0xff_ffff_ffff), (tag & 0xffff) as usize),
            _ => return None,
        })
    }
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
            // Виділення Sht — та сама інверсія з підмішаним відтінком теми:
            // видно, що виділене вже в PRIMARY (I-4.17).
            let tint = (selection.kind == SelectionKind::Primary).then(|| self.theme.primary_selection.bg.opacity(PRIMARY_TINT));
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
                            .bg(tint.map_or(colors.0, |tint| colors.0.blend(tint)))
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
                        // Фаза захоплення: Sht-миша і притримане натискання
                        // забираються до того, як дійдуть до панелі, діалогу
                        // чи редактора.
                        let down = this.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture
                                && down
                                    .update(cx, |shell, cx| shell.selection_down(event, window, cx))
                                    .unwrap_or(false)
                            {
                                cx.stop_propagation();
                            }
                        });
                        let moved = this.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture
                                && moved
                                    .update(cx, |shell, cx| shell.selection_move(event, window, cx))
                                    .unwrap_or(false)
                            {
                                cx.stop_propagation();
                            }
                        });
                        let up = this.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture
                                && up
                                    .update(cx, |shell, cx| shell.selection_up(event, window, cx))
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

    /// Нове виділення знімає попереднє (I-4.17b, MK-1.3): ClipSel і PriSel,
    /// виділення термінала й позначене в полі вводу. Блок редактора й
    /// позначені файли — постійні позначки MC, їх нове виділення не знімає.
    pub(crate) fn fresh_selection(&mut self, cx: &mut Context<Self>) {
        self.selection = None;
        self.unselect_terminal();
        if let Some(input) = self.input_field() {
            input.unmark();
        }
        if let Some(view) = self.active_markdown().cloned() {
            view.update(cx, |view, cx| view.unselect(cx));
        }
        cx.notify();
    }

    fn selection_down(&mut self, event: &MouseDownEvent, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Повтор притриманого натискання — клік, він іде елементам.
        if self.mouse_replay {
            return false;
        }
        // PriSel гасне саме (DR-454); ClipSel знімає будь-який клік.
        self.selection_press = None;
        if !is_selection_press(event) {
            self.pause_click = ScreenRecorder::cell_at(cx, event.position).map(|cell| (event.button, cell));
            if self.selection.as_ref().is_some_and(|s| s.kind == SelectionKind::Clip) {
                self.selection = None;
                cx.notify();
            }
            return self.hold_press(event, cx);
        }
        self.pause_click = None;
        let Some((row, col)) = ScreenRecorder::cell_at(cx, event.position) else {
            return false;
        };
        self.fresh_selection(cx);
        let grid = ScreenRecorder::grid(cx);
        // Відрендереного Markdown у сітці нема: його знаки не стоять по
        // клітинках, тож Sht-протягування там — його власне (MR-7.8).
        if self.active_markdown().is_some() && grid.drag_owner(row, col) == mc_widget::screen::DragOwner::Gesture {
            return false;
        }
        // Sht-подвійний клік (B-088) — слово в межах бокса, потрійний — рядок
        // бокса, а не зняте виділення (codeReview260929 WGF #89).
        if event.click_count >= 2 {
            self.selection = clicked(&grid, (row, col), event.click_count, SelectionKind::Primary);
            cx.notify();
            return true;
        }
        self.selection = grid.box_at(row, col).map(|rect| ScreenSelection {
            kind: SelectionKind::Primary,
            rect,
            anchor: (row, col),
            head: (row, col),
            dragging: true,
            word: false,
        });
        cx.notify();
        true
    }

    /// Ліва кнопка без Sht притримується до відпускання (I-4.17e): клік
    /// спрацьовує, лише коли не було протягування. Не притримується
    /// натискання з Ctl, Win, Fn, з Alt поза елементами з власним виділенням
    /// і в елементі з власним жестом.
    fn hold_press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let m = &event.modifiers;
        if event.button != MouseButton::Left || m.control || m.platform || m.function {
            return false;
        }
        let Some(cell) = ScreenRecorder::cell_at(cx, event.position) else {
            return false;
        };
        let grid = ScreenRecorder::grid(cx);
        let owner = grid.drag_owner(cell.0, cell.1);
        // Клік поспіль там, де він нічого не робить, бере слово чи рядок, як із
        // Sht, але для Ctl-Ins (I-4.17f). У діалозі й меню кліки — їхні.
        if event.click_count >= 2
            && !m.alt
            && owner == mc_widget::screen::DragOwner::Window
            && !matches!(self.input_layer().top(), crate::input::InputLayer::Menu | crate::input::InputLayer::Modal)
            && let Some(selection) = clicked(&grid, cell, event.click_count, SelectionKind::Clip)
            && !grid.selected_text(selection.rect, selection.anchor, selection.head).is_empty()
        {
            self.fresh_selection(cx);
            self.selection = Some(selection);
            return true;
        }
        let target = match owner {
            // Термінал і Markdown ставлять своє виділення самі, уже після шару
            // миші: попереднє — геть (MK-1.3, R-347).
            mc_widget::screen::DragOwner::Gesture => {
                self.fresh_selection(cx);
                return false;
            }
            mc_widget::screen::DragOwner::Select(tag) => match SelectTarget::from_tag(tag) {
                Some(target) => PressTarget::Select(target),
                None => return false,
            },
            // Alt-протягування поза елементами з власним виділенням лишено
            // під перетягування файлів (PRD V-7.9): натискання йде одразу.
            mc_widget::screen::DragOwner::Window | mc_widget::screen::DragOwner::Click if m.alt => return false,
            mc_widget::screen::DragOwner::Window | mc_widget::screen::DragOwner::Click => PressTarget::Window(grid.box_at(cell.0, cell.1)),
        };
        let span = grid.owner_span(cell.0, cell.1);
        let layer = self.press_layer();
        let text = match target {
            PressTarget::Select(SelectTarget::Editor) => self.active_editor_mut(),
            PressTarget::Select(SelectTarget::Viewer) => self.active_source_mut(),
            _ => None,
        };
        if let Some(text) = text {
            text.drag_start(event.position, cx);
        }
        self.selection_press = Some(Press { down: event.clone(), cell, span, target, dragging: false, head: event.position, layer });
        true
    }

    fn selection_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(press) = self.selection_press.as_mut() {
            if event.pressed_button != Some(MouseButton::Left) {
                return false;
            }
            let Some(at) = ScreenRecorder::cell_near(cx, event.position) else { return true };
            // Протягування — щойно миша зійшла з клітинки, де натиснули.
            if !press.dragging && at == press.cell {
                return true;
            }
            let started = !press.dragging;
            press.dragging = true;
            press.head = event.position;
            let (target, anchor) = (press.target, press.cell);
            // Нове виділення — одне на екрані (MK-1.3, R-46, R-67).
            if started {
                self.fresh_selection(cx);
            }
            match target {
                PressTarget::Window(None) => {}
                PressTarget::Window(Some(rect)) => {
                    let head = (at.0.clamp(rect.top, rect.bottom), at.1.clamp(rect.left, rect.right));
                    if head != anchor {
                        self.selection = Some(ScreenSelection { kind: SelectionKind::Clip, rect, anchor, head, dragging: true, word: false });
                    } else {
                        self.selection = None;
                    }
                    cx.notify();
                }
                PressTarget::Select(target) => {
                    self.drag_select(target, window, cx);
                    if matches!(target, SelectTarget::Editor | SelectTarget::Viewer) {
                        self.drag_scroll(window, cx);
                    }
                }
            }
            return true;
        }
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

    fn selection_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.mouse_replay {
            return false;
        }
        if event.button == MouseButton::Left {
            self.remember_terminal_selection(cx);
        }
        // Відпускання там само, де натиснули, — клік: він знімає паузу
        // (ST-5.3, MK-3.3); протягування з Sht чи без паузу лишає.
        let click = self.pause_click.take().is_some_and(|(button, cell)| button == event.button && ScreenRecorder::cell_at(cx, event.position) == Some(cell));
        if event.button == MouseButton::Left
            && let Some(press) = self.selection_press.take()
        {
            self.drag_scroll = None;
            if !press.dragging {
                // Натискання належить шару, на якому його зроблено (RH-2.3):
                // Esc закрив діалог — відпускання не клік по тому, що під ним.
                if press.layer == self.press_layer() {
                    self.release_pause(cx);
                    self.replay_click(press.down, event.clone(), window, cx);
                }
            } else if let Some(selection) = self.selection.as_mut() {
                // Протягнуте без Sht — лише для явного копіювання (B-189).
                selection.dragging = false;
            }
            cx.notify();
            return true;
        }
        if click {
            self.release_pause(cx);
        }
        let Some(selection) = self.selection.as_mut().filter(|s| s.dragging) else {
            return false;
        };
        if event.button != MouseButton::Left {
            return false;
        }
        selection.dragging = false;
        if selection.kind == SelectionKind::Clip {
            // Протягнуте без Sht — лише для явного копіювання (B-189).
            cx.notify();
            return true;
        }
        if selection.anchor == selection.head && !selection.word {
            // Sht-клік без протягування — явне скидання виділення.
            self.selection = None;
        } else {
            let (start, end) = selection.ordered();
            let text = ScreenRecorder::grid(cx).selected_text(selection.rect, start, end);
            // Лише в PRIMARY — вставка середньою кнопкою. Буфер обміну
            // міняє тільки явна команда над ClipSel (B-071, DR-454).
            cx.write_to_primary(ClipboardItem::new_string(text));
            self.fade_primary(cx);
        }
        cx.notify();
        true
    }

    /// Шар, що бере мишу зараз (RH-2.3).
    fn press_layer(&self) -> (crate::input::InputLayer, Option<crate::input::modals::Ticket>) {
        (self.input_layer().top(), self.modals.top_ticket())
    }

    /// PriSel гасне через `PRIMARY_FADE` після відпускання, якщо його не
    /// змінили новим протягуванням (DR-454).
    fn fade_primary(&mut self, cx: &mut Context<Self>) {
        self.primary_fade = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PRIMARY_FADE).await;
            let _ = this.update(cx, |this, cx| {
                if this.selection.as_ref().is_some_and(|s| s.kind == SelectionKind::Primary && !s.dragging) {
                    this.selection = None;
                    cx.notify();
                }
            });
        }));
    }

    /// Клік без протягування: притримане натискання і відпускання ідуть
    /// елементам як є, після поточної події — вкладена розсилка подій GPUI
    /// не бачила б слухачів.
    fn replay_click(&mut self, down: MouseDownEvent, up: MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().downgrade();
        let handle = window.window_handle();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                let _ = shell.update(cx, |shell, _| shell.mouse_replay = true);
                window.dispatch_event(gpui::PlatformInput::MouseDown(down), cx);
                window.dispatch_event(gpui::PlatformInput::MouseUp(up), cx);
                let _ = shell.update(cx, |shell, _| shell.mouse_replay = false);
            });
        });
    }

    /// Протягування в елементі з власним виділенням: позначене від точки
    /// натискання до миші, курсор і каретка стоять (I-4.17e).
    fn drag_select(&mut self, target: SelectTarget, window: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = self.selection_press.as_ref() else { return };
        let (head, column) = (press.head, press.down.modifiers.alt);
        // Поле — у колонках від його лівого краю; миша за краєм — край.
        let (left, right) = press.span;
        let from = press.cell.1 - left;
        let to = ScreenRecorder::cell_near(cx, head).map_or(from, |(_, col)| col.clamp(left, right + 1) - left);
        match target {
            SelectTarget::Editor | SelectTarget::Viewer => {
                let editor = if target == SelectTarget::Editor { self.active_editor_mut() } else { self.active_source_mut() };
                if let Some(editor) = editor {
                    editor.drag_block(head, column, cx);
                    if target == SelectTarget::Editor {
                        self.editor_observed(cx);
                    }
                }
            }
            SelectTarget::Prompt => {
                let (cell, span) = (press.cell, press.span);
                let to = ScreenRecorder::cell_near(cx, head).unwrap_or(cell);
                self.prompt_dragged(cell, to, span, window);
            }
            // Протягування ставить фокус у поле, як клік, — позначене буває
            // лише там, де його видно й бере копіювання (MK-1.4, R-45).
            SelectTarget::Field(ticket, id) => {
                self.with_dialog(ticket, window, cx, move |dialog, dcx| {
                    if crate::dialog::focus_field(dialog, dcx, id)
                        && let Some(input) = dialog.field(id)
                    {
                        input.mark_columns(from, to);
                    }
                    crate::dialog::DialogKey::Taken
                });
            }
        }
        cx.notify();
    }

    /// Поки триває протягування блоку, вікно раз у `DRAG_EVERY` гортає текст до
    /// миші, якщо та за краєм, і повторює її останню точку.
    fn drag_scroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag_scroll.is_some() {
            return;
        }
        self.drag_scroll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(crate::scrolling::DRAG_EVERY).await;
                let going = this.update_in(cx, |this, window, cx| {
                    let Some((PressTarget::Select(target), head)) = this.selection_press.as_ref().filter(|p| p.dragging).map(|p| (p.target, p.head)) else {
                        return false;
                    };
                    let over = this.shown_text().map_or(0., |state| state.over_edge(head, cx));
                    let rows = crate::scrolling::drag_rows(over, this.metrics.line_height.into());
                    if rows != 0 {
                        this.text_shift(crate::scrolling::Shift::Rows(rows, crate::scrolling::paces(cx).line), window, cx);
                    }
                    this.drag_select(target, window, cx);
                    true
                });
                if !matches!(going, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Клавіша прийшла (MK-3.1): ClipSel знімає будь-яка, і копіювання теж
    /// (I-4.17b). Знімається він уже після розсилки: команді копіювання він ще
    /// потрібен. PriSel клавіш не бачить (DR-454). Кличе гачок клавіш вікна:
    /// слухач `on_key_down` клавіш із прив'язками (F9, стрілки) не бачить. Самий
    /// модифікатор GPUI теж подає клавішею, коли його відпустили, — він нічого
    /// не знімає.
    pub(crate) fn selection_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        if matches!(keystroke.key.as_str(), "shift" | "control" | "alt" | "platform" | "function") {
            return;
        }
        if !self.selection.as_ref().is_some_and(|s| s.kind == SelectionKind::Clip) {
            return;
        }
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| {
                if this.selection.as_ref().is_some_and(|s| s.kind == SelectionKind::Clip) {
                    this.selection = None;
                    cx.notify();
                }
            })
            .ok();
        });
    }

    /// ClipSel — його бере явна команда копіювання; PriSel — ні (DR-454).
    pub(crate) fn clip_selection_text(&self, cx: &App) -> Option<String> {
        let selection = self.selection.as_ref().filter(|s| s.kind == SelectionKind::Clip)?;
        let (start, end) = selection.ordered();
        Some(ScreenRecorder::grid(cx).selected_text(selection.rect, start, end))
    }
}
