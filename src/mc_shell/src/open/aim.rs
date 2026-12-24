//! Ціль на екрані файла й запит екрана файла (SPEC file-screen-query FQ-1).
//!
//! Довга дія людини над екраном файла — перехід на рядок, Ctl-End, край рядка,
//! розрізаного вікном, каретка на місці lscode, знахідка пошуку — кінчається
//! не замиканням, що шукає вікно, а ціллю: місцем у файлі й тим, що з ним
//! зробити. Куди її поставити, вирішує екран за тілом, яке на ньому зараз:
//! вікно, увесь текст (репліка, вигляд над буфером, двійник) чи простий
//! переглядач. Тіло могло змінитися, поки Opsbox рахував (FS-1.2, B-191).

use std::ops::Range;

use mc_textfile::place::FilePlace;
use mc_vfs::VfsError;

use super::*;
use super::window::Asked;

/// Що зробити з місцем у файлі (FQ-1.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Aim {
    /// Лише вікно навколо зміщення: каретка й верх лишаються (ріст за край,
    /// за яким вікно не росте; перебудова над файлом, знайденим наново).
    Around(u64),
    /// Рядок, у якому лежить `offset`: у вигляді — верхнім з початку
    /// (`mcview_bol`), у редакторі — каретка на його початок (FS-4.9).
    /// `lines` — число рядків, якщо його вже порахував номер від кінця.
    Line { offset: u64, lines: Option<u64> },
    /// Каретка на місце у файлі; `start` — зміщення початку його рядка.
    Caret { place: FilePlace, start: u64 },
    /// Каретка на зміщення (край рядка, розрізаного вікном, FS-5.4).
    CaretAt(u64),
    /// Знахідка пошуку (FO-4.2, FS-4.2).
    Hit(Range<u64>),
    /// Край файла; `size` — новий розмір від Opsbox (FS-4.7).
    Edge { bottom: bool, size: Option<u64> },
    /// Верх вигляду на зміщенні (повернення з простого переглядача, FS-4.8).
    Top(u64),
}

impl Aim {
    /// Куди стати новому вікну, коли ціль поза старим (FO-4.5): зміщення у
    /// файлі розміру `size`. Колонку місця — оцінкою від початку рядка
    /// (FQ-2.3).
    pub(crate) fn target(&self, size: u64) -> u64 {
        let at = match self {
            Aim::Around(offset) | Aim::CaretAt(offset) | Aim::Top(offset) | Aim::Line { offset, .. } => *offset,
            Aim::Caret { place, start } => start.saturating_add(place.bytes_hint()),
            Aim::Hit(range) => range.start,
            Aim::Edge { bottom: false, .. } => 0,
            Aim::Edge { bottom: true, size: new } => new.unwrap_or(size),
        };
        at.min(size)
    }
}

