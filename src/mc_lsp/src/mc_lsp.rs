//! Клієнт lscode (bigjob lscode): запуск процесу на хості табору крейтом
//! `lsp` Zed своїм процесом чи через `ssh`, `initialize` зі станом індексу,
//! хід індексації. Без `Project` і `LspStore` Zed.

pub mod client;
pub mod launch;

pub use lsp;
pub use serde_json;
