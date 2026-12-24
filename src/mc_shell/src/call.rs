//! Виклик до Opsbox (bigjob state-owners SO-1.7, SO-1.8): адресат, канал
//! помилки й очікування — одним шляхом замість ручних `quiet()` + `spawn` +
//! `update` + `notify`.
//!
//! Адресат обов'язковий: відповідь застосовується, лише поки він той самий
//! (`still`). Канал каже, хто бачить помилку: дія людини — червоне
//! повідомлення, фон — сповіщення, службове — журнал. Продовження `call`
//! отримує лише значення; продовження `call_result` — відповідь `CallReply`, з
//! якої значення дістається лише разом із рішенням про помилку (bigjob
//! call-error CE-3).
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

/// Підпис заглушки очікування виклику.
#[derive(Clone)]
enum WaitSays {
    /// Чекають хост табору (`host_wait`).
    Host,
    Text(String),
}

/// Як іде виклик: канал помилки, контекст повідомлення й заглушка
/// очікування.
pub(crate) struct Call {
    channel: Channel,
    context: Option<String>,
    wait: Option<WaitSays>,
    /// Вихід чекає виклику (bigjob quit-debts QD-1.2).
    debt: bool,
}

impl Call {
    /// Дія людини: без сесії — пояснення `no_session`, помилка — червоним
    /// повідомленням.
    pub(crate) fn action() -> Self {
        Self { channel: Channel::Action, context: None, wait: None, debt: false }
    }

    /// Фонова робота: без сесії мовчить, помилка — сповіщенням.
    pub(crate) fn background() -> Self {
        Self { channel: Channel::Background, context: None, wait: None, debt: false }
    }

    /// Службове: без сесії мовчить, помилка — у журнал.
    pub(crate) fn service() -> Self {
        Self { channel: Channel::Service, context: None, wait: None, debt: false }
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
        self.wait = Some(WaitSays::Host);
        self
    }

    /// `wait` зі своїм підписом: чого саме чекають.
    pub(crate) fn wait_saying(mut self, text: impl Into<String>) -> Self {
        self.wait = Some(WaitSays::Text(text.into()));
        self
    }

    /// Зобов'язання перед виходом (QD-1.2): вихід чекає виклику, а помилка
    /// дії людини скасовує вихід — людина бачить її, а не закрите вікно.
    /// Заглушки (`wait`) такий виклик не має: його задачею володіє вікно.
    pub(crate) fn debt(mut self) -> Self {
        self.debt = true;
        self
    }

