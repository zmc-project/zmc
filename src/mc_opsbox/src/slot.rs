//! Приймач, який Pult дає Opsbox (SPEC §38 SC-5.1), і контракт приймача
//! (SPEC §40.1): одна політика на обрив і відбирання сесії для
//! документів, операцій, командного приймача, Runner, Runs, полотен і валізи.
//!
//! Кожен новий приймач — нова епоха слота. Невдалий виклик приймача епохи N
//! знімає його, лише якщо в слоті досі він: пізня невдача старого з'єднання
//! не знімає приймача нового. Кінець з'єднання знімає приймачі, які дало
//! саме воно.
//!
//! Під'єднати приймач (`attach`) — поставити його й тим самим ходом
//! виконавця надіслати знімок поточного стану об'єкта (`Current`). Opsbox
//! однопотоковий, а Cap'n Proto зберігає порядок викликів на одній
//! capability, тож приймач бачить знімок раніше за будь-яку пізнішу подію.
//! Усі виклики приймача йдуть через `call` чи `ask`: невдача знімає приймач
//! своєї епохи в одному місці.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use capnp::capability::Promise;

use crate::session::ConnId;

struct Held<C> {
    epoch: u64,
    owner: Option<ConnId>,
    client: C,
}

struct Inner<C> {
    held: RefCell<Option<Held<C>>>,
    epoch: Cell<u64>,
}

impl<C> Inner<C> {
    fn lost(&self, epoch: u64) {
        let mut held = self.held.borrow_mut();
        if held.as_ref().is_some_and(|held| held.epoch == epoch) {
            *held = None;
        }
    }
}

pub struct Slot<C> {
    inner: Rc<Inner<C>>,
}

impl<C> Default for Slot<C> {
    fn default() -> Self {
        Self { inner: Rc::new(Inner { held: RefCell::new(None), epoch: Cell::new(0) }) }
    }
}

/// Об'єкт сесії з приймачем: уміє привести новий приймач у свій поточний
/// стан. Синхронно — лише формує й шле виклики через `slot.call`.
pub trait Current<C> {
    fn current(&self, slot: &Slot<C>);
}

/// Об'єкт без знімка: новий приймач чекає лише на події (валіза, командний
/// приймач).
pub struct Nothing;

impl<C> Current<C> for Nothing {
    fn current(&self, _: &Slot<C>) {}
}

