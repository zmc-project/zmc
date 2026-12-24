//! Старт вікна: на екран — лише готове. `McShell` створюється й відкриває
//! сесію ще без вікна; вікно відкривається, коли є перший стан (сесія і
//! перший перелік обох панелей), коли треба спитати людину, або за межею
//! часу. Порожнього кадру з заготовкою панелей (`..` з датою 1970, каталог
//! запуску, повний шлях замість `~`) людина не бачить.

use std::time::Duration;

use gpui::{AppContext as _, Context, Window};

use crate::McShell;
use crate::Side;

/// Найдовше очікування першого стану: далі вікно відкривається з тим, що є.
const SHOW_LIMIT: Duration = Duration::from_secs(1);

/// Дія, якій потрібне вікно.
pub(crate) type AfterWindow = Box<dyn FnOnce(&mut McShell, &mut Window, &mut Context<McShell>)>;

#[derive(Default)]
pub(crate) struct Startup {
    /// Пора на екран: вийшла межа часу.
    want: bool,
    /// Сесію відкрито.
    session: bool,
    /// Перший перелік панелі (лівої, правої) застосовано.
    panels: [bool; 2],
    /// Дії, яким потрібне вікно, — коли воно з'явиться.
    after: Vec<AfterWindow>,
}

impl McShell {
    /// Вікна ще нема, а показати вже є що: перший стан, питання людині, дія,
    /// якій потрібне вікно, чи межа часу. Питає той, хто відкриває вікно.
    pub fn wants_window(&self) -> bool {
        // Запрошення bash до першого стану не входить: shell стартує довше
        // за панелі (на тестовому хості — 1,3 с), а рядок команди до того
        // показує свій справжній стан — «F12 fresh prompt», не заготовку.
        let first_state = self.startup.session && self.startup.panels.iter().all(|ready| *ready);
        self.window_handle.is_none() && (first_state || self.startup.want || !self.startup.after.is_empty() || self.modals.asks())
    }

    /// Межа очікування першого стану (`SHOW_LIMIT`).
    pub fn start_show_limit(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHOW_LIMIT).await;
            this.update(cx, |this, cx| this.want_window(cx)).ok();
        })
        .detach();
    }

    fn want_window(&mut self, cx: &mut Context<Self>) {
        if !self.startup.want {
            self.startup.want = true;
            cx.notify();
        }
    }

    /// Сесію відкрито — частина першого стану.
    pub(crate) fn startup_session(&mut self, cx: &mut Context<Self>) {
        self.startup.session = true;
        cx.notify();
    }

    /// Перелік панелі `side` застосовано — частина першого стану.
    pub(crate) fn startup_panel(&mut self, side: Side, cx: &mut Context<Self>) {
        self.startup.panels[match side {
            Side::Left => 0,
            Side::Right => 1,
        }] = true;
        cx.notify();
    }

    /// `then` — з вікном: є — одразу (наступним кроком циклу), нема — коли
    /// воно відкриється; така дія сама просить вікно.
    pub(crate) fn with_window(&mut self, then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static, cx: &mut Context<Self>) {
        match self.window_handle {
            Some(handle) => {
                cx.spawn(async move |this, cx| {
                    cx.update_window(handle, |_, window, cx| this.update(cx, |this, cx| then(this, window, cx)).ok()).ok();
                })
                .detach();
            }
            None => {
                self.startup.after.push(Box::new(then));
                cx.notify();
            }
        }
    }

    /// Вікно відкрилось: дії, що його чекали.
    pub(crate) fn run_after_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for then in std::mem::take(&mut self.startup.after) {
            then(self, window, cx);
        }
    }

    /// Поле, яким відкриється вікно: Shell і Run, що стартують до вікна,
    /// отримують розмір екрана, а не 2×1 — `~/.bashrc` у терміналі на один
    /// рядок може чекати клавіші, і запрошення не буде.
    pub fn plan_window(&mut self, size: gpui::Size<gpui::Pixels>) {
        self.size_terminals(size);
    }

    /// Розмір Run і Shell screens — за полем `size` (SH-10.5, SL-10.5): і
    /// коли їх не видно, команда з панелей бачить справжню ширину екрана.
    pub(crate) fn size_terminals(&mut self, size: gpui::Size<gpui::Pixels>) {
        let (cols, rows) = (self.columns_in(size) as u16, self.rows_in(size) as u16);
        self.resize_runs(cols, rows);
        self.resize_shells(cols, rows);
    }

    /// Метрики знакомісця з масштабом вікна: до вікна `McShell` живе з
    /// метриками без масштабу.
    pub fn set_metrics(&mut self, metrics: mc_text::TextMetrics) {
        mc_editor::LineAxer::install(metrics.cell_width);
        self.metrics = metrics;
    }

    /// Метрики — під теперішній масштаб вікна: разом із ними мінімум вікна
    /// (WM-1.1) і шрифт редактора Zed.
    pub(crate) fn follow_scale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let metrics = self.metrics.with_scale(window.scale_factor(), cx);
        log::info!("scale {} → {}: line {:?}", self.metrics.scale, metrics.scale, metrics.line_height);
        window.set_window_min_size(crate::min_window_size(&metrics));
        if let Some(apply) = cx.try_global::<crate::EditorFont>().map(|hook| hook.0) {
            apply(&metrics, cx);
        }
        self.set_metrics(metrics);
        cx.notify();
    }
}
