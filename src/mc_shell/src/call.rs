//! Виклик до Opsbox (bigjob state-owners SO-1.7, SO-1.8): адресат, канал
//! помилки й очікування — одним шляхом замість ручних `quiet()` + `spawn` +
//! `update` + `notify`.
//!
//! Адресат обов'язковий: відповідь застосовується, лише поки він той самий
//! (`still`). Канал каже, хто бачить помилку: дія людини — червоне
//! повідомлення, фон — сповіщення, службове — журнал. Продовження отримує
//! лише `Ok`; кому потрібна сама помилка — `call_result`.
//!
//! Це єдиний вхід до сесії для дії людини (codeReview261018 R-52): `require`
//! — приватний метод цього модуля, тож зібрати виклик самому (`spawn` +
//! `update` + своя помилка) поза ним не можна. Другий вхід — задача з
//! файлами (`run_fs_task`), теж тут. `quiet` лишається службовим (SO-1.4).

use super::*;
use crate::operations::WorldShell;
use crate::targets::Target;

/// Хто бачить помилку виклику.
enum Channel {
    /// Дія людини: червоне повідомлення.
    Action,
    /// Фонова робота: сповіщення.
    Background,
    /// Службове: лише журнал.
    Service,
}

/// Як іде виклик: канал помилки, контекст повідомлення й заглушка
/// очікування.
pub(crate) struct Call {
    channel: Channel,
    context: Option<String>,
    wait: bool,
}

impl Call {
    /// Дія людини: без сесії — пояснення `no_session`, помилка — червоним
    /// повідомленням.
    pub(crate) fn action() -> Self {
        Self { channel: Channel::Action, context: None, wait: false }
    }

    /// Фонова робота: без сесії мовчить, помилка — сповіщенням.
    pub(crate) fn background() -> Self {
        Self { channel: Channel::Background, context: None, wait: false }
    }

    /// Службове: без сесії мовчить, помилка — у журнал.
    pub(crate) fn service() -> Self {
        Self { channel: Channel::Service, context: None, wait: false }
    }

    /// Контекст повідомлення: «контекст\nпомилка» (`Cannot create
    /// directory\n{path}`).
    pub(crate) fn context(mut self, text: impl Into<String>) -> Self {
        self.context = Some(text.into());
        self
    }

    /// Заглушка `WaitDialog` на час виклику: тримає клавіші й володіє
    /// задачею виклику — Esc знімає її разом із задачею (O-1.4).
    pub(crate) fn wait(mut self) -> Self {
        self.wait = true;
        self
    }

    fn report(&self, shell: &mut McShell, err: &dyn std::fmt::Display, cx: &mut Context<McShell>) {
        let text = match &self.context {
            Some(context) => format!("{context}\n{err}"),
            None => err.to_string(),
        };
        match self.channel {
            Channel::Action => {
                shell.modals.error(text);
            }
            Channel::Background => shell.notice(text, cx),
            Channel::Service => log::warn!("{text}"),
        }
    }
}

/// Продовження виклику: з вікном (новий екран, фокус) чи без.
enum Then<T> {
    Plain(PlainThen<T>),
    Window(WindowThen<T>),
}

type PlainThen<T> = Box<dyn FnOnce(&mut McShell, T, &mut Context<McShell>)>;
type WindowThen<T> = Box<dyn FnOnce(&mut McShell, T, &mut Window, &mut Context<McShell>)>;

