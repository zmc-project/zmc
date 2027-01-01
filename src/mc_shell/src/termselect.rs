//! Виділення термінала (SPEC SH-10.7): одне для Run і Shell, на весь екран і в
//! strip. Стоїть на документі, а не на клітинках: новий вивід і прокрутка його
//! не зсувають. Текст запам'ятовується, щойно відпустили мишу: програма, що
//! стерла екран разом з історією й намалювала все наново (Claude Code), дає
//! рядкам нові номери, і за старими копіювати вже нічого (DR-562).

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::Shared;
use mc_termview::canvas::{DocPoint, Selection};

use super::*;
use crate::runs::ShellScreen;
use crate::runscroll::Scroller;
use crate::selection::word_in;

/// Текст виділеного; рядки, яких нема на екрані, ще можуть іти з Opsbox.
type Text = Shared<gpui::Task<Arc<str>>>;

pub(crate) struct TermSelection {
    /// Де намальовано; `None` — Run скінчився, і номери рядків стали іншими, а
    /// текст лишився.
    span: Option<Selection>,
    /// Слово чи рядок, узяті кліком: рух миші їх не тягне, і виділене — навіть
    /// один знак.
    whole: bool,
    text: Option<Text>,
}

impl TermSelection {
    fn dragged(at: DocPoint) -> Self {
        Self { span: Some((at, at)), whole: false, text: None }
    }

    fn whole(span: Selection) -> Self {
        Self { span: Some(span), whole: true, text: None }
    }

    pub(crate) fn span(&self) -> Option<Selection> {
        self.span
    }

    /// Є що копіювати; натиснуте й ще не протягнуте — нема.
    fn is_some(&self) -> bool {
        self.text.is_some() || self.whole || self.span.is_some_and(|(a, b)| a != b)
    }

    /// Чи тягне його миша.
    pub(crate) fn is_begun(&self) -> bool {
        !self.whole && self.span.is_some_and(|(a, b)| a == b)
    }

    fn stretch(&mut self, to: DocPoint) {
        if !self.whole
            && let Some((_, end)) = self.span.as_mut()
        {
            *end = to;
        }
    }

    /// Run скінчився: його рядки тепер — рядки файла виводу, з іншими номерами
    /// (DR-431). Малювати за старими не можна, а запам'ятований текст той самий.
    pub(crate) fn renumbered(self) -> Option<Self> {
        self.text.is_some().then_some(Self { span: None, ..self })
    }
}

/// Слово чи рядок під точкою: `offset` — номер першого знака `text` у
/// логічному рядку (його початок буває над екраном).
fn clicked(at: DocPoint, offset: usize, text: &str, clicks: usize) -> Option<Selection> {
    let point = |ch| DocPoint { line: at.line, ch };
    if clicks >= 3 {
        // До кінця рядка, хоч би де він був: показане — лише його шматок.
        return (!text.trim().is_empty()).then_some((point(0), point(usize::MAX)));
    }
    let chars: Vec<char> = text.chars().collect();
    let (first, last) = word_in(&chars, at.ch.checked_sub(offset)?)?;
    Some((point(offset + first), point(offset + last)))
}

/// Текст виділеного з рядків документа `known`; рядків до `first` уже нема.
/// Логічний рядок — без `\n` усередині, пробіли в кінці — геть.
fn piece(known: &HashMap<usize, String>, (start, end): Selection, first: usize) -> String {
    let mut out = Vec::new();
    for line in start.line.max(first)..=end.line {
        let chars: Vec<char> = known.get(&line).map(|text| text.chars().collect()).unwrap_or_default();
        let from = if line == start.line { start.ch.min(chars.len()) } else { 0 };
        let to = if line == end.line { end.ch.saturating_add(1).min(chars.len()) } else { chars.len() };
        let piece: String = chars[from..to.max(from)].iter().collect();
        out.push(piece.trim_end().to_string());
    }
    out.join("\n")
}

fn scroller(screen: ShellScreen) -> Option<Scroller> {
    match screen {
        ShellScreen::Run(id) => Some(Scroller::Run(id)),
        ShellScreen::Shell(id) => Some(Scroller::Shell(id)),
        ShellScreen::Runs => None,
    }
}

impl McShell {
    fn term_selection(&self, who: Scroller) -> Option<&TermSelection> {
        match who {
            Scroller::Run(id) => self.session.shell.runs.get(id)?.taken(),
            Scroller::Shell(id) => self.session.shell.shells.get(id)?.taken(),
        }
    }

