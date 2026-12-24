//! Показане місце редактора (SPEC GL-5.6, GL-7.1). Місце — прокрутка
//! рушія: рядок стану, каретка й пошук беруть його. Екран у русі відстає від
//! нього на лишок, і про це рушій питає щокадру (`Editor::shown_scroll`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{App, Context, Window};
use mc_scroll::{Glide, Pace};

use crate::McEditor;

/// Рух одного редактора.
#[derive(Default)]
pub(crate) struct Slide {
    glide: Glide,
    /// Клавіша сторінки веде каретку: на скільки рушій підтягне за нею екран, на
    /// стільки й рух.
    after_caret: Option<Turn>,
    /// Екран їде за кареткою: де вона стала, видно лише наприкінці.
    follows_caret: bool,
    /// Висота рядка в пікселях екрана: лишок лягає на них цілим (GL-4.2).
    row: u32,
}

impl Slide {
    /// Що малювати згори: місце, останній рядок і на скільки рядків рушій щойно
    /// підтягнув екран до каретки; `None` — його не просили.
    fn shown(&mut self, place: f64, last: f64, pulled: Option<f64>) -> f64 {
        if let Some(rows) = pulled {
            match self.after_caret.take() {
                Some(turn) => {
                    self.glide.go(rows, turn.pace, Instant::now());
                    self.follows_caret = true;
                }
                // Правка чи рух каретки: її рядок видно одразу.
                None => self.stop(),
            }
        }
        self.glide.limit(place, last - place);
        let row = self.row.max(1);
        let (up, over) = self.glide.above(row);
        place - up as f64 + f64::from(over) / f64::from(row)
    }

    fn stop(&mut self) {
        self.glide.stop();
        (self.after_caret, self.follows_caret) = (None, false);
    }
}

/// Клавіша сторінки.
#[derive(Clone, Copy)]
pub(crate) struct Turn {
    pub pace: Pace,
    /// На скільки рядків веде каретку.
    pub rows: u32,
}

/// Гачок рушія — на рух цього редактора.
pub(crate) fn hook(slide: &Rc<RefCell<Slide>>) -> Rc<dyn Fn(f64, f64, Option<f64>) -> f64> {
    let slide = slide.clone();
    Rc::new(move |place, last, pulled| slide.borrow_mut().shown(place, last, pulled))
}

/// Показане місце: рядок екрана, з якого він починається, з часткою рядка, що
/// вже за краєм.
pub(crate) fn top(editor: &mut editor::Editor, cx: &mut Context<editor::Editor>) -> f64 {
    let place = editor.scroll_position(cx).y;
    let Some(shown) = editor.shown_scroll.clone() else { return place };
    let last = editor.display_snapshot(cx).max_point().row().0;
    shown(place, last.into(), None)
}

impl McEditor {
    /// Рух — тому, хто веде кадри й жести. Діяти може й сам редактор
    /// (`lead`), тож на час дії рух у нього не позичено.
    pub fn glide<R>(&self, act: impl FnOnce(&mut Glide) -> R) -> R {
        let mut glide = std::mem::take(&mut self.slide.borrow_mut().glide);
        let done = act(&mut glide);
        self.slide.borrow_mut().glide = glide;
        done
    }

    /// Висота рядка в пікселях екрана.
    pub fn set_row_pixels(&self, row: u32) {
        self.slide.borrow_mut().row = row;
    }

    /// Екран стоїть на своєму місці.
    pub fn stop_motion(&self) {
        self.slide.borrow_mut().stop();
    }

    /// Рух редактора `old`, на місце якого стає цей: лишок у рядках екрана й від
    /// буфера не залежить (GL-5.7).
    pub fn take_motion(&self, old: &McEditor) {
        self.slide.swap(&old.slide);
    }

    /// Наступний рух каретки — сторінка в `rows` рядків (GL-5.6): екран, який
    /// рушій за нею підтягне, доїде.
    pub fn turn_by_caret(&self, pace: Pace, rows: u32) {
        self.slide.borrow_mut().after_caret = Some(Turn { pace, rows });
    }

    pub(crate) fn turn(&self) -> Option<Turn> {
        self.slide.borrow().after_caret
    }

