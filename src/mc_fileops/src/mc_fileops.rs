//! Файлові операції (§12 специфікації).
//!
//! Задача нічого не знає про UI (I-12.3): вона шле повідомлення про прогрес і
//! читає рішення з іншого каналу. Показ діалогів — справа каркаса.

use std::path::PathBuf;

use futures::channel::mpsc::UnboundedSender;

mod asker;
mod compare;
mod contract;
mod delete;
mod engine;
mod mask;
mod pace;
mod target;
mod trash;
pub use asker::Tally;
pub use compare::{Compared, compare};
pub use contract::{Answer, FileInfo, Masks, Mode, Options, Overwrite, QUERY_NO_ANSWER, QueryKind, Recursive, Request};
pub use delete::delete;
pub use trash::trash;
pub use engine::copy;
use pace::Paced;
pub use mask::{capture, escape as escape_mask, is_wildcarded, rename as rename_by_mask, rename_by_regex, rename_with, substitute, unescape as unescape_mask, valid_source};

/// Рішення користувача щодо помилки (F-3.15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnError {
    Retry,
    Skip,
    IgnoreAll,
    Abort,
}

/// Повідомлення задачі до UI.
#[derive(Debug, Clone)]
pub enum Progress {
    /// Підрахунок завершено: скільки всього записів і скільки байтів.
    Total(usize),
    /// Скільки всього байтів у плані. Приходить раз, після `Total`.
    TotalBytes(u64),
    /// Почався новий файл: звідки, куди і скільки в ньому байтів.
    Started {
        source: PathBuf,
        target: PathBuf,
        bytes: u64,
    },
    /// Хід копіювання поточного файлу і всієї операції в байтах.
    Bytes { file: u64, overall: u64 },
    /// Опрацьовано черговий запис.
    Item { path: PathBuf, done: usize },
    /// Помилка на конкретному записі. У цьому кроці задача пропускає і йде далі.
    Failed { path: PathBuf, error: String },
    /// Кінець: скільки помилок було, чи операцію перервано (Abort у
    /// питанні чи Kill) і чи якийсь запис свідомо пропущено (TA-5.3).
    /// «Перервано» вирішує рушій, а не вікно: так його бачать і підсумок
    /// Opsbox, і вікно, і `zmc-cmd`, хоч би яке питання людина перервала.
    /// Пропуск помилкою не є — лише лишає позначки (SO-5.3).
    Finished { errors: usize, aborted: bool, skipped: bool },
}

/// Керування задачею ззовні (I-12.15): перервати, пропустити поточний файл,
/// призупинити — `mc_vfs::Control` (SPEC §41.2): маршрут
/// передачі перевіряє його між шматками у своєму потоці.
pub use mc_vfs::Control as Cancel;

/// Питає користувача про помилку і чекає на відповідь (I-12.3). Abort
/// перериває операцію тут, у рушії: вікно лише відповідає.
pub(crate) async fn ask_error(requests: &UnboundedSender<Request>, cancel: &Cancel, text: String) -> OnError {
    let (tx, rx) = futures::channel::oneshot::channel();
    let answer = if requests.unbounded_send(Request::Error { text, reply: tx }).is_err() {
        OnError::Abort
    } else {
        rx.await.unwrap_or(OnError::Abort)
    };
    if answer == OnError::Abort {
        cancel.cancel();
    }
    answer
}

pub use mc_vfs::unix_error_string;

#[cfg(test)]
mod tests;