    fn term_selection_slot(&mut self, who: Scroller) -> Option<&mut Option<TermSelection>> {
        match who {
            Scroller::Run(id) => self.session.shell.runs.get_mut(id).map(crate::runs::RunView::taken_mut),
            Scroller::Shell(id) => self.session.shell.shells.get_mut(id).map(crate::shells::ShellView::taken_mut),
        }
    }

    /// Термінал із власним виділенням (протягування без Sht чи подвійний клік),
    /// яке бере явна команда копіювання (B-189): Run чи Shell на весь екран або
    /// той, що в strip.
    pub(crate) fn selected_terminal(&self) -> Option<ShellScreen> {
        use crate::shelllayer::StripState;
        let screen = self.session.shell.input_terminal().or(match self.session.shell.strip_state() {
            StripState::Command(screen) | StripState::Pause(screen) => Some(screen),
            StripState::Rest => None,
        })?;
        self.term_selection(scroller(screen)?).is_some_and(TermSelection::is_some).then_some(screen)
    }

    pub(crate) fn unselect_terminal(&mut self) {
        if let Some(slot) = self.selected_terminal().and_then(scroller).and_then(|who| self.term_selection_slot(who)) {
            *slot = None;
        }
    }

    /// Ліва кнопка на екрані термінала: `clicks` — натиснули й котрий це клік
    /// поспіль, `None` — відпустили. Протягнуте лишається виділеним для явної
    /// команди копіювання: у PRIMARY — лише Sht-протягування, виділенням вікна
    /// (B-189).
    pub(crate) fn terminal_select(&mut self, who: Scroller, position: gpui::Point<gpui::Pixels>, clicks: Option<usize>, cx: &mut Context<Self>) {
        let begun = clicks.map(|clicks| {
            let at = self.terminal_point(who, position)?;
            let whole = (clicks >= 2).then(|| self.terminal_line(who, at.line)).flatten().and_then(|(offset, text)| clicked(at, offset, &text, clicks));
            Some(whole.map_or(TermSelection::dragged(at), TermSelection::whole))
        });
        let Some(slot) = self.term_selection_slot(who) else { return };
        match begun {
            Some(begun) => *slot = begun,
            None => *slot = slot.take().filter(TermSelection::is_some),
        }
        cx.notify();
    }

    /// Протягування: виділення до точки під мишею.
    pub(crate) fn terminal_select_to(&mut self, who: Scroller, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(point) = self.terminal_point(who, position) else { return };
        if let Some(selection) = self.term_selection_slot(who).and_then(Option::as_mut) {
            selection.stretch(point);
            cx.notify();
        }
    }

    pub(crate) fn terminal_select_begun(&self, who: Scroller) -> bool {
        self.term_selection(who).is_some_and(TermSelection::is_begun)
    }

    /// Логічний рядок під мишею: з буфера прокрутки — цілий, з полотна — шматок,
    /// що на екрані, з номером його першого знака.
    fn terminal_line(&self, who: Scroller, line: usize) -> Option<(usize, String)> {
        let (canvas, scroll) = self.terminal_shown(who)?;
        match scroll.filter(|scroll| scroll.ready) {
            Some(scroll) => Some((0, mc_text::sgr::strip(scroll.lines.get(line.checked_sub(scroll.start)?)?))),
            None => canvas.line_piece(line),
        }
    }

    /// Ліву кнопку відпущено — де завгодно, хоч і поза терміналом: виділене
    /// запам'ятовується зараз, бо за мить програма перемалює екран (DR-562).
    pub(crate) fn remember_terminal_selection(&mut self, cx: &mut Context<Self>) {
        let Some(who) = self.selected_terminal().and_then(scroller) else { return };
        if self.term_selection(who).is_none_or(|selection| selection.text.is_some()) {
            return;
        }
        let text = self.read_terminal_selection(who, cx);
        if let Some(selection) = self.term_selection_slot(who).and_then(Option::as_mut) {
            selection.text = text;
        }
    }

