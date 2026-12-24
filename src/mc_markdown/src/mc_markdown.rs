//! Документ Markdown без графіки (SPEC §63): де в ньому частини (`Outline`,
//! рахує Opsbox), з чого складається частина (`Block`) і отриманий вікном
//! документ (`Document`). Мова між ними — рядок файла.

pub mod block;
pub mod document;
pub mod outline;
pub mod text;

pub use block::{Align, Block, Kind, Marker, Spot, Table, Wrap};
pub use document::{BlockAt, Document, Hit, Near, Part, Side};
pub use outline::{Answer, At, Outline, Parts, Scan};
pub use text::{Link, Mark, Style, Target, Text};

use pulldown_cmark::Options;
use std::ops::Range;

/// Шматок тексту `range`; межі не на межі знака чи поза текстом — порожньо.
pub fn piece(text: &str, range: Range<usize>) -> &str {
    text.get(range).unwrap_or_default()
}

/// Опції розбору (MR-3.3). Front matter `+++` можливий лише на початку файла,
/// тож його дозволено лише першій частині: частина, що починається з `+++`
/// посеред документа, — не front matter.
fn options(first: bool) -> Options {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_SMART_PUNCTUATION
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_OLD_FOOTNOTES
        | Options::ENABLE_GFM
        | Options::ENABLE_SUPERSCRIPT
        | Options::ENABLE_SUBSCRIPT;
    if first { options | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS } else { options }
}
