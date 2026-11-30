//! Термінал без графіки (bigjob terminal, TM-1.1): псевдотермінал і процес у
//! ньому (`pty`), емулятор за трейтом (`emulator`, реалізація — `alacritty`),
//! Terminal, що їх з'єднує (`terminal`), логічні рядки з SGR (`lines`) і
//! ознаки вводу з `/proc` (`procs`); спільні перевірки реалізацій
//! (`conformance`).

mod alacritty;
pub mod conformance;
pub mod emulator;
pub mod lines;
pub mod procs;
mod pty;
pub mod terminal;

pub use emulator::{Cell, Color, Cursor, CursorShape, DocPoint, Emulator, Event, Features, Gone, LineNo, Mark, MarkKind, Palette, Rgb, Row, Screen, Style, View, Width, emulator, emulators};
pub use pty::Command;
pub use terminal::{Control, FeedFilter, Options, ScreenListener, Step, Terminal, Waiting};