/// Як сказати людині про збій запиту екрана (FQ-1.3).
pub(crate) enum Fail {
    /// Дія з назвою: «Goto», «End».
    Titled(&'static str),
    /// Читання файла: «Cannot read», ім'я файла й причина (CE-6.2).
    Read(String),
}

impl Fail {
    pub(crate) fn say(self, shell: &mut McShell, err: VfsError) {
        match self {
            Fail::Titled(title) => {
                shell.modals.message(title, err.to_string());
            }
            Fail::Read(shown) => {
                shell.modals.error(format!("Cannot read\n{shown}\n{err}"));
            }
        }
    }
}

/// Запити дій людини над екраном, що йдуть (FQ-1.3): належать екранові, і
/// закриття екрана кидає їх разом із ним (FS-4.6). Відповідь, що прийшла,
/// сама виписується.
#[derive(Default)]
pub(crate) struct Queries {
    next: u64,
    tasks: Vec<(u64, gpui::Task<()>)>,
}

impl Queries {
    fn ticket(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn hold(&mut self, ticket: u64, task: gpui::Task<()>) {
        self.tasks.push((ticket, task));
    }

    /// Відповідь прийшла: задача доходить сама, екран її більше не тримає.
    fn done(&mut self, ticket: u64) {
        if let Some(at) = self.tasks.iter().position(|(held, _)| *held == ticket) {
            self.tasks.swap_remove(at).1.detach();
        }
    }
}

impl McShell {
    /// Ціль — тілу екрана `id`, яке на ньому зараз (FQ-1.2): у вікні —
    /// показати, поза ним — перейти поза вікно; в усьому тексті — через
    /// зміщення документа; у простому переглядачі — його кроком. `landed` —
    /// ціль приніс перехід поза вікно: нового переходу вона не починає, а що
    /// не влізло в нове вікно, ставиться якнайближче.
    pub(crate) fn aim_screen(&mut self, id: u64, aim: Aim, landed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file_by_id(id) else { return };
        let Some(holder) = file.shown().map(|shown| shown.holder()) else { return };
        match holder {
            Holder::Window => {
                if let Aim::Edge { bottom: true, size: Some(size) } = aim {
                    self.window_size(id, size);
                }
                if landed || self.window_holds(id, &aim, cx) {
                    self.aim_in_window(id, aim, window, cx);
                } else {
                    self.window_jump(id, aim, None, window, cx);
                }
            }
            Holder::Whole => self.aim_in_text(id, aim, window, cx),
            Holder::Viewer => self.aim_in_viewer(aim, cx),
            // Документ Markdown місце називає лише зміщенням верху.
            Holder::Other => {
                if let (Aim::Top(offset), Some(view)) = (aim, file.shown_view().and_then(FileView::markdown).cloned()) {
                    view.update(cx, |view, cx| view.goto(crate::goto::Goto::Offset(offset), window, cx));
                }
            }
        }
        self.editor_observed(cx);
        cx.notify();
    }

    /// Ціль у редакторі над усім текстом (FQ-1.2): зміщення — через формат
    /// документа (FO-3.5), місце — рядком буфера, бо рядок буфера тут і є
    /// рядок файла.
    fn aim_in_text(&mut self, id: u64, aim: Aim, window: &mut Window, cx: &mut Context<Self>) {
        let found = crate::editsearch::found_style(&self.theme);
        let Some(file) = self.file_by_id_mut(id) else { return };
        let edit = file.mode() == FileMode::Edit;
        let state = match (edit, file) {
            (true, file) => match file.doc_body_mut() {
                Some(Doc::Editor(editor)) => editor,
                _ => return,
            },
            (false, file) => match file.shown_view_mut() {
                Some(FileView::Whole(state)) => state,
                _ => return,
            },
        };
        // Рядок і байт у ньому для байта буфера.
        fn point(state: &mc_editor::McEditor, offset: usize, cx: &mut Context<McShell>) -> (u32, u32) {
            let row = state.line_of_offset(offset, cx);
            (row, offset.saturating_sub(state.line_offset(row, cx)) as u32)
        }
        match aim {
            Aim::Around(_) => {}
            Aim::Line { offset, .. } => {
                let row = state.line_of_offset(state.buffer_offset_of(offset, cx), cx);
                if edit {
                    state.goto_line(row + 1, window, cx);
                } else {
                    state.view_search_start = state.line_offset(row, cx);
                    state.show_line_at_top(row, window, cx);
                }
            }
            Aim::Caret { place, .. } => super::window::caret_in_text(state, place, window, cx),
            Aim::CaretAt(offset) => {
                let offset = state.buffer_offset_of(offset, cx);
                state.goto_offset(offset, window, cx);
            }
            Aim::Hit(hit) => {
                let (start, end) = (state.buffer_offset_of(hit.start, cx), state.buffer_offset_of(hit.end, cx));
                // Як знахідка першого етапу: каретка на початку в редакторі,
                // рядок знахідки — першим на екрані (FS-4.2).
                if edit {
                    state.goto_offset(start, window, cx);
                }
                state.view_search_start = start + 1;
                let (row, byte) = point(state, start, cx);
                state.show_byte_at_top(row, byte, window, cx);
                state.show_found(Some(start..end), found, cx);
            }
            Aim::Edge { bottom, .. } => {
                state.scroll_edge(bottom, window, cx);
                if edit {
                    let motion = if bottom { mc_editor::Motion::Bottom } else { mc_editor::Motion::Top };
                    state.move_plain(motion, window, cx);
                }
            }
            Aim::Top(offset) => {
                let (row, byte) = point(state, state.buffer_offset_of(offset, cx), cx);
                state.show_byte_at_top(row, byte, window, cx);
            }
        }
    }

