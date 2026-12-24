//! Зобов'язання перед виходом (bigjob quit-debts QD-1): справи, які почала
//! дія людини і які мусять скінчитись до того, як закриється сесія чи
//! вікно, — повернення файлів з копій злиття, закриття пункту з позицією,
//! точка повернення на переїзді, зупинка lscode. Справа реєструється тут і
//! тримає квиток, поки йде; вихід чекає, доки квитків не лишиться, а
//! невдача справи, що сталась від початку виходу, скасовує вихід.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::channel::oneshot;

#[derive(Clone, Default)]
pub(crate) struct Debts(Rc<Inner>);

#[derive(Default)]
struct Inner {
    /// Справи, що йдуть.
    pending: Cell<usize>,
    /// Скільки справ не вдалось за життя вікна: вихід звіряє число на своєму
    /// початку й наприкінці.
    failed: Cell<u64>,
    /// Ті, хто чекає, доки справ не лишиться.
    waiters: RefCell<Vec<oneshot::Sender<()>>>,
}

/// Квиток справи: поки живий, вихід її чекає.
pub(crate) struct Debt(Rc<Inner>);

impl Drop for Debt {
    fn drop(&mut self) {
        let left = self.0.pending.get().saturating_sub(1);
        self.0.pending.set(left);
        if left == 0 {
            for waiter in self.0.waiters.borrow_mut().drain(..) {
                let _ = waiter.send(());
            }
        }
    }
}

impl Debts {
    /// Справа почалась: квиток живе, поки вона йде.
    pub(crate) fn hold(&self) -> Debt {
        self.0.pending.set(self.0.pending.get() + 1);
        Debt(self.0.clone())
    }

    /// Справа не вдалась (її повідомлення людина вже бачить): вихід, що
    /// йде, скасовується.
    pub(crate) fn failed(&self) {
        self.0.failed.set(self.0.failed.get() + 1);
    }

    /// Мітка невдач — на початку виходу.
    pub(crate) fn mark(&self) -> u64 {
        self.0.failed.get()
    }

    /// Чи не вдалась якась справа після мітки `mark`.
    pub(crate) fn failed_since(&self, mark: u64) -> bool {
        self.0.failed.get() > mark
    }

    /// Справа-майбутнє: вікно тримає її задачу до кінця, вихід її чекає.
    pub(crate) fn owe<T: 'static>(&self, future: impl std::future::Future<Output = T> + 'static, cx: &mut gpui::Context<crate::McShell>) {
        let debt = self.hold();
        cx.spawn(async move |_, _| {
            future.await;
            drop(debt);
        })
        .detach();
    }

    /// Доки справ не лишиться.
    pub(crate) fn settled(&self) -> impl std::future::Future<Output = ()> + 'static + use<> {
        let wait = (self.0.pending.get() > 0).then(|| {
            let (tx, rx) = oneshot::channel();
            self.0.waiters.borrow_mut().push(tx);
            rx
        });
        async move {
            if let Some(rx) = wait {
                let _ = rx.await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future as _;

    #[test]
    fn вихід_чекає_останнього_квитка() {
        let debts = Debts::default();
        let (a, b) = (debts.hold(), debts.hold());
        let mut settled = Box::pin(debts.settled());
        let waker = futures::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        assert!(settled.as_mut().poll(&mut cx).is_pending());
        drop(a);
        assert!(settled.as_mut().poll(&mut cx).is_pending());
        drop(b);
        assert!(settled.as_mut().poll(&mut cx).is_ready());
        let mark = debts.mark();
        debts.failed();
        assert!(debts.failed_since(mark));
    }
}