impl<C: Clone + 'static> Slot<C> {
    /// Новий приймач від з'єднання `owner` (`None` — з'єднання не відоме,
    /// приймач знімає лише невдача чи новий приймач) і знімок стану для
    /// нього. Повертає епоху.
    pub fn attach(&self, owner: Option<ConnId>, client: C, current: &impl Current<C>) -> u64 {
        let epoch = self.inner.epoch.get() + 1;
        self.inner.epoch.set(epoch);
        *self.inner.held.borrow_mut() = Some(Held { epoch, owner, client });
        current.current(self);
        epoch
    }

    /// Чи є приймач і його епоха — для тих, хто звіряє відповіді зі своєю
    /// епохою (полотно).
    pub fn epoch(&self) -> Option<u64> {
        self.inner.held.borrow().as_ref().map(|held| held.epoch)
    }

    pub fn is_set(&self) -> bool {
        self.inner.held.borrow().is_some()
    }

    /// Виклик приймача без відповіді: невдача знімає приймач цієї епохи.
    /// `false` — приймача нема, виклик не пішов.
    pub fn call<T: 'static>(&self, call: impl FnOnce(&C) -> Promise<T, capnp::Error>) -> bool {
        let Some((_, sent)) = self.ask(call) else { return false };
        crate::server::spawn_local(async move {
            let _ = sent.await;
        });
        true
    }

    /// Виклик приймача, на відповідь якого чекають: епоха і відповідь; невдача
    /// вже зняла приймач своєї епохи, коли результат повернувся. `None` —
    /// приймача нема.
    #[allow(clippy::type_complexity)]
    pub fn ask<T: 'static>(
        &self,
        call: impl FnOnce(&C) -> Promise<T, capnp::Error>,
    ) -> Option<(u64, std::pin::Pin<Box<dyn Future<Output = Result<T, capnp::Error>>>>)> {
        self.try_ask(|client| Some(call(client)))
    }

    /// `ask`, у якому виклик може й не скластися (кадр полотна без змін):
    /// `None` від `call` — нічого не пішло.
    #[allow(clippy::type_complexity)]
    pub fn try_ask<T: 'static>(
        &self,
        call: impl FnOnce(&C) -> Option<Promise<T, capnp::Error>>,
    ) -> Option<(u64, std::pin::Pin<Box<dyn Future<Output = Result<T, capnp::Error>>>>)> {
        let (epoch, client) = {
            let held = self.inner.held.borrow();
            let held = held.as_ref()?;
            (held.epoch, held.client.clone())
        };
        let sent = call(&client)?;
        let inner = Rc::downgrade(&self.inner);
        Some((
            epoch,
            Box::pin(async move {
                let result = sent.await;
                if result.is_err()
                    && let Some(inner) = inner.upgrade()
                {
                    inner.lost(epoch);
                }
                result
            }),
        ))
    }

    /// Виклик приймача епохи `epoch` не вдався: зняти, якщо в слоті досі він.
    pub fn lost(&self, epoch: u64) {
        self.inner.lost(epoch);
    }

    /// З'єднання `owner` скінчилось: зняти його приймач.
    pub fn clear(&self, owner: ConnId) {
        let mut held = self.inner.held.borrow_mut();
        if held.as_ref().is_some_and(|held| held.owner == Some(owner)) {
            *held = None;
        }
    }

    /// Зняти приймач, хоч би чий він (Run скінчився, сесію закрито).
    pub fn take(&self) -> Option<C> {
        self.inner.held.borrow_mut().take().map(|held| held.client)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct Sink(&'static str);

    /// Знімок, що пише в журнал, — щоб бачити порядок.
    struct Log<'a>(&'a RefCell<Vec<String>>);

    impl Current<Sink> for Log<'_> {
        fn current(&self, slot: &Slot<Sink>) {
            let client = slot.inner.held.borrow().as_ref().map(|held| held.client.clone());
            self.0.borrow_mut().push(format!("snapshot to {}", client.map_or("none", |c| c.0)));
        }
    }

    #[test]
    fn пізня_невдача_старого_не_знімає_нового() {
        let slot = Slot::default();
        let old = slot.attach(Some(ConnId(1)), Sink("old"), &Nothing);
        let new = slot.attach(Some(ConnId(2)), Sink("new"), &Nothing);
        slot.lost(old);
        slot.clear(ConnId(1));
        assert_eq!(slot.epoch(), Some(new));
        slot.clear(ConnId(2));
        assert_eq!(slot.epoch(), None);
    }

    fn failing(_: &Sink) -> Promise<(), capnp::Error> {
        Promise::err(mc_proto::convert::rpc_failure(mc_vfs::VfsError::Protocol("gone".into())))
    }

    #[test]
    fn невдалий_виклик_знімає_лише_свою_епоху() {
        let slot = Slot::default();
        slot.attach(Some(ConnId(1)), Sink("old"), &Nothing);
        let (_, late) = slot.ask(failing).unwrap();
        let new = slot.attach(Some(ConnId(2)), Sink("new"), &Nothing);
        assert!(futures::executor::block_on(late).is_err());
        assert_eq!(slot.epoch(), Some(new), "пізня невдача старого не знімає нового");
        let (_, own) = slot.ask(failing).unwrap();
        assert!(futures::executor::block_on(own).is_err());
        assert_eq!(slot.epoch(), None, "невдача свого знімає");
    }

    #[test]
    fn знімок_іде_новому_приймачу_одразу_під_час_attach() {
        let journal = RefCell::new(Vec::new());
        let slot = Slot::default();
        slot.attach(Some(ConnId(1)), Sink("first"), &Log(&journal));
        journal.borrow_mut().push("event".into());
        slot.attach(Some(ConnId(2)), Sink("second"), &Log(&journal));
        assert_eq!(*journal.borrow(), ["snapshot to first", "event", "snapshot to second"]);
    }
}
