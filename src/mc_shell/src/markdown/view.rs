//! Екран відрендереного Markdown (MR-3.1, MR-7): де людина читає, що
//! виділено й знайдено, дії клавіш і миші. Дії стають у чергу: та, якій
//! бракує частин документа, просить їх і чекає, а екран тим часом показує те,
//! що показував.

use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase, Entity, Hsla, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, ScrollWheelEvent, Size, Styled, Task, WeakEntity, Window, div, point, px, size,
};
use mc_markdown::{Answer, At, BlockAt, Document, Hit, Kind, Near, Parts, Side, Spot, Target};
use mc_scroll::{Carry, Glide, Pace};
use mc_textfile::column::{CharCol, TextPos};
use mc_vfs::{VfsError, VfsPath, VfsResult};

use super::laid::{CodeColors, Laid};
use super::layout::{Key, Layout, Page, Shown, Stop, Top};
use super::look::{Look, column_width};
use super::select::{Selection, Unit, word};
use crate::McShell;
use crate::open::WinText;
use crate::scrolling::paces;
use crate::selection::{PRIMARY_FADE, SelectionKind};

/// Скільки байтів документа просити в кожен бік від місця (MR-5.1) і скільки
/// їх лишається до краю отриманого, коли пора просити ще.
pub(crate) const AROUND: u32 = 64 << 10;
const SPARE: u64 = 32 << 10;
/// Скільки перший кадр чекає кольорів коду (MR-5.6).
const COLORS_WAIT: Duration = Duration::from_millis(100);
/// Скільки просити за раз, коли бракує виділеного для копіювання.
const COPY_AT_ONCE: u32 = 1 << 20;
/// На скільки миша відходить від натиснутого, щоб клік став протягуванням.
const DRAG_START: f64 = 3.;
/// Такт прокрутки, коли протягування вийшло за край екрана.
const DRAG_TICK: Duration = Duration::from_millis(30);

/// Файл, який показується відрендереним.
pub(crate) fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mkd" | "mdown"))
}

/// Прокрутка переглядача клавішами.
#[derive(Clone, Copy)]
pub(crate) enum MarkdownScroll {
    Lines(isize),
    Pages(f32),
    Top,
    Bottom,
}

/// Де людина читає (MR-3.2): міняє його лише її дія.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    At(TextPos),
    End,
}

/// Дія, що веде екран (MR-6.5).
#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// Викласти екран від місця читання.
    Show,
    /// Та сама сторінка іншої висоти: місце читання — те саме.
    Resize,
    /// Гортання: екран стає на рядок (GL-5.1). `flow` — дрібний зсув, що
    /// складається з наступними: утримана клавіша, протягування за край.
    By { by: Pixels, pace: Pace, flow: bool },
    /// Пальці на тачпаді зсунули показане (GL-3.4).
    Follow { by: Pixels, pace: Pace },
    Line(u32),
    /// Рядок, у якому лежить байт.
    Offset(u64),
    End,
    /// Знайдене; `sure` — його зміщення з того самого тексту, що й документ.
    Found { range: Range<u64>, sure: bool },
    Heading(String),
    Footnote(String),
    /// Копіювати виділене; екрана не чіпає.
    Copy(SelectionKind),
    /// Перечитати документ (B-225): `sure` — відповідь уже прийшла. Текст той
    /// самий — екран не ворухнеться; інший — стає на той самий рядок.
    Reread { sure: bool },
}

impl Step {
    /// Веде на назване місце, а не від того, що на екрані.
    fn is_absolute(&self) -> bool {
        !matches!(self, Step::Show | Step::Resize | Step::By { .. } | Step::Follow { .. } | Step::Copy(_))
    }
}

struct Found {
    range: Range<u64>,
    marks: Vec<(BlockAt, Hit)>,
}

/// Натиснута ліва кнопка.
struct Drag {
    from: Point<Pixels>,
    at: Point<Pixels>,
    /// Миша відійшла від натиснутого: це вже не клік.
    moved: bool,
    /// Посилання під натисканням: клік без протягування йде за ним.
    link: Option<Target>,
    /// Прокрутка, поки протягують за краєм.
    scroll: Option<Task<()>>,
}

pub(crate) struct MarkdownView {
    shell: WeakEntity<McShell>,
    /// Файл документа: від нього — відносні посилання.
    path: VfsPath,
    /// Звідки береться текст: файл переглядача в Opsbox.
    text: WinText,
    document: Document,
    layout: Layout,
    place: Place,
    /// Розмір тіла екрана.
    size: Size<Pixels>,
    /// Екран на місці, куди людина прийшла: від нього — рядок стану, пошук, F4 і
    /// наступний крок.
    home: Page,
    /// Що намальовано: те саме, поки аркуш не їде (GL-1.1). Миша — по ньому.
    page: Page,
    /// Версія тексту, з якого викладено екран: інша — показане застаріло і
    /// чекає частин.
    page_version: u64,
    /// Місце файла згори екрана.
    top: TextPos,
    steps: VecDeque<Step>,
    glide: Glide,
    /// Кадр для руху замовлено.
    framed: bool,
    /// Частки клацання колеса.
    clicks: Carry,
    /// Дрібні зсуви, з яких ще не склався рядок.
    owed: Pixels,
    /// Запит, на який чекає перша дія черги, і чи на нього вже відповіли.
    asked: Option<Task<()>>,
    answered: Option<At>,
    /// Запит наперед; збій його не повторюється, поки людина нічого не
    /// зробила.
    ahead: Option<Task<()>>,
    ahead_failed: bool,
    /// Частини, чий код уже фарбується.
    colored: HashSet<u64>,
    coloring: Vec<Task<()>>,
    ready: Option<futures::channel::oneshot::Sender<()>>,
    found: Option<Found>,
    selection: Option<Selection>,
    /// PriSel гасне сам (DR-454).
    fade: Option<Task<()>>,
    drag: Option<Drag>,
    cursor: Option<CursorStyle>,
}

/// Блок кадру: де він, зсув убік і заливки.
struct Painted {
    y: Pixels,
    sideways: Pixels,
    laid: Rc<Laid>,
    fills: Vec<(Bounds<Pixels>, Hsla)>,
}

