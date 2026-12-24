//! Блок очікування (O-1.4, DR-349): «Waiting for the host... N s» посередині
//! екрана, коли відповідь затягнулась довше за [`WAIT_NOTICE`], — інакше
//! людина не відрізняє «чекаємо» від «зависло». Один показ на два джерела:
//! - запити до Opsbox — облік `mc_session::asked`: відповіді приходять в одне
//!   місце, там же запит стає на облік, тож біля викликів очікувань нема;
//! - очікування вікна, на яке тримає клавіші заглушка (`WaitDialog`):
//!   з'єднання з табором, валіза, встановлення розширення, дія `Call::wait`.
//!   Його підпис — свій («Connecting to deb13»).
//!
//! Блок не модальний і клавіш не забирає; поки клавіші тримає заглушка, він
//! каже ще «Press Esc to cancel» — Esc знімає заглушку разом із задачею.

use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Після скількох очікування видно.
pub(crate) const WAIT_NOTICE: Duration = Duration::from_secs(1);

/// Як часто оновлюється лічильник секунд.
const WAIT_TICK: Duration = Duration::from_millis(500);

struct Pending {
    id: u64,
    what: String,
    since: Instant,
    /// Очікування дії вікна — `zmc-cmd` чекає його кінця (PT-7.7); `false` —
    /// чекання дії людини (черга першого етапу F4), вікна воно не займає
    /// (AO-3.5).
    holds: bool,
}

/// Очікування вікна, що йдуть.
#[derive(Default)]
pub(crate) struct Waits {
    list: Rc<RefCell<Vec<Pending>>>,
    next: u64,
}

/// Очікування на обліку вікна: знімається, коли його відпускають (разом із
/// заглушкою, що його тримає).
pub(crate) struct WaitGuard {
    list: Rc<RefCell<Vec<Pending>>>,
    id: u64,
    /// Кинутий разом зі сторожем будить відлік: вікно перемальовується
    /// одразу, і хто чекає вільного вікна (`zmc-cmd`, PT-7.7), дізнається
    /// про кінець.
    _ended: futures::channel::oneshot::Sender<()>,
}

impl WaitGuard {
    /// Підпис цього очікування, який задача міняє на ходу.
    pub(crate) fn title(&self) -> WaitTitle {
        WaitTitle { list: self.list.clone(), id: self.id }
    }
}

/// Підпис очікування на обліку: задача, що йде кроками, каже, на якому
/// кроці вона (I-11.12).
pub(crate) struct WaitTitle {
    list: Rc<RefCell<Vec<Pending>>>,
    id: u64,
}

impl WaitTitle {
    pub(crate) fn set(&self, what: impl Into<String>) {
        if let Some(pending) = self.list.borrow_mut().iter_mut().find(|pending| pending.id == self.id) {
            pending.what = what.into();
        }
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        self.list.borrow_mut().retain(|pending| pending.id != self.id);
    }
}

impl std::fmt::Debug for WaitGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("WaitGuard").field(&self.id).finish()
    }
}

impl McShell {
    /// Очікування вікна з підписом `what` («Connecting to deb13») — на
    /// облік, доки живе сторож. Поки воно на обліку, вікно
    /// перемальовується: блок з'являється за [`WAIT_NOTICE`], лічильник
    /// іде, а знятий зникає.
    pub(crate) fn wait_notice(&mut self, what: impl Into<String>, cx: &mut Context<Self>) -> WaitGuard {
        self.wait_noticed(what.into(), true, cx)
    }

    /// `wait_notice` для чекання дії людини: блок той самий, але відповіді
    /// `zmc-cmd` воно не тримає (AO-3.5, R-81).
    pub(crate) fn wait_notice_aside(&mut self, what: impl Into<String>, cx: &mut Context<Self>) -> WaitGuard {
        self.wait_noticed(what.into(), false, cx)
    }

    fn wait_noticed(&mut self, what: String, holds: bool, cx: &mut Context<Self>) -> WaitGuard {
        self.waits.next += 1;
        let id = self.waits.next;
        let list = self.waits.list.clone();
        list.borrow_mut().push(Pending { id, what, since: Instant::now(), holds });
        let (ended, over) = futures::channel::oneshot::channel::<()>();
        let watched = list.clone();
        cx.spawn(async move |this, cx| {
            let alive = || watched.borrow().iter().any(|pending| pending.id == id);
            Self::tick(this, cx, over, alive).await;
        })
        .detach();
        WaitGuard { list, id, _ended: ended }
    }

