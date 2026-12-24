//! Меню Format редактора (`create_format_menu`, `editmenu.c:191`): Insert
//! literal, Insert date/time, Format paragraph, Sort, Paste output of.
//! Команди виконує Opsbox на своєму хості, у каталозі активної панелі.

use std::ops::Range;

use super::*;

/// `TAB_SIZE` форматування абзацу.
const TAB_SIZE: usize = 8;
/// `stop_format_chars` MC за замовчуванням (`setup.c`): рядок, що з них
/// починається, — межа абзацу.
const STOP_FORMAT_CHARS: &str = "-+*\\,.;:&>";

impl McShell {
    /// Ctl-q (`edit_insert_literal_cmd`): «Insert literal» / «Press any key:».
    pub(crate) fn editor_insert_literal(&mut self, _: &EditorInsertLiteral, _w: &mut Window, cx: &mut Context<Self>) {
        if self.active_editor().is_none() {
            return;
        }
        self.show_dialog(crate::messages::InsertLiteralDialog::new());
        cx.notify();
    }

    /// `CK_Date` (`edit.c:4000`): дата й час `strftime ("%c")` у курсор.
    pub(crate) fn editor_date(&mut self, _: &EditorDate, window: &mut Window, cx: &mut Context<Self>) {
        let now = local_time_c();
        if let Some(state) = self.active_editor_mut() {
            state.insert_text(&now, true, window, cx);
        }
    }

    /// Alt-p (`format_paragraph (edit, TRUE)`): абзац під кареткою —
    /// переносами по `word_wrap_line_length`.
    pub(crate) fn editor_paragraph_format(&mut self, _: &EditorParagraphFormat, _w: &mut Window, cx: &mut Context<Self>) {
        let width = self.conf.config().editor.word_wrap_line_length as usize;
        let Some(state) = self.active_editor_mut() else {
            return;
        };
        let line = state.caret_pos(cx).row;
        let text = state.text(cx);
        if let Some((range, formatted)) = format_paragraph(&text, line as usize, width) {
            state.replace(range, &formatted, cx);
        }
        cx.notify();
    }

    /// Alt-t (`edit_sort_cmd`): блок — через `sort` з опціями людини.
    pub(crate) fn editor_sort(&mut self, _: &EditorSort, _w: &mut Window, cx: &mut Context<Self>) {
        let has_block = match self.active_editor() {
            Some(state) => state.block_range(cx).is_some(),
            None => return,
        };
        if !has_block {
            self.modals.error("You must first highlight a block of text");
            cx.notify();
            return;
        }
        self.modals.show(crate::input_dialog::InputDialog::new("Run sort", "Enter sort options (see sort(1) manpage) separated by whitespace:".into(), self.history_input("", 40, "mc.edit.sort"), |this, value, _, cx| {
            this.editor_sort_done(value, cx);
        }).boxed());
        cx.notify();
    }