    /// Ціль у простому переглядачі (FQ-1.2): тіло, що стало замість вигляду
    /// вікна (HEX, Format, сторінка).
    fn aim_in_viewer(&mut self, aim: Aim, cx: &mut Context<Self>) {
        match aim {
            Aim::Around(_) => {}
            Aim::Hit(hit) => self.viewer_show_found(hit, cx),
            Aim::Edge { bottom, .. } => self.viewer_step(move |viewer| viewer.goto_percent(if bottom { 100 } else { 0 }), cx),
            Aim::Line { offset, .. } | Aim::Top(offset) | Aim::CaretAt(offset) | Aim::Caret { start: offset, .. } => {
                self.viewer_step(move |viewer| viewer.goto_offset_line(offset), cx);
            }
        }
    }

    /// Запит екрана файла `id` (FQ-1.3): `asked` — відповідь джерела тексту
    /// вікна. Кінці: екран уже не той (закритий, не активний) — відповідь
    /// кинуто; збій — людині (`fail`); значення — `land`. Файл, знайдений
    /// наново, стає файлом вікна, а вікно — старим (PT-6.24); на збої вікно
    /// ще й перебудовується, бо ніхто інший його не перебудує.
    pub(crate) fn screen_query<T: 'static>(
        &mut self,
        id: u64,
        fail: Fail,
        asked: Asked<T>,
        land: impl FnOnce(&mut McShell, u64, T, &mut Window, &mut Context<McShell>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = crate::targets::Target::ActiveScreen(id);
        let Some(ticket) = self.file_by_id_mut(id).map(|file| file.queries.ticket()) else { return };
        let task = cx.spawn_in(window, async move |this, cx| {
            let (result, refound) = asked.await;
            this.update_in(cx, |this, window, cx| {
                if let Some(file) = this.file_by_id_mut(id) {
                    file.queries.done(ticket);
                }
                if !this.still(&target) {
                    return;
                }
                match result {
                    Ok(value) => {
                        this.window_refound(id, refound, false, cx);
                        land(this, id, value, window, cx);
                    }
                    Err(err) => {
                        this.window_refound(id, refound, true, cx);
                        fail.say(this, err);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(file) = self.file_by_id_mut(id) {
            file.queries.hold(ticket, task);
        }
    }

    /// Запит, чия відповідь — ціль (FQ-1.4): продовження одне — `aim_screen`.
    pub(crate) fn query_aim(&mut self, id: u64, fail: Fail, asked: Asked<Aim>, window: &mut Window, cx: &mut Context<Self>) {
        self.screen_query(id, fail, asked, |this, id, aim, window, cx| this.aim_screen(id, aim, false, window, cx), window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_textfile::place::FileColumn;

    /// Ціль переходу: колонка — від початку рядка (FQ-2.3, R-140), край —
    /// новим розміром, усе — не далі за кінець файла.
    #[test]
    fn ціль_переходу() {
        let place = FilePlace { line: 0, column: FileColumn::Byte(450_000) };
        assert_eq!(Aim::Caret { place, start: 100 }.target(1 << 30), 450_100);
        assert_eq!(Aim::Caret { place, start: 100 }.target(1000), 1000);
        assert_eq!(Aim::Edge { bottom: true, size: Some(5000) }.target(4000), 4000);
        assert_eq!(Aim::Edge { bottom: true, size: None }.target(4000), 4000);
        assert_eq!(Aim::Edge { bottom: false, size: None }.target(4000), 0);
        assert_eq!(Aim::Hit(10..20).target(4000), 10);
    }
}
