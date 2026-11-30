//! Ввід термінала — об'єкт-потік (PT-2.38) і сигнальні клавіші поза потоком
//! (PT-2.39), однаково для Shell і Run. Порядок і зворотний тиск тримає Cap'n
//! Proto: `write` кінчається, коли ввід дописано в pty, і наступний запис
//! потоку чекає за ним; сигнал іде методом власника вводу й потоку не чекає.

use std::rc::Rc;

use mc_proto::opsbox_capnp::{Signal, input};

/// Власник вводу: Shell чи Run.
pub trait Target {
    /// Клавіші — програмі (чи, для вільного Shell, — набраним наперед).
    fn write(&self, bytes: &[u8]);
    /// Ctrl+D: байт 0x04 у pty.
    fn eof(&self);
    /// Термінал, у який пише ввід: його `flushed` — зворотний тиск.
    fn terminal(&self) -> Option<Rc<mc_term::Terminal>>;
}

/// `Input` для Pult над власником вводу.
pub struct InputImpl(pub Rc<dyn Target>);

impl input::Server for InputImpl {
    async fn write(self: capnp::capability::Rc<Self>, params: input::WriteParams) -> Result<(), capnp::Error> {
        self.0.write(params.get()?.get_data()?);
        // Запис потоку кінчається, коли ввід дописано: поки програма не читає
        // і pty повний, Cap'n Proto тримає наступні шматки (PT-2.38).
        let flushed = self.0.terminal().map(|terminal| terminal.flushed());
        if let Some(flushed) = flushed {
            flushed.await;
        }
        Ok(())
    }

    async fn eof(self: capnp::capability::Rc<Self>, _: input::EofParams, _: input::EofResults) -> Result<(), capnp::Error> {
        self.0.eof();
        Ok(())
    }
}

/// Сигнал протоколу: сигнальна клавіша термінала чи сигнал групі.
pub enum Sent {
    Key(mc_term::Control),
    Group(i32),
}

pub fn sent(signal: Signal) -> Sent {
    match signal {
        Signal::Interrupt => Sent::Key(mc_term::Control::Interrupt),
        Signal::Quit => Sent::Key(mc_term::Control::Quit),
        Signal::Suspend => Sent::Key(mc_term::Control::Suspend),
        Signal::Terminate => Sent::Group(libc::SIGTERM),
        Signal::Kill => Sent::Group(libc::SIGKILL),
    }
}
