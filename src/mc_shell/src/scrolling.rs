//! Прокрутка вікна (SPEC §64): характер руху з налаштувань, рука людини на
//! колесі й клавішах сторінки, кадри аркуша, що їде. Де місце й що намальовано,
//! знає сам екран.

use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{App, Context, DispatchPhase, Global, HitboxBehavior, IntoElement, Pixels, ScrollDelta, ScrollWheelEvent, Window, canvas, px};
use mc_scroll::{Carry, Glide, Pace};
use mc_text::TextMetrics;

use crate::McShell;
use crate::keysflow::{self, Step};
use crate::runs::ShellScreen;
use crate::runscroll::Scroller;
use crate::screens::Screen;
use crate::views::{FileMode, FileScreen, FileView};

/// Характер руху за жестом (GL-3.1): звідки прийшов зсув, такий і рух.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Paces {
    /// Клацання колеса.
    pub wheel: Pace,
    /// Стрілки й протягування виділення за край.
    pub line: Pace,
    /// PageUp, PageDown і половини сторінки.
    pub page: Pace,
    /// Скільки екранів за секунду гортає утримана клавіша сторінки (GL-3.2).
    pub page_speed: f64,
}

impl Paces {
    /// Скільки проходить утримана сторінка за `time`: `screen` — екран, `page` —
    /// крок натискання, більшого й важкий кадр не дає.
    pub fn flowed(&self, screen: f64, page: f64, time: Duration) -> f64 {
        (screen * self.page_speed * time.as_secs_f64()).min(page)
    }
}

#[derive(Default)]
struct Scrolling(mc_config::Scrolling);

impl Global for Scrolling {}

/// Налаштування прочитано чи змінено: діє з наступного жесту (GL-6).
pub(crate) fn set(config: mc_config::Scrolling, cx: &mut App) {
    cx.set_global(Scrolling(config));
}

pub(crate) fn paces(cx: &App) -> Paces {
    let config = cx.try_global::<Scrolling>().map_or_else(mc_config::Scrolling::default, |scrolling| scrolling.0);
    let pace = |start: u32, fade: u32| Pace { start: start.into(), fade: fade.into() };
    Paces {
        wheel: pace(config.wheel_start, config.wheel_fade),
        line: pace(config.line_start, config.line_fade),
        page: pace(config.page_start, config.page_fade),
        page_speed: config.page_speed.into(),
    }
}

/// Зсув, якого просить людина; плюс — униз.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Shift {
    /// Цілі рядки.
    Rows(i64, Pace),
    /// Пальці на тачпаді: показане йде рівно за ними, а місцем стає найближчий
    /// рядок (GL-3.4). У рядках.
    Fingers(f64, Pace),
}

impl Shift {
    /// На скільки рядків просять.
    pub fn rows(self) -> f64 {
        match self {
            Shift::Rows(by, _) => by as f64,
            Shift::Fingers(by, _) => by,
        }
    }

    /// Той самий жест на `by` рядків.
    pub fn of(self, by: f64) -> Self {
        match self {
            Shift::Rows(_, pace) => Shift::Rows(by.round() as i64, pace),
            Shift::Fingers(_, pace) => Shift::Fingers(by, pace),
        }
    }

    /// `lead` веде місце на стільки рядків і каже, на скільки воно справді
    /// зсунулося.
    pub fn apply(self, glide: &mut Glide, lead: impl FnOnce(i64) -> i64) {
        match self {
            Shift::Rows(by, pace) => glide.go(lead(by) as f64, pace, Instant::now()),
            Shift::Fingers(by, pace) => {
                let to = by - glide.rest();
                let moved = lead(to.round() as i64);
                glide.follow(moved as f64 - to, pace, Instant::now());
            }
        }
    }
}

/// У скільки разів швидше гортають колесо й тачпад із Alt — як у рушії
/// (`fast_scroll_sensitivity`).
const FAST: f32 = 4.;

/// Скільки гортає подія колеса чи тачпада (GL-3.5).
pub(crate) fn wheel_delta(event: &ScrollWheelEvent) -> ScrollDelta {
    let speed = if event.modifiers.alt { FAST } else { 1. };
    match event.delta {
        ScrollDelta::Lines(by) => ScrollDelta::Lines(by * speed),
        ScrollDelta::Pixels(by) => ScrollDelta::Pixels(by * speed),
    }
}

/// Рука людини на колесі й клавішах сторінки — для екранів, що гортають рядками.
#[derive(Default)]
pub(crate) struct Hand {
    clicks: Carry,
    pages: Carry,
}

