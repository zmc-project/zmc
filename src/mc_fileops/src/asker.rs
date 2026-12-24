//! Крок операції, що може не вдатись, і підсумок операції (archReview261122
//! П1, `Asker` і `Verdict`). У MC це один перелік відповідей
//! (`FileProgressStatus`, `filegui.h:47`) і контекст операції з «для всіх»
//! (`file_op_context_t`, `filegui.h:104`), де питає одна функція `file_error`
//! (`file.c:3759`). Тут так само: копіювання, видалення й команди атрибутів
//! вікна ведуть облік одним `Tally`, а питають про крок одним `Asker`.

use futures::channel::mpsc::UnboundedSender;
use mc_vfs::VfsError;

use crate::{Cancel, OnError, Progress, Request};

/// Облік однієї операції: «Ignore all», помилки, свідомий пропуск і
/// «перервано». Підсумок (`Progress::Finished`) — лише з нього.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    errors: usize,
    ignore_all: bool,
    aborted: bool,
    /// Якийсь запис не оброблено з волі людини чи правила (TA-5.3).
    skipped: bool,
}

impl Tally {
    pub fn errors(&self) -> usize {
        self.errors
    }

    /// «Ignore all» уже відповіли: далі помилки — без питань.
    pub fn ignore_all(&self) -> bool {
        self.ignore_all
    }

    pub fn aborted(&self) -> bool {
        self.aborted
    }

    pub fn skipped(&self) -> bool {
        self.skipped
    }

    /// Запис не оброблено з волі людини чи правила: No чи None на перезапис,
    /// Skip, маска, що не збіглась (TA-5.3). Помилкою не лічиться, але
    /// позначки лишає, як помилка (SO-5.3).
    pub fn skip(&mut self) {
        self.skipped = true;
    }

    /// Крок не вдався без питання (повідомлення, помилка після «Ignore all»).
    pub fn failed(&mut self) {
        self.errors += 1;
    }

    /// Решту операції не оброблено: Abort у будь-якому питанні, Kill.
    pub fn abort(&mut self) {
        self.aborted = true;
    }

    /// Відповідь людини на помилку кроку. `true` — крок повторити. Помилкою
    /// лічиться лише пропущений крок (Skip, Ignore all): вдалий повтор
    /// (людина звільнила місце, дала права) не робить операцію невдалою, а
    /// невдалий спитає знову; Abort — не помилка кроку, а «перервано», як у
    /// MC, що після Abort нічого не показує (R-103).
    pub fn answered(&mut self, answer: OnError) -> bool {
        match answer {
            OnError::Retry => return true,
            OnError::Abort => {
                self.aborted = true;
                return false;
            }
            OnError::IgnoreAll => self.ignore_all = true,
            OnError::Skip => {}
        }
        self.errors += 1;
        false
    }

    /// Підсумок операції; `cancelled` — Kill ззовні чи Abort, який бачить
    /// керування задачею.
    pub fn verdict(&self, cancelled: bool) -> Progress {
        Progress::Finished { errors: self.errors, aborted: self.aborted || cancelled, skipped: self.skipped }
    }
}

/// Питання про крок однієї операції: облік і канал до людини.
pub(crate) struct Asker {
    pub(crate) tally: Tally,
    requests: UnboundedSender<Request>,
    cancel: Cancel,
}

impl Asker {
    pub(crate) fn new(requests: UnboundedSender<Request>, cancel: Cancel) -> Self {
        Self { tally: Tally::default(), requests, cancel }
    }

    /// Помилка з питанням, як `file_error` MC: після «Ignore all» уже не
    /// питає. `failed` — помилка, яка лічиться, іде в журнал вікна. Abort
    /// перериває операцію тут, у рушії.
    pub(crate) async fn ask(&mut self, text: String, failed: impl FnOnce()) -> OnError {
        if self.tally.ignore_all() {
            self.tally.failed();
            failed();
            return OnError::Skip;
        }
        let answer = crate::ask_error(&self.requests, &self.cancel, text).await;
        if !self.tally.answered(answer) && answer != OnError::Abort {
            failed();
        }
        answer
    }

    /// Крок, який людина може повторити: помилка — питання, Retry повторює
    /// крок, будь-яка інша відповідь — `Err(відповідь)`, і помилку вже
    /// злічено. Єдиний спосіб питати про крок, щоб Retry не пропускав його
    /// мовчки (R-24, R-185, R-275).
    pub(crate) async fn retry<T, F, Fut>(&mut self, text: impl Fn(&VfsError) -> String, mut step: F, failed: impl Fn(&VfsError)) -> Result<T, OnError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, VfsError>>,
    {
        loop {
            match step().await {
                Ok(value) => return Ok(value),
                Err(err) => match self.ask(text(&err), || failed(&err)).await {
                    OnError::Retry => continue,
                    other => return Err(other),
                },
            }
        }
    }

    pub(crate) fn verdict(&self) -> Progress {
        self.tally.verdict(self.cancel.is_cancelled())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn облік_відповідей() {
        let mut tally = Tally::default();
        assert!(tally.answered(OnError::Retry));
        assert_eq!(tally.errors(), 0, "повтор — ще не помилка");
        assert!(!tally.answered(OnError::Skip));
        assert!(!tally.answered(OnError::IgnoreAll));
        assert!(tally.ignore_all());
        assert!(!tally.answered(OnError::Abort));
        assert!(tally.aborted());
        assert_eq!(tally.errors(), 2, "Abort — перервано, а не помилка");
        assert!(matches!(tally.verdict(false), Progress::Finished { errors: 2, aborted: true, skipped: false }));
        tally.skip();
        assert!(matches!(tally.verdict(false), Progress::Finished { errors: 2, skipped: true, .. }), "пропуск — не помилка");
    }
}