    fn report(&self, shell: &mut McShell, err: &dyn std::fmt::Display, cx: &mut Context<McShell>) {
        if self.debt && matches!(self.channel, Channel::Action) {
            shell.debts.failed();
        }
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

/// Відповідь виклику для продовження, що розбирає помилку саме (CE-3.1,
/// DR-461): значення дістається лише разом із рішенням, що зроблено з
/// помилкою, — показано каналом виклику (`or_report`) чи продовженням
/// (`or`). `let Ok(..) = … else { return }` тут не пишеться.
#[must_use = "відповідь виклику: помилку треба показати, записати чи назвати, чому мовчати"]
pub(crate) struct CallReply<T, E> {
    result: Result<T, E>,
    call: Call,
}

/// Що продовження зробило з помилкою виклику (CE-3.1).
pub(crate) enum Handled {
    /// Показало людині: повідомлення, сповіщення, питання, рядок стану.
    Shown,
    /// Записало в журнал: службове.
    Logged,
    /// Свідомо мовчить; причина — словами.
    Quiet(&'static str),
}

impl<T, E: std::fmt::Display> CallReply<T, E> {
    /// Значення; помилку показує канал виклику, як у `call`.
    pub(crate) fn or_report(self, shell: &mut McShell, cx: &mut Context<McShell>) -> Option<T> {
        match self.result {
            Ok(value) => Some(value),
            Err(err) => {
                self.call.report(shell, &err, cx);
                None
            }
        }
    }

    /// Значення; помилку розбирає `failed` і каже, що з нею зробило.
    pub(crate) fn or(self, failed: impl FnOnce(E) -> Handled) -> Option<T> {
        match self.result {
            Ok(value) => Some(value),
            Err(err) => {
                if let Handled::Quiet(why) = failed(err) {
                    log::debug!("call error left quiet: {why}");
                }
                None
            }
        }
    }
}

impl<T, E> CallReply<T, E> {
    /// Відповідь — далі, у розбір, де помилка має свою гілку: спільний
    /// `view_opened` (F3 з виклику й з `add_and_view`) чи `match`, що
    /// розкладає помилку за видами. Не для `let Ok(..) else` і `if let Ok`.
    pub(crate) fn passed_on(self) -> Result<T, E> {
        self.result
    }
}

impl<T> CallReply<T, std::convert::Infallible> {
    /// Виклик, чия відмова — частина відповіді, яку продовження розбирає
    /// вичерпно (`Compared`, `Asked`).
    pub(crate) fn value(self) -> T {
        match self.result {
            Ok(value) => value,
            Err(never) => match never {},
        }
    }
}

/// Виклик, чия відмова — частина самої відповіді (`Asked`, `Compared`) чи
/// про яку він каже сам, подією у вікно чи журналом (SC-8.3): як виклик він
/// не відмовляє, а продовження розбирає відповідь вичерпно (`value`).
pub(crate) async fn in_reply<T>(work: impl std::future::Future<Output = T>) -> Result<T, std::convert::Infallible> {
    Ok(work.await)
}

/// Продовження виклику: з вікном (новий екран, фокус) чи без.
enum Then<T> {
    Plain(PlainThen<T>),
    Window(WindowThen<T>),
}

type PlainThen<T> = Box<dyn FnOnce(&mut McShell, T, &mut Context<McShell>)>;
type WindowThen<T> = Box<dyn FnOnce(&mut McShell, T, &mut Window, &mut Context<McShell>)>;

/// Кінець задачі з файлами (`run_fs_task`, AO-3.4): ознака «скасовано» Esc
/// на заглушці і частина відповіді `zmc-cmd`, якщо задачу почала дія
/// протоколу. Частина кінчається один раз — першим із трьох кінців.
pub(crate) struct FsTaskEnd {
    cancelled: std::cell::Cell<bool>,
    part: std::cell::RefCell<Option<crate::cmd_server::CommandReply>>,
}

impl FsTaskEnd {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled.get()
    }

    /// Esc на заглушці: задача більше нічого не показує, а `zmc-cmd`
    /// дістає «cancelled» одразу, не чекаючи, поки відповість сервер.
    pub(crate) fn cancel(&self) {
        self.cancelled.set(true);
        if let Some(part) = self.part.borrow_mut().take() {
            part.fail("cancelled");
        }
    }

    /// Задача не вдалась: текст, показаний людині.
    pub(crate) fn fail(&self, text: String) {
        if let Some(part) = self.part.borrow_mut().take() {
            part.fail(text);
        }
    }

    /// Задача дійшла до кінця.
    fn finish(&self) {
        if let Some(part) = self.part.borrow_mut().take() {
            part.done();
        }
    }
}

impl McShell {
    /// Виклик до Opsbox з результатом `Result`: помилка — каналом `call`,
    /// продовження — лише зі значенням.
    pub(crate) fn call<T: 'static, E: std::fmt::Display + 'static, F: std::future::Future<Output = Result<T, E>> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let then = move |this: &mut Self, reply: CallReply<T, E>, cx: &mut Context<Self>| {
            if let Some(value) = reply.or_report(this, cx) {
                then(this, value, cx);
            }
        };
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
        let then = move |this: &mut Self, reply: CallReply<T, E>, window: &mut Window, cx: &mut Context<Self>| {
            if let Some(value) = reply.or_report(this, cx) {
                then(this, value, window, cx);
            }
        };
        self.call_with(target, call, work, Then::Window(Box::new(then)), Some(window), cx);
    }

    /// Виклик, чию відповідь продовження розбирає саме (`CallReply`, CE-3.1):
    /// канал вирішує, чи пояснювати відсутність сесії, і показує помилку, що
    /// прийшла, коли адресат уже інший.
    pub(crate) fn call_result<T: 'static, E: std::fmt::Display + 'static, F: std::future::Future<Output = Result<T, E>> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, CallReply<T, E>, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.call_with(target, call, work, Then::Plain(Box::new(then)), None, cx);
    }

