//! Приймач командного інтерфейсу сесії (P-6.7): виклик `zmc-cmd` зі shell
//! приходить з Opsbox, Pult виконує його, як клавішу, і відповідає. Виклик
//! має номер у сесії (PT-7.1): Opsbox повторює виклик без відповіді новому
//! приймачу після обриву, а прийняті номери тут пам'ятаються з відповіддю,
//! тож повтор команди вдруге не виконує (PT-7.3).

use crate::asked::Ask as _;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use futures::channel::{mpsc, oneshot};
use mc_proto::opsbox_capnp::command_sink;
use mc_vfs::VfsResult;

use crate::Host;

/// Виклик команди.
pub struct Call {
    pub command: String,
    pub args: Vec<String>,
    pub data: Option<Vec<u8>>,
    /// Відповідь вікна.
    pub reply: CallAnswer,
}

/// Відповідь вікна на команду: статус, повідомлення, елементи; `local` —
/// місця `Get … local`, які копіює Opsbox для Run, що кличе (SPEC
/// §48 TS-3.3).
#[derive(Clone, Debug, Default)]
pub struct CallReply {
    pub status: u8,
    pub message: String,
    pub items: Vec<String>,
    pub local: Vec<mc_vfs::VfsPath>,
}

/// Вікно відпустило сесію, не відповівши (PT-7.4): статус 1.
pub const WINDOW_LEFT: &str = "The window left the session";

impl CallReply {
    /// Статус 1 (`Failed`, CI-3.10) з причиною.
    pub fn failed(message: &str) -> Self {
        Self { status: 1, message: message.to_string(), ..Self::default() }
    }
}

/// Чим відповіла чи відповість перша доставка виклику.
enum Answer {
    /// Вікно ще виконує: доставки номера чекають тієї самої відповіді.
    Waiting(Vec<oneshot::Sender<CallReply>>),
    Done(CallReply),
}

/// Прийняті виклики сесії за номером (PT-7.3). Живуть разом із каналом
/// викликів, тобто переживають з'єднання; нова сесія вікна (підхоплення,
/// `Restored`) — новий канал і нова таблиця.
#[derive(Default)]
pub struct Accepted(RefCell<BTreeMap<u64, Answer>>, std::cell::Cell<bool>);

impl Accepted {
    /// Виклик `number` має відповідь: тим, хто чекає, і повторам потім.
    fn finish(&self, number: u64, reply: CallReply) {
        let mut calls = self.0.borrow_mut();
        let Some(answer) = calls.get_mut(&number) else { return };
        if let Answer::Waiting(waiters) = std::mem::replace(answer, Answer::Done(reply.clone())) {
            for waiter in waiters {
                let _ = waiter.send(reply.clone());
            }
        }
    }

    /// Вікно відпускає сесію (Keep, Close): прийняті й ще не скінчені виклики
    /// — статус 1 (PT-7.4). Відповідь, що прийде від вікна пізніше, нічого
    /// не міняє.
    pub fn leave(&self) {
        // Від викликів, що дійдуть після, вікно теж відмовилось (PT-7.4):
        // їх не виконують над сесією, яку вікно вже взяло іншу (R-669).
        self.1.set(true);
        let waiting: Vec<u64> = self.0.borrow().iter().filter(|(_, answer)| matches!(answer, Answer::Waiting(_))).map(|(number, _)| *number).collect();
        for number in waiting {
            self.finish(number, CallReply::failed(WINDOW_LEFT));
        }
    }

    /// Доставка виклику `number`: відповідь, якої чекати, і чи номер новий
    /// (тоді його треба виконати). Номери, менші за `lowest`, Opsbox уже не
    /// повторить — вони забуваються.
    fn receive(&self, number: u64, lowest: u64) -> (oneshot::Receiver<CallReply>, bool) {
        let mut calls = self.0.borrow_mut();
        calls.retain(|known, _| *known >= lowest);
        let (sender, receiver) = oneshot::channel();
        if self.1.get() {
            let _ = sender.send(CallReply::failed(WINDOW_LEFT));
            return (receiver, false);
        }
        let fresh = match calls.get_mut(&number) {
            Some(Answer::Waiting(waiters)) => {
                waiters.push(sender);
                false
            }
            Some(Answer::Done(reply)) => {
                let _ = sender.send(reply.clone());
                false
            }
            None => {
                calls.insert(number, Answer::Waiting(vec![sender]));
                true
            }
        };
        (receiver, fresh)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.borrow().len()
    }
}

/// Відповідь вікна на прийнятий виклик. Кинута без відповіді (вікно
/// закривається, виклик загубився) — статус 1 «вікно пішло», і повтор номера
/// отримає те саме.
pub struct CallAnswer {
    number: u64,
    accepted: Weak<Accepted>,
    sent: bool,
}

impl CallAnswer {
    pub fn send(mut self, reply: CallReply) {
        self.sent = true;
        if let Some(accepted) = self.accepted.upgrade() {
            accepted.finish(self.number, reply);
        }
    }
}

impl Drop for CallAnswer {
    fn drop(&mut self) {
        if !self.sent
            && let Some(accepted) = self.accepted.upgrade()
        {
            accepted.finish(self.number, CallReply::failed(WINDOW_LEFT));
        }
    }
}

/// Канал викликів вікна з пам'яттю прийнятих номерів.
#[derive(Clone)]
pub(crate) struct Calls {
    pub(crate) sender: mpsc::UnboundedSender<Call>,
    pub(crate) accepted: Rc<Accepted>,
}

