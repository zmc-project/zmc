//! Поле вводу в кілька рядків екрана: текст Prompt, що має переводи рядка чи не
//! влазить в один (SPEC SH-7.13, DR-563, DR-565). Кожен рядок тексту — зі свого
//! рядка екрана, задовгий переноситься посеред слова, як у readline. Відступ першого — запрошення, що
//! стоїть перед ним; решта починається з лівого краю.
//!
//! Розкладка одна на малюнок, курсор і мишу: хто малює, той її й робить
//! (`rows_laid`, `rows_view`), решта бере готову. Місця — у знакомісцях від
//! верхнього лівого кута видимого, разом із відступом.

use super::*;

/// Розкладка поля; дійсна, поки текст і розміри ті самі.
#[derive(Default)]
pub(crate) struct Rows {
    text: String,
    indent: usize,
    width: usize,
    /// Початок і кінець кожного рядка екрана в байтах; перевід рядка в рядок не
    /// входить.
    spans: Vec<(usize, usize)>,
    /// Перший видимий рядок і скільки їх видно.
    top: usize,
    height: usize,
    /// Курсор, за яким стоїть `top`. Поки він той самий, видиме не рушає — інакше
    /// колесо повертало б його до курсора щокадру.
    followed: Option<ByteCol>,
    /// Колонка тексту, якої тримається рух ↑/↓, і курсор, де він її лишив.
    /// Запрошення не рахується: з кінця `echo two` угору — на кінець `echo one`.
    column: Option<(ByteCol, usize)>,
}

/// Місце під мишею в полі: як воно намальоване, знає той, хто малює.
#[derive(Clone, Copy, Debug)]
pub enum Place {
    /// Колонка видимої частини поля в один рядок.
    Line(usize),
    /// Рядок і колонка видимого в полі рядками, разом із відступом.
    Rows(usize, usize),
}

impl Rows {
    /// Рядок екрана, на якому стоїть `at`. Місце між двома рядками переносу —
    /// початок нижнього, як у readline.
    fn row_of(&self, at: usize) -> usize {
        self.spans.partition_point(|(from, _)| *from <= at).saturating_sub(1)
    }

    fn indent_of(&self, row: usize) -> usize {
        if row == 0 { self.indent } else { 0 }
    }

    /// Рядок кінчається переносом, а не переводом рядка: його кінець — уже
    /// початок наступного.
    fn wrapped(&self, row: usize) -> bool {
        self.spans.get(row + 1).is_some_and(|(next, _)| *next == self.spans[row].1)
    }
}

impl Input {
    /// Текст має переводи рядка: їх ходять ↑/↓ (`rows_step`).
    pub fn multiline(&self) -> bool {
        !self.masked && self.value.contains('\n')
    }

    /// Розкласти текст на рядки по `width` знакомісць, перший — з відступом
    /// `indent`; повертає, скільки їх. Остання колонка кожного рядка лишається
    /// вільною: на ній стоїть курсор за останнім знаком.
    pub fn rows_laid(&self, indent: usize, width: usize) -> usize {
        let mut rows = self.rows.borrow_mut();
        // Розкладку питають кілька разів за кадр, а текст буває на тисячі рядків.
        if !rows.spans.is_empty() && (rows.indent, rows.width) == (indent, width) && rows.text == self.value {
            return rows.spans.len();
        }
        let mut spans = Vec::new();
        let mut from = 0;
        for line in self.value.split('\n') {
            let to = from + line.len();
            let mut start = from;
            loop {
                let room = width.saturating_sub(1 + if spans.is_empty() { indent } else { 0 }).max(1);
                let end = self.row_end(start, to, room);
                spans.push((start, end));
                if end == to {
                    break;
                }
                start = end;
            }
            from = to + 1;
        }
        rows.text.clone_from(&self.value);
        (rows.indent, rows.width) = (indent, width);
        rows.spans = spans;
        rows.followed = None;
        rows.column = None;
        rows.spans.len()
    }

