//! Події terminal за кадрами (bigjob no-flicker, NF-3). Opsbox шле події
//! (кінець, запрошення, екран) одразу, а кадр полотна — щонайменше через
//! 3 мс тиші: подія майже завжди обганяє кадр, що показує те саме. Подія
//! несе номер стану terminal, кадр — теж (NF-2); вигляд terminal (`ShellView`,
//! `RunView`) застосовує подію, коли його полотно має кадр із номером, не
//! меншим, — і показ не випереджає вмісту.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Найдовше очікування кадру (NF-3.3): далі подія йде без нього.
pub(crate) const WAIT: Duration = Duration::from_millis(250);

/// Черга подій одного terminal.
pub(crate) struct Gate<T> {
    queue: VecDeque<(u64, Instant, T)>,
}

impl<T> Default for Gate<T> {
    fn default() -> Self {
        Self { queue: VecDeque::new() }
    }
}

impl<T> Gate<T> {
    /// Подія з номером `seq` при полотні з номером `canvas` (NF-3.1, NF-3.2):
    /// `Some` — застосувати зараз; `None` — стала в чергу, і власник ставить
    /// таймер на `WAIT`. Подія без номера (0) обходить лише порожню чергу:
    /// порядок подій не міняється.
    pub(crate) fn push(&mut self, seq: u64, canvas: u64, now: Instant, item: T) -> Option<T> {
        if self.queue.is_empty() && seq <= canvas {
            return Some(item);
        }
        self.queue.push_back((seq, now, item));
        None
    }

    /// Готові з голови черги (NF-3.1, NF-3.3): номер не більший за полотно,
    /// без номера чи чекала `WAIT`.
    pub(crate) fn ready(&mut self, canvas: u64, now: Instant) -> Vec<T> {
        let mut out = Vec::new();
        while let Some((seq, since, _)) = self.queue.front() {
            if *seq > canvas && now.duration_since(*since) < WAIT {
                break;
            }
            if let Some((_, _, item)) = self.queue.pop_front() {
                out.push(item);
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NF-3.1: подія з номером, більшим за полотно, чекає кадру з цим
    /// номером; кадр, що його має, застосовує її.
    #[test]
    fn подія_чекає_свого_кадру() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert_eq!(gate.push(5, 5, now, "готова"), Some("готова"));
        assert_eq!(gate.push(7, 5, now, "кінець"), None);
        assert!(gate.ready(6, now).is_empty(), "кадр 6 не показує стану 7");
        assert_eq!(gate.ready(7, now), vec!["кінець"]);
        assert!(gate.is_empty());
    }

    /// NF-3.2: порядок подій не міняється — подія без номера за непорожньої
    /// черги стоїть за попередніми, а з голови йде одразу.
    #[test]
    fn порядок_зберігається() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert_eq!(gate.push(0, 3, now, "без номера"), Some("без номера"));
        assert_eq!(gate.push(9, 3, now, "кінець"), None);
        assert_eq!(gate.push(0, 3, now, "набране"), None);
        assert_eq!(gate.push(4, 3, now, "ранній номер"), None, "навіть готова — за чергою");
        assert_eq!(gate.ready(9, now), vec!["кінець", "набране", "ранній номер"]);
    }

    /// NF-3.3: голова, що чекала `WAIT`, іде без кадру, а за нею — решта, що
    /// вже готова; свіжа подія з невідомим кадром чекає свого.
    #[test]
    fn запобіжник_не_дає_зависнути() {
        let start = Instant::now();
        let mut gate = Gate::default();
        assert_eq!(gate.push(9, 3, start, "стара"), None);
        assert_eq!(gate.push(0, 3, start, "за нею"), None);
        let later = start + WAIT / 2;
        assert_eq!(gate.push(12, 3, later, "свіжа"), None);
        assert!(gate.ready(3, start + WAIT / 3).is_empty());
        assert_eq!(gate.ready(3, start + WAIT), vec!["стара", "за нею"]);
        assert!(gate.ready(3, start + WAIT).is_empty(), "свіжа ще чекає");
        assert_eq!(gate.ready(3, later + WAIT), vec!["свіжа"]);
    }
}
