//! Запити до Opsbox, що чекають відповіді (O-1.4, DR-349): один облік на
//! процес. Відповідь Opsbox приходить в одне місце — сюди ж стає на облік і
//! запит: вікно не розставляє очікувань біля кожного виклику, а бачить
//! найстаріший запит без відповіді й показує блок очікування, коли той
//! затягнувся.
//!
//! Кожен запит `mc_session` іде через [`Ask`] (прямий `send` заборонено в
//! `clippy.toml`): запит іде в мить виклику, а викликач отримує [`Reply`] —
//! відповідь на запит, який уже пішов (bigjob call-order CO-1). Там же
//! вирішується, чи стає запит на облік:
//! - [`Ask::ask`] — відповіді чекають: на облік до відповіді чи до відмови від
//!   неї (відповідь кинуто);
//! - [`Ask::long`] — відповідь за задумом довга (кінець команди, обхід
//!   дерева, черга мосту, ввід програмі): її тривалість — робота, а не
//!   затримка хоста; поза обліком;
//! - [`Ask::pipe`] — лише об'єкт конвеєром, відповідь не потрібна;
//! - [`Ask::ask_with`] — об'єкт конвеєром і відповідь на обліку.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use capnp::capability::{Request, Response, StreamingRequest};
use capnp::traits::{Owned, Pipelined};

#[derive(Default)]
struct Book {
    next: u64,
    open: Vec<(u64, Instant)>,
    wake: Vec<futures::channel::mpsc::UnboundedSender<()>>,
}

thread_local! {
    // Клієнт сесії живе в одному потоці (capability Cap'n Proto — не `Send`).
    static BOOK: RefCell<Book> = RefCell::default();
}

impl Book {
    /// Облік спорожнів чи перестав бути порожнім — тим, хто стежить.
    fn wake(&mut self) {
        self.wake.retain(|wake| wake.unbounded_send(()).is_ok());
    }
}

/// Найстаріший запит без відповіді — коли пішов. `None` — всі відповіли.
pub fn oldest() -> Option<Instant> {
    BOOK.with(|book| book.borrow().open.first().map(|(_, since)| *since))
}

/// Знак щоразу, як облік стає порожнім чи непорожнім: вікно починає чи
/// кидає відлік до блоку очікування.
pub fn watch() -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (wake, watch) = futures::channel::mpsc::unbounded();
    BOOK.with(|book| book.borrow_mut().wake.push(wake));
    watch
}

/// Майбутнє відповіді на обліку: знімається, коли готове чи кинуте.
struct Asked<F> {
    id: Option<u64>,
    inner: Pin<Box<F>>,
}

/// Майбутнє — на облік (його вже послано: відлік — з цієї миті).
fn asked<F: Future>(inner: F) -> Asked<F> {
    let id = BOOK.with(|book| {
        let mut book = book.borrow_mut();
        book.next += 1;
        let id = book.next;
        book.open.push((id, Instant::now()));
        if book.open.len() == 1 {
            book.wake();
        }
        id
    });
    Asked { id: Some(id), inner: Box::pin(inner) }
}

impl<F> Asked<F> {
    fn done(&mut self) {
        let Some(id) = self.id.take() else { return };
        // Знімається й тоді, коли потік уже згортається (кинуте при виході).
        let _ = BOOK.try_with(|book| {
            let mut book = book.borrow_mut();
            book.open.retain(|(open, _)| *open != id);
            if book.open.is_empty() {
                book.wake();
            }
        });
    }
}

impl<F: Future> Future for Asked<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let poll = self.inner.as_mut().poll(cx);
        if poll.is_ready() {
            self.done();
        }
        poll
    }
}

impl<F> Drop for Asked<F> {
    fn drop(&mut self) {
        self.done();
    }
}

/// Відповідь на запит, який уже пішов до Opsbox (bigjob call-order CO-1.1,
/// DR-486). Створюють її лише `Ask` і `AskStream` цього модуля, і лише
/// відіславши запит: конструктора з довільного майбутнього нема, тож
/// «збудував запит і послав потім» не компілюється. Порядок, у якому
/// викликач отримав `Reply`, — порядок, у якому запити пішли.
#[must_use = "запит уже пішов; кинута відповідь скасовує виклик у Opsbox"]
pub struct Reply<T>(futures::future::LocalBoxFuture<'static, T>);

impl<T: 'static> Reply<T> {
    /// Запит відіслано — відповідь з читачем.
    fn sent<F: Future + 'static>(answer: F, read: impl FnOnce(F::Output) -> T + 'static) -> Self {
        Self(Box::pin(async move { read(answer.await) }))
    }

    /// Відповідь відома без запиту: ворота зачинено, з'єднання нема.
    pub(crate) fn ready(value: T) -> Self {
        Self(Box::pin(std::future::ready(value)))
    }

    /// Прочитати відповідь інакше.
    pub fn map<U: 'static>(self, map: impl FnOnce(T) -> U + 'static) -> Reply<U> {
        Reply(Box::pin(async move { map(self.0.await) }))
    }

    /// Продовження після відповіді: запит, що залежить від першого, іде
    /// звідси, звичайною функцією.
    pub fn then<U: 'static, F: Future<Output = U> + 'static>(self, then: impl FnOnce(T) -> F + 'static) -> Reply<U> {
        Reply(Box::pin(async move { then(self.0.await).await }))
    }

    /// Відповіді кількох запитів, у порядку запитів.
    pub fn all(replies: Vec<Reply<T>>) -> Reply<Vec<T>> {
        Reply(Box::pin(futures::future::join_all(replies)))
    }

    /// Дві відповіді разом (конвеєр).
    pub fn join<U: 'static>(self, other: Reply<U>) -> Reply<(T, U)> {
        Reply(Box::pin(async move { futures::join!(self.0, other.0) }))
    }
}