impl Hand {
    /// Колесо — `click` рядків за клацання — чи тачпад.
    pub fn wheel(&mut self, delta: ScrollDelta, click: f64, metrics: &TextMetrics, paces: &Paces) -> Option<Shift> {
        match delta {
            // Клацання GPUI віддає трьома рядками, а частками — колесо з дрібним
            // кроком і тачпад на X11 (GL-3.5).
            ScrollDelta::Lines(lines) => {
                let rows = self.clicks.whole(-f64::from(lines.y) * click / 3.);
                (rows != 0).then_some(Shift::Rows(rows, paces.wheel))
            }
            ScrollDelta::Pixels(by) => (by.y != px(0.)).then(|| Shift::Fingers(-f64::from(by.y / metrics.line_height), paces.line)),
        }
    }

    /// Гортання вбік, у колонках; `None` — подія більше вниз чи вгору.
    pub fn sideways(&mut self, delta: ScrollDelta, metrics: &TextMetrics) -> Option<f64> {
        let (x, y, column) = match delta {
            ScrollDelta::Lines(by) => (by.x, by.y, 1.),
            ScrollDelta::Pixels(by) => (by.x.into(), by.y.into(), metrics.cell_width.into()),
        };
        (x.abs() > y.abs()).then(|| -f64::from(x / column))
    }

    /// Клавіша сторінки: `page` — крок натискання, `screen` — рядків на екрані.
    /// Утримана тече (GL-3.2).
    pub fn page(&mut self, down: bool, page: usize, screen: usize, paces: &Paces) -> Shift {
        let way = if down { 1. } else { -1. };
        let rows = match keysflow::step() {
            Step::Whole => {
                self.pages = Carry::default();
                way as i64 * page as i64
            }
            Step::Part(time) => self.pages.whole(way * paces.flowed(screen as f64, page as f64, time)),
        };
        Shift::Rows(rows, paces.page)
    }
}

/// Як часто гортає миша, що тягне виділення за край.
pub(crate) const DRAG_EVERY: Duration = Duration::from_millis(50);

/// Рядків за раз, поки мишу тримають за краєм на `over` пікселів: далі від краю
/// — швидше.
pub(crate) fn drag_rows(over: f32, line_height: f32) -> i64 {
    if over == 0. {
        return 0;
    }
    ((over.abs() / line_height / 2.) as i64 + 1).min(4) * over.signum() as i64
}

/// Висота рядка в пікселях екрана: вона там завжди ціла (GL-4.2).
pub(crate) fn row_pixels(metrics: &TextMetrics) -> u32 {
    (f32::from(metrics.line_height) * metrics.scale).round() as u32
}

/// Показане: на скільки рядків вище за місце починається екран і скільки
/// верхнього рядка вже за краєм.
pub(crate) fn above(glide: &Glide, metrics: &TextMetrics) -> (i64, Pixels) {
    let (up, over) = glide.above(row_pixels(metrics));
    (up, px(over as f32 / metrics.scale))
}

/// Аркуш вікна, що їде.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sheet {
    Terminal(Scroller),
    Runs,
    /// Файл у режимі: сховане за F3 чи F4 вже не їде.
    File(u64, Option<FileMode>),
}

impl McShell {
    /// Аркуш, який зараз на екрані.
    fn shown_sheet(&self) -> Option<Sheet> {
        match self.session.shell.shown() {
            Some(ShellScreen::Run(id)) => Some(Sheet::Terminal(Scroller::Run(id))),
            Some(ShellScreen::Shell(id)) => Some(Sheet::Terminal(Scroller::Shell(id))),
            Some(ShellScreen::Runs) => Some(Sheet::Runs),
            None => Some(Sheet::File(self.active_screen(), self.file().map(FileScreen::mode))),
        }
    }

    /// Рух аркуша — на дію `act`. Відрендерений Markdown веде свої кадри сам.
    fn with_glide<R>(&mut self, sheet: Sheet, act: impl FnOnce(&mut Glide) -> R) -> Option<R> {
        let glide = match sheet {
            Sheet::Terminal(who) => self.terminal_glide(who)?,
            Sheet::Runs => self.session.shell.main_log_mut().glide(),
            Sheet::File(id, mode) => match self.screen_by_id_mut(id)? {
                Screen::Diff(state) => state.glide(),
                Screen::File(file) if mode == Some(FileMode::Edit) => return Some(file.editor()?.glide(act)),
                Screen::File(file) => match file.view_mut()? {
                    FileView::Text { viewer, .. } => &mut viewer.glide,
                    view => return Some(view.source()?.glide(act)),
                },
                Screen::Panels => return None,
            },
        };
        Some(act(glide))
    }