    /// `call_result`, чиє продовження потребує вікна.
    pub(crate) fn call_result_in<T: 'static, E: std::fmt::Display + 'static, F: std::future::Future<Output = Result<T, E>> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, CallReply<T, E>, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.call_with(target, call, work, Then::Window(Box::new(then)), Some(window), cx);
    }

    /// `call_result_in`, чию задачу тримає той, хто кличе: відпущена задача
    /// кидає й запит (доповнення Prompt — подальший набір, SH-7.4). `None` —
    /// сесії нема (дії людини — з поясненням).
    pub(crate) fn call_owned_in<T: 'static, E: std::fmt::Display + 'static, F: std::future::Future<Output = Result<T, E>> + 'static>(
        &mut self,
        target: Target,
        call: Call,
        work: impl FnOnce(mc_session::Session) -> F,
        then: impl FnOnce(&mut Self, CallReply<T, E>, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Task<()>> {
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
        then: Then<CallReply<T, E>>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        // З заглушкою задачею володіє вона: Esc зупиняє роботу, а не лише
        // забуває відповідь. Без заглушки скасовувати нема чим; борг виходу
        // тримає вікно, поки задача не скінчиться (QD-1.2).
        let debt = call.debt.then(|| self.debts.clone());
        match self.call_task(target, call, work, then, window, cx) {
            Some((task, Some(ticket))) => self.modals.hold_work(ticket, task),
            Some((task, None)) => match debt {
                Some(debts) => debts.owe(task, cx),
                None => task.detach(),
            },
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
        then: Then<CallReply<T, E>>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Option<(gpui::Task<()>, Option<crate::modals::Ticket>)> {
        let session = match call.channel {
            Channel::Action => self.require(cx),
            Channel::Background | Channel::Service => self.quiet(),
        };
        let session = session?;
        // Без заглушки очікування видно з обліку запитів `mc_session` (O-1.4).
        let ticket = call.wait.clone().map(|says| self.wait_begin(says, cx));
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
            // Адресат уже інший: значення — нікому, а помилку дії людина
            // бачить каналом виклику (SO-1.7, CE-3.2).
            if !this.still(&target) {
                if let Err(err) = result {
                    call.report(this, &err, cx);
                }
                cx.notify();
                return;
            }
            let reply = CallReply { result, call };
            match (then, window) {
                (Then::Plain(then), _) => then(this, reply, cx),
                (Then::Window(then), Some(window)) => then(this, reply, window, cx),
                (Then::Window(_), None) => {}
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
        self.wait_noted(target, notice, future, cancel, then, cx);
    }

    /// `wait_for` з очікуванням, яке вже на обліку: `future` міняє його підпис
    /// на ходу (`WaitGuard::title`).
    pub(crate) fn wait_noted<T: 'static>(
        &mut self,
        target: Option<Target>,
        notice: crate::waits::WaitGuard,
        future: impl std::future::Future<Output = T> + 'static,
        cancel: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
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
    ///
    /// Задачу, почату дією протоколу (`zmc-cmd MakeDir x`), чекає частина
    /// відповіді (AO-3.4): тіло кличе `fail` з текстом помилки, кінець
    /// задачі кінчає її успіхом, Esc — одразу «cancelled» (R-232). Вікна для
    /// інших викликів задача не займає (R-384).
    pub(crate) fn run_fs_task<Fut: std::future::Future<Output = ()> + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        task: impl FnOnce(mc_session::Session, WorldShell, gpui::AsyncApp) -> Fut + 'static,
    ) {
        let end = std::rc::Rc::new(FsTaskEnd { cancelled: std::cell::Cell::new(false), part: std::cell::RefCell::new(self.command_part()) });
        let Some((host, ticket)) = self.fs_wait_begin(Some(end.clone()), cx) else {
            return;
        };
        let world = self.modals.world();
        cx.spawn(async move |this, cx| {
            task(host, WorldShell { this: this.clone(), world, end: end.clone() }, cx.clone()).await;
            end.finish();
            this.update(cx, |this, cx| {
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
    fn fs_wait_begin(&mut self, cancelled: Option<std::rc::Rc<FsTaskEnd>>, cx: &mut Context<Self>) -> Option<(mc_session::Session, crate::modals::Ticket)> {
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
    fn wait_begin(&mut self, says: WaitSays, cx: &mut Context<Self>) -> crate::modals::Ticket {
        let text = match says {
            WaitSays::Host => self.host_wait(),
            WaitSays::Text(text) => text,
        };
        let notice = self.wait_notice(text, cx);
        let ticket = self.modals.wait(Some(notice), None);
        cx.notify();
        ticket
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AO-3.4: кінець задачі з файлами для `zmc-cmd` — перший із трьох:
    /// Esc — «cancelled» одразу (R-232), помилка тіла — її текст, кінець
    /// задачі без помилки — успіх.
    #[test]
    fn кінець_задачі_з_файлами() {
        use crate::cmd_server::CommandReply;
        use mc_cmd::protocol::Status;
        let end = |sender| FsTaskEnd { cancelled: std::cell::Cell::new(false), part: std::cell::RefCell::new(Some(CommandReply::new(sender))) };
        let answer = |receiver: &mut futures::channel::oneshot::Receiver<crate::cmd_server::Reply>| receiver.try_recv().ok().flatten().map(|reply| (reply.status(), reply.message().to_string()));

        let (sender, mut receiver) = futures::channel::oneshot::channel();
        let task = end(sender);
        task.cancel();
        assert!(task.cancelled());
        assert_eq!(answer(&mut receiver), Some((Status::Failed, "cancelled".into())), "Esc відповідає одразу");
        task.fail("Cannot create directory: x".into());
        task.finish();

        let (sender, mut receiver) = futures::channel::oneshot::channel();
        let task = end(sender);
        task.fail("Cannot create directory: x".into());
        task.finish();
        assert_eq!(answer(&mut receiver), Some((Status::Failed, "Cannot create directory: x".into())));

        let (sender, mut receiver) = futures::channel::oneshot::channel();
        end(sender).finish();
        assert_eq!(answer(&mut receiver), Some((Status::Ok, String::new())));
    }

    fn reply<T>(result: Result<T, String>) -> CallReply<T, String> {
        CallReply { result, call: Call::action() }
    }

    #[test]
    fn значення_без_розбору_помилки() {
        let mut asked = false;
        let value = reply(Ok(7)).or(|_| {
            asked = true;
            Handled::Shown
        });
        assert_eq!(value, Some(7));
        assert!(!asked, "успіх не кличе розбір помилки");
    }

    #[test]
    fn помилка_доходить_до_розбору() {
        let mut seen = None;
        let value: Option<u8> = reply(Err("Broken pipe".into())).or(|err| {
            seen = Some(err);
            Handled::Shown
        });
        assert_eq!(value, None);
        assert_eq!(seen.as_deref(), Some("Broken pipe"));
    }

    #[test]
    fn відповідь_у_самому_значенні() {
        let answer = CallReply { result: Ok::<_, std::convert::Infallible>("Failed"), call: Call::service() };
        assert_eq!(answer.value(), "Failed");
    }
}
