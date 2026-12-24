//! Назад і вперед (SPEC §65, DR-542): місця, з яких людина стрибнула, — одна
//! історія вікна на переглядач і редактор, через файли.
//!
//! Стрибок — дія, що веде на назване місце: пошук, край файла, Goto, закладка,
//! посилання, визначення й символ lscode. Перед ним викликається
//! [`McShell::trail_leave`], перед показом знахідки — [`McShell::trail_search`].
//! Гортання сюди не пише.

use gpui::{Context, Window};
use mc_textfile::place::{ColumnUnit, FilePlace};
use mc_vfs::DocPlace;

use crate::open::{Aim, At, OpenRequest, Placed, Shown, Top};
use crate::views::FileMode;
use crate::{JumpBack, JumpForward, McShell};

/// Де людина була у файлі.
#[derive(Clone, Copy, Debug)]
enum Spot {
    /// Редактор: каретка.
    Caret(FilePlace),
    /// Переглядач: зміщення у файлі того, що згори, і його рядок, коли він
    /// відомий (простий переглядач рядків не рахує).
    Top { offset: u64, line: Option<u32> },
}

impl PartialEq for Spot {
    /// Рядок верху — лише підказка: у вікні файла він з'являється згодом, а
    /// місце те саме.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Spot::Caret(a), Spot::Caret(b)) => a == b,
            (Spot::Top { offset: a, .. }, Spot::Top { offset: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// Місце історії: файл, екран, на якому він був, і де в ньому.
#[derive(Clone, Debug)]
struct Stop {
    /// Екран показу: файл законно буває на двох (FL-4.3), а документ без імені
    /// інакше й не знайти. Закритий — файл відкривається за шляхом.
    screen: u64,
    path: DocPlace,
    spot: Spot,
}

impl PartialEq for Stop {
    fn eq(&self, other: &Self) -> bool {
        let same_file = self.screen == other.screen || (self.path == other.path && self.path.path().is_some());
        same_file && self.spot == other.spot
    }
}

/// Пошук, що триває: показана знахідка і що шукали.
struct Series {
    screen: u64,
    pattern: String,
    hit: u64,
}

/// Історія вікна.
#[derive(Default)]
pub(crate) struct Trail {
    stops: Vec<Stop>,
    /// Місце, на якому людина стоїть, ходячи історією; за останнім — ще не
    /// ходила.
    at: usize,
    series: Option<Series>,
}

impl Trail {
    /// Стрибок з місця `here`: «вперед» зникає.
    fn leave(&mut self, here: Stop) {
        self.series = None;
        self.stops.truncate(self.at);
        if self.stops.last() != Some(&here) {
            self.stops.push(here);
        }
        self.at = self.stops.len();
    }

    /// Крок назад від `here`. Місце, де людина вже стоїть, і місце, якого
    /// більше нема (`gone`), кроком не є. Перший крок назад лишає `here` в
    /// історії, щоб було куди вертатись.
    fn back(&mut self, here: Option<Stop>, gone: impl Fn(&Stop) -> bool) -> Option<Stop> {
        let to = (0..self.at).rev().find(|index| Some(&self.stops[*index]) != here.as_ref() && !gone(&self.stops[*index]))?;
        if self.at == self.stops.len()
            && let Some(here) = here
            && self.stops.last() != Some(&here)
        {
            self.stops.push(here);
        }
        self.go(to)
    }

    fn forward(&mut self, here: Option<Stop>, gone: impl Fn(&Stop) -> bool) -> Option<Stop> {
        let to = (self.at + 1..self.stops.len()).find(|index| Some(&self.stops[*index]) != here.as_ref() && !gone(&self.stops[*index]))?;
        self.go(to)
    }

    fn go(&mut self, to: usize) -> Option<Stop> {
        self.series = None;
        self.at = to;
        self.stops.get(to).cloned()
    }
}

impl McShell {
    /// Людина зараз стрибне: місце, де вона є, — в історію.
    pub(crate) fn trail_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(here) = self.trail_here(window, cx) {
            self.trail.leave(here);
        }
    }

    /// Пошук `pattern` зараз покаже знахідку на `hit`. Пошук того самого, поки
    /// попередня знахідка перед очима, — один стрибок: назад він вертає туди,
    /// де людина читала до пошуку, а не на попередню знахідку.
    pub(crate) fn trail_search(&mut self, pattern: &str, hit: u64, window: &mut Window, cx: &mut Context<Self>) {
        let screen = self.active_screen();
        let shown = self.trail.series.as_ref().filter(|series| series.screen == screen && series.pattern == pattern).map(|series| series.hit);
        if !shown.is_some_and(|hit| self.trail_sees(hit, window, cx)) {
            self.trail_leave(window, cx);
        }
        self.trail.series = Some(Series { screen, pattern: pattern.to_string(), hit });
    }

    /// Чи знахідка `hit` ще перед очима: у переглядачі — на екрані, у
    /// редакторі — під кареткою.
    fn trail_sees(&self, hit: u64, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(shown) = self.file().and_then(|file| file.shown()) else { return false };
        match shown {
            Shown::Editor(state, None) => state.cursor_offset(cx) as u64 == hit,
            Shown::Editor(state, Some(win)) | Shown::Source(state, Some(win)) => {
                let ((top, from), (bottom, to)) = state.visible_points(cx);
                (win.offset_of(top, from as usize)..=win.offset_of(bottom, to as usize)).contains(&hit)
            }
            Shown::Source(state, None) => {
                let ((top, from), (bottom, to)) = state.visible_points(cx);
                let at = |row: u32, column: u32, cx: &mut Context<Self>| state.line_offset(row, cx) as u64 + u64::from(column);
                (at(top, from, cx)..=at(bottom, to, cx)).contains(&hit)
            }
            Shown::Text(viewer) => (viewer.top..viewer.dpy_end).contains(&hit),
            Shown::Markdown(view) => view.read(cx).search_start(window) == hit + 1,
            Shown::Image => false,
        }
    }

    /// Де людина є: у файлі на активному екрані. Панелі, картинка, перший етап
    /// F4, поки номер рядка невідомий, — місця не мають.
    fn trail_here(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Stop> {
        let screen = self.active_screen();
        let file = self.file()?;
        let path = file.path().clone();
        let spot = match file.mode() {
            FileMode::Edit => match self.caret_place(screen, ColumnUnit::Byte, cx)? {
                Placed::At(place) => Spot::Caret(place),
                Placed::Unknown => return None,
            },
            FileMode::View => {
                let (line, offset) = self.screen_top(screen, window, cx)?;
                Spot::Top { offset, line }
            }
        };
        Some(Stop { screen, path, spot })
    }

    /// Alt--: туди, звідки стрибнули. Нема куди — нічого.
    pub(crate) fn jump_back(&mut self, _: &JumpBack, window: &mut Window, cx: &mut Context<Self>) {
        self.trail_step(false, window, cx);
    }

    /// Alt-+: знову туди, звідки вернулись.
    pub(crate) fn jump_forward(&mut self, _: &JumpForward, window: &mut Window, cx: &mut Context<Self>) {
        self.trail_step(true, window, cx);
    }

    fn trail_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.trail_here(window, cx);
        let mut trail = std::mem::take(&mut self.trail);
        // Документ без імені живе, поки відкритий його екран.
        let gone = |stop: &Stop| stop.path.path().is_none() && self.file_by_id(stop.screen).is_none();
        let to = if forward { trail.forward(here, gone) } else { trail.back(here, gone) };
        self.trail = trail;
        if let Some(stop) = to {
            self.trail_go(stop, window, cx);
        }
    }

    fn trail_go(&mut self, stop: Stop, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.file_by_id(stop.screen).map(|file| (file.path().clone(), file.mode()));
        // Шлях — теперішній: файл могли зберегти під іншим іменем.
        let path = open.as_ref().map_or(stop.path, |(path, _)| path.clone());
        let request = match stop.spot {
            Spot::Caret(place) => OpenRequest::edit(path).at(At::Caret(place)),
            // З редактора в перегляд екран переходить на рядок.
            Spot::Top { line: Some(line), .. } if matches!(open, Some((_, FileMode::Edit))) => OpenRequest::view(path).at(At::Top(Top::Line(line))),
            Spot::Top { offset, .. } => OpenRequest::view(path).at(At::Top(Top::Offset(offset as usize))).then(move |_, id, window, cx| {
                // Вікно файла стає в екран після продовження запиту.
                cx.defer_in(window, move |this, window, cx| {
                    if this.active_screen() == id && this.is_viewing() {
                        this.aim_screen(id, Aim::Top(offset), false, window, cx);
                    }
                });
            }),
        };
        let request = if open.is_some() { request.screen(stop.screen) } else { request };
        self.open_file(request, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(screen: u64, offset: u64) -> Stop {
        Stop { screen, path: DocPlace::Unnamed, spot: Spot::Top { offset, line: None } }
    }

    fn offset(stop: Option<Stop>) -> Option<(u64, u64)> {
        stop.map(|stop| match stop.spot {
            Spot::Top { offset, .. } => (stop.screen, offset),
            Spot::Caret(place) => (stop.screen, place.line),
        })
    }

    #[test]
    fn назад_і_вперед_через_файли() {
        let mut trail = Trail::default();
        trail.leave(stop(1, 10));
        trail.leave(stop(1, 500));
        assert_eq!(offset(trail.back(Some(stop(2, 7)), |_| false)), Some((1, 500)));
        assert_eq!(offset(trail.back(Some(stop(1, 500)), |_| false)), Some((1, 10)));
        assert_eq!(offset(trail.back(Some(stop(1, 10)), |_| false)), None);
        assert_eq!(offset(trail.forward(Some(stop(1, 10)), |_| false)), Some((1, 500)));
        assert_eq!(offset(trail.forward(Some(stop(1, 500)), |_| false)), Some((2, 7)));
        assert_eq!(offset(trail.forward(Some(stop(2, 7)), |_| false)), None);
    }

    #[test]
    fn новий_стрибок_прибирає_вперед() {
        let mut trail = Trail::default();
        trail.leave(stop(1, 10));
        trail.leave(stop(1, 20));
        trail.back(Some(stop(1, 30)), |_| false);
        trail.back(Some(stop(1, 20)), |_| false);
        // Прочитали трохи далі й стрибнули знову.
        trail.leave(stop(1, 12));
        assert_eq!(offset(trail.forward(Some(stop(1, 90)), |_| false)), None);
        assert_eq!(offset(trail.back(Some(stop(1, 90)), |_| false)), Some((1, 12)));
        assert_eq!(offset(trail.back(Some(stop(1, 12)), |_| false)), None);
    }

    /// Стрибок, що нікуди не привів, — не крок: Alt-- завжди видно.
    #[test]
    fn крок_на_місці_пропускається() {
        let mut trail = Trail::default();
        trail.leave(stop(1, 10));
        trail.leave(stop(1, 0));
        trail.leave(stop(1, 0));
        assert_eq!(offset(trail.back(Some(stop(1, 0)), |_| false)), Some((1, 10)));
        assert_eq!(offset(trail.forward(Some(stop(1, 10)), |_| false)), Some((1, 0)));
    }

    #[test]
    fn закритий_документ_без_імені_пропускається() {
        let mut trail = Trail::default();
        trail.leave(stop(1, 10));
        trail.leave(stop(2, 10));
        assert_eq!(offset(trail.back(Some(stop(3, 0)), |stop| stop.screen == 2)), Some((1, 10)));
        assert_eq!(offset(trail.back(Some(stop(1, 10)), |stop| stop.screen == 2)), None);
    }
}
