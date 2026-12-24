//! Розклад документа (MR-6): блоки один під одним від того, що згори екрана.
//! Висоти того, що вище й нижче екрана, ніхто не лічить.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use gpui::{Bounds, Pixels, Point, Window, point, px};
use mc_markdown::{BlockAt, Document, Hit, Kind, Near, Spot};
use mc_textfile::column::TextPos;

use super::laid::{CodeColors, Laid};
use super::look::Look;

/// Блок, незалежний від правок решти документа (`Document::key`).
pub(crate) type Key = (u64, usize);

/// Що згори: верх блока `at` — на висоті `y` екрана.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Top {
    pub at: BlockAt,
    pub y: Pixels,
}

/// Блок на екрані.
#[derive(Clone)]
pub(crate) struct Shown {
    pub at: BlockAt,
    pub key: Key,
    pub y: Pixels,
    pub laid: Rc<Laid>,
    /// Кольори коду дійшли: розклад — наново, місце те саме.
    pub stale: bool,
}

/// Те, що видно: хоч один блок.
#[derive(Clone, Default)]
pub(crate) struct Page {
    pub blocks: Vec<Shown>,
    /// Видно кінець документа.
    pub end: bool,
    /// На скільки нижче, ніж просили, став текст: край документа.
    pub fixed: Pixels,
}

/// На який рядок стати відносно верху екрана (GL-5.1).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    /// Рядок, що вже почався.
    Before,
    /// Наступний.
    After,
    Nearest,
}

impl Page {
    pub fn top(&self) -> Option<Top> {
        self.blocks.first().map(|shown| Top { at: shown.at, y: shown.y })
    }

    /// Блок на висоті `y`; вище першого — перший, у проміжку — той, що над
    /// ним.
    pub fn at(&self, y: Pixels) -> Option<&Shown> {
        self.blocks.iter().rev().find(|shown| shown.y <= y).or(self.blocks.first())
    }

    pub fn find(&self, at: BlockAt) -> Option<&Shown> {
        self.blocks.iter().find(|shown| shown.at == at)
    }
}

pub(crate) struct Layout {
    pub look: Rc<Look>,
    /// Ширина колонки тексту.
    pub width: Pixels,
    laid: HashMap<Key, Rc<Laid>>,
    /// Зсуви вбік блоків, довших за колонку.
    sideways: HashMap<Key, Pixels>,
    colors: HashMap<Key, CodeColors>,
}

impl Layout {
    pub fn new(look: Rc<Look>, width: Pixels) -> Self {
        Self { look, width, laid: HashMap::new(), sideways: HashMap::new(), colors: HashMap::new() }
    }

    /// Інший вигляд чи ширина: розклад — наново (MR-6.1).
    pub fn dress(&mut self, look: Rc<Look>, width: Pixels) {
        (self.look, self.width) = (look, width);
        self.laid.clear();
        self.sideways.clear();
    }

    /// Текст інший: чого в документі вже нема, того й розклад — геть.
    pub fn keep(&mut self, parts: &HashSet<u64>) {
        self.laid.retain(|(part, _), _| parts.contains(part));
        self.sideways.retain(|(part, _), _| parts.contains(part));
        self.colors.retain(|(part, _), _| parts.contains(part));
    }

    /// Кольори коду блока; висоти вони не міняють.
    pub fn color(&mut self, key: Key, colors: CodeColors) {
        self.colors.insert(key, colors);
        self.laid.remove(&key);
    }

    pub fn is_colored(&self, key: &Key) -> bool {
        self.colors.contains_key(key)
    }

    pub fn laid(&mut self, document: &Document, at: BlockAt, window: &Window) -> Option<(Key, Rc<Laid>)> {
        let key = document.key(at)?;
        if let Some(laid) = self.laid.get(&key) {
            return Some((key, laid.clone()));
        }
        let laid = Rc::new(Laid::new(document.block(at)?, self.width, &self.look, self.colors.get(&key).cloned(), window));
        self.laid.insert(key, laid.clone());
        Some((key, laid))
    }

    /// Проміжок над блоком: частка попереднього й своя. Блоки одного списку
    /// чи цитати стоять щільно, їхні відступи — у самому розкладі.
    fn gaps(&self, document: &Document, at: BlockAt) -> (Pixels, Pixels) {
        let m = &self.look.m;
        let none = (px(0.), px(0.));
        let is_heading = |at: BlockAt| document.block(at).is_some_and(|block| block.wraps.is_empty() && matches!(block.kind, Kind::Heading(..)));
        let is_empty = |at: BlockAt| document.block(at).is_none_or(|block| block.kind == Kind::Nothing);
        if is_empty(at) {
            return none;
        }
        let own = if is_heading(at) { (m.heading_before - m.block).max(px(0.)) } else { px(0.) };
        let mut before = document.previous(at);
        loop {
            match before {
                None => return (px(0.), m.document_top),
                Some(Near::Missing(_)) => return (m.block, own),
                Some(Near::Here(previous)) if is_empty(previous) => before = document.previous(previous),
                Some(Near::Here(previous)) if document.one_root(previous, at) => return none,
                Some(Near::Here(previous)) => return (if is_heading(previous) { m.heading_after } else { m.block }, own),
            }
        }
    }