    /// Кінець рядка екрана, що починається з `start` у рядку тексту до `to`.
    fn row_end(&self, start: usize, to: usize, room: usize) -> usize {
        let (from, to) = (self.value.clip(start), self.value.clip(to));
        let line = self.value.part(from..to);
        // Знак ASCII — одне знакомісце, хоч би й керівний (`shown`).
        if line.bytes().take(room + 1).all(|byte| byte.is_ascii()) {
            return start + line.len().min(room);
        }
        let end = self.at_shown_col(from, room).min(to);
        // Знак, ширший за весь рядок, лишається на своєму: інакше рядків було б
        // без кінця.
        if end == from { self.value.next_grapheme(from).get() } else { end.get() }
    }

    /// Показати `height` рядків розкладеного, з курсором серед них; повертає
    /// перший видимий.
    pub fn rows_view(&self, height: usize) -> usize {
        let mut rows = self.rows.borrow_mut();
        let height = height.max(1);
        if rows.followed != Some(self.cursor) || rows.height != height {
            let row = rows.row_of(self.cursor.get());
            rows.top = rows.top.clamp((row + 1).saturating_sub(height), row);
            rows.followed = Some(self.cursor);
            rows.height = height;
        }
        rows.top = rows.top.min(rows.spans.len().saturating_sub(height));
        rows.top
    }

    /// Гортання колесом; `false` — видно вже все або далі нема куди.
    pub fn rows_scroll(&self, by: i64) -> bool {
        let mut rows = self.rows.borrow_mut();
        let last = rows.spans.len().saturating_sub(rows.height);
        let top = rows.top.saturating_add_signed(by as isize).min(last);
        std::mem::replace(&mut rows.top, top) != top
    }

    /// Знак на місці `(рядок, колонка)`; за кінцем рядка — його кінець.
    fn rows_at(&self, (row, column): (usize, usize)) -> ByteCol {
        let rows = self.rows.borrow();
        let row = (rows.top + row).min(rows.spans.len().saturating_sub(1));
        let Some(&(from, to)) = rows.spans.get(row) else { return self.value.end() };
        self.at_shown_col(self.value.clip(from), column.saturating_sub(rows.indent_of(row))).min(self.value.clip(to))
    }

    /// Курсор на місце `place`. Кінець рядка, що переноситься, — на його
    /// останній знак: за ним уже наступний рядок екрана.
    fn cursor_to(&mut self, place: (usize, usize)) {
        let at = self.rows_at(place);
        let rows = self.rows.borrow();
        let row = (rows.top + place.0).min(rows.spans.len().saturating_sub(1));
        let over = rows.wrapped(row) && at.get() == rows.spans[row].1;
        drop(rows);
        self.cursor = if over { self.value.prev_grapheme(at) } else { at };
    }

    /// Клік мишею: курсор на знак під нею.
    fn rows_click(&mut self, place: (usize, usize)) {
        self.first = false;
        self.mark = None;
        self.cursor_to(place);
        // Видиме стоїть: знак, по якому клацнули, лишається під мишею.
        self.rows.borrow_mut().followed = Some(self.cursor);
    }

    /// Протягування мишею (I-4.17e): позначене від місця до місця, курсор
    /// стоїть.
    pub fn rows_mark(&mut self, from: (usize, usize), to: (usize, usize)) {
        self.mark = Some((self.rows_at(from), self.rows_at(to)));
        self.first = false;
    }