    /// Аркуш на екрані їде — замовити наступний кадр, один на вікно (GL-4.1). Не
    /// з `render` (OP-4.2): `request_animation_frame` бере view, що малюється, а
    /// поза `render` його нема — паніка в `Window::current_view`.
    pub(crate) fn keep_gliding(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.shown_sheet().filter(|_| !self.scroll_frame) else { return };
        if !self.with_glide(sheet, |glide| glide.is_moving()).unwrap_or(false) {
            return;
        }
        self.scroll_frame = true;
        let this = cx.entity().downgrade();
        window.on_next_frame(move |_, cx| {
            this.update(cx, |this, cx| {
                this.scroll_frame = false;
                let shown = this.shown_sheet() == Some(sheet);
                let pixel = 1. / f64::from(row_pixels(&this.metrics));
                // Аркуш, якого вже не видно, стоїть на своєму місці.
                let going = this.with_glide(sheet, |glide| if shown { glide.frame(Instant::now(), pixel) } else { glide.stop(); true });
                if going == Some(false)
                    && let Some(state) = this.shown_text()
                {
                    state.motion_done(cx);
                }
                // Наступний кадр замовить `settle`.
                cx.notify();
            })
            .ok();
        });
    }

    /// Текст рушія Zed на екрані: редактор чи вигляд файла.
    pub(crate) fn shown_text(&self) -> Option<&mc_editor::McEditor> {
        self.active_editor().or_else(|| self.active_source())
    }

    /// Зсув тексту на екрані: редактор гортається до останнього рядка, вигляд — до
    /// останньої сторінки.
    pub(crate) fn text_shift(&self, shift: Shift, window: &mut Window, cx: &mut Context<Self>) {
        let last_page = self.active_editor().is_none();
        let Some(state) = self.shown_text() else { return };
        state.glide(|glide| shift.apply(glide, |by| state.lead(by, last_page, window, cx)));
        // Пальці не тягнуть вигляд за останню сторінку.
        if last_page && matches!(shift, Shift::Fingers(..)) && state.at_last_page(window, cx) {
            state.glide(|glide| glide.limit(f64::INFINITY, 0.));
        }
        cx.notify();
    }

    /// Колесо над текстом бере вікно, а не рушій (GL-5.6): той гортав би стрибками
    /// по три рядки й лишав тачпад посеред рядка. Над меню доповнення й підказкою
    /// колесо їхнє: вони накривають це поле.
    pub(crate) fn text_wheel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, field, window, _| {
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                    // Рушій бере подію на підйомі, тож вікно — ще на спуску.
                    if phase != DispatchPhase::Capture || !field.should_handle_scroll(window) {
                        return;
                    }
                    cx.stop_propagation();
                    let delta = wheel_delta(event);
                    this.update(cx, |this, cx| {
                        if let Some(columns) = this.hand.sideways(delta, &this.metrics) {
                            if let Some(state) = this.shown_text() {
                                state.scroll_columns(columns, window, cx);
                            }
                        } else if let Some(shift) = this.hand.wheel(delta, 3., &this.metrics, &paces(cx)) {
                            this.text_shift(shift, window, cx);
                        }
                    })
                    .ok();
                });
            },
        )
        .absolute()
        .size_full()
    }

    /// Клавіша сторінки в редакторі зсуває екран і каретку разом
    /// (`edit_move_updown` з `do_scroll`): каретка лишається на своєму рядку екрана,
    /// а на краях файла далі йде сама (GL-5.6). `false` — утримана клавіша ще не
    /// набрала рядка.
    pub(crate) fn page_by_caret(&mut self, motion: mc_editor::Motion, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use mc_editor::Motion::{PageDown, PageUp};
        let Some(state) = self.active_editor().filter(|state| matches!(motion, PageUp | PageDown) && !state.menu_open(cx)) else { return true };
        let rows = state.page_rows(cx) as usize;
        let shift = self.hand.page(motion == PageDown, rows.saturating_sub(1).max(1), rows, &paces(cx));
        let (Shift::Rows(by, pace), Some(state)) = (shift, self.active_editor()) else { return true };
        if by != 0 {
            state.glide(|glide| shift.apply(glide, |by| state.lead(by, true, window, cx)));
            state.turn_by_caret(pace, by.unsigned_abs() as u32);
        }
        by != 0
    }
}
