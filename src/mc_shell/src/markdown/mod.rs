//! Markdown у переглядачі (SPEC MR): відрендерений документ у вигляді
//! відповідей Claude Web (DR-054). Файл — пронумеровані рядки; Opsbox дає його
//! частини навколо потрібного місця, `mc_markdown::Document` тримає їх
//! розібраними, `Layout` викладає блоки від того, що згори екрана, а
//! `MarkdownView` — екран: клавіші, миша, малювання. Вигляд — тема
//! (`doc/MarkdownRender.md`). Сирий текст — Sht-F3, редактор — F4.

mod flow;
mod laid;
mod layout;
mod link;
mod look;
mod search;
mod select;
mod view;

pub(crate) use search::across_lines;
pub(crate) use view::{AROUND, MarkdownScroll, MarkdownView, is_markdown};
