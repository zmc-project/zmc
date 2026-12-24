//! Текст, розкладений рядками за шириною: де на екрані який знак.

use std::ops::Range;

use gpui::{App, Bounds, Pixels, Point, SharedString, TextAlign, TextRun, Window, WrappedLine, point, px, size};

/// Рядок екрана: відтинок тексту.
struct Row {
    /// Рядок тексту до переносів (`\n`), частиною якого він є.
    line: usize,
    /// Байти тексту.
    range: Range<usize>,
    /// Де він починається в нерозірваному рядку.
    start_x: Pixels,
    width: Pixels,
}

pub(crate) struct Flow {
    /// Рядки між `\n` і байт початку кожного.
    lines: Vec<(usize, WrappedLine)>,
    rows: Vec<Row>,
    pub line_height: Pixels,
    align: TextAlign,
    width: Pixels,
}

impl Flow {
    /// Розкладає текст; `width: None` — без переносів.
    pub fn new(text: &str, font_size: Pixels, line_height: Pixels, runs: &[TextRun], width: Option<Pixels>, align: TextAlign, window: &Window) -> Self {
        let shaped = window.text_system().shape_text(SharedString::from(text.to_string()), font_size, runs, width, None).unwrap_or_default();
        let (mut lines, mut rows) = (Vec::with_capacity(shaped.len()), Vec::new());
        let mut start = 0;
        for shaped in shaped {
            let layout = &shaped.unwrapped_layout;
            let mut from = (0, px(0.));
            let ends = shaped.wrap_boundaries().iter().map(|at| {
                let glyph = &layout.runs[at.run_ix].glyphs[at.glyph_ix];
                (glyph.index, glyph.position.x)
            });
            for (end, end_x) in ends.chain([(layout.len, layout.width)]) {
                rows.push(Row { line: lines.len(), range: start + from.0..start + end, start_x: from.1, width: end_x - from.1 });
                from = (end, end_x);
            }
            let len = layout.len;
            lines.push((start, shaped));
            start += len + 1;
        }
        if rows.is_empty() {
            rows.push(Row { line: 0, range: 0..0, start_x: px(0.), width: px(0.) });
        }
        let natural = rows.iter().fold(px(0.), |width, row| width.max(row.width));
        Self { lines, rows, line_height, align, width: width.unwrap_or(natural) }
    }

    pub fn rows(&self) -> usize {
        self.rows.len()
    }

    pub fn height(&self) -> Pixels {
        self.line_height * self.rows.len() as f32
    }

    /// Ширина найдовшого рядка.
    pub fn natural_width(&self) -> Pixels {
        self.rows.iter().fold(px(0.), |width, row| width.max(row.width))
    }

    /// Ширина найдовшого слова тексту, розкладеного без переносів.
    pub fn longest_word(&self, text: &str) -> Pixels {
        let mut longest = px(0.);
        for (start, line) in &self.lines {
            let text = mc_markdown::piece(text, *start..*start + line.len());
            let mut from = None;
            for (at, ch) in text.char_indices().chain([(text.len(), ' ')]) {
                match from {
                    Some(word) if ch.is_whitespace() => {
                        longest = longest.max(line.unwrapped_layout.x_for_index(at) - line.unwrapped_layout.x_for_index(word));
                        from = None;
                    }
                    None if !ch.is_whitespace() => from = Some(at),
                    _ => {}
                }
            }
        }
        longest
    }

    pub fn row_start(&self, row: usize) -> usize {
        self.rows.get(row).map_or(0, |row| row.range.start)
    }

    pub fn row_range(&self, row: usize) -> Range<usize> {
        self.rows.get(row).map_or(0..0, |row| row.range.clone())
    }

    /// Рядок екрана, у якому лежить байт `at`.
    pub fn row_of(&self, at: usize) -> usize {
        self.rows.partition_point(|row| row.range.start <= at).saturating_sub(1)
    }

    fn indent(&self, row: &Row) -> Pixels {
        match self.align {
            TextAlign::Left => px(0.),
            TextAlign::Center => (self.width - row.width) / 2.,
            TextAlign::Right => self.width - row.width,
        }
    }

    fn x_of(&self, row: &Row, at: usize) -> Pixels {
        let Some((start, line)) = self.lines.get(row.line) else { return px(0.) };
        self.indent(row) + line.unwrapped_layout.x_for_index(at - start) - row.start_x
    }

    /// Межа знаків, найближча до точки.
    pub fn hit(&self, at: Point<Pixels>) -> usize {
        let index = ((at.y / self.line_height).max(0.) as usize).min(self.rows.len() - 1);
        let row = &self.rows[index];
        let Some((start, line)) = self.lines.get(row.line) else { return 0 };
        let x = at.x - self.indent(row);
        if x <= px(0.) {
            row.range.start
        } else if x >= row.width {
            // Кінець рядка, перенесеного словом, — перед пробілом, а не
            // початок наступного рядка.
            let last = self.rows.get(index + 1).is_some_and(|next| next.line == row.line);
            if last { mc_markdown::piece(&line.text, 0..row.range.end - start).trim_end().len().max(row.range.start - start) + start } else { row.range.end }
        } else {
            start + line.unwrapped_layout.closest_index_for_x(x + row.start_x)
        }
    }

    /// Знак під точкою; `None` — точка не на тексті.
    pub fn char_at(&self, at: Point<Pixels>) -> Option<usize> {
        if at.y < px(0.) || at.y >= self.height() {
            return None;
        }
        let row = self.rows.get((at.y / self.line_height) as usize)?;
        let (start, line) = self.lines.get(row.line)?;
        let x = at.x - self.indent(row);
        (x >= px(0.) && x < row.width).then(|| line.unwrapped_layout.index_for_x(x + row.start_x)).flatten().map(|at| start + at)
    }

    /// Де на екрані відтинок тексту — прямокутник на рядок.
    pub fn bounds(&self, range: &Range<usize>) -> Vec<Bounds<Pixels>> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.range.start < range.end && range.start < row.range.end)
            .map(|(index, row)| {
                let from = self.x_of(row, range.start.max(row.range.start));
                let to = if range.end >= row.range.end { self.indent(row) + row.width } else { self.x_of(row, range.end) };
                Bounds::new(point(from, self.line_height * index as f32), size(to - from, self.line_height))
            })
            .collect()
    }

    pub fn paint(&self, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let mut row = 0;
        for (_, line) in &self.lines {
            let rows = line.wrap_boundaries().len() + 1;
            let at = point(origin.x, origin.y + self.line_height * row as f32);
            let bounds = Bounds::new(at, size(self.width, self.line_height * rows as f32));
            if bounds.intersects(&window.content_mask().bounds) {
                line.paint(at, self.line_height, self.align, Some(bounds), window, cx).ok();
            }
            row += rows;
        }
    }
}
