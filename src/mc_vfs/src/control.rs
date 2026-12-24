//! Керування передачею (SPEC §41.2): перервати, пропустити
//! поточний файл, призупинити — кнопки діалогу прогресу MC. Маршрут
//! перевіряє його між шматками у своєму потоці; колбек ходу лише рахує байти.
//! Звіт передачі — що маршрут уже зробив (§2).

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use futures::channel::{mpsc::UnboundedSender, oneshot};

use crate::{Step, TargetState, TransferError, VfsError};

/// Керування задачею ззовні (I-12.15).
#[derive(Clone, Default)]
pub struct Control(Arc<Inner>);

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    skip: AtomicBool,
    /// Skip уже забрав маршрут: передача перервалась через нього.
    skipped: AtomicBool,
    suspended: AtomicBool,
    /// Кому сказати про кожну зміну: задача, що виконується деінде (Opsbox),
    /// дізнається про кнопки вікна прогресу не опитуванням.
    notify: Mutex<Option<UnboundedSender<()>>>,
    /// Маршрути, що чекають кінця паузи асинхронно.
    waiters: Mutex<Vec<oneshot::Sender<()>>>,
}

impl Control {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
        self.changed();
    }

    /// Кожна зміна стану — `()` у канал.
    pub fn set_notify(&self, tx: UnboundedSender<()>) {
        if let Ok(mut slot) = self.0.notify.lock() {
            *slot = Some(tx);
        }
    }

    fn changed(&self) {
        if let Ok(slot) = self.0.notify.lock()
            && let Some(tx) = slot.as_ref()
        {
            let _ = tx.unbounded_send(());
        }
        if let Ok(mut waiters) = self.0.waiters.lock() {
            for waiter in waiters.drain(..) {
                let _ = waiter.send(());
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    /// Той самий токен (та сама задача), а не лише такий самий стан.
    pub fn same(&self, other: &Control) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Пропустити поточний файл і йти далі. Skip під час паузи знімає її,
    /// як `file_progress_check_buttons` MC (`filegui.c:832-840`): інакше
    /// пропуск чекав би Continue (R-101).
    pub fn skip(&self) {
        self.0.skip.store(true, Ordering::Relaxed);
        self.0.suspended.store(false, Ordering::Relaxed);
        self.changed();
    }

    /// Новий пункт задачі (TR-3.4): Skip, натиснутий поза передачею, на
    /// наступний пункт не переходить.
    pub fn next_item(&self) {
        self.0.skip.store(false, Ordering::Relaxed);
        self.0.skipped.store(false, Ordering::Relaxed);
    }

    /// Забирає ознаку пропуску: тим, хто керує задачею не через маршрут
    /// (переказ кнопок у інший Opsbox).
    pub fn take_skip(&self) -> bool {
        self.0.skip.swap(false, Ordering::Relaxed)
    }

    /// Стоїть, поки задачу призупинено, — у власному потоці (пошук файлів).
    pub fn wait_while_suspended(&self) {
        while self.is_suspended() && !self.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Передачу перервав Skip, а не помилка й не Abort; ознака діє раз.
    pub fn take_skipped(&self) -> bool {
        self.0.skipped.swap(false, Ordering::Relaxed)
    }

    pub fn set_suspended(&self, on: bool) {
        self.0.suspended.store(on, Ordering::Relaxed);
        self.changed();
    }

    pub fn is_suspended(&self) -> bool {
        self.0.suspended.load(Ordering::Relaxed)
    }

    /// Після паузи: скасовано чи пропустити — `Cancelled` (причину рушій
    /// бере з `take_skipped`), інакше далі.
    fn verdict(&self) -> Result<(), VfsError> {
        if self.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if self.0.skip.swap(false, Ordering::Relaxed) {
            self.0.skipped.store(true, Ordering::Relaxed);
            return Err(VfsError::Cancelled);
        }
        Ok(())
    }

    /// Перевірка між шматками у власному потоці (потік операції): пауза —
    /// сон, він тут нікому не заважає.
    pub fn check_blocking(&self) -> Result<(), VfsError> {
        while self.is_suspended() && !self.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        self.verdict()
    }

    /// Перевірка між шматками в чужому виконавці (потік tokio SFTP,
    /// з'єднання `ops://`): пауза чекає повідомлення, а не спить — потік
    /// вільний для інших (SPEC §41.2).
    pub async fn check(&self) -> Result<(), VfsError> {
        while self.is_suspended() && !self.is_cancelled() {
            let (tx, rx) = oneshot::channel();
            if let Ok(mut waiters) = self.0.waiters.lock() {
                waiters.push(tx);
            }
            // Зміна між перевіркою й постановкою в чергу вже розбудила б нас.
            if !self.is_suspended() || self.is_cancelled() {
                break;
            }
            let _ = rx.await;
        }
        self.verdict()
    }
}

/// Звіт передачі (SPEC §41.1, §45.2): крок, який маршрут зараз робить, і
/// чи ціль уже відкрито на запис. Маршрут веде його сам; фасад нічого не
/// виводить із прогресу.
#[derive(Default)]
pub struct Report {
    step: AtomicU8,
    created: AtomicBool,
    /// Ціль Append до запису (`Anchor`), коли її відкрито.
    appended: std::sync::Mutex<Option<crate::Anchor>>,
    /// Квиток наступного запису, коли його дає сама ціль (розділ Markdown,
    /// SPEC section-write SW-1.4).
    stamp: std::sync::Mutex<Option<crate::Stamp>>,
}

impl Report {
    /// Маршрут починає крок `step`.
    pub fn step(&self, step: Step) {
        self.step.store(step as u8, Ordering::Relaxed);
    }

    /// Ціль відкрито на запис (створено чи обрізано): збій далі лишає її
    /// недописаною.
    pub fn created(&self) {
        self.created.store(true, Ordering::Relaxed);
    }

    /// Append відкрив ціль: розмір і тотожність до запису.
    pub fn appended(&self, anchor: crate::Anchor) {
        *self.appended.lock().unwrap_or_else(|e| e.into_inner()) = Some(anchor);
    }

    /// Ціль Append до запису, якщо її відкрито.
    pub fn anchor(&self) -> Option<crate::Anchor> {
        *self.appended.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ціль дала квиток наступного запису (SW-1.4).
    pub fn stamped(&self, stamp: crate::Stamp) {
        *self.stamp.lock().unwrap_or_else(|e| e.into_inner()) = Some(stamp);
    }

    /// Квиток наступного запису від цілі; `None` — його дає stat місця.
    pub fn stamp(&self) -> Option<crate::Stamp> {
        *self.stamp.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Чи ціль уже відкрито на запис.
    pub fn touched(&self) -> bool {
        self.created.load(Ordering::Relaxed)
    }

    /// Крок, на якому маршрут зараз.
    pub fn current(&self) -> Step {
        match self.step.load(Ordering::Relaxed) {
            1 => Step::CreateTarget,
            2 => Step::ReadSource,
            3 => Step::WriteTarget,
            _ => Step::OpenSource,
        }
    }

    /// Помилка маршруту — з кроком, на якому він був, і станом цілі.
    pub fn error(&self, error: VfsError) -> TransferError {
        let target = if self.created.load(Ordering::Relaxed) { TargetState::Incomplete } else { TargetState::Untouched };
        TransferError { step: self.current(), error, target, appended: self.anchor() }
    }
}

/// Скільки байтів файла вже передано — лише хід, без відповіді.
pub type Progress = Arc<dyn Fn(u64) + Send + Sync>;

/// Передача одного файла: хід, керування задачею і звіт. `sync` — перед
/// «нова й повна» дочекатися, що дані на диску (`fsync`): там, де після
/// запису знищується інша копія нового вмісту (Save, Move між ФС; SPEC
/// §45.2).
#[derive(Clone)]
pub struct Transfer {
    pub progress: Progress,
    pub control: Control,
    pub report: Arc<Report>,
    pub sync: bool,
}

impl Transfer {
    pub fn new(progress: Progress, control: Control) -> Self {
        Self { progress, control, report: Arc::default(), sync: false }
    }

    /// Передача без ходу й керування ззовні: свій звіт, хід у нікуди.
    pub fn quiet() -> Self {
        Self::new(Arc::new(|_| {}), Control::new())
    }

    /// Передача фази, у якій джерело готується до читання (архів із сервера
    /// — локально, OP-2.4): той самий хід і керування, але свій звіт —
    /// внутрішня копія не ціль, і її відкриття не робить ціль недописаною.
    pub fn phase(&self) -> Self {
        Self::new(self.progress.clone(), self.control.clone())
    }

    /// Та сама передача з `fsync` перед кінцем (TS-6).
    pub fn with_sync(mut self) -> Self {
        self.sync = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn звіт_каже_крок_і_стан_цілі() {
        let report = Report::default();
        report.step(Step::CreateTarget);
        let err = report.error(VfsError::PermissionDenied);
        assert_eq!((err.step, err.target), (Step::CreateTarget, TargetState::Untouched), "ціль ще не відкрито");
        report.created();
        report.step(Step::WriteTarget);
        assert!(report.error(VfsError::Cancelled).incomplete());
    }

    #[test]
    fn skip_діє_раз_і_не_переходить_на_наступний_пункт() {
        let control = Control::new();
        control.skip();
        assert_eq!(control.check_blocking(), Err(VfsError::Cancelled));
        assert!(control.take_skipped());
        assert_eq!(control.check_blocking(), Ok(()));
        control.skip();
        control.next_item();
        assert_eq!(control.check_blocking(), Ok(()), "Skip поза передачею знято");
    }

    #[test]
    fn асинхронна_пауза_чекає_повідомлення() {
        let control = Control::new();
        control.set_suspended(true);
        let waker = control.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            waker.set_suspended(false);
        });
        assert_eq!(futures::executor::block_on(control.check()), Ok(()));
        thread.join().unwrap();
    }

    /// R-101: Skip під час паузи знімає її й пропускає одразу, не чекаючи
    /// Continue.
    #[test]
    fn skip_знімає_паузу() {
        let control = Control::new();
        control.set_suspended(true);
        let waker = control.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            waker.skip();
        });
        assert_eq!(futures::executor::block_on(control.check()), Err(VfsError::Cancelled));
        assert!(control.take_skipped() && !control.is_suspended());
        thread.join().unwrap();
    }
}