impl Calls {
    pub(crate) fn new() -> (Self, mpsc::UnboundedReceiver<Call>) {
        let (sender, received) = mpsc::unbounded();
        (Self { sender, accepted: Rc::default() }, received)
    }
}

impl Host {
    /// Pult приймає команди сесії. Перше — шлях сокета сесії, друге —
    /// виклики.
    pub fn set_command_sink(&self) -> (crate::Reply<VfsResult<PathBuf>>, mpsc::UnboundedReceiver<Call>) {
        let (calls, received) = Calls::new();
        (self.set_command_sink_into(calls), received)
    }

    /// Приймач команд, що пише в наявний канал (дзеркало сесії, EN-8).
    pub(crate) fn set_command_sink_into(&self, calls: Calls) -> crate::Reply<VfsResult<PathBuf>> {
        let sink: command_sink::Client = capnp_rpc::new_client(Sink(calls));
        let mut request = self.session().set_command_sink_request();
        request.get().set_sink(sink);
        request.ask(move |reply| {
            use std::os::unix::ffi::OsStringExt as _;
            let reply = reply.map_err(crate::call_error)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |socket| Ok(PathBuf::from(std::ffi::OsString::from_vec(socket.to_vec()))))
        })
    }
}

struct Sink(Calls);

impl command_sink::Server for Sink {
    async fn call(
        self: capnp::capability::Rc<Self>,
        params: command_sink::CallParams,
        mut results: command_sink::CallResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let mut args = Vec::new();
        for arg in params.get_args()?.iter() {
            args.push(arg?.to_string()?);
        }
        let data = params.get_has_data().then(|| params.get_data().map(<[u8]>::to_vec)).transpose()?;
        let command = params.get_command()?.to_string()?;
        let number = params.get_number();
        let (answered, fresh) = self.0.accepted.receive(number, params.get_lowest());
        if fresh {
            let reply = CallAnswer { number, accepted: Rc::downgrade(&self.0.accepted), sent: false };
            let call = Call { command, args, data, reply };
            // Канал закрито — вікно пішло: `CallAnswer`, кинутий разом із
            // викликом, відповідає саме це.
            drop(self.0.sender.unbounded_send(call));
        }
        let reply = answered.await.unwrap_or_else(|_| CallReply::failed(WINDOW_LEFT));
        let mut reply_out = results.get().init_result().init_ok();
        reply_out.set_status(reply.status);
        reply_out.set_message(reply.message.as_str());
        let mut list = reply_out.reborrow().init_items(reply.items.len() as u32);
        for (index, item) in reply.items.iter().enumerate() {
            list.set(index as u32, item.as_str());
        }
        let mut list = reply_out.init_local(reply.local.len() as u32);
        for (index, place) in reply.local.iter().enumerate() {
            mc_proto::convert::write_path(list.reborrow().get(index as u32), place);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deliver(accepted: &Rc<Accepted>, number: u64, lowest: u64) -> (oneshot::Receiver<CallReply>, Option<CallAnswer>) {
        let (answered, fresh) = accepted.receive(number, lowest);
        (answered, fresh.then(|| CallAnswer { number, accepted: Rc::downgrade(accepted), sent: false }))
    }

    /// PT-7.3: повтор номера, поки перша доставка виконується, і після неї —
    /// та сама відповідь, команда — раз.
    #[test]
    fn повтор_номера_не_виконує_вдруге() {
        let accepted: Rc<Accepted> = Rc::default();
        let (first, run) = deliver(&accepted, 1, 1);
        let (second, again) = deliver(&accepted, 1, 1);
        assert!(again.is_none(), "повтор, поки виконується, — не виконувати");
        run.expect("перша доставка виконується").send(CallReply { status: 0, message: "done".into(), ..CallReply::default() });
        let (third, late) = deliver(&accepted, 1, 1);
        assert!(late.is_none(), "повтор після відповіді — не виконувати");
        for answered in [first, second, third] {
            let reply = futures::executor::block_on(answered).unwrap();
            assert_eq!((reply.status, reply.message.as_str()), (0, "done"));
        }
    }

    /// PT-7.3: номери, менші за найменший, що чекає в Opsbox, забуваються.
    #[test]
    fn менші_номери_забуваються() {
        let accepted: Rc<Accepted> = Rc::default();
        for number in 1..=3 {
            let (_, run) = deliver(&accepted, number, 1);
            run.unwrap().send(CallReply::default());
        }
        assert_eq!(accepted.len(), 3);
        drop(deliver(&accepted, 4, 3));
        assert_eq!(accepted.len(), 2, "лишились 3 і 4");
    }

    /// PT-7.4: Keep і Close — прийняті й не скінчені виклики отримують
    /// статус 1; пізня відповідь вікна нічого не міняє. Кинута відповідь —
    /// теж «вікно пішло».
    #[test]
    fn вікно_що_пішло_відповідає_статусом_1() {
        let accepted: Rc<Accepted> = Rc::default();
        let (waiting, run) = deliver(&accepted, 1, 1);
        accepted.leave();
        run.unwrap().send(CallReply::default());
        let reply = futures::executor::block_on(waiting).unwrap();
        assert_eq!((reply.status, reply.message.as_str()), (1, WINDOW_LEFT));
        let (dropped, run) = deliver(&accepted, 2, 1);
        drop(run);
        let reply = futures::executor::block_on(dropped).unwrap();
        assert_eq!((reply.status, reply.message.as_str()), (1, WINDOW_LEFT));
    }
}
