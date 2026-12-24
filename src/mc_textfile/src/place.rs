//! Місце у файлі (SPEC first-stage-edit FS-1.1): рядок файла й стовпець у
//! рядку файла. Окремий тип, а не `TextPos`: великий файл показує вікно, і
//! рядок буфера там — не рядок файла. Переводить між ними лише вікно файла.

/// Стовпець у рядку файла в одиниці того, кому він потрібен (FO-3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileColumn {
    /// Знаки від початку рядка: `Get edit-col`, позиція запиту відкриття.
    Char(usize),
    /// Байти UTF-8 від початку рядка: lscode (LC-5.1).
    Byte(usize),
    /// Знакомісця від початку рядка: колонка `filepos` (B-125).
    Screen(usize),
}

/// Одиниця стовпця, яку просить той, хто бере місце.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnUnit {
    Char,
    Byte,
    /// Знакомісця з табуляцією до зупинки через стільки знакомісць — як
    /// `curs_col` MC і `at_screen` редактора (screen-state SS-1.3, R-49).
    Screen(usize),
}

/// Місце у файлі: рядок файла з нуля і стовпець у ньому.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilePlace {
    pub line: u64,
    pub column: FileColumn,
}

impl FilePlace {
    /// Рядок з 1 (`файл:42`) і знак з 0.
    pub fn at_line(line: u64, column: usize) -> Self {
        Self { line: line.saturating_sub(1), column: FileColumn::Char(column) }
    }

    /// Початок рядка з нуля.
    pub fn line_start(line: u64) -> Self {
        Self { line, column: FileColumn::Char(0) }
    }

    /// Рядок з 1.
    pub fn line_number(&self) -> u64 {
        self.line + 1
    }

    /// Стовпець у знаках у рядку `text`, з якого відрізано `cut` знаків і
    /// `cut_bytes` байтів (перший рядок вікна посеред рядка файла; інакше
    /// нулі). Місце в межах відрізаного — початок `text`. Знакомісця
    /// рахуються з табуляцією до зупинки через `tab` (SS-1.3).
    pub fn char_in(&self, text: &str, cut: usize, cut_bytes: usize, tab: usize) -> usize {
        match self.column {
            FileColumn::Char(column) => column.saturating_sub(cut),
            FileColumn::Byte(byte) => {
                let byte = byte.saturating_sub(cut_bytes);
                text.char_indices().take_while(|(at, _)| *at < byte).count()
            }
            FileColumn::Screen(screen) => {
                let byte = crate::column::byte_at_screen(text, crate::column::ScreenCol::new(screen.saturating_sub(cut)), tab);
                text.char_indices().take_while(|(at, _)| *at < byte.get()).count()
            }
        }
    }

    /// Стовпець лежить у `text` — частині рядка файла після відрізаного
    /// початку (`cut` знаків, `cut_bytes` байтів), а не в відрізаному
    /// початку і не за кінцем `text`, коли рядок триває далі (`whole` —
    /// рядок у `text` скінчився). Вікно файла так вирішує, чи місце з
    /// колонкою в ньому (SPEC file-screen-query FQ-2.3).
    pub fn within(&self, text: &str, cut: usize, cut_bytes: usize, tab: usize, whole: bool) -> bool {
        match self.column {
            FileColumn::Char(column) => column >= cut && (whole || column - cut <= text.chars().count()),
            FileColumn::Byte(byte) => byte >= cut_bytes && (whole || byte - cut_bytes <= text.len()),
            FileColumn::Screen(screen) => {
                screen >= cut && (whole || screen - cut <= crate::column::screen_col(text, crate::column::ByteCol::at(text.len()), tab).get())
            }
        }
    }

    /// Скільки байтів файла щонайменше від початку рядка до стовпця: байти —
    /// точно, знаки й знакомісця — оцінкою знизу для знаків (знак займає
    /// щонайменше байт). Ціль переходу поза вікно до колонки (FQ-2.3).
    pub fn bytes_hint(&self) -> u64 {
        match self.column {
            FileColumn::Char(column) | FileColumn::Byte(column) | FileColumn::Screen(column) => column as u64,
        }
    }
}

/// Стовпець знака `column` рядка `text` в одиниці `unit`, з відрізаним
/// початком рядка (`cut` знаків і `cut_bytes` байтів).
pub fn column_of(text: &str, column: usize, unit: ColumnUnit, cut: usize, cut_bytes: usize) -> FileColumn {
    match unit {
        ColumnUnit::Char => FileColumn::Char(cut + column),
        ColumnUnit::Byte => FileColumn::Byte(cut_bytes + text.char_indices().nth(column).map_or(text.len(), |(at, _)| at)),
        ColumnUnit::Screen(tab) => {
            let byte = text.char_indices().nth(column).map_or(text.len(), |(at, _)| at);
            FileColumn::Screen(cut + crate::column::screen_col(text, crate::column::ByteCol::at(byte), tab).get())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn стовпець_туди_й_назад() {
        let text = "аб\tв";
        assert_eq!(column_of(text, 2, ColumnUnit::Byte, 0, 0), FileColumn::Byte(4));
        assert_eq!(column_of(text, 2, ColumnUnit::Char, 5, 9), FileColumn::Char(7));
        assert_eq!(column_of(text, 2, ColumnUnit::Byte, 5, 9), FileColumn::Byte(13));
        let place = FilePlace { line: 3, column: FileColumn::Byte(13) };
        assert_eq!(place.char_in(text, 5, 9, 8), 2);
        let place = FilePlace { line: 3, column: FileColumn::Char(7) };
        assert_eq!(place.char_in(text, 5, 9, 8), 2);
        // Місце у відрізаному початку — початок тексту вікна.
        assert_eq!(FilePlace { line: 0, column: FileColumn::Char(3) }.char_in(text, 5, 9, 8), 0);
    }
    #[test]
    fn знакомісце_з_табуляцією_туди_й_назад() {
        // Каретка на `foo` у `\t\tfoo`: знакомісце 16, як `curs_col` MC.
        let text = "\t\tfoo";
        assert_eq!(column_of(text, 2, ColumnUnit::Screen(8), 0, 0), FileColumn::Screen(16));
        let place = FilePlace { line: 0, column: FileColumn::Screen(16) };
        assert_eq!(place.char_in(text, 0, 0, 8), 2);
    }

    /// FQ-2.3, R-140: колонка в відрізаному початку чи за кінцем шматка
    /// рядка, що триває, — не у вікні; рядок, що скінчився, бере будь-яку.
    #[test]
    fn колонка_в_шматку_рядка() {
        let text = "абв";
        let char_at = |column| FilePlace { line: 0, column: FileColumn::Char(column) };
        assert!(char_at(12).within(text, 10, 20, 8, false));
        assert!(char_at(13).within(text, 10, 20, 8, false));
        assert!(!char_at(14).within(text, 10, 20, 8, false));
        assert!(char_at(14).within(text, 10, 20, 8, true));
        assert!(!char_at(9).within(text, 10, 20, 8, true));
        let byte_at = |byte| FilePlace { line: 0, column: FileColumn::Byte(byte) };
        assert!(byte_at(26).within(text, 10, 20, 8, false));
        assert!(!byte_at(27).within(text, 10, 20, 8, false));
        assert!(!byte_at(19).within(text, 10, 20, 8, false));
        let screen_at = |screen| FilePlace { line: 0, column: FileColumn::Screen(screen) };
        assert!(screen_at(9).within("\tx", 0, 0, 8, false));
        assert!(!screen_at(10).within("\tx", 0, 0, 8, false));
        assert_eq!(char_at(450_000).bytes_hint(), 450_000);
    }
}
