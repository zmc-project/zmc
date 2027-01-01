//! Слово під курсором, підсвічене всюди на екрані, поки людина тримає Alt
//! (doc/SPEC-zmc.md I-19.17, DR-557). Збіг — за текстом, а не за символом:
//! діє в будь-якому файлі, без індексу.

use std::time::Duration;

use gpui::{Modifiers, Task};
use mc_textfile::usertext::UserText as _;

use super::*;
use crate::input::InputLayer;

/// Скільки тримати Alt: швидша за це комбінація з Alt екраном не блимає.
const HOLD: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(crate) struct SameWord {
    pending: Option<Task<()>>,
    /// Екран і слово, поки підсвічено.
    shown: Option<(u64, String)>,
}

/// Слово навколо байта `at`.
pub(crate) fn word_at(text: &str, at: usize) -> String {
    text.part(text.word_around(text.clip(at), mc_editor::is_word_char)).to_string()
}

impl McShell {
    pub(crate) fn same_word_modifiers(&mut self, modifiers: &Modifiers, window: &mut Window, cx: &mut Context<Self>) {
        if *modifiers != Modifiers::alt() || self.input_layer().top() != InputLayer::Editor {
            return self.same_word_hide(cx);
        }
        if self.same_word.shown.is_some() || self.same_word.pending.is_some() {
            return;
        }
        let screen = self.active_screen();
        self.same_word.pending = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD).await;
            this.update(cx, |this, cx| {
                this.same_word.pending = None;
                let Some(editor) = this.active_editor().filter(|_| this.active_screen() == screen) else { return };
                let caret = editor.caret_pos(cx);
                let line = editor.line_text(caret.row, cx);
                let word = word_at(&line, line.char_indices().nth(caret.column.get()).map_or(line.len(), |(at, _)| at));
                if !word.is_empty() {
                    this.same_word.shown = Some((screen, word));
                    this.same_word_sync(cx);
                }
            })
            .ok();
        }));
    }

    /// Екран прокрутили чи текст змінився — видиме підсвічується наново.
    pub(crate) fn same_word_sync(&mut self, cx: &mut Context<Self>) {
        let Some((screen, word)) = self.same_word.shown.clone() else { return };
        let style = self.theme.editor_same_word;
        if let Some(editor) = self.file_by_id(screen).and_then(|file| file.editor()) {
            editor.show_same_words(Some(&word), style, cx);
        }
    }

    /// Alt відпущено, інша клавіша, миша, вікно без фокуса.
    pub(crate) fn same_word_hide(&mut self, cx: &mut Context<Self>) {
        self.same_word.pending = None;
        let Some((screen, _)) = self.same_word.shown.take() else { return };
        let style = self.theme.editor_same_word;
        if let Some(editor) = self.file_by_id(screen).and_then(|file| file.editor()) {
            editor.show_same_words(None, style, cx);
        }
        cx.notify();
    }
}