    fn gap(&self, document: &Document, at: BlockAt) -> Pixels {
        let (above, own) = self.gaps(document, at);
        above + own
    }

    /// Блок `at` з точкою `y` його розкладу — згори екрана. Перший рядок
    /// блока стає згори разом зі своїм відступом.
    fn row_top(&self, document: &Document, at: BlockAt, y: Pixels, first: bool) -> Top {
        Top { at, y: if first { self.gaps(document, at).1 } else { -y } }
    }

    /// Рядок екрана з місцем `place` — згори (MR-6.4); `Err` — бракує рядка.
    pub fn top_of(&mut self, document: &Document, place: TextPos, window: &Window) -> Result<Top, u32> {
        let (at, spot) = document.find(place)?;
        let Some((_, laid)) = self.laid(document, at, window) else { return Err(place.row) };
        let row = laid.row_of(spot);
        Ok(self.row_top(document, at, laid.row_top(row), row == 0))
    }

    /// Знайдене — згори, з рядком над ним (MR-7.5).
    pub fn top_of_hit(&mut self, document: &Document, at: BlockAt, hit: &Hit, window: &Window) -> Option<Top> {
        let (key, laid) = self.laid(document, at, window)?;
        if let Hit::Shown(cell, range) | Hit::Link(cell, range) = hit {
            let now = self.sideways(&key);
            let shift = laid.reveal(Spot { cell: *cell, at: range.start }, range.end, now, &self.look, window);
            self.sideways.insert(key, shift);
        }
        let line = laid.line_height(&self.look);
        // Смужка лежить під рядком, а згори стає сам рядок.
        let y = self.mark(&laid, hit, window).first().map_or(px(0.), |bounds| if matches!(hit, Hit::Shown(..)) { bounds.top() } else { bounds.bottom() - line });
        Some(Top { at, y: line - y })
    }

    /// Де на блоці позначка знайденого.
    pub fn mark(&self, laid: &Laid, hit: &Hit, window: &Window) -> Vec<Bounds<Pixels>> {
        match hit {
            Hit::Shown(cell, range) => laid.bounds(*cell, range, &self.look, window),
            Hit::Link(cell, range) => laid.strips(*cell, range, &self.look, window),
            Hit::Hidden(spot) => vec![laid.strip_after(*spot, self.width)],
        }
    }

    /// Кінець документа — знизу екрана.
    pub fn bottom(&mut self, document: &Document, window: &Window) -> Result<Top, u32> {
        match document.last() {
            Near::Here(at) => Ok(Top { at, y: self.laid(document, at, window).map_or(px(0.), |(_, laid)| -laid.height) }),
            Near::Missing(line) => Err(line),
        }
    }

    /// Викладає екран заввишки `height` від `top`: угору й униз, поки не
    /// заповниться. За кінцем документа й над його початком порожнього не
    /// буває: кінець стає знизу, а коротший документ — згори.
    /// Місця — цілі пікселі екрана, як і всі висоти (MR-6.6).
    pub fn page(&mut self, document: &Document, mut top: Top, height: Pixels, window: &Window) -> Result<Page, u32> {
        let (mut end, mut fixed) = (false, px(0.));
        let (height, half) = (window.pixel_snap(height), px(0.5 / window.scale_factor()));
        top.y = window.pixel_snap(top.y);
        loop {
            loop {
                let above = top.y - self.gap(document, top.at);
                if above <= px(0.) {
                    break;
                }
                match document.previous(top.at) {
                    Some(Near::Here(at)) => {
                        let Some((_, laid)) = self.laid(document, at, window) else { break };
                        top = Top { at, y: above - laid.height };
                    }
                    Some(Near::Missing(line)) => return Err(line),
                    None => {
                        fixed -= above;
                        top.y = self.gap(document, top.at);
                        break;
                    }
                }
            }
            let mut blocks: Vec<Shown> = Vec::new();
            let mut next = top;
            let bottom = loop {
                let Some((key, laid)) = self.laid(document, next.at, window) else { break None };
                let edge = next.y + laid.height;
                blocks.push(Shown { at: next.at, key, y: next.y, laid, stale: false });
                match document.next(next.at) {
                    None => break Some(edge + self.look.m.document_bottom),
                    _ if edge >= height => break None,
                    Some(Near::Missing(line)) => return Err(line),
                    Some(Near::Here(at)) => next = Top { at, y: edge + self.gap(document, at) },
                }
                if next.y >= height {
                    break None;
                }
            };
            if let Some(bottom) = bottom.filter(|bottom| !end && *bottom < height - half) {
                end = true;
                fixed += height - bottom;
                top.y += height - bottom;
                continue;
            }
            // Те, що вже вище екрана, — не на екрані.
            let above = blocks.iter().take_while(|shown| shown.y + shown.laid.height <= px(0.)).count().min(blocks.len().saturating_sub(1));
            blocks.drain(..above);
            return Ok(Page { blocks, end: bottom.is_some_and(|bottom| bottom <= height + half), fixed });
        }
    }