    /// Блок у тимчасовий файл на хості, `sort ОПЦІЇ файл`, вивід — на місце
    /// блоку. Вертикальний блок і шматки: видаляються самі шматки, вивід
    /// стає на місце першого (MC вставляє його в рядок курсора,
    /// `editcmd.c:541`); текст між шматками лишається.
    pub(crate) fn editor_sort_done(&mut self, options: String, cx: &mut Context<Self>) {
        let Some((ranges, text)) = self.active_editor().and_then(|state| {
            let ranges = state.mark_ranges(cx);
            (!ranges.is_empty()).then_some(())?;
            Some((ranges, state.block_bytes(cx)?))
        }) else {
            return;
        };
        let cwd = self.local_dir(self.active);
        self.call_result(self.screen_target(), crate::call::Call::action().wait(),
            move |host| async move {
                // Блок — копія вікна, яку відпускає кінець виклику (EN-4.4).
                let file = host.temp_copy(std::ffi::OsStr::new("mcedit.block"), &text, false).await?;
                let command = format!("sort {options} {}", quote_path(file.path()));
                host.launch().capture(&command, &cwd).await
            },
            move |this, result, cx| {
                // Збій виклику — з причиною, а не лише тексом MC (CE-3.1).
                let Some(result) = result.or(|err| {
                    this.modals.error(format!("Cannot execute sort command\n{err}"));
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                let error = match result {
                    (stdout, _, Some(0)) => {
                        if let Some(state) = this.active_editor_mut() {
                            state.replace_output(ranges, stdout, cx);
                        }
                        return;
                    }
                    // `system` повертає 127, коли команду не знайдено.
                    (_, _, Some(127)) => "Cannot execute sort command".to_string(),
                    (_, _, code) => format!("Sort returned non-zero: {} ", code.unwrap_or(-1)),
                };
                this.modals.error(error);
            },
            cx,
        );
    }

    /// Alt-u (`edit_ext_cmd`): вивід команди — у курсор.
    pub(crate) fn editor_external_command(&mut self, _: &EditorExternalCommand, _w: &mut Window, cx: &mut Context<Self>) {
        if self.active_editor().is_none() {
            return;
        }
        self.modals.show(crate::input_dialog::InputDialog::new("Paste output of external command", "Enter shell command(s):".into(), self.history_input("", 40, "mc.edit.paste-extcmd"), |this, value, window, cx| {
            this.editor_external_command_done(value, window, cx);
        }).boxed());
        cx.notify();
    }

    pub(crate) fn editor_external_command_done(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        if command.trim().is_empty() {
            return;
        }
        let cwd = self.local_dir(self.active);
        self.call_result_in(self.screen_target(), crate::call::Call::action().wait(),
            move |host| async move { host.launch().capture(&command, &cwd).await },
            move |this, result, window, cx| match result.or(|err| {
                this.modals.error(format!("Cannot execute external command\n{err}"));
                crate::call::Handled::Shown
            }) {
                Some((stdout, _, Some(0))) => {
                    let after = this.conf.config().editor.cursor_after_inserted_block;
                    if let Some(state) = this.active_editor_mut() {
                        state.insert_output(stdout, after, window, cx);
                    }
                }
                Some(_) => {
                    this.modals.error("Cannot execute external command");
                }
                None => {}
            },
            window,
            cx,
        );
    }
}

/// Шлях для `sh -c`: в одинарних лапках.
fn quote_path(path: &std::path::Path) -> String {
    mc_paths::shell::quote(&path.to_string_lossy())
}

/// `keycode_to_cntrl` (`lib/util.c:1158`): Ctl-знак і Tab, Enter — як є;
/// `@`…`_` і `a`…`z` — їхні керувальні знаки; `?` — DEL; решта — нічого.
pub(crate) fn keycode_to_cntrl(keystroke: &gpui::Keystroke) -> Option<char> {
    // Alt чи Win — нічого: перша перевірка MC відкидає код з бітами поза
    // `KEY_M_CTRL | 0x7f` (`lib/util.c:1161`, R-148).
    if keystroke.modifiers.alt || keystroke.modifiers.platform {
        return None;
    }
    let named = match keystroke.key.as_str() {
        "tab" => Some('\t'),
        "enter" => Some('\n'),
        // Esc (0x1b) `keycode_to_cntrl` MC не перекладає ні в що (`ch < 0x1b`
        // хибне): діалог закривається без вставки; ESC — через Ctl-[ (R-192).
        _ => None,
    };
    if let Some(ch) = named {
        return Some(ch);
    }
    let mut chars = keystroke.key.chars();
    let (Some(key), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if keystroke.modifiers.control {
        return key.is_ascii().then(|| char::from(key as u8 & 0x1f));
    }
    let ch = keystroke.key_char.as_deref().and_then(|s| s.chars().next()).unwrap_or(key);
    match ch {
        '@'..='_' => Some(char::from(ch as u8 - b'@')),
        'a'..='z' => Some(char::from(ch as u8 - b'`')),
        '?' => Some('\u{7f}'),
        _ => None,
    }
}

/// `strftime ("%c")` у місцевому часі, як `FMT_LOCALTIME_CURRENT`, у локалі
/// часу людини (`LC_TIME` з оточення), як MC. Локаль — лише цього потоку
/// (`uselocale`): глобальний `setlocale` у багатопотоковому процесі
/// небезпечний (codeReview261006-1100 WGF #37).
fn local_time_c() -> String {
    // SAFETY: `time`, `localtime_r` і `strftime` пишуть лише в наші буфери;
    // локаль, створена `newlocale`, звільняється після повернення старої.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        let locale = libc::newlocale(libc::LC_TIME_MASK, c"".as_ptr(), std::ptr::null_mut());
        let previous = if locale.is_null() { std::ptr::null_mut() } else { libc::uselocale(locale) };
        let mut buf = [0u8; 256];
        let len = libc::strftime(buf.as_mut_ptr().cast(), buf.len(), c"%c".as_ptr(), &tm);
        if !locale.is_null() {
            libc::uselocale(previous);
            libc::freelocale(locale);
        }
        String::from_utf8_lossy(&buf[..len]).into_owned()
    }
}

/// `format_paragraph (edit, TRUE)` (`format.c:469`): абзац навколо рядка
/// `line` — від порожнього рядка чи рядка зі `STOP_FORMAT_CHARS` до такого ж,
/// переноси — по `width` колонок. Спільний відступ усіх рядків абзацу
/// лишається. `None` — форматувати нічого.
fn format_paragraph(text: &str, line: usize, width: usize) -> Option<(Range<usize>, String)> {
    if width < 2 {
        return None;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let blank = |i: usize| lines[i].chars().all(|c| c == ' ' || c == '\t');
    let bad_start = |i: usize| {
        let body = lines[i].trim_start_matches([' ', '\t']).as_bytes();
        match body.first() {
            // `...` і `---` — не межа.
            Some(b'.') => !body.starts_with(b"..."),
            Some(b'-') => !body.starts_with(b"---"),
            Some(c) => STOP_FORMAT_CHARS.as_bytes().contains(c),
            None => false,
        }
    };
    if line >= lines.len() || blank(line) {
        return None;
    }
    let mut first = 0;
    for i in (0..line).rev() {
        if blank(i) || bad_start(i) {
            first = i + 1;
            break;
        }
    }
    let mut last = lines.len() - 1;
    for i in line + 1..lines.len() {
        if blank(i) || bad_start(i) {
            last = i - 1;
            break;
        }
    }
    // `test_indent`: відступ — лише якщо однаковий у всіх рядках абзацу.
    fn indent_of(s: &str) -> (&str, usize) {
        let body = s.trim_start_matches([' ', '\t']);
        let lead = s.strip_suffix(body).unwrap_or_default();
        (lead, columns(lead))
    }
    let (lead, indent) = indent_of(lines[first]);
    let indent = if indent > 0 && (first + 1..=last).all(|i| indent_of(lines[i]).1 == indent) { indent } else { 0 };
    // `get_paragraph`: рядки абзацу — без відступу, якщо він спільний.
    let mut t: Vec<char> = Vec::new();
    for (k, i) in (first..=last).enumerate() {
        if k > 0 {
            t.push('\n');
        }
        let body = if indent > 0 { lines[i].trim_start_matches([' ', '\t']) } else { lines[i] };
        t.extend(body.chars());
    }
    let size = t.len();
    t.push('\n');
    format_this(&mut t, size, width.saturating_sub(indent).max(2));
    let body: String = t[..size].iter().collect();
    let formatted = if indent > 0 {
        body.split('\n').map(|l| format!("{lead}{l}")).collect::<Vec<_>>().join("\n")
    } else {
        body
    };
    let start: usize = lines[..first].iter().map(|l| l.len() + 1).sum();
    let end = start + lines[first..=last].iter().map(|l| l.len() + 1).sum::<usize>() - 1;
    (text.get(start..end) != Some(formatted.as_str())).then_some((start..end, formatted))
}

/// Колонки рядка відступу: таб — до наступної кратної `TAB_SIZE`.
fn columns(lead: &str) -> usize {
    lead.chars().fold(0, |x, c| if c == '\t' { x + TAB_SIZE - x % TAB_SIZE } else { x + 1 })
}

fn whitespace(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// `format_this`: переводи рядків стають пробілами, а пробіл перед словом,
/// що не вміщується в `ww` колонок, — переводом рядка. `t[size]` — `\n`.
fn format_this(t: &mut [char], size: usize, ww: usize) {
    for c in t[..size].iter_mut() {
        if *c == '\n' {
            *c = ' ';
        }
    }
    let mut q = 0;
    loop {
        q = line_pixel_length(t, q, ww);
        if q > size || t[q] == '\n' {
            break;
        }
        let next = match word_start(t, q, size) {
            Some(p) => Some(p),
            // Слово від самого початку рядка — довше за рядок: до його кінця.
            None => next_word_start(t, q, size),
        };
        let Some(next) = next else {
            break;
        };
        q = next;
        if q != 0 {
            t[q - 1] = '\n';
        }
    }
}

/// `line_pixel_length`: індекс першого знака від `b`, що вже не вміщується
/// в `l` колонок, або `\n`.
fn line_pixel_length(t: &[char], mut b: usize, l: usize) -> usize {
    let (mut x, mut step) = (0, 0);
    loop {
        b += step;
        step = 1;
        let xn = match t.get(b) {
            None | Some('\n') => return b,
            Some('\t') => x + TAB_SIZE - x % TAB_SIZE,
            Some(&c) => x + mc_text::display_width(&c.to_string()).max(1),
        };
        x = xn;
        if xn > l {
            return b;
        }
    }
}

fn next_word_start(t: &[char], q: usize, size: usize) -> Option<usize> {
    let mut saw_ws = false;
    for (i, &c) in t.iter().enumerate().take(size).skip(q) {
        match c {
            '\n' => return None,
            ' ' | '\t' => saw_ws = true,
            _ if saw_ws => return Some(i),
            _ => {}
        }
    }
    None
}

fn word_start(t: &[char], q: usize, size: usize) -> Option<usize> {
    if whitespace(t[q]) {
        return next_word_start(t, q, size);
    }
    let mut i = q;
    loop {
        if i == 0 {
            return None;
        }
        let c = t[i - 1];
        if c == '\n' {
            return None;
        }
        if whitespace(c) {
            return Some(i);
        }
        i -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(text: &str, line: usize, width: usize) -> String {
        match format_paragraph(text, line, width) {
            Some((range, new)) => format!("{}{new}{}", text.get(..range.start).unwrap_or_default(), text.get(range.end..).unwrap_or_default()),
            None => text.to_string(),
        }
    }

    #[test]
    fn переносить_по_ширині() {
        assert_eq!(fmt("aaa bbb ccc ddd", 0, 8), "aaa bbb\nccc ddd");
    }

    #[test]
    fn зливає_короткі_рядки() {
        assert_eq!(fmt("aaa\nbbb\nccc", 1, 72), "aaa bbb ccc");
    }

    #[test]
    fn абзац_до_порожнього_рядка() {
        assert_eq!(fmt("x y\n\naaa\nbbb\n\nz w", 2, 72), "x y\n\naaa bbb\n\nz w");
    }

    #[test]
    fn рядок_зі_стоп_знаком_межа() {
        assert_eq!(fmt("aaa\nbbb\n- item\nccc", 0, 72), "aaa bbb\n- item\nccc");
    }

    #[test]
    fn спільний_відступ_лишається() {
        assert_eq!(fmt("    aaa bbb\n    ccc ddd", 0, 12), "    aaa bbb\n    ccc ddd");
        assert_eq!(fmt("    aaa\n    bbb", 0, 72), "    aaa bbb");
    }

    #[test]
    fn довге_слово_не_рветься() {
        assert_eq!(fmt("aaaaaaaaaaaa bb", 0, 5), "aaaaaaaaaaaa\nbb");
    }

    #[test]
    fn порожній_рядок_нічого() {
        assert!(format_paragraph("aaa\n\nbbb", 1, 72).is_none());
    }

    #[test]
    fn керувальні_знаки() {
        let k = |s: &str| keycode_to_cntrl(&gpui::Keystroke::parse(s).unwrap());
        assert_eq!(k("ctrl-a"), Some('\u{1}'));
        assert_eq!(k("a"), Some('\u{1}'));
        assert_eq!(k("tab"), Some('\t'));
        assert_eq!(k("1"), None);
        assert_eq!(k("escape"), None, "Esc нічого не вставляє, як у MC");
        assert_eq!(k("ctrl-["), Some('\u{1b}'));
        assert_eq!(k("alt-a"), None, "Alt-літера — нічого, як у MC (R-148)");
        assert_eq!(k("alt-h"), None);
    }
}