impl McShell {
    /// Виклик до Opsbox з результатом `Result`: помилка — каналом `call`,
    /// продовження — лише з `Ok`.
    pub(crate) fn call<T: 'static, E: std::fmt::Display + 'static, F: std::future::Future<Output = Result<T, E>> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.call_with(target, call, work, Then::Plain(Box::new(then)), None, cx);
    }

    /// `call`, чиє продовження потребує вікна.
    pub(crate) fn call_in<T: 'static, E: std::fmt::Display + 'static, F: std::future::Future<Output = Result<T, E>> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.call_with(target, call, work, Then::Window(Box::new(then)), Some(window), cx);
    }

    /// Виклик, чий результат продовження розбирає саме (`then_result`):
    /// канал лише вирішує, чи пояснювати відсутність сесії.
    pub(crate) fn call_result<T: 'static, F: std::future::Future<Output = T> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let work = move |session| {
            let future = work(session);
            async move { Ok::<T, std::convert::Infallible>(future.await) }
        };
        self.call_with(target, call, work, Then::Plain(Box::new(then)), None, cx);
    }

    /// `call_result`, чиє продовження потребує вікна.
    pub(crate) fn call_result_in<T: 'static, F: std::future::Future<Output = T> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let work = move |session| {
            let future = work(session);
            async move { Ok::<T, std::convert::Infallible>(future.await) }
        };
        self.call_with(target, call, work, Then::Window(Box::new(then)), Some(window), cx);
    }

    /// `call_result_in`, чию задачу тримає той, хто кличе: відпущена задача
    /// кидає й запит (доповнення Prompt — подальший набір, SH-7.4). `None` —
    /// сесії нема (дії людини — з поясненням).
    pub(crate) fn call_owned_in<T: 'static, F: std::future::Future<Output = T> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<()>> {
        let work = move |session| {
            let future = work(session);
            async move { Ok::<T, std::convert::Infallible>(future.await) }
        };
        let (task, ticket) = self.call_task(target, call, work, Then::Window(Box::new(then)), Some(window), cx)?;
        match ticket {
            Some(ticket) => {
                self.modals.hold_work(ticket, task);
                None
            }
            None => Some(task),
        }
    }

    /// Чи є сесія для дії людини; нема — пояснення одне, `no_session`. Самої
    /// сесії не дає: потрібна, коли до виклику треба щось показати (вікно
    /// операції порівняння).
    pub(crate) fn session_ready(&mut self, cx: &mut Context<Self>) -> bool {
        self.require(cx).is_some()
    }

    /// Сесія для дії людини (SO-1.4): нема — пояснення одне, `no_session`.
    /// Приватна: поза цим модулем сесію для дії людини дає лише виклик.
    fn require(&mut self, cx: &mut Context<Self>) -> Option<mc_session::Session> {
        let session = self.quiet();
        if session.is_none() {
            self.no_session(cx);
        }
        session
    }

    fn call_with<T: 'static, E: std::fmt::Display + 'static, F: std::future::Future<Output = Result<T, E>> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: Then<T>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        // З заглушкою задачею володіє вона: Esc зупиняє роботу, а не лише
        // забуває відповідь. Без заглушки скасовувати нема чим.
        match self.call_task(target, call, work, then, window, cx) {
            Some((task, Some(ticket))) => self.modals.hold_work(ticket, task),
            Some((task, None)) => task.detach(),
            None => {}
        }
    }

    /// Задача виклику і квиток заглушки, якщо вона є; `None` — сесії нема.
    #[allow(clippy::type_complexity)]
    fn call_task<T: 'static, E: std::fmt::Display + 'static, F: std::future::Future<Output = Result<T, E>> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: Then<T>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Option<(gpui::Task<()>, Option<crate::modals::Ticket>)> {
        let session = match call.channel {
            Channel::Action => self.require(cx),
            Channel::Background | Channel::Service => self.quiet(),
        };
        let session = session?;
        // Без заглушки очікування видно з обліку запитів `mc_session` (O-1.4).
        let ticket = call.wait.then(|| self.wait_begin(cx));
        let work = work(session);
        // Відповідь: заглушку знято Esc — задачі вже нема (вона належала
        // заглушці); адресат уже інший — нічия.
        let land = move |this: &mut Self, result: Result<T, E>, window: Option<&mut Window>, cx: &mut Context<Self>| {
            if let Some(ticket) = ticket {
                this.modals.release_work(ticket);
                if !this.dismiss(ticket, cx) {
                    return;
                }
            }
            match result {
                // Помилку дії людина бачить, хоч би адресат уже змінився.
                Err(err) => call.report(this, &err, cx),
                Ok(_) if !this.still(&target) => {}
                Ok(value) => match (then, window) {
                    (Then::Plain(then), _) => then(this, value, cx),
                    (Then::Window(then), Some(window)) => then(this, value, window, cx),
                    (Then::Window(_), None) => {}
                },
            }
            cx.notify();
        };
        let task = match window {
            Some(window) => cx.spawn_in(window, async move |this, cx| {
                let result = work.await;
                this.update_in(cx, |this, window, cx| land(this, result, Some(window), cx)).ok();
            }),
            None => cx.spawn(async move |this, cx| {
                let result = work.await;
                this.update(cx, |this, cx| land(this, result, None, cx)).ok();
            }),
        };
        Some((task, ticket))
    }

    /// Очікування без сесії (SO-1.8): заглушка з написом `text` над будь-яким
    /// майбутнім, що належить їй. Esc — скасування дії: `cancel` ставить
    /// кінцевий стан вікна, а майбутнє кидається разом із заглушкою.
    /// Адресат — сама заглушка: поки вона на екрані, відповідь чекають, і
    /// обрив зв'язку її не губить (B-146, SO-1.13). `target` — ще й своє
    /// покоління, як у спроби з'єднання, яку новіша спроба робить нічиєю.
    pub(crate) fn wait_for<T: 'static>(
        &mut self,
        target: Option<Target>,
        text: impl Into<String>,
        future: impl std::future::Future<Output = T> + 'static,
        cancel: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let notice = self.wait_notice(text, cx);
        let ticket = self.modals.wait_window(notice, Box::new(cancel));
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let result = future.await;
            this.update(cx, |this, cx| {
                this.modals.release_work(ticket);
                if this.dismiss(ticket, cx) && target.as_ref().is_none_or(|target| this.still(target)) {
                    then(this, result, cx);
                }
                cx.notify();
            })
            .ok();
        });
        self.modals.hold_work(ticket, task);
    }

    /// `wait_for`, чиє продовження потребує вікна.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wait_for_in<T: 'static>(
        &mut self,
        target: Option<Target>,
        text: impl Into<String>,
        future: impl std::future::Future<Output = T> + 'static,
        cancel: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let notice = self.wait_notice(text, cx);
        let ticket = self.modals.wait_window(notice, Box::new(cancel));
        cx.notify();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = future.await;
            this.update_in(cx, |this, window, cx| {
                this.modals.release_work(ticket);
                if this.dismiss(ticket, cx) && target.as_ref().is_none_or(|target| this.still(target)) {
                    then(this, result, window, cx);
                }
                cx.notify();
            })
            .ok();
        });
        self.modals.hold_work(ticket, task);
    }

    /// Задача з файлами, що може спитати людину посеред роботи (`file_error`).
    /// Поки вона йде, екран тримає заглушка очікування, як у `call(…).wait()`: клавіші
    /// не йдуть у панель, а запит фонової операції не показується. Запит про
    /// помилку (`try_fs`) і повідомлення про неї лягають поверх заглушки;
    /// наприкінці знімається лише заглушка, за її квитком. Esc на заглушці
    /// скасовує задачу (DB-3.4): вона більше нічого не питає й не показує,
    /// виходить перед наступним файлом, а панелі перечитуються одразу.
    ///
    /// Тіло задачі звертається до вікна лише через `WorldShell` світу запуску
    /// (SPEC transitions TS-2.3): після зміни сесії воно вже не показує
    /// наступного діалогу про файли старої.
    pub(crate) fn run_fs_task<Fut: std::future::Future<Output = ()> + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        task: impl FnOnce(mc_session::Session, WorldShell, gpui::AsyncApp) -> Fut + 'static,
    ) {
        let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
        let Some((host, ticket)) = self.fs_wait_begin(Some(cancelled.clone()), cx) else {
            return;
        };
        let world = self.modals.world();
        // Поки задача йде, вікно для `zmc-cmd` зайняте (SO-5.5): чекач
        // отримує відповідь, коли вона дійде до кінця, а не раніше.
        self.session.pending_fs += 1;
        cx.spawn(async move |this, cx| {
            task(host, WorldShell { this: this.clone(), world, cancelled }, cx.clone()).await;
            this.update(cx, |this, cx| {
                this.session.pending_fs = this.session.pending_fs.saturating_sub(1);
                // Заглушку вже зняла зміна сесії — вікну тут робити нічого.
                this.fs_wait_end(ticket, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Заглушка очікування на місці діалогу з квитком на неї; Esc знімає її
    /// завжди, а задачі з файлами ще й ставить `cancelled`. Блок очікування
    /// видно, якщо відповідь затрималась. `None` — сесії нема (людині — `no_session`).
    fn fs_wait_begin(&mut self, cancelled: Option<std::rc::Rc<std::cell::Cell<bool>>>, cx: &mut Context<Self>) -> Option<(mc_session::Session, crate::modals::Ticket)> {
        let host = self.require(cx)?;
        let notice = self.wait_notice(self.host_wait(), cx);
        let ticket = self.modals.wait(Some(notice), cancelled);
        cx.notify();
        Some((host, ticket))
    }

    /// Відповідь прийшла: `true` — її ще чекають (заглушку не зняли Esc), і
    /// заглушку прибрано.
    fn fs_wait_end(&mut self, ticket: crate::modals::Ticket, cx: &mut Context<Self>) -> bool {
        self.dismiss(ticket, cx)
    }

    /// Заглушка очікування відповіді хоста з квитком на неї.
    fn wait_begin(&mut self, cx: &mut Context<Self>) -> crate::modals::Ticket {
        let notice = self.wait_notice(self.host_wait(), cx);
        let ticket = self.modals.wait(Some(notice), None);
        cx.notify();
        ticket
    }
}