    /// Рядок екрана біля верху сторінки `page`, на який екран стає: він сам — згори
    /// — і як далеко він нижче за верх сторінки.
    pub fn stop(&mut self, document: &Document, page: &Page, side: Stop, window: &Window) -> Option<(Top, Pixels)> {
        let half = px(0.5 / window.scale_factor());
        let mut stops: Vec<(Top, Pixels)> = Vec::new();
        let first = page.blocks.first()?;
        // Верх сторінки буває в проміжку між блоками: рядок, що вже почався, —
        // останній у попередньому.
        let mut edge = first.y - self.gap(document, first.at);
        let mut above = document.previous(first.at);
        while let Some(Near::Here(at)) = above {
            let (_, laid) = self.laid(document, at, window)?;
            let y = edge - laid.height;
            self.stops_of(document, at, y, &laid, &mut stops);
            if !stops.is_empty() {
                break;
            }
            edge = y - self.gap(document, at);
            above = document.previous(at);
        }
        for shown in &page.blocks {
            self.stops_of(document, shown.at, shown.y, &shown.laid, &mut stops);
            if stops.last().is_some_and(|(_, below)| *below > half) {
                break;
            }
        }
        let far = |stop: &(Top, Pixels)| f32::from(stop.1);
        match side {
            Stop::Before => stops.into_iter().filter(|(_, below)| *below <= half).max_by(|a, b| far(a).total_cmp(&far(b))),
            Stop::After => stops.into_iter().filter(|(_, below)| *below >= -half).min_by(|a, b| far(a).total_cmp(&far(b))),
            Stop::Nearest => stops.into_iter().min_by(|a, b| far(a).abs().total_cmp(&far(b).abs())),
        }
    }

    /// Рядки екрана блока з верхом на `y`, що лежать біля верху екрана.
    fn stops_of(&self, document: &Document, at: BlockAt, y: Pixels, laid: &Laid, stops: &mut Vec<(Top, Pixels)>) {
        if document.block(at).is_none_or(|block| block.kind == Kind::Nothing) {
            return;
        }
        for (first, row) in laid.stops_near(-y, &self.look) {
            let top = self.row_top(document, at, row, first);
            stops.push((top, y - top.y));
        }
    }

    /// Перший показаний знак верхнього рядка екрана.
    pub fn top_place(&self, document: &Document, page: &Page) -> Option<TextPos> {
        let first = page.blocks.first()?;
        document.place(first.at, first.laid.row_spot(first.laid.row_at(px(1.) - first.y)))
    }

    // --- Убік ----------------------------------------------------------------

    pub fn sideways(&self, key: &Key) -> Pixels {
        self.sideways.get(key).copied().unwrap_or_default()
    }

    /// Зсуває вбік блок під висотою `y`; `false` — він не довший за колонку.
    pub fn slide(&mut self, shown: &Shown, y: Pixels, by: Pixels) -> bool {
        if !shown.laid.over_wide(y - shown.y) {
            return false;
        }
        let shift = (self.sideways(&shown.key) + by).clamp(px(0.), shown.laid.overflow());
        self.sideways.insert(shown.key, shift);
        true
    }

    // --- Точка екрана --------------------------------------------------------

    /// Межа знаків, найближча до точки.
    pub fn hit(&self, page: &Page, at: Point<Pixels>, window: &Window) -> Option<(BlockAt, Spot)> {
        let shown = page.at(at.y)?;
        Some((shown.at, shown.laid.hit(at - point(px(0.), shown.y), self.sideways(&shown.key), &self.look, window)))
    }

    /// Знак під точкою.
    pub fn char_at(&self, page: &Page, at: Point<Pixels>) -> Option<(BlockAt, Spot)> {
        let shown = page.at(at.y)?;
        Some((shown.at, shown.laid.char_at(at - point(px(0.), shown.y), self.sideways(&shown.key))?))
    }

    /// Показані знаки рядка екрана зі `spot`.
    pub fn row_range(&mut self, document: &Document, at: BlockAt, spot: Spot, window: &Window) -> Range<usize> {
        self.laid(document, at, window).map_or(0..0, |(_, laid)| laid.row_range(spot))
    }
}