    /// Відлік блоку для запитів до Opsbox: облік `mc_session` будить вікно,
    /// щойно перший запит пішов, і вікно перемальовується, доки є запити без
    /// відповіді. Ставиться раз, на старті вікна.
    pub(crate) fn watch_asked(cx: &mut Context<Self>) {
        let mut watch = mc_session::asked::watch();
        cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            while watch.next().await.is_some() {
                let (_ended, over) = futures::channel::oneshot::channel::<()>();
                if !Self::tick(this.clone(), cx, over, || mc_session::asked::oldest().is_some()).await {
                    break;
                }
            }
        })
        .detach();
    }

    /// Перемальовує вікно за [`WAIT_NOTICE`] і далі кожні [`WAIT_TICK`],
    /// доки `alive`; `over` — кінець раніше. `false` — вікна вже нема.
    async fn tick(this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp, mut over: futures::channel::oneshot::Receiver<()>, alive: impl Fn() -> bool) -> bool {
        let mut pause = WAIT_NOTICE;
        loop {
            let timer = cx.background_executor().timer(pause);
            futures::future::select(timer, &mut over).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                return false;
            }
            if !alive() {
                return true;
            }
            pause = WAIT_TICK;
        }
    }

    /// Чи вікно чекає: запит до Opsbox без відповіді чи заглушка. Відповідь
    /// `zmc-cmd` на команду без аргументів — коли не чекає (PT-7.7).
    pub(crate) fn waiting(&self) -> bool {
        self.waits.list.borrow().iter().any(|pending| pending.holds) || mc_session::asked::oldest().is_some()
    }

    /// Підпис очікування відповіді Opsbox: свій хост — «the host», хост
    /// табору через SSH — його адреса.
    pub(crate) fn host_wait(&self) -> String {
        match self.camp.connecting() {
            Some(_) => format!("Waiting for {}", self.camp.label()),
            None => "Waiting for the host".to_string(),
        }
    }

    /// Блок найстаршого очікування, що триває довше за [`WAIT_NOTICE`]. Над
    /// діалогом і меню його нема: там людина зайнята — відповідь шару вводу,
    /// а не своя (R-51); над заглушкою, що тримає клавіші, — є, з Esc.
    pub(crate) fn render_waits(&self) -> Option<AnyElement> {
        // Клавіші тримає й набір наперед відкриття файла (FO-6.1) і переходу
        // панелі (DR-078, R-72): Esc їх скасовує, тож рядок про Esc — і тут.
        let typeahead = matches!(*self.file_typeahead.borrow(), crate::open::FileTypeahead::Pending(..))
            || matches!(*self.typeahead.borrow(), crate::panelload::Typeahead::Pending(..));
        let held = self.modals.top_is::<crate::messages::WaitDialog>() || typeahead;
        if self.input_layer().blocked() && !held {
            return None;
        }
        let list = self.waits.list.borrow();
        let window = list.iter().min_by_key(|pending| pending.since).map(|pending| (pending.since, pending.what.clone()));
        let host = mc_session::asked::oldest().map(|since| (since, self.host_wait()));
        let (since, what) = [window, host].into_iter().flatten().min_by_key(|(since, _)| *since)?;
        if since.elapsed() < WAIT_NOTICE {
            return None;
        }
        let mut lines = vec![format!(" {}... {} s ", mc_text::truncate_middle(&what, 80), since.elapsed().as_secs())];
        if held {
            lines.push(" Press Esc to cancel ".to_string());
        }
        let width = lines.iter().map(|line| mc_text::display_width(line)).max().unwrap_or(0);
        let style = self.theme.dialog;
        let line = |text: String| self.text(text, style, Some(width + 4));
        // Блок посередині екрана кольором діалогу, без тіні й без клавіш.
        let mut frame = div().flex().flex_col().child(line(" ".repeat(width + 4)));
        for text in lines {
            let pad = width - mc_text::display_width(&text);
            frame = frame.child(line(format!("  {text}{}  ", " ".repeat(pad))));
        }
        frame = frame.child(line(" ".repeat(width + 4)));
        Some(div().absolute().inset_0().flex().items_center().justify_center().child(frame).into_any_element())
    }
}
