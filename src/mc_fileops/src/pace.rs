//! Темп ходу у вікно (OP-8.1): хід у файлі (`Progress::Bytes`) — не
//! частіше, ніж раз на `PACE`. З диска шматки біжать тисячами за секунду,
//! кожна подія — виклик до Pult, і черга, що росте швидше, ніж її шлють,
//! відстає від передачі на секунди — разом із нею відстають і кнопки вікна
//! (Abort здається непрацюючим). Через `Paced` іде весь хід рушія копіювання
//! й порівняння.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;

use crate::Progress;

/// Найменший проміжок між двома `Bytes`.
pub(crate) const PACE: Duration = Duration::from_millis(100);

/// Хід задачі у вікно з темпом `PACE`. `Bytes`, що прийшов раніше, не
/// губиться, а чекає: його заміняє наступний `Bytes`, а будь-яка інша подія
/// (`Item`, `Started`, `Finished`…) спершу шле його — вікно бачить файл
/// цілим до переходу до наступного.
#[derive(Clone)]
pub(crate) struct Paced {
    tx: UnboundedSender<Progress>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// Коли пішов останній `Bytes`; `None` — ще жоден.
    sent: Option<Instant>,
    /// `Bytes`, що чекає свого часу.
    pending: Option<Progress>,
}

impl Paced {
    pub(crate) fn new(tx: UnboundedSender<Progress>) -> Self {
        Self { tx, state: Arc::default() }
    }

    pub(crate) fn send(&self, event: Progress) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(event, Progress::Bytes { .. }) {
            let now = Instant::now();
            if state.sent.is_some_and(|sent| now.duration_since(sent) < PACE) {
                state.pending = Some(event);
                return;
            }
            state.sent = Some(now);
            state.pending = None;
        } else if let Some(pending) = state.pending.take() {
            state.sent = Some(Instant::now());
            let _ = self.tx.unbounded_send(pending);
        }
        let _ = self.tx.unbounded_send(event);
    }
}