impl<T> Future for Reply<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        self.0.as_mut().poll(cx)
    }
}

/// Відповідь Cap'n Proto на запит.
pub(crate) type Answer<R> = capnp::Result<Response<R>>;

/// Як запит іде до Opsbox і чи стає на облік (див. модуль). Кожен метод
/// шле запит одразу й повертає `Reply` з читачем відповіді (CO-1.2).
pub(crate) trait Ask<R: Pipelined + Owned + 'static> {
    fn ask<T: 'static>(self, read: impl FnOnce(Answer<R>) -> T + 'static) -> Reply<T>;
    fn long<T: 'static>(self, read: impl FnOnce(Answer<R>) -> T + 'static) -> Reply<T>;
    fn pipe(self) -> R::Pipeline;
    fn ask_with<T: 'static>(self, read: impl FnOnce(Answer<R>) -> T + 'static) -> (R::Pipeline, Reply<T>);
}

#[allow(clippy::disallowed_methods)]
impl<P: Owned, R: Pipelined + Owned + 'static + Unpin> Ask<R> for Request<P, R>
where
    R::Pipeline: capnp::capability::FromTypelessPipeline,
{
    fn ask<T: 'static>(self, read: impl FnOnce(Answer<R>) -> T + 'static) -> Reply<T> {
        Reply::sent(asked(self.send().promise), read)
    }

    fn long<T: 'static>(self, read: impl FnOnce(Answer<R>) -> T + 'static) -> Reply<T> {
        Reply::sent(self.send().promise, read)
    }

    fn pipe(self) -> R::Pipeline {
        self.send().pipeline
    }

    fn ask_with<T: 'static>(self, read: impl FnOnce(Answer<R>) -> T + 'static) -> (R::Pipeline, Reply<T>) {
        let sent = self.send();
        (sent.pipeline, Reply::sent(asked(sent.promise), read))
    }
}

/// Потоковий запит (шматок запису, ввід програмі): кінчається, коли хост
/// його забрав.
pub(crate) trait AskStream {
    /// Шматок файла: хост, що не забирає, — затримка хоста.
    fn ask<T: 'static>(self, read: impl FnOnce(capnp::Result<()>) -> T + 'static) -> Reply<T>;
    /// Ввід програмі: програма, що не читає, — її справа, не хоста.
    fn long<T: 'static>(self, read: impl FnOnce(capnp::Result<()>) -> T + 'static) -> Reply<T>;
}

#[allow(clippy::disallowed_methods)]
impl<P: Owned> AskStream for StreamingRequest<P> {
    fn ask<T: 'static>(self, read: impl FnOnce(capnp::Result<()>) -> T + 'static) -> Reply<T> {
        Reply::sent(asked(self.send()), read)
    }

    fn long<T: 'static>(self, read: impl FnOnce(capnp::Result<()>) -> T + 'static) -> Reply<T> {
        Reply::sent(self.send(), read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Запит на обліку від посилання до відповіді чи до відмови від неї;
    /// стежач дізнається про перехід порожній ↔ непорожній.
    #[test]
    fn облік_від_запиту_до_відповіді() {
        let mut watch = watch();
        assert!(oldest().is_none());
        let (answer, reply) = futures::channel::oneshot::channel::<u8>();
        let mut waiting = asked(reply);
        let first = oldest().expect("на обліку");
        assert!(watch.try_recv().is_ok(), "непорожній — знак");
        let dropped = asked(futures::future::pending::<()>());
        assert_eq!(oldest(), Some(first), "найстаріший — перший");
        drop(dropped);
        assert!(oldest().is_some());
        answer.send(7).unwrap();
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(Pin::new(&mut waiting).poll(&mut cx), Poll::Ready(Ok(7))));
        assert!(oldest().is_none(), "відповів — знято");
        assert!(watch.try_recv().is_ok(), "порожній — знак");
        drop(waiting);
        assert!(oldest().is_none());
    }
}