/// Кадр: що малювати.
pub(crate) struct Frame {
    look: Rc<Look>,
    origin: Point<Pixels>,
    blocks: Vec<Painted>,
    cursor: Option<CursorStyle>,
}

impl MarkdownView {
    /// Документ із перших частин: згори — рядок місця, навколо якого їх
    /// просили.
    #[allow(clippy::too_many_arguments)]
    pub fn new(shell: WeakEntity<McShell>, path: VfsPath, text: WinText, parts: Parts, look: Rc<Look>, body: Size<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let place = Place::At(line_start(parts.line));
        let mut view = Self {
            shell,
            path,
            text,
            document: Document::default(),
            layout: Layout::new(look, px(0.)),
            place,
            size: body,
            home: Page::default(),
            page: Page::default(),
            page_version: 0,
            top: TextPos::default(),
            steps: VecDeque::new(),
            glide: Glide::default(),
            framed: false,
            clicks: Carry::default(),
            owed: px(0.),
            asked: None,
            answered: None,
            ahead: None,
            ahead_failed: false,
            colored: HashSet::new(),
            coloring: Vec::new(),
            ready: None,
            found: None,
            selection: None,
            fade: None,
            drag: None,
            cursor: None,
        };
        view.document.take(parts);
        let look = view.layout.look.clone();
        view.layout.dress(look, view.text_width());
        view.step(Step::Show, window, cx);
        view.paint_code(cx);
        view
    }

    /// Чекає, поки коду, який видно, дадуть кольори, але недовго (MR-5.6).
    pub fn ready(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let (sender, receiver) = futures::channel::oneshot::channel();
        if self.waits_colors() {
            self.ready = Some(sender);
        }
        let timer = cx.background_executor().timer(COLORS_WAIT);
        async move {
            futures::future::select(receiver, Box::pin(timer)).await;
        }
    }

    fn waits_colors(&self) -> bool {
        self.page.blocks.iter().any(|shown| !self.layout.is_colored(&shown.key) && self.document.block(shown.at).is_some_and(|block| code_language(&block.kind).is_some()))
    }

    /// Той самий документ з іншого файла переглядача (F3 з редактора, MR-7.3):
    /// текст той самий — екран такий, як був, а `line` згори, якщо в редакторі
    /// гортали.
    pub fn rejoin(&mut self, path: VfsPath, text: WinText, parts: Parts, window: &mut Window, cx: &mut Context<Self>) {
        // Файл могли записати під іншим іменем: відносні посилання — від нього.
        (self.path, self.text) = (path, text);
        self.steps.clear();
        (self.asked, self.ahead, self.answered) = (None, None, None);
        let line = parts.line;
        self.taken(parts);
        if line != u64::from(self.top.row) || self.page_version != self.document.version() {
            self.step(Step::Line(clamp(line)), window, cx);
        }
        self.paint_code(cx);
        cx.notify();
    }

    pub fn version(&self) -> u64 {
        self.document.version()
    }

    pub fn text(&self) -> &WinText {
        &self.text
    }

    // --- Дії -----------------------------------------------------------------

    pub fn scroll(&mut self, how: MarkdownScroll, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.layout.look.m.text_line;
        match how {
            MarkdownScroll::Lines(lines) => self.by(line * lines as f32, paces(cx).line, false, window, cx),
            MarkdownScroll::Pages(pages) => {
                let (paces, page) = (paces(cx), (self.size.height - line * 2.).max(line) * pages.abs());
                // Утримана сторінка тече (GL-3.2).
                let (by, flows) = match crate::keysflow::step() {
                    crate::keysflow::Step::Whole => (page, false),
                    crate::keysflow::Step::Part(time) => (px(paces.flowed(self.size.height.into(), page.into(), time) as f32), true),
                };
                self.by(by * pages.signum(), paces.page, flows, window, cx);
            }
            MarkdownScroll::Top => self.step(Step::Line(0), window, cx),
            MarkdownScroll::Bottom => self.step(Step::End, window, cx),
        }
    }