    /// Текст виділеного з документа — рядки полотна й буфера прокрутки, решта
    /// — з Opsbox.
    fn read_terminal_selection(&self, who: Scroller, cx: &mut Context<Self>) -> Option<Text> {
        let (a, b) = self.term_selection(who)?.span?;
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let (canvas, scroll) = self.terminal_shown(who)?;
        // Полотно, буфер і рядки Opsbox — в одних номерах документа: знімок
        // скінченого Run Opsbox переводить у рядки файла виводу (DR-431).
        let mut known = canvas.line_texts();
        if let Some(scroll) = scroll {
            for (index, line) in scroll.lines.iter().enumerate() {
                known.entry(scroll.start + index).or_insert_with(|| mc_text::sgr::strip(line));
            }
        }
        if (start.line..=end.line).all(|line| known.contains_key(&line)) {
            return Some(gpui::Task::ready(piece(&known, (start, end), 0).into()).shared());
        }
        let asked = self.scroll_fetch(who)?(start.line as u64, (end.line - start.line + 1) as u32);
        Some(
            cx.spawn(async move |_, _| {
                let found = asked.await.unwrap_or_else(|err| {
                    log::warn!("рядки термінала для копіювання: {err}");
                    Default::default()
                });
                for (index, line) in found.lines.iter().enumerate() {
                    known.entry(found.at as usize + index).or_insert_with(|| mc_text::sgr::strip(line));
                }
                // Рядки, що випали з емулятора, не копіюються (TM-3.6).
                piece(&known, (start, end), found.first as usize).into()
            })
            .shared(),
        )
    }

    /// Виділення термінала — у буфер обміну (SH-10.7).
    pub(crate) fn copy_terminal_selection(&mut self, screen: ShellScreen, cx: &mut Context<Self>) {
        let Some(who) = scroller(screen) else { return };
        // Кнопку ще тримають — текст того, що виділено зараз.
        let Some(text) = self.term_selection(who).and_then(|selection| selection.text.clone()).or_else(|| self.read_terminal_selection(who, cx)) else { return };
        cx.spawn(async move |_, cx| {
            let text = text.await;
            if !text.is_empty() {
                cx.update(|cx| mc_clipboard::write_text(text.to_string(), cx));
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: usize, ch: usize) -> DocPoint {
        DocPoint { line, ch }
    }

    #[test]
    fn слово_й_рядок_під_кліком() {
        let text = "cp ./шлях/a-b.txt: ok";
        assert_eq!(clicked(at(5, 6), 0, text, 2), Some((at(5, 3), at(5, 17))));
        assert_eq!(clicked(at(5, 2), 0, text, 2), None, "пробіл — не слово");
        assert_eq!(clicked(at(5, 90), 0, text, 2), None, "за кінцем рядка");
        // Початок логічного рядка — над екраном: знаки рахуються від нього.
        assert_eq!(clicked(at(5, 42), 40, "ab cd", 2), None);
        assert_eq!(clicked(at(5, 43), 40, "ab cd", 2), Some((at(5, 43), at(5, 44))));
        assert_eq!(clicked(at(5, 6), 0, text, 3), Some((at(5, 0), at(5, usize::MAX))));
        assert_eq!(clicked(at(5, 0), 0, "   ", 3), None);
    }

    #[test]
    fn текст_з_рядків_документа() {
        let known = HashMap::from([(3, "one two  ".to_string()), (4, "three".to_string())]);
        assert_eq!(piece(&known, (at(3, 4), at(4, 1)), 0), "two\nth");
        assert_eq!(piece(&known, (at(3, 0), at(3, usize::MAX)), 0), "one two");
        assert_eq!(piece(&known, (at(1, 0), at(3, 2)), 3), "one", "рядків, що випали, нема");
    }

    #[test]
    fn виділене_кліком_не_тягнеться_і_буває_одним_знаком() {
        let mut word = TermSelection::whole((at(1, 2), at(1, 2)));
        assert!(word.is_some() && !word.is_begun());
        word.stretch(at(9, 9));
        assert_eq!(word.span(), Some((at(1, 2), at(1, 2))));
        let mut drag = TermSelection::dragged(at(1, 2));
        assert!(!drag.is_some() && drag.is_begun());
        drag.stretch(at(1, 5));
        assert!(drag.is_some());
        assert!(drag.renumbered().is_none(), "без запам'ятованого тексту за старими номерами копіювати нічого");
    }

    /// DR-562: Run скінчився, номери рядків інші, а скопіювати виділене можна.
    #[test]
    fn запамятований_текст_переживає_нові_номери() {
        let mut drag = TermSelection::dragged(at(1, 2));
        drag.stretch(at(1, 5));
        drag.text = Some(gpui::Task::ready(Arc::from("text")).shared());
        let kept = drag.renumbered().expect("текст лишився");
        assert!(kept.is_some() && kept.span().is_none());
        assert_eq!(kept.text.and_then(|text| text.now_or_never()).as_deref(), Some("text"));
    }
}