    /// Рух каретки скінчено. Стояла вона вже на краю файла — рушій екрана не
    /// підтягуватиме, і наступний її рух уже не сторінка.
    pub(crate) fn turned<T: 'static>(&self, cx: &Context<T>) {
        if !self.editor.read(cx).has_autoscroll_request() {
            self.slide.borrow_mut().after_caret = None;
        }
    }

    /// Відкрите меню доповнення: клавіші сторінки ходять по ньому.
    pub fn menu_open(&self, cx: &App) -> bool {
        self.editor.read(cx).context_menu_visible()
    }

    /// Аркуш став. Їхав він за кареткою — рушій ще раз підтягує до неї екран:
    /// убік він уміє лише тоді, коли її рядок намальовано.
    pub fn motion_done<T: 'static>(&self, cx: &mut Context<T>) {
        if std::mem::take(&mut self.slide.borrow_mut().follows_caret) {
            self.editor.update(cx, |editor, cx| editor.request_autoscroll(editor::scroll::Autoscroll::fit(), cx));
        }
    }

    /// Місце — на `by` рядків екрана без руху каретки; вертає, на скільки воно
    /// зсунулося. Переглядач (`last_page`) униз стає на останній сторінці, а не
    /// відкриває порожній екран (`mcview_ascii_move_down`; codeReview261009
    /// #25), редактор — на останньому рядку.
    pub fn lead<T: 'static>(&self, by: i64, last_page: bool, window: &mut Window, cx: &mut Context<T>) -> i64 {
        {
            let mut slide = self.slide.borrow_mut();
            (slide.after_caret, slide.follows_caret) = (None, false);
        }
        let rows = self.rows.get();
        self.editor.update(cx, |editor, cx| {
            let mut position = editor.scroll_position(cx);
            let was = position.y.round();
            let mut to = (was + by as f64).max(0.);
            if by > 0 {
                let end = if last_page { crate::last_page_y(editor, rows, window, cx) } else { editor.display_snapshot(cx).max_point().row().0.into() };
                to = to.min(end.max(was));
            }
            if to != position.y {
                position.y = to;
                editor.set_scroll_position(position, window, cx);
            }
            (to - was) as i64
        })
    }

    /// Місце вигляду — на останній сторінці: далі показувати нема чого.
    pub fn at_last_page<T: 'static>(&self, window: &mut Window, cx: &mut Context<T>) -> bool {
        let rows = self.rows.get();
        self.editor.update(cx, |editor, cx| editor.scroll_position(cx).y.round() >= crate::last_page_y(editor, rows, window, cx))
    }

    /// На скільки пікселів точка вікна за верхнім (мінус) чи нижнім краєм тексту;
    /// нуль — у полі.
    pub fn over_edge(&self, at: gpui::Point<gpui::Pixels>, cx: &App) -> f32 {
        let Some(bounds) = self.editor.read(cx).last_bounds() else { return 0. };
        let over = if at.y < bounds.top() { at.y - bounds.top() } else { (at.y - bounds.bottom()).max(gpui::px(0.)) };
        over.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: Pace = Pace { start: 30., fade: 80. };

    #[test]
    fn сторінка_їде_за_кареткою_а_правка_стає_одразу() {
        let mut slide = Slide { row: 26, ..Default::default() };
        slide.after_caret = Some(Turn { pace: PAGE, rows: 40 });
        // Рушій підтягнув екран на 40 рядків: показане ще там, де було.
        assert_eq!(slide.shown(140., 1000., Some(40.)), 100.);
        assert!(slide.glide.is_moving() && slide.follows_caret);
        // Не просили — рух триває.
        assert_eq!(slide.shown(140., 1000., None), 100.);
        // Каретка пішла без жесту сторінки, хоч екран і не зсунувся.
        assert_eq!(slide.shown(140., 1000., Some(0.)), 140.);
        assert!(!slide.glide.is_moving());
    }

    #[test]
    fn показане_не_виходить_за_текст() {
        let mut slide = Slide { row: 26, ..Default::default() };
        slide.glide.go(40., PAGE, Instant::now());
        // Вікно великого файла відрізало початок: рядків над місцем лише 12.
        assert_eq!(slide.shown(12., 1000., None), 0.);
        slide.glide.go(-100., PAGE, Instant::now());
        assert_eq!(slide.shown(12., 50., None), 50.);
    }

    #[test]
    fn частка_рядка_лягає_на_піксель() {
        let mut slide = Slide { row: 26, ..Default::default() };
        slide.glide.go(0.51, PAGE, Instant::now());
        let shown = slide.shown(10., 100., None);
        assert_eq!(shown * 26., (shown * 26.).round());
        assert!((shown - 9.5).abs() < 0.001, "{shown}");
    }
}