    /// Гортання на `by`; поки попереднє чекає частин документа, вони
    /// складаються.
    fn by(&mut self, by: Pixels, pace: Pace, flow: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Step::By { by: waiting, pace: same, flow: also }) = self.steps.back_mut()
            && (*same, *also) == (pace, flow)
        {
            *waiting += by;
            return;
        }
        self.step(Step::By { by, pace, flow }, window, cx);
    }

    /// «Goto» (I-18.5): рядок, відсоток чи зміщення; дві останні — з початку
    /// рядка, як `mcview_bol` MC.
    pub fn goto(&mut self, goto: crate::goto::Goto, window: &mut Window, cx: &mut Context<Self>) {
        use crate::goto::Goto;
        let size = self.document.size();
        let step = match goto {
            Goto::Line(line) => Step::Line(clamp(line.saturating_sub(1))),
            Goto::Percent(percent) => Step::Offset((u128::from(size) * u128::from(percent.min(100)) / 100) as u64),
            Goto::Offset(offset) => Step::Offset(offset.min(size)),
            Goto::FromEnd(_) => return,
        };
        self.step(step, window, cx);
    }

    /// Заголовок зі slug, як рахує GitHub (CS-11.1).
    pub fn go_to_heading(&mut self, slug: String, window: &mut Window, cx: &mut Context<Self>) {
        self.step(Step::Heading(slug), window, cx);
    }

    /// Збіг пошуку — згори, з рядком над ним, і позначений.
    /// Refresh (Ctl-l): текст — з файла чи буфера, яким він є зараз.
    pub fn reread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step(Step::Reread { sure: false }, window, cx);
    }

    pub fn show_found(&mut self, range: Range<u64>, window: &mut Window, cx: &mut Context<Self>) {
        self.step(Step::Found { range, sure: false }, window, cx);
    }

    /// Текст, з якого прийшла відповідь (`WinText::live`), — тепер текст
    /// документа.
    pub fn renew(&mut self, text: WinText) {
        self.text = text;
    }

    /// Рядок файла (з нуля), що згори.
    pub fn top_line(&self) -> u32 {
        self.top.row
    }

    /// Зміщення початку рядка, що згори.
    pub fn top_offset(&self) -> u64 {
        self.document.offset_of(line_start(self.top.row.into())).unwrap_or(0)
    }

    /// Звідки шукати далі (`search_start` MC): від знайденого, а коли його
    /// прокрутили з екрана, — від верху екрана (FS-4.3).
    pub fn search_start(&self, window: &Window) -> u64 {
        let on_screen = |found: &&Found| {
            found.marks.first().is_some_and(|(at, hit)| {
                self.home.find(*at).is_some_and(|shown| {
                    let marks = self.layout.mark(&shown.laid, hit, window);
                    marks.first().is_some_and(|bounds| shown.y + bounds.bottom() > px(0.) && shown.y + bounds.top() < self.size.height)
                })
            })
        };
        match self.found.as_ref().filter(on_screen) {
            Some(found) => found.range.start + 1,
            None => self.document.offset_of(self.top).unwrap_or(0),
        }
    }

    // --- Черга ---------------------------------------------------------------

    fn step(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.ahead_failed = false;
        self.steps.push_back(step);
        self.run(window, cx);
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(step) = self.steps.front().cloned() {
            match self.attempt(&step, window) {
                Ok(()) => {
                    self.steps.pop_front();
                    self.answered = None;
                    if let Step::Copy(kind) = step {
                        self.put_selected(kind, cx);
                    }
                }
                // Відповідь прийшла, а частини з цим місцем у ній не було:
                // питати вдруге те саме — вічне коло.
                Err(at) if self.asked.is_none() && self.answered.as_ref() == Some(&at) => {
                    log::error!("Markdown: {at:?} бракує й після відповіді — {step:?} кинуто");
                    self.steps.pop_front();
                    self.answered = None;
                }
                Err(at) => {
                    if self.asked.is_none() {
                        self.ask(at, None, window, cx);
                    }
                    break;
                }
            }
        }
        self.look_ahead(window, cx);
        if self.glide.is_moving() && !self.framed {
            self.framed = true;
            cx.on_next_frame(window, |view, window, cx| {
                view.framed = false;
                view.glide.frame(Instant::now(), (1. / window.scale_factor()).into());
                view.show(window);
                view.run(window, cx);
            });
        }
        cx.notify();
    }

    /// Робить крок; `Err` — для нього бракує частин навколо цього місця.
    fn attempt(&mut self, step: &Step, window: &Window) -> Result<(), At> {
        let missing = |line: u32| At::Line(line.into());
        match step {
            Step::Show => self.show_place(self.place, window).map_err(missing),
            Step::Resize => {
                let same = |page: &Page, was: Top| page.top().is_some_and(|now| now.at == was.at && (now.y - was.y).abs() < px(0.5));
                let (Some(top), true) = (self.home.top(), self.place != Place::End && self.is_current()) else {
                    return self.show_place(self.place, window).map_err(missing);
                };
                let line = self.top;
                self.lay(top, window).map_err(missing)?;
                if same(&self.home, top) {
                    self.top = line;
                }
                Ok(())
            }
            Step::Line(line) => self.show_place(Place::At(line_start((*line).min(self.document.lines().saturating_sub(1)).into())), window).map_err(missing),
            Step::Offset(offset) => {
                let place = self.document.place_of(*offset).ok_or(At::Offset(*offset))?;
                self.show_place(Place::At(line_start(place.row.into())), window).map_err(missing)
            }
            Step::End => self.show_place(Place::End, window).map_err(missing),
            Step::By { .. } | Step::Follow { .. } if !self.is_current() => self.show_place(self.place, window).map_err(missing),
            Step::By { by, pace, flow } => {
                let line = self.layout.look.m.text_line;
                let owed = if *flow && self.owed * f32::from(*by) >= px(0.) { self.owed } else { px(0.) };
                let by = owed + *by;
                if *flow && by.abs() < line {
                    self.owed = by;
                    return Ok(());
                }
                let moved = self.travel(by, window).map_err(missing)?;
                self.owed = if *flow { (by - moved).clamp(-line, line) } else { px(0.) };
                self.glide.go(moved.into(), *pace, Instant::now());
                self.show(window);
                self.read_here();
                Ok(())
            }
            Step::Follow { by, pace } => {
                let Some(home) = self.home.top() else { return Ok(()) };
                // Показане йде за пальцями, місце — найближчий до нього рядок.
                let to = *by - px(self.glide.rest() as f32);
                let mut page = self.page_at(Top { y: home.y - to, ..home }, window).map_err(missing)?;
                let mut moved = to - page.fixed;
                if !page.end
                    && let Some((top, below)) = self.layout.stop(&self.document, &page, Stop::Nearest, window)
                {
                    page = self.page_at(top, window).map_err(missing)?;
                    moved += below - page.fixed;
                }
                self.put(page);
                self.glide.follow((moved - to).into(), *pace, Instant::now());
                self.show(window);
                self.read_here();
                Ok(())
            }
            Step::Found { range, sure } => {
                let held = |offset: u64| self.document.place_of(offset).ok_or(At::Offset(offset));
                if !sure {
                    return Err(At::Offset(range.start));
                }
                held(range.start)?;
                held(range.end)?;
                let marks = self.document.hits(range);
                if let Some((at, hit)) = marks.first()
                    && let Some(mut top) = self.layout.top_of_hit(&self.document, *at, hit, window)
                {
                    // Рядок над знайденим — цілий (GL-5.1).
                    let page = self.page_at(top, window).map_err(missing)?;
                    if !page.end
                        && let Some((row, _)) = self.layout.stop(&self.document, &page, Stop::Before, window)
                    {
                        top = row;
                    }
                    self.lay(top, window).map_err(missing)?;
                    self.read_here();
                }
                self.found = Some(Found { range: range.clone(), marks });
                Ok(())
            }
            Step::Copy(_) => match self.selection.as_ref().and_then(|selection| self.document.gap(&selection.range)) {
                Some(line) => Err(missing(line)),
                None => Ok(()),
            },
            Step::Reread { sure: false } => Err(missing(self.top.row)),
            Step::Reread { sure: true } if self.page_version == self.document.version() => Ok(()),
            Step::Reread { sure: true } => {
                let line = self.top.row.min(self.document.lines().saturating_sub(1));
                self.show_place(Place::At(line_start(line.into())), window).map_err(missing)
            }
            Step::Heading(slug) => Err(At::Heading(slug.clone())),
            Step::Footnote(label) => Err(At::Footnote(label.clone())),
        }
    }

    /// Викладає екран від місця читання.
    fn show_place(&mut self, place: Place, window: &Window) -> Result<(), u32> {
        let top = match place {
            Place::At(at) => self.layout.top_of(&self.document, at, window)?,
            Place::End => self.layout.bottom(&self.document, window)?,
        };
        self.lay(top, window)?;
        self.place = place;
        // Місце стало згори — рядок стану називає його, а не перший знак
        // того самого рядка екрана. Коментар нічого не показує: згори тоді
        // те, що після нього.
        let exact = self.home.top().is_some_and(|now| if now.at == top.at { (now.y - top.y).abs() < px(0.5) } else { now.y > px(-0.5) && self.is_blank_until(top.at, now.at) });
        if let Place::At(at) = place
            && exact
        {
            self.top = at;
        }
        Ok(())
    }

    /// Між блоками нема нічого показаного: коментар чи front matter згори.
    fn is_blank_until(&self, from: BlockAt, to: BlockAt) -> bool {
        let mut next = Some(Near::Here(from));
        while let Some(Near::Here(at)) = next {
            if at == to {
                return true;
            }
            if self.document.block(at).is_none_or(|block| block.kind != Kind::Nothing) {
                return false;
            }
            next = self.document.next(at);
        }
        false
    }

    /// Викладає екран від `top` і показує одразу; невдача екрана не чіпає.
    fn lay(&mut self, top: Top, window: &Window) -> Result<(), u32> {
        let page = self.page_at(top, window)?;
        self.put(page);
        self.glide.stop();
        self.owed = px(0.);
        self.page = self.home.clone();
        Ok(())
    }

    fn page_at(&mut self, top: Top, window: &Window) -> Result<Page, u32> {
        self.layout.page(&self.document, top, self.size.height, window)
    }

    /// Екран на новому місці; показане доїжджає окремо.
    fn put(&mut self, page: Page) {
        self.home = page;
        self.page_version = self.document.version();
        self.top = self.layout.top_place(&self.document, &self.home).unwrap_or_default();
    }

    /// Веде місце на `by` і стає на рядок: на останній не далі за крок, але
    /// щонайменше на наступний — під заголовком проміжок більший за рядок
    /// (GL-5.1). Повертає, на скільки місце справді зсунулося.
    fn travel(&mut self, by: Pixels, window: &Window) -> Result<Pixels, u32> {
        let half = px(0.5 / window.scale_factor());
        let Some(home) = self.home.top() else { return Ok(px(0.)) };
        let page = self.page_at(Top { y: home.y - by, ..home }, window)?;
        let moved = by - page.fixed;
        if moved.abs() < half {
            return Ok(px(0.));
        }
        let down = by > px(0.);
        // Кінець документа: цілий там останній рядок, а не верхній.
        if down && page.end {
            self.put(page);
            return Ok(moved);
        }
        let (near, far) = if down { (Stop::Before, Stop::After) } else { (Stop::After, Stop::Before) };
        let ahead = |below: Pixels| if down { moved + below > half } else { moved + below < -half };
        let mut stop = self.layout.stop(&self.document, &page, near, window).filter(|(_, below)| ahead(*below));
        if stop.is_none() {
            stop = self.layout.stop(&self.document, &page, far, window);
        }
        let Some((top, below)) = stop else {
            self.put(page);
            return Ok(moved);
        };
        let page = self.page_at(top, window)?;
        let moved = moved + below - page.fixed;
        self.put(page);
        Ok(moved)
    }

    /// Показане — місце мінус лишок (GL-1.1), цілими пікселями екрана.
    fn show(&mut self, window: &Window) {
        let Some(home) = self.home.top().filter(|_| self.is_current()) else { return };
        let rest = window.pixel_snap(px(self.glide.rest() as f32));
        if rest == px(0.) {
            self.page = self.home.clone();
            return;
        }
        match self.page_at(Top { y: home.y + rest, ..home }, window) {
            Ok(page) => {
                // Далі за край документа показувати нема чого.
                if page.fixed != px(0.) {
                    let left = self.glide.rest() + f64::from(page.fixed);
                    self.glide.limit(left.max(0.), (-left).max(0.));
                }
                self.page = page;
            }
            Err(_) => {
                self.glide.stop();
                self.page = self.home.clone();
            }
        }
    }

    /// Місце читання — те, що стало згори.
    fn read_here(&mut self) {
        // Сам верх документа — його перший рядок, навіть коли він нічого не
        // показує.
        if self.home.top().is_some_and(|top| top.y >= px(0.) && self.is_first(top.at)) {
            self.top = TextPos::default();
        }
        self.place = Place::At(self.top);
    }

    fn is_first(&self, at: BlockAt) -> bool {
        match self.document.block_of(0) {
            Near::Here(first) => self.is_blank_until(first, at),
            Near::Missing(_) => false,
        }
    }

    // --- Частини документа ---------------------------------------------------

    fn ask(&mut self, at: At, ahead: Option<Side>, window: &mut Window, cx: &mut Context<Self>) {
        let (before, after) = match (ahead, &at) {
            (Some(Side::Before), _) => (AROUND, 0),
            (Some(Side::After), _) => (0, AROUND),
            // Частина зі знайденим уже є: питання лише, чи текст той самий.
            (None, At::Offset(offset)) if self.document.place_of(*offset).is_some() => (0, 0),
            (None, _) if matches!(self.steps.front(), Some(Step::Copy(_))) => (0, COPY_AT_ONCE),
            (None, _) => (AROUND, AROUND),
        };
        let (text, known, shell) = (self.text.clone(), self.document.version(), self.shell.clone());
        let task = cx.spawn_in(window, {
            let at = at.clone();
            async move |this, cx| {
                let Ok(asker) = shell.update(cx, |shell, cx| shell.win_asker(cx)) else { return };
                let (answer, text) = text.live(|text| text.markdown(&asker, at.clone(), before, after, known, ahead.is_some())).await;
                this.update_in(cx, |view, window, cx| {
                    view.renew(text);
                    view.answer(at, ahead.is_some(), answer, window, cx);
                })
                .ok();
            }
        });
        match ahead {
            Some(_) => self.ahead = Some(task),
            None => self.asked = Some(task),
        }
    }

    fn answer(&mut self, at: At, ahead: bool, answer: VfsResult<Answer>, window: &mut Window, cx: &mut Context<Self>) {
        // Задача дійшла кінця: кинути її тут — не скасувати нічого.
        let done = if ahead { self.ahead.take() } else { self.asked.take() };
        if let Some(done) = done {
            done.detach();
        }
        let parts = match answer {
            Ok(Answer::Parts(parts)) => parts,
            Ok(Answer::NoSuchPlace) => {
                self.steps.pop_front();
                let notice = match at {
                    At::Footnote(label) => format!("No such footnote: {label}"),
                    At::Heading(slug) => format!("No such heading: #{slug}"),
                    At::Line(_) | At::Offset(_) => return self.run(window, cx),
                };
                self.shell.update(cx, |shell, cx| shell.notice(notice, cx)).ok();
                return self.run(window, cx);
            }
            Ok(Answer::Plain) => return self.failed(ahead, VfsError::Io("Not a UTF-8 text".into()), cx),
            Err(err) => return self.failed(ahead, err, cx),
        };
        let line = clamp(parts.line);
        self.taken(parts);
        if !ahead {
            match self.steps.front_mut() {
                Some(step @ (Step::Heading(_) | Step::Footnote(_))) => *step = Step::Line(line),
                Some(Step::Found { sure, .. } | Step::Reread { sure }) => *sure = true,
                _ => {}
            }
            self.answered = Some(at);
        }
        self.paint_code(cx);
        self.run(window, cx);
    }

    /// Частини — в документ. Інша версія — інший текст (MR-7.6): виділення й
    /// знайдене були в старому, а екран стає на той самий рядок.
    fn taken(&mut self, parts: Parts) {
        if !self.document.take(parts) {
            return;
        }
        (self.selection, self.found, self.drag) = (None, None, None);
        let known = self.document.known();
        self.layout.keep(&known);
        self.colored.retain(|part| known.contains(part));
        if self.page_version != 0 && !self.steps.front().is_some_and(Step::is_absolute) {
            if self.place != Place::End {
                self.place = Place::At(line_start(self.top.row.into()));
            }
            self.steps.push_front(Step::Show);
        }
    }

    /// Не прочиталось: показане лишається, дії, що чекали, кинуто. Запас для
    /// гортання мовчить — скаже дія, якій його забракне.
    fn failed(&mut self, ahead: bool, err: VfsError, cx: &mut Context<Self>) {
        if ahead {
            self.ahead_failed = true;
            return;
        }
        self.steps.clear();
        self.ahead_failed = true;
        let shown = self.path.display();
        self.shell.update(cx, |shell, cx| shell.viewer_read_error("View", &shown, err, cx)).ok();
    }

    /// Частини для гортання — до того, як екран до них дійшов (MR-5.1).
    fn look_ahead(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ahead.is_some() || self.ahead_failed || self.page_version != self.document.version() {
            return;
        }
        let line = |shown: Option<&Shown>| shown.and_then(|shown| self.document.line_of(shown.at));
        let ends = |page: &Page| Some((line(page.blocks.first())?, line(page.blocks.last())?));
        let (Some(home), Some(shown)) = (ends(&self.home), ends(&self.page)) else { return };
        let (first, last) = (home.0.min(shown.0), home.1.max(shown.1));
        if let Some((at, side)) = self.document.shortage(first, last, SPARE) {
            self.ask(at, Some(side), window, cx);
        }
    }

    /// Фарбує код нових частин — у фоні, від місця читання (MR-5.6).
    fn paint_code(&mut self, cx: &mut Context<Self>) {
        let mut jobs: Vec<(bool, Key, String, String)> = Vec::new();
        for (line, part) in self.document.parts_at() {
            if !self.colored.insert(part.id()) {
                continue;
            }
            for (index, block) in part.blocks().iter().enumerate() {
                if let (Some(language), Kind::Code(_, text)) = (code_language(&block.kind), &block.kind) {
                    jobs.push((line + block.line < self.top.row, (part.id(), index), language.to_string(), text.shown().to_string()));
                }
            }
        }
        if jobs.is_empty() {
            return;
        }
        jobs.sort_by_key(|(above, ..)| *above);
        let registry = mc_editor::language_registry(cx);
        self.coloring.retain(|task| !task.is_ready());
        self.coloring.push(cx.spawn(async move |this, cx| {
            for (_, key, name, text) in jobs {
                let language = registry.language_for_name_or_extension(&name).await.ok();
                let colors: CodeColors = match language {
                    Some(language) => {
                        cx.background_spawn(async move {
                            let rope = language::Rope::from(text.as_str());
                            language.highlight_text(&rope, 0..text.len()).into()
                        })
                        .await
                    }
                    None => Vec::new().into(),
                };
                if this.update(cx, |view, cx| view.painted(key, colors, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    fn painted(&mut self, key: Key, colors: CodeColors, cx: &mut Context<Self>) {
        // Частини, поки її фарбували, у документі не стало.
        if !self.colored.contains(&key.0) {
            return;
        }
        self.layout.color(key, colors);
        // Аркуш, що їде, стане на `home`: кольори потрібні й там.
        for shown in self.page.blocks.iter_mut().chain(&mut self.home.blocks).filter(|shown| shown.key == key) {
            shown.stale = true;
            cx.notify();
        }
        if !self.waits_colors()
            && let Some(ready) = self.ready.take()
        {
            ready.send(()).ok();
        }
    }

    // --- Кадр ----------------------------------------------------------------

    fn text_width(&self) -> Pixels {
        let m = &self.layout.look.m;
        (column_width(self.size.width, m) - m.column_margin * 2.).max(m.text)
    }

    /// Лівий край тексту.
    fn left(&self) -> Pixels {
        ((self.size.width - self.layout.width) / 2.).round().max(px(0.))
    }

    /// Вигляд і розмір цього кадру: інші — екран викладається наново від
    /// місця читання, а сама інша висота місця не міняє.
    fn dress(&mut self, look: Option<Rc<Look>>, body: Size<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.size, body);
        let look = look.unwrap_or_else(|| self.layout.look.clone());
        let width = self.text_width_in(&look);
        if !Rc::ptr_eq(&look, &self.layout.look) || width != self.layout.width {
            self.layout.dress(look, width);
            self.steps.push_front(Step::Show);
        } else if old.height != body.height {
            self.steps.push_front(Step::Resize);
        } else {
            return;
        }
        self.run(window, cx);
    }

    fn text_width_in(&self, look: &Look) -> Pixels {
        (column_width(self.size.width, &look.m) - look.m.column_margin * 2.).max(look.m.text)
    }

    /// Збирає кадр: блоки з їхніми заливками.
    fn frame(&mut self, look: Option<Rc<Look>>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Frame {
        self.dress(look, bounds.size, window, cx);
        let current = self.page_version == self.document.version();
        if current {
            for shown in self.page.blocks.iter_mut().chain(&mut self.home.blocks) {
                if std::mem::take(&mut shown.stale)
                    && let Some((_, laid)) = self.layout.laid(&self.document, shown.at, window)
                {
                    shown.laid = laid;
                }
            }
        }
        let look = self.layout.look.clone();
        let marked: Vec<(BlockAt, usize, Range<usize>)> = match (&self.selection, self.page.blocks.first(), self.page.blocks.last()) {
            (Some(selection), Some(first), Some(last)) if current && !selection.is_empty() => {
                // Лише видима частина: виділення буває на весь документ.
                let from = self.document.line_of(first.at).map_or(selection.range.start, |line| selection.range.start.max(line_start(line.into())));
                let to = match self.document.next(last.at) {
                    Some(Near::Here(next)) => self.document.line_of(next).map_or(selection.range.end, |line| selection.range.end.min(line_start(line.into()))),
                    _ => selection.range.end,
                };
                if from < to { self.document.shown_between(&(from..to)) } else { Vec::new() }
            }
            _ => Vec::new(),
        };
        let selected = match self.selection.as_ref().map(|selection| selection.kind) {
            Some(SelectionKind::Primary) => look.primary,
            _ => look.colors.selection,
        };
        let blocks = self
            .page
            .blocks
            .iter()
            .map(|shown| {
                let mut fills: Vec<(Bounds<Pixels>, Hsla)> = Vec::new();
                if let Some(found) = self.found.as_ref().filter(|_| current) {
                    for (_, hit) in found.marks.iter().filter(|(at, _)| *at == shown.at) {
                        fills.extend(self.layout.mark(&shown.laid, hit, window).into_iter().map(|bounds| (bounds, look.found)));
                    }
                }
                for (_, cell, range) in marked.iter().filter(|(at, ..)| *at == shown.at) {
                    fills.extend(shown.laid.bounds(*cell, range, &look, window).into_iter().map(|bounds| (bounds, selected)));
                }
                Painted { y: shown.y, sideways: self.layout.sideways(&shown.key), laid: shown.laid.clone(), fills }
            })
            .collect();
        self.cursor = self.cursor_at(window.mouse_position() - bounds.origin);
        Frame { look, origin: window.pixel_snap_point(bounds.origin + point(self.left(), px(0.))), blocks, cursor: self.cursor }
    }

    /// Рядок стану праворуч: рядок файла згори й скільки прочитано (MR-7.1).
    fn progress(&self) -> String {
        let (line, lines) = (u64::from(self.top.row), u64::from(self.document.lines()).max(1));
        let percent = if self.home.end { 100 } else { line * 100 / lines };
        format!("{:>9}/{lines}  {percent:>3}%", line + 1)
    }

    // --- Миша ----------------------------------------------------------------

    /// Точка тіла екрана — від лівого верхнього кута тексту.
    fn inside(&self, at: Point<Pixels>) -> Point<Pixels> {
        at - point(self.left(), px(0.))
    }

    fn is_current(&self) -> bool {
        self.page_version == self.document.version() && self.page_version != 0
    }

    fn link_at(&self, at: Point<Pixels>) -> Option<Target> {
        let (block, spot) = self.layout.char_at(&self.page, self.inside(at)).filter(|_| self.is_current())?;
        self.document.block(block)?.text(spot.cell)?.link_at(spot.at).map(|link| link.target.clone())
    }

    fn cursor_at(&self, at: Point<Pixels>) -> Option<CursorStyle> {
        if self.drag.as_ref().is_some_and(|drag| drag.link.is_none()) {
            return Some(CursorStyle::IBeam);
        }
        if !Bounds::new(Point::default(), self.size).contains(&at) {
            return None;
        }
        if self.link_at(at).is_some() {
            return Some(CursorStyle::PointingHand);
        }
        let x = self.inside(at).x;
        (x >= px(0.) && x <= self.layout.width).then_some(CursorStyle::IBeam)
    }

    /// Що береться під точкою: місце, слово чи рядок екрана.
    fn unit_at(&mut self, at: Point<Pixels>, unit: Unit, window: &Window) -> Option<Range<TextPos>> {
        let (block, spot) = self.layout.hit(&self.page, self.inside(at), window)?;
        let range = match unit {
            Unit::Char => spot.at..spot.at,
            Unit::Word => word(self.document.block(block)?.text(spot.cell).map_or("", |text| text.shown()), spot.at),
            Unit::Row => self.layout.row_range(&self.document, block, spot, window),
        };
        let place = |at: usize| self.document.place(block, Spot { at, ..spot });
        let start = place(range.start)?;
        // Кінець — після останнього знака, а не перед наступним: між ними
        // буває розмітка.
        let end = if range.is_empty() { start } else { self.document.place_after(block, Spot { at: range.end, ..spot })? };
        Some(start..end)
    }

    fn press(&mut self, at: Point<Pixels>, clicks: usize, kind: SelectionKind, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_current() {
            return;
        }
        let unit = Unit::of(clicks);
        self.selection = self.unit_at(at, unit, window).map(|range| Selection::new(range, unit, kind));
        // Sht-клік — виділення, а не перехід за посиланням (I-4.17).
        let link = self.link_at(at).filter(|_| kind == SelectionKind::Clip);
        self.drag = Some(Drag { from: at, at, moved: false, link, scroll: None });
        self.fade = None;
        cx.notify();
    }

    fn pull(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let outside = at.y < px(0.) || at.y > self.size.height;
        let Some(drag) = self.drag.as_mut() else {
            // Лише курсор: рука над посиланням.
            if self.cursor_at(at) != self.cursor {
                cx.notify();
            }
            return;
        };
        drag.at = at;
        // Рука тремтить: клік, що зсунувся на піксель, — клік (MR-7.7).
        drag.moved |= (at - drag.from).magnitude() > DRAG_START;
        if !drag.moved {
            return;
        }
        match (outside, drag.scroll.is_some()) {
            (true, false) => {
                drag.scroll = Some(cx.spawn_in(window, async move |this, cx| {
                    loop {
                        cx.background_executor().timer(DRAG_TICK).await;
                        if !this.update_in(cx, |view, window, cx| view.pull_scroll(window, cx)).unwrap_or(false) {
                            return;
                        }
                    }
                }));
            }
            (false, true) => drag.scroll = None,
            _ => {}
        }
        self.stretch(window, cx);
    }

    /// Виділення — до точки миші.
    fn stretch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(at), Some(unit), true) = (self.drag.as_ref().map(|drag| drag.at), self.selection.as_ref().map(|selection| selection.unit), self.is_current()) else { return };
        // Протягування за край довгого коду чи таблиці гортає їх убік.
        let x = self.inside(at).x;
        let over = if x < px(0.) { x } else { (x - self.layout.width).max(px(0.)) };
        if over != px(0.)
            && let Some(shown) = self.page.at(at.y).cloned()
        {
            self.layout.slide(&shown, at.y, over / 4.);
        }
        let to = point(at.x, at.y.clamp(px(0.), (self.size.height - px(1.)).max(px(0.))));
        if let Some(to) = self.unit_at(to, unit, window)
            && let Some(selection) = self.selection.as_mut()
        {
            selection.extend(to);
        }
        cx.notify();
    }

    /// Крок прокрутки, поки мишу тримають за краєм; `false` — вже ні.
    fn pull_scroll(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.drag.as_ref().map(|drag| drag.at) else { return false };
        let over = if at.y < px(0.) { at.y } else { (at.y - self.size.height).max(px(0.)) };
        if over == px(0.) {
            return false;
        }
        // Далі від краю — швидше.
        let line = self.layout.look.m.text_line;
        if self.steps.is_empty() {
            self.by((over / 2.).clamp(-line * 4., line * 4.), paces(cx).line, true, window, cx);
        }
        self.stretch(window, cx);
        true
    }

    /// Кнопку відпущено. Повертає посилання, на якому клацнули.
    fn release(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Option<Target> {
        let drag = self.drag.take()?;
        cx.notify();
        if let Some(selection) = self.selection.as_ref().filter(|selection| !selection.is_empty()) {
            // Протягнуте без Sht чекає на Ctl-Ins, у PRIMARY не йде (V-8.8).
            if selection.kind == SelectionKind::Primary {
                self.step(Step::Copy(SelectionKind::Primary), window, cx);
            }
            return None;
        }
        self.selection = None;
        let link = drag.link?;
        (self.link_at(at).as_ref() == Some(&link)).then_some(link)
    }

    fn wheel(&mut self, event: &ScrollWheelEvent, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let turned = crate::scrolling::wheel_delta(event);
        let mut delta = turned.pixel_delta(self.layout.look.m.text_line);
        if event.modifiers.shift && delta.x == px(0.) {
            delta = point(delta.y, px(0.));
        }
        if delta.x.abs() > delta.y.abs() {
            if let Some(shown) = self.page.at(at.y).cloned()
                && self.layout.slide(&shown, at.y, -delta.x)
            {
                cx.notify();
            }
        } else if delta.y != px(0.) {
            match turned {
                gpui::ScrollDelta::Lines(lines) => {
                    let rows = self.clicks.whole(-f64::from(lines.y));
                    if rows != 0 {
                        self.by(self.layout.look.m.text_line * rows as f32, paces(cx).wheel, false, window, cx);
                    }
                }
                gpui::ScrollDelta::Pixels(_) => {
                    let pace = paces(cx).line;
                    self.step(Step::Follow { by: -delta.y, pace }, window, cx);
                }
            }
        }
    }

    // --- Виділення -----------------------------------------------------------

    /// Виділене для явного копіювання; PriSel до нього не належить.
    fn clip(&self) -> Option<&Selection> {
        self.selection.as_ref().filter(|selection| !selection.is_empty() && selection.kind == SelectionKind::Clip)
    }

    /// Виділене знято: новим виділенням деінде чи згаслим PriSel.
    pub fn unselect(&mut self, cx: &mut Context<Self>) {
        self.fade = None;
        if self.selection.take().is_some() {
            cx.notify();
        }
    }

    pub fn has_selection(&self) -> bool {
        self.clip().is_some()
    }

    /// Copy: виділене буває довше за отримане — решту спершу просять (MR-5.5).
    pub fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_selection() {
            self.step(Step::Copy(SelectionKind::Clip), window, cx);
        }
    }

    /// Виділене — на своє місце; воно вже все тут.
    fn put_selected(&mut self, kind: SelectionKind, cx: &mut Context<Self>) {
        let Some(selection) = self.selection.as_ref().filter(|selection| selection.kind == kind) else { return };
        let text = self.document.text_between(&selection.range);
        match kind {
            SelectionKind::Clip if text.is_empty() => {}
            SelectionKind::Clip => mc_clipboard::write_text(text, cx),
            SelectionKind::Primary => {
                cx.write_to_primary(ClipboardItem::new_string(text));
                self.fade = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(PRIMARY_FADE).await;
                    this.update(cx, |view, cx| view.unselect(cx)).ok();
                }));
            }
        }
    }
}

/// Мова блока коду — перше слово після огорожі; без неї коду не фарбують.
fn code_language(kind: &Kind) -> Option<&str> {
    let Kind::Code(language, _) = kind else { return None };
    language.split(|c: char| c.is_whitespace() || c == ',').next().filter(|name| !name.is_empty())
}

fn clamp(line: u64) -> u32 {
    line.min(u32::MAX.into()) as u32
}

fn line_start(line: u64) -> TextPos {
    TextPos { row: clamp(line), column: CharCol::new(0) }
}

impl McShell {
    /// Вигляд відрендереного Markdown за темою й кеглем.
    pub(crate) fn markdown_look(&self) -> Look {
        Look::new(&self.markdown_theme, self.conf.config().appearance.markdown_font_size, &self.metrics, &self.theme)
    }

    pub(crate) fn render_markdown(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = self.active_markdown().cloned() else {
            return div().into_any_element();
        };
        let columns = self.metrics.columns_in(window.viewport_size().width);
        let (same, text_modified) = {
            let view = view.read(cx);
            let points = self.conf.config().appearance.markdown_font_size;
            (view.layout.look.is(&self.markdown_theme, points, &self.metrics, &self.theme), view.text.modified())
        };
        let look = (!same).then(|| Rc::new(self.markdown_look()));
        let body = gpui::canvas(
            {
                let view = view.clone();
                move |bounds, window, cx| {
                    let frame = view.update(cx, |view, cx| view.frame(look, bounds, window, cx));
                    (frame, view, window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal))
                }
            },
            |bounds, (frame, view, hitbox), window, cx| {
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| frame.paint(window, cx));
                if let Some(cursor) = frame.cursor {
                    window.set_cursor_style(cursor, &hitbox);
                }
                listen(view, bounds, hitbox, window);
            },
        );
        // Рядок стану — як у переглядачі сирців: ім'я файла, рядок файла
        // згори й скільки прочитано. Будується після розкладу документа: лише
        // він знає, що згори, і рядок каже про той самий кадр.
        // Тимчасова копія файла з сервера чи архіву — під адресою оригіналу.
        let shown = self.file().map_or_else(|| view.read(cx).path.display(), crate::views::FileScreen::shown_name);
        // «M» — незбережене в документі екрана чи в буфері іншого вікна, знімок
        // якого показано (FO-2.7).
        let modified = match self.file() {
            Some(file) if file.editor().is_some() => file.modified(cx),
            _ => text_modified,
        };
        let (metrics, theme) = (self.metrics.clone(), (self.theme.status_bar, self.theme.error));
        let status = gpui::canvas(
            move |bounds, window, cx| {
                let right = view.read(cx).progress();
                let mark = if modified { 2 } else { 0 };
                let name = mc_text::truncate_middle(&shown, columns.saturating_sub(right.len() + 2 + mark).max(1));
                let modified_at = modified.then(|| mc_text::display_width(&name) + 1);
                let name = if modified { format!("{name} M") } else { name };
                let line = format!("{}{right}", crate::pad_right(&name, columns.saturating_sub(right.len())));
                let mut row = crate::screens::status_element(&metrics, theme, line, modified_at, columns);
                row.layout_as_root(bounds.size.into(), window, cx);
                row.prepaint_at(bounds.origin, window, cx);
                row
            },
            |_, mut row, window, cx| row.paint(window, cx),
        );
        // Знизу вгору: рядок стану розкладається після документа.
        div()
            .size_full()
            .flex()
            .flex_col_reverse()
            .bg(self.markdown_theme.colors.background)
            // Протягування без Sht — виділення документа (B-189).
            .child(
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .child(body.size_full())
                    .child(mc_widget::screen::record_own_drag()),
            )
            .child(div().flex_none().w_full().h(self.metrics.line_height).bg(self.theme.status_bar.bg).child(status.size_full()))
            .into_any_element()
    }

    /// Прокрутка екрана Markdown клавішами переглядача. `false` — екран інший.
    pub(crate) fn markdown_scroll(&mut self, how: MarkdownScroll, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.active_markdown().cloned() else {
            return false;
        };
        view.update(cx, |view, cx| view.scroll(how, window, cx));
        true
    }

    /// Розмір тіла екрана Markdown: вікно без рядка стану.
    pub(crate) fn markdown_body(&self, window: &Window) -> Size<Pixels> {
        size(window.viewport_size().width, self.metrics.line_height * self.file_rows(window) as f32)
    }
}

