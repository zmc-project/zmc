//! Запити до Opsbox, що чекають відповіді (O-1.4, DR-349): один облік на
//! процес. Відповідь Opsbox приходить в одне місце — сюди ж стає на облік і
//! запит: вікно не розставляє очікувань біля кожного виклику, а бачить
//! найстаріший запит без відповіді й показує блок очікування, коли той
//! затягнувся.
//!
//! Кожен запит `mc_session` іде через [`Ask`] (прямий `send` заборонено в
//! `clippy.toml`), і там вирішується, чи стає він на облік:
//! - [`Ask::ask`] — відповіді чекають: на облік до відповіді чи до відмови від
//!   неї (майбутнє кинуто);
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

use capnp::capability::{Promise, Request, Response, StreamingRequest};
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
pub struct Asked<F> {
    id: Option<u64>,
    inner: Pin<Box<F>>,
}

/// Майбутнє — на облік (його вже послано: відлік — з цієї миті).
pub(crate) fn asked<F: Future>(inner: F) -> Asked<F> {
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

type Answer<R> = Promise<Response<R>, capnp::Error>;

/// Як запит іде до Opsbox і чи стає на облік (див. модуль).
pub(crate) trait Ask<R: Pipelined + Owned + 'static> {
    fn ask(self) -> Asked<Answer<R>>;
    fn long(self) -> Answer<R>;
    fn pipe(self) -> R::Pipeline;
    fn ask_with(self) -> (R::Pipeline, Asked<Answer<R>>);
}

#[allow(clippy::disallowed_methods)]
impl<P: Owned, R: Pipelined + Owned + 'static + Unpin> Ask<R> for Request<P, R>
where
    R::Pipeline: capnp::capability::FromTypelessPipeline,
{
    fn ask(self) -> Asked<Answer<R>> {
        asked(self.send().promise)
    }

    fn long(self) -> Answer<R> {
        self.send().promise
    }

    fn pipe(self) -> R::Pipeline {
        self.send().pipeline
    }

    fn ask_with(self) -> (R::Pipeline, Asked<Answer<R>>) {
        let sent = self.send();
        (sent.pipeline, asked(sent.promise))
    }
}

/// Потоковий запит (шматок запису, ввід програмі): кінчається, коли хост
/// його забрав.
pub(crate) trait AskStream {
    /// Шматок файла: хост, що не забирає, — затримка хоста.
    fn ask(self) -> Asked<Promise<(), capnp::Error>>;
    /// Ввід програмі: програма, що не читає, — її справа, не хоста.
    fn long(self) -> Promise<(), capnp::Error>;
}

#[allow(clippy::disallowed_methods)]
impl<P: Owned> AskStream for StreamingRequest<P> {
    fn ask(self) -> Asked<Promise<(), capnp::Error>> {
        asked(self.send())
    }

    fn long(self) -> Promise<(), capnp::Error> {
        self.send()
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