    /// ↑ чи ↓ на рядок екрана. `false` — рядка в той бік нема, і клавіша не
    /// цього поля. Один рядок тексту, хоч і перенесений, їх не бере ніколи: ↑ з
    /// довгого запису історії мусить вести до старшого, а не бродити в ньому
    /// (DR-565).
    pub fn rows_step(&mut self, down: bool) -> bool {
        if !self.multiline() {
            return false;
        }
        let (indent, width) = {
            let rows = self.rows.borrow();
            (rows.indent, rows.width)
        };
        // Текст міг змінитися після останнього кадру.
        let count = self.rows_laid(indent, width);
        let (row, column) = self.cursor_row();
        let to = if down { row + 1 } else { row.wrapping_sub(1) };
        if to >= count {
            return false;
        }
        let top = self.rows.borrow().top;
        // Рядок — номером у тексті, а не на екрані: він буває й за краєм.
        self.rows.borrow_mut().top = 0;
        let indent = self.rows.borrow().indent_of(to);
        self.cursor_to((to, indent + column));
        let mut rows = self.rows.borrow_mut();
        rows.top = top;
        rows.column = Some((self.cursor, column));
        drop(rows);
        self.first = false;
        self.mark = None;
        true
    }

    /// Рядок курсора в тексті й колонка, якої тримається рух.
    fn cursor_row(&self) -> (usize, usize) {
        let rows = self.rows.borrow();
        let row = rows.row_of(self.cursor.get());
        let held = rows.column.filter(|(at, _)| *at == self.cursor).map(|(_, column)| column);
        (row, held.unwrap_or_else(|| self.column_in(&rows, row)))
    }

    /// Колонка курсора від початку його рядка `row`.
    fn column_in(&self, rows: &Rows, row: usize) -> usize {
        let from = self.value.clip(rows.spans.get(row).map_or(0, |(from, _)| *from));
        self.shown_width(from, self.cursor)
    }

    /// Колонка курсора на екрані, разом із відступом.
    pub fn cursor_column(&self) -> usize {
        let rows = self.rows.borrow();
        let row = rows.row_of(self.cursor.get());
        rows.indent_of(row) + self.column_in(&rows, row)
    }

    /// Рядок екрана `row` (у тексті) шириною поля без відступу.
    pub fn render_row(&self, row: usize, style: Style, metrics: &TextMetrics, focused: bool) -> AnyElement {
        let rows = self.rows.borrow();
        let Some(&(from, to)) = rows.spans.get(row) else { return div().into_any_element() };
        let field = rows.width.saturating_sub(rows.indent_of(row));
        let pieces = self.pieces(self.value.clip(from), self.value.clip(to), field, style, focused);
        div().flex().flex_none().w(metrics.width_of(field)).children(pieces.into_iter().map(|piece| piece.element(metrics))).into_any_element()
    }
}

/// Слово й рядок під мишею — для поля в один рядок теж.
impl Input {
    /// Клік мишею: курсор на знак під нею.
    pub fn click_at(&mut self, place: Place) {
        match place {
            Place::Line(column) => self.click(column),
            Place::Rows(row, column) => self.rows_click((row, column)),
        }
    }

    /// Знак у колонці видимої частини поля в один рядок.
    fn column_at(&self, column: usize) -> ByteCol {
        self.value.floor_grapheme(self.at_shown_col(self.value.clip(self.first_shown.get().get()), column))
    }