impl Frame {
    fn paint(&self, window: &mut Window, cx: &mut App) {
        for Painted { y, sideways, laid, fills } in &self.blocks {
            laid.paint(self.origin + point(px(0.), *y), *sideways, fills, &self.look, window, cx);
        }
    }
}

/// Миша над документом.
fn listen(view: Entity<MarkdownView>, bounds: Bounds<Pixels>, hitbox: gpui::Hitbox, window: &mut Window) {
    let origin = bounds.origin;
    window.on_mouse_event({
        let (view, hitbox) = (view.clone(), hitbox.clone());
        move |event: &ScrollWheelEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                view.update(cx, |view, cx| view.wheel(event, event.position - origin, window, cx));
            }
        }
    });
    window.on_mouse_event({
        let (view, hitbox) = (view.clone(), hitbox.clone());
        move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left && hitbox.is_hovered(window) {
                let kind = match event.modifiers {
                    m if !m.modified() => SelectionKind::Clip,
                    m if m == gpui::Modifiers::shift() => SelectionKind::Primary,
                    _ => return,
                };
                view.update(cx, |view, cx| view.press(event.position - origin, event.click_count, kind, window, cx));
            }
        }
    });
    window.on_mouse_event({
        let view = view.clone();
        move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && (hitbox.is_hovered(window) || view.read(cx).drag.is_some()) {
                view.update(cx, |view, cx| view.pull(event.position - origin, window, cx));
            }
        }
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
            return;
        }
        let clicked = view.update(cx, |view, cx| view.release(event.position - origin, window, cx));
        match clicked {
            Some(Target::Footnote(label)) => {
                let shell = view.read(cx).shell.clone();
                shell.update(cx, |shell, cx| shell.trail_leave(window, cx)).ok();
                view.update(cx, |view, cx| view.step(Step::Footnote(label), window, cx));
            }
            Some(Target::Url(url)) => {
                let (shell, path) = (view.read(cx).shell.clone(), view.read(cx).path.clone());
                shell.update(cx, |shell, cx| shell.open_doc_link(&url, &path, window, cx)).ok();
            }
            None => {}
        }
    });
}
