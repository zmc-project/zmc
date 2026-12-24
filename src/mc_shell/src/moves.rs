//! Журнал ходів Pult (P-4.4a): що людина робила у вікні — дія за клавішею
//! з шаром, де її натиснуто, пункт меню, команда `zmc-cmd`, діалог і
//! повідомлення, — рядками в журнал Pult, щоб розбір вади починався з того,
//! що сталося, а не з переказу. Набраний текст сюди не йде: клавіша без дії
//! (літера в Prompt, полі, редакторі чи програмі термінала) не пишеться, як і
//! значення полів діалогів — там бувають паролі.

use std::cell::RefCell;

use gpui::Keystroke;

/// Ціль записів: свій крейт для журналу (`zmc*`), рівень `info`.
const TARGET: &str = "zmc::moves";

thread_local! {
    /// Ходи всіх вікон процесу — в одному порядку, як вони йшли: інтерфейс
    /// живе в одному потоці.
    static MOVES: RefCell<Moves> = RefCell::default();
}

/// Клавіша прийшла, дії ще нема (перехоплювач GPUI): `place` — шар, що
/// візьме клавішу. Події, що стануться, поки клавіша обробляється (діалог
/// відкрився, повідомлення), стають у чергу за рядком клавіші.
pub(crate) fn key_begin(place: String) {
    MOVES.with_borrow_mut(|moves| {
        moves.release();
        moves.key = Some(place);
    });
}

/// Клавіша оброблена (спостерігач GPUI): з дією — рядок клавіші, за ним
/// події черги; без дії — лише черга, бо це набраний текст.
pub(crate) fn key_end(keystroke: &Keystroke, action: Option<&str>) {
    MOVES.with_borrow_mut(|moves| {
        let place = moves.key.take();
        if let (Some(place), Some(action)) = (place, action) {
            moves.note(format!("{place}: {} → {action}", keystroke.unparse()));
        }
        moves.release();
    });
}

/// Дія не з клавіші: `source` — звідки (меню, `zmc-cmd`).
pub(crate) fn command(source: &str, name: &str) {
    note(format!("{source}: {name}"));
}

/// Подія вікна, яку людина бачить (діалог, повідомлення).
pub(crate) fn event(text: String) {
    note(text);
}

fn note(line: String) {
    MOVES.with_borrow_mut(|moves| {
        if moves.key.is_some() {
            moves.held.push(line);
        } else {
            moves.note(line);
        }
    });
}

/// Повтор того самого ходу (стрілка з автоповтором, PgDn) не множить рядків:
/// перший пишеться одразу, решта — числом, коли прийде інший хід.
#[derive(Default)]
struct Moves {
    last: Option<String>,
    repeats: usize,
    /// Шар клавіші, що обробляється, і події, які стались за цей час.
    key: Option<String>,
    held: Vec<String>,
}

impl Moves {
    /// Черга — у журнал; клавіша, обробки якої спостерігач так і не побачив
    /// (зупинене поширення), рядка не дає.
    fn release(&mut self) {
        self.key = None;
        for line in std::mem::take(&mut self.held) {
            self.note(line);
        }
    }

    fn note(&mut self, line: String) {
        if self.last.as_deref() == Some(line.as_str()) {
            self.repeats += 1;
            return;
        }
        self.flush();
        log::info!(target: TARGET, "{line}");
        self.last = Some(line);
    }

    fn flush(&mut self) {
        if self.repeats > 0 {
            log::info!(target: TARGET, "  … {} more", self.repeats);
            self.repeats = 0;
        }
    }
}