    /// Подвійний клік — слово під мишею, потрійний — рядок тексту, як у
    /// редакторі; курсор — за взятим. `false` — під мишею не слово.
    pub fn mark_clicked(&mut self, place: Place, clicks: usize, in_word: impl Fn(char) -> bool) -> bool {
        let at = match place {
            Place::Line(column) => self.column_at(column),
            Place::Rows(row, column) => self.rows_at((row, column)),
        };
        let (head, tail) = (self.value.before(at), self.value.after(at));
        let take = |found: &dyn Fn(char) -> bool| {
            let back: usize = head.chars().rev().take_while(|c| found(*c)).map(char::len_utf8).sum();
            let ahead: usize = tail.chars().take_while(|c| found(*c)).map(char::len_utf8).sum();
            (self.value.clip(at.get() - back), self.value.clip(at.get() + ahead))
        };
        let (from, to) = if clicks >= 3 {
            take(&|c| c != '\n')
        } else if tail.chars().next().is_some_and(&in_word) {
            take(&in_word)
        } else {
            return false;
        };
        self.first = false;
        self.mark = Some((from, to));
        self.cursor = to;
        from != to
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(input: &Input) -> Vec<String> {
        let rows = input.rows.borrow();
        rows.spans.iter().map(|(from, to)| input.value.part(input.value.clip_range(*from..*to)).to_string()).collect()
    }

    fn laid(text: &str, indent: usize, width: usize) -> Input {
        let mut input = Input::new("", 20);
        input.paste(text);
        input.rows_laid(indent, width);
        input.rows_view(10);
        input
    }

    /// Рядок тексту — зі свого рядка екрана, задовгий переноситься, остання
    /// колонка вільна для курсора; перший вужчий на запрошення.
    #[test]
    fn текст_лягає_рядками() {
        let input = laid("echo one\necho two\n\nabcdefghijklmnop", 4, 11);
        assert_eq!(rows(&input), ["echo o", "ne", "echo two", "", "abcdefghij", "klmnop"]);
        // Рівно на рядок — зайвого порожнього нема.
        assert_eq!(rows(&laid("a\nabcdefghij", 0, 11)), ["a", "abcdefghij"]);
        // Перевід рядка в кінці — ще один рядок, для курсора.
        assert_eq!(rows(&laid("ls\n", 0, 11)), ["ls", ""]);
        assert!(!Input::new("ls", 20).multiline());
        assert!(!Input::new("a\nb", 20).masked().multiline());
    }

    /// Широкий знак не розривається краєм, комбінувальний — не відривається;
    /// знак, ширший за рядок, не робить рядків без кінця.
    #[test]
    fn незручні_знаки_в_рядках() {
        assert_eq!(rows(&laid("x\n界界界", 0, 6)), ["x", "界界", "界"]);
        assert_eq!(rows(&laid("x\nаe\u{301}яю", 0, 4)), ["x", "аe\u{301}я", "ю"]);
        assert_eq!(rows(&laid("界\n界", 0, 1)), ["界", "界"]);
        for text in mc_text::usertext::AWKWARD {
            for width in 1..8 {
                let mut input = laid(&format!("{text}\n{text}"), 2, width);
                for row in 0..6 {
                    for column in 0..9 {
                        input.rows_click((row, column));
                        assert!(input.value.is_char_boundary(input.cursor.get()));
                        input.rows_step(row % 2 == 0);
                        input.rows_mark((0, column), (row, 3));
                        let _ = input.marked_text();
                    }
                }
            }
        }
    }

    /// ↑ і ↓ тримаються колонки через коротший рядок, на краю відмовляються.
    #[test]
    fn рух_між_рядками() {
        let mut input = laid("echo one two\nls\necho three", 4, 40);
        assert!(!input.rows_step(true), "останній рядок");
        assert!(input.rows_step(false));
        assert_eq!(input.value.before(input.cursor), "echo one two\nls");
        assert!(input.rows_step(false));
        // Колонка — тексту, а не екрана: запрошення не рахується.
        assert_eq!(input.value.before(input.cursor), "echo one t");
        assert!(!input.rows_step(false), "перший рядок");
        assert!(input.rows_step(true) && input.rows_step(true));
        assert_eq!(input.cursor, input.value.end());
        // Рух убік колонку забуває.
        input.handle_key(&Keystroke::parse("left").unwrap());
        assert!(input.rows_step(false) && input.rows_step(false));
        assert_eq!(input.value.before(input.cursor), "echo one ");
        // Один рядок, хоч і перенесений, стрілок не бере.
        let mut long = laid(&"x".repeat(500), 4, 40);
        assert!(rows(&long).len() > 10 && !long.rows_step(false) && !long.rows_step(true));
    }

    /// Рядок переносу: за його останнім знаком курсора нема — там уже
    /// наступний рядок екрана.
    #[test]
    fn рух_по_перенесеному() {
        let mut input = laid("x\nabcdefghijklmno", 0, 11);
        input.rows_click((1, 30));
        assert_eq!(input.value.before(input.cursor), "x\nabcdefghi");
        assert!(input.rows_step(true));
        assert_eq!(input.value.before(input.cursor), "x\nabcdefghijklmno");
        assert!(input.rows_step(false));
        assert_eq!(input.value.before(input.cursor), "x\nabcdefghi");
    }

    /// Довга команда без переводів: переноситься, щойно не влазить, і миша в
    /// перенесеному бере свій знак, а скопійоване переводів не має.
    #[test]
    fn довгий_рядок_переноситься() {
        let mut input = laid("abcdefghijklmnopqrst", 4, 11);
        assert_eq!(rows(&input), ["abcdef", "ghijklmnop", "qrst"]);
        assert!(!input.fits(20) && input.fits(21));
        input.click_at(Place::Rows(1, 2));
        assert_eq!(input.value.before(input.cursor), "abcdefgh");
        input.rows_mark((0, 8), (2, 2));
        assert_eq!(input.marked_text().as_deref(), Some("efghijklmnopqr"));
        // Курсор за останнім знаком стоїть на вільній колонці того самого рядка.
        let input = laid("abcdefghijklmnop", 4, 11);
        assert_eq!((rows(&input).len(), input.cursor_column()), (2, 10));
    }

    /// Миша позначає через рядки, і переводи рядка — справжні.
    #[test]
    fn позначене_через_рядки() {
        let mut input = laid("echo one\necho two\necho three", 4, 40);
        input.rows_mark((0, 9), (2, 4));
        assert_eq!(input.marked_text().as_deref(), Some("one\necho two\necho"));
        input.rows_mark((2, 4), (0, 9));
        assert_eq!(input.marked_text().as_deref(), Some("one\necho two\necho"));
        // Відступ — ще не текст; нижче за останній рядок — він сам.
        input.rows_mark((0, 1), (7, 99));
        assert_eq!(input.marked_text().as_deref(), Some("echo one\necho two\necho three"));
    }

    /// Слово й рядок кліком, у полі на один рядок теж.
    #[test]
    fn слово_під_мишею() {
        let word = |c: char| c.is_alphanumeric();
        let mut input = laid("echo one\ncat файл.txt", 4, 40);
        assert!(input.mark_clicked(Place::Rows(1, 5), 2, word));
        assert_eq!(input.marked_text().as_deref(), Some("файл"));
        assert!(!input.mark_clicked(Place::Rows(1, 3), 2, word), "пропуск");
        assert!(input.mark_clicked(Place::Rows(0, 5), 3, word));
        assert_eq!(input.marked_text().as_deref(), Some("echo one"));
        let mut input = Input::new("echo one", 40);
        assert!(input.mark_clicked(Place::Line(6), 2, word));
        assert_eq!(input.marked_text().as_deref(), Some("one"));
    }

    /// Велика вставка: видиме йде за курсором, колесо його від курсора відводить,
    /// а рух повертає.
    #[test]
    fn видиме_йде_за_курсором() {
        let text: Vec<String> = (0..5000).map(|n| format!("echo {n}")).collect();
        let mut input = laid(&text.join("\n"), 4, 40);
        assert_eq!(input.rows_laid(4, 40), 5000);
        assert_eq!(input.rows_view(15), 4985);
        assert!(input.rows_scroll(-100));
        assert_eq!(input.rows_view(15), 4885);
        assert!(!input.rows_scroll(0));
        // Клік видимого не рушає, хоч курсор був поза ним.
        input.rows_click((3, 2));
        assert_eq!(input.rows_view(15), 4885);
        assert!(input.rows_step(true));
        assert_eq!(input.rows_view(15), 4885);
        input.handle_key(&Keystroke::parse("home").unwrap());
        assert_eq!(input.rows_view(15), 0);
        // Поменшало — порожнього місця під текстом нема.
        input.set_value_at("a\nb\nc", 5);
        input.rows_laid(4, 40);
        assert_eq!(input.rows_view(15), 0);
    }
}
