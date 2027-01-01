//! Prompt (SPEC §37 SH-7; bigjob entities EN-11): рядок з історією й
//! доповненням у двох режимах — команда або відповідь на питання Run. Enter
//! — Run, простий `cd` — панель; історія, підстановки, доповнення від bash.

use super::*;

/// Prompt вікна: рядок, історія bash валізи, доповнення, що чекає, і поле
/// відповіді на питання Run. Частина вікна, а не сесії: скидання сесії
/// знімає доповнення й питання, а рядок і історія лишаються.
pub(crate) struct Prompt {
    line: Input,
    /// Історія — історія bash валізи (I-15.8).
    history: Vec<String>,
    history_pos: usize,
    /// Набране до першого Alt-p: Alt-n за останнім записом повертає.
    typed: String,
    /// Запит доповнення, що йде (SH-7.2). Доповнення, що чекає вибору,
    /// несе продовження списку, а не поле (DC-1.9, R-128).
    completion_task: Option<gpui::Task<()>>,
    /// Enter над Parent shell, що чекає відповіді про повноту рядка (PT-4.8):
    /// новий Enter кидає попередній, тож рядок не запускається двічі. Те
    /// саме для Enter над Shell (`shell_enter`).
    pub(crate) enter_task: Option<gpui::Task<()>>,
    /// Рядок і курсор після першого Tab без `complete_show_all`: другий Tab
    /// на тому самому рядку показує список (`input_complete`, DO_QUERY).
    completion_tabbed: Option<(String, usize)>,
    /// Поле відповіді на питання Run на місці Prompt і питання, для якого
    /// воно (Run, текст, secret).
    answer: Input,
    answer_key: Option<(u64, String, bool)>,
    /// Стани рядка до правок — для Ctl-_ (`undo` readline, B-120).
    undo: Vec<(String, usize)>,
    /// Останній Alt-.: запис історії, звідки вставлено слово, і де воно в
    /// рядку (початок і довжина в знаках) — повтор бере ранішу команду.
    yank_arg: Option<(usize, usize, usize)>,
    /// Ctl-r, що йде (`reverse-search-history`).
    search: Option<HistorySearch>,
    /// Набране наперед, уже поставлене на початок рядка: наступна подія
    /// `typeahead` (набране, поки Pult ще не знав про вільний Shell) стає
    /// після нього, а не перед ним (R-103).
    typeahead: String,
    /// Остання вставка кількох рядків: рядок до неї і рядок після. Esc
    /// повертає перший, поки рядок — другий (SH-7.8, R-122).
    pasted: Option<((String, usize), String)>,
}

/// Рядок, який Prompt віддав Enter (SPEC prompt-commitment PC-1): власність
/// Prompt, доки не прийде один із кінців — `Prompt::done` чи
/// `Prompt::refused`. Створює лише `Prompt::give`.
#[must_use = "відданий рядок мусить отримати кінець: Prompt::done чи Prompt::refused"]
pub(crate) struct Given {
    line: String,
    ended: bool,
}

impl Given {
    /// Рядок, як його набрано: так він іде bash.
    pub(crate) fn line(&self) -> &str {
        &self.line
    }

    /// Рядок без пробілів по краях — для перевірок Pult (`exit`, `cd`).
    pub(crate) fn trimmed(&self) -> &str {
        self.line.trim()
    }
}

impl Drop for Given {
    fn drop(&mut self) {
        if !self.ended {
            log::warn!("prompt: відданий рядок зник без кінця: {:?}", self.line);
        }
    }
}

/// Пошук в історії Ctl-r: що шукаємо, знайдений запис і рядок до пошуку.
struct HistorySearch {
    query: String,
    found: Option<usize>,
    failed: bool,
    saved: (String, usize),
}

/// Скільки станів рядка пам'ятає Ctl-_.
const UNDO_LIMIT: usize = 100;

impl Default for Prompt {
    fn default() -> Self {
        Self {
            line: Input::new("", 200),
            history: Vec::new(),
            history_pos: 0,
            typed: String::new(),
            completion_task: None,
            enter_task: None,
            completion_tabbed: None,
            answer: Input::new("", 200),
            answer_key: None,
            undo: Vec::new(),
            yank_arg: None,
            search: None,
            typeahead: String::new(),
            pasted: None,
        }
    }
}

impl Prompt {
    pub(crate) fn line(&self) -> &Input {
        &self.line
    }

    pub(crate) fn line_mut(&mut self) -> &mut Input {
        &mut self.line
    }

    pub(crate) fn set_completion_task(&mut self, task: Option<gpui::Task<()>>) {
        self.completion_task = task;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.line.value().is_empty()
    }

    /// Набране наперед (SL-5.8): лише текст на початок рядка — керуючі
    /// послідовності й знаки викинуто, CR і LF — переводи рядка, кінцевий
    /// перевід відкинуто. Нічого не виконується без Enter. Рядок, що досі
    /// починається з набраного наперед попередньої події, отримує новий
    /// текст після нього: набране раніше лишається попереду (R-103).
    pub(crate) fn prepend_typeahead(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' | '\n' => {
                    // CRLF — один перевід.
                    if c == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    out.push('\n');
                }
                // Керуючі послідовності за ECMA-48 (SL-5.8): CSI — байти
                // параметрів і проміжні (0x20–0x3F), тоді один завершальний
                // (0x40–0x7E): стрілки, `\e[3~`, межі вставки, послідовності
                // мосту; SS3 і `ESC` + знак — ще один знак. Текст після них
                // лишається.
                '\x1b' => match chars.next() {
                    Some('[') => {
                        while chars.next_if(|n| ('\x20'..='\x3f').contains(n)).is_some() {}
                        chars.next_if(|n| ('\x40'..='\x7e').contains(n));
                    }
                    Some('O') => {
                        chars.next();
                    }
                    _ => {}
                },
                c if c.is_control() => {}
                c => out.push(c),
            }
        }
        while out.ends_with('\n') {
            out.pop();
        }
        if out.is_empty() {
            return;
        }
        let before = self.snapshot();
        let line = self.line.value().to_string();
        let (head, rest) = match line.strip_prefix(self.typeahead.as_str()) {
            Some(rest) if !self.typeahead.is_empty() => (format!("{}{out}", self.typeahead), rest.to_string()),
            _ => (out, line),
        };
        self.line.set_value_at(format!("{head}{rest}"), head.chars().count());
        self.typeahead = head;
        self.remember(before);
    }

    /// Набір у рядку: запит доповнення, що йде, — геть (SH-7.4).
    pub(crate) fn typed_key(&mut self, keystroke: &gpui::Keystroke) -> bool {
        let before = self.snapshot();
        let taken = self.line.handle_key(keystroke);
        if taken {
            self.completion_task = None;
            self.remember(before);
        }
        self.yank_arg = None;
        taken
    }

    fn snapshot(&self) -> (String, usize) {
        (self.line.value().to_string(), self.line.cursor())
    }

    /// Рядок змінився — його попередній стан стає кроком Ctl-_.
    fn remember(&mut self, before: (String, usize)) {
        if before.0 != self.line.value() {
            self.undo.push(before);
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
        }
    }

    /// Правка рядка readline (B-120): Ctl-w, Ctl-u, Ctl-t, Alt-t,
    /// Alt-u, Alt-l, Alt-c.
    pub(crate) fn readline(&mut self, op: mc_widget::Readline) {
        let before = self.snapshot();
        if self.line.readline(op) {
            self.completion_task = None;
            self.remember(before);
        }
        self.yank_arg = None;
    }

    /// Ctl-_ (`undo`): рядок до останньої правки.
    /// Є що відкотити: undo діє й на спорожнілому рядку, — інакше правку,
    /// що його спорожнила, не повернути (DR-527).
    fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    fn undo(&mut self) {
        if let Some((value, cursor)) = self.undo.pop() {
            self.line.set_value_at(value, cursor);
            self.completion_task = None;
        }
        self.yank_arg = None;
    }

    /// Alt-. (`yank-last-arg`): останнє слово попередньої команди на місце
    /// курсора; повтор одразу після — слово ще ранішої замість вставленого.
    pub(crate) fn yank_last_arg(&mut self) {
        let cursor = self.line.cursor();
        let (from, start, len) = match self.yank_arg {
            Some((index, start, len)) if start + len == cursor => (index, start, len),
            _ => (self.history.len(), cursor, 0),
        };
        let Some((index, word)) = (0..from).rev().find_map(|index| last_word(&self.history[index]).map(|word| (index, word))) else {
            return;
        };
        let before = self.snapshot();
        let mut chars: Vec<char> = self.line.value().chars().collect();
        let end = (start + len).min(chars.len());
        let inserted: Vec<char> = word.chars().collect();
        let count = inserted.len();
        chars.splice(start.min(end)..end, inserted);
        self.line.set_value_at(chars.into_iter().collect::<String>(), start + count);
        self.remember(before);
        self.yank_arg = Some((index, start, count));
    }

    /// Ctl-r: початок пошуку чи наступний, ранішій збіг.
    pub(crate) fn search_history(&mut self) {
        let from = match &self.search {
            Some(search) => search.found.unwrap_or(self.history.len()),
            None => {
                self.search = Some(HistorySearch { query: String::new(), found: None, failed: false, saved: self.snapshot() });
                return;
            }
        };
        self.search_from(from);
    }

    /// Збіг рядка пошуку в записі, ранішому за `before`.
    fn search_from(&mut self, before: usize) {
        let Some(search) = self.search.as_mut() else { return };
        if search.query.is_empty() {
            return;
        }
        match (0..before.min(self.history.len())).rev().find(|index| self.history[*index].contains(&search.query)) {
            Some(index) => {
                search.found = Some(index);
                search.failed = false;
            }
            None => search.failed = true,
        }
    }

    /// Пошук Ctl-r на екрані: підпис і знайдений рядок.
    pub(crate) fn search_line(&self) -> Option<(String, String)> {
        let search = self.search.as_ref()?;
        let label = format!("({}reverse-i-search)`{}': ", if search.failed { "failed " } else { "" }, search.query);
        let found = search.found.and_then(|index| self.history.get(index)).cloned().unwrap_or_default();
        Some((label, found))
    }

    /// Пошук закінчено: знайдене стає рядком, курсор — у кінці.
    pub(crate) fn search_accept(&mut self) {
        let Some(search) = self.search.take() else { return };
        if let Some(found) = search.found.and_then(|index| self.history.get(index)).cloned() {
            self.line.set_value(found);
            self.undo.push(search.saved);
        }
    }

    /// Клавіша під час Ctl-r. `Some(true)` — взята пошуком, `None` — пошук
    /// прийнято, клавіша йде далі як звичайна.
    fn search_key(&mut self, keystroke: &gpui::Keystroke) -> Option<bool> {
        let search = self.search.as_mut()?;
        let m = &keystroke.modifiers;
        let plain = !m.control && !m.alt && !m.platform;
        let printable = keystroke.key_char.as_deref().filter(|c| c.chars().count() == 1 && !c.chars().next().is_some_and(char::is_control));
        match (m.control, keystroke.key.as_str()) {
            (false, "escape") | (true, "g") => {
                let (value, cursor) = std::mem::take(&mut search.saved);
                self.search = None;
                self.line.set_value_at(value, cursor);
                Some(true)
            }
            (true, "r") => {
                self.search_history();
                Some(true)
            }
            (false, "backspace") => {
                search.query.pop();
                self.search_from(self.history.len());
                Some(true)
            }
            _ if plain && printable.is_some() => {
                search.query.push_str(printable.unwrap_or_default());
                let from = search.found.map_or(self.history.len(), |index| index + 1);
                self.search_from(from);
                Some(true)
            }
            _ => {
                self.search_accept();
                None
            }
        }
    }

    /// `command_insert` (`command.c:326`), F-6.7, F-6.10: ім'я екранується
    /// `name_quote`, як у MC (інакше файл із пробілом або `$` ламає
    /// команду), і стає на місце курсора; `extra_space` — пробіл після.
    /// Ім'я — байтами: байт не в UTF-8 доходить до bash тим самим (PF-3.2,
    /// R-416).
    pub(crate) fn insert_name(&mut self, name: &std::ffi::OsStr, extra_space: bool) {
        if name.is_empty() {
            return;
        }
        self.search_accept();
        self.line.insert(&mc_paths::shell::name_quote(name.as_encoded_bytes()));
        if extra_space {
            self.line.insert(" ");
        }
    }

    /// Enter: рядок віддано бекенду (SPEC prompt-commitment PC-1.1). Prompt
    /// порожній, позиція історії — за останнім записом, як після Enter у
    /// readline. Рядок — як набраний (пробіл попереду — для `HISTCONTROL`
    /// людини, R-56); кінець йому дає лише Prompt (`done`, `refused`).
    pub(crate) fn give(&mut self) -> Option<Given> {
        let line = self.line.value().to_string();
        if line.trim().is_empty() {
            return None;
        }
        self.completion_task = None;
        self.history_pos = self.history.len();
        self.line.set_value("");
        self.undo.clear();
        self.yank_arg = None;
        Some(Given { line, ended: false })
    }

    /// Відданий рядок виконано чи взято функцією каталогу (PC-1.2).
    pub(crate) fn done(&mut self, mut given: Given) {
        given.ended = true;
    }

    /// Відданий рядок не виконано (PC-1.2): знову в полі, якщо поле
    /// порожнє, — нового набраного він не затирає.
    pub(crate) fn refused(&mut self, mut given: Given) {
        given.ended = true;
        if self.line.value().is_empty() {
            let line = std::mem::take(&mut given.line);
            let at = line.chars().count();
            self.line.set_value_at(line, at);
        }
    }

    /// Ctl-c у Prompt без позначеного (DR-451): набраний рядок відкинуто,
    /// як у bash, — без історії й без сигналу: бекенд вільний, переривати
    /// нічого.
    pub(crate) fn interrupt(&mut self) {
        self.search = None;
        self.completion_task = None;
        self.history_pos = self.history.len();
        self.line.set_value("");
        self.undo.clear();
        self.yank_arg = None;
    }

    /// Історія bash прийшла з Opsbox: поки людина гортає історію, позиція
    /// не скидається.
    pub(crate) fn set_history(&mut self, lines: Vec<String>) {
        let browsing = self.history_pos < self.history.len();
        self.history = lines;
        // Історія могла покоротшати (`history -c`): позиція — не за кінцем
        // (codeReview261006 WGF #78).
        if !browsing || self.history_pos > self.history.len() {
            self.history_pos = self.history.len();
        }
    }

    fn history_prev(&mut self) {
        if self.history_pos == 0 || self.history.is_empty() {
            return;
        }
        // Набране — у пам'ять перед першим кроком назад, як MC кладе його в
        // історію (`input.c:600`); Alt-n за останнім записом його повертає
        // (codeReview261006 WGF #79).
        if self.history_pos >= self.history.len() {
            self.typed = self.line.value().to_string();
        }
        self.history_pos = self.history_pos.min(self.history.len()) - 1;
        let value = self.history[self.history_pos].clone();
        self.line.set_value(value);
    }

    fn history_next(&mut self) {
        if self.history_pos + 1 >= self.history.len() {
            if self.history_pos < self.history.len() {
                let typed = std::mem::take(&mut self.typed);
                self.line.set_value(typed);
            }
            self.history_pos = self.history.len();
        } else {
            self.history_pos += 1;
            let value = self.history[self.history_pos].clone();
            self.line.set_value(value);
        }
    }

    /// Кнопка історії (`draw_history_button`, `input.c:109`): нема історії —
    /// нема кнопки; на найновішому — `^`, на найстаршому — `v`, посередині —
    /// `|`.
    pub(crate) fn history_button(&self) -> Option<char> {
        if self.history.is_empty() {
            None
        } else if self.history_pos >= self.history.len() {
            Some('^')
        } else if self.history_pos == 0 {
            Some('v')
        } else {
            Some('|')
        }
    }

    /// Run, чиє питання стоїть на місці Prompt (SH-8.8, EN-11.2): похідна —
    /// Prompt порожній, і шар каже, чиє питання перше.
    pub(crate) fn question(&self, shell: &crate::shelllayer::ShellLayer) -> Option<u64> {
        shell.question(self.is_empty())
    }

    /// Поле відповіді — під питання, що зараз на місці Prompt: інше питання
    /// — чисте поле, приховане для пароля. Інше — це й інший текст чи секрет
    /// того самого Run: `read -p User; read -s -p Password` дає два питання
    /// одного Run (codeReview261009 #11). Людина, що набирає, рядка не
    /// втрачає: поки рядок не порожній, питання на місці Prompt нема.
    pub(crate) fn follow_question(&mut self, shell: &crate::shelllayer::ShellLayer) {
        let key = self.question(shell).and_then(|id| {
            let (text, secret) = shell.runs.get(id)?.facts().open_question()?;
            Some((id, text.to_string(), secret))
        });
        if key == self.answer_key {
            return;
        }
        let secret = key.as_ref().is_some_and(|(_, _, secret)| *secret);
        self.answer_key = key;
        self.answer = if secret { Input::new("", 200).masked() } else { Input::new("", 200) };
    }

    pub(crate) fn answer(&self) -> &Input {
        &self.answer
    }

    pub(crate) fn answer_mut(&mut self) -> &mut Input {
        &mut self.answer
    }

    /// Скидання сесії (EN-11.4): доповнення й питання знімаються, рядок і
    /// історія лишаються.
    pub(crate) fn session_reset(&mut self) {
        self.completion_task = None;
        self.answer_key = None;
        self.answer = Input::new("", 200);
    }

    /// Клавіша питання на місці Prompt (SH-8.8) — у відповідь; Enter і Esc
    /// — прив'язки шару `question`.
    pub(crate) fn answer_key(&mut self, keystroke: &gpui::Keystroke) -> bool {
        self.answer.handle_key(keystroke)
    }

    /// Esc прибирає вставку кількох рядків (SH-7.8).
    /// Esc, поки доповнення рахується (SH-7.4): запит — геть, клавіша
    /// взята; відповідь, що прийде, застосовувати нікому.
    pub(crate) fn escape_completion(&mut self, keystroke: &gpui::Keystroke) -> bool {
        keystroke.key == "escape" && keystroke.modifiers == gpui::Modifiers::none() && self.completion_task.take().is_some()
    }

    /// Вставка в рядок; кілька рядків — запам'ятати, як було до неї (SH-7.8).
    pub(crate) fn paste(&mut self, text: &str) {
        let before = self.snapshot();
        self.line.paste(text);
        let after = self.line.value().to_string();
        let multiline = after.matches('\n').count() > before.0.matches('\n').count();
        self.pasted = multiline.then(|| (before.clone(), after));
        self.remember(before);
    }

    /// Esc прибирає вставку кількох рядків (SH-7.8): рядок — як до неї,
    /// кроком Ctl-_. Перевід рядка, що прийшов не вставкою (продовження
    /// неповної команди, запис історії), і вставку, після якої рядок
    /// правили, Esc не чіпає (R-122). Під Ctl-r Esc — пошуку: інакше вставка
    /// зникла б непомітно, схована за ним.
    pub(crate) fn escape_paste(&mut self, keystroke: &gpui::Keystroke) -> bool {
        if keystroke.key != "escape" || self.search.is_some() {
            return false;
        }
        let Some((before, after)) = self.pasted.take() else { return false };
        if self.line.value() != after {
            return false;
        }
        let now = self.snapshot();
        self.line.set_value_at(before.0, before.1);
        self.remember(now);
        true
    }

    /// I-15.3: друковані символи належать рядку, стрілки — панелі; рядок бере
    /// лише те, що він вставить, і команди `[input]` з Ctl і Alt, яких
    /// панель не бере. Набраний рядок бере ще Ctl-← / Ctl-→ (`WordLeft`,
    /// `WordRight` `[input]` MC) і Home / End (SH-7.10). Подальший набір
    /// скасовує доповнення (SH-7.4).
    pub(crate) fn command_key(&mut self, keystroke: &gpui::Keystroke) -> bool {
        if let Some(taken) = self.search_key(keystroke) {
            return taken;
        }
        // Клавіші readline — лише команди `Prompt*` keymap (DR-527): чого
        // keymap не дав, того Prompt не знає.
        let printable = keystroke.key_char.as_deref().is_some_and(|c| c.chars().count() == 1 && !c.chars().next().is_some_and(char::is_control));
        let m = &keystroke.modifiers;
        let plain = !m.control && !m.alt && !m.shift && !m.platform;
        // Sht з ←/→, Ctl-Sht з ←/→, Sht з Home/End — позначення
        // набраного (`[input]` MC, B-189); панель цих клавіш не має.
        let marking = m.shift && !m.alt && !m.platform && (matches!(keystroke.key.as_str(), "left" | "right") || (!m.control && matches!(keystroke.key.as_str(), "home" | "end")));
        let typed_motion = !self.is_empty()
            && ((m.control && !m.alt && !m.shift && matches!(keystroke.key.as_str(), "left" | "right")) || (plain && matches!(keystroke.key.as_str(), "home" | "end")) || marking);
        // Клавіша, яку має `[input]` keymap, — лише його команда і лише над
        // набраним рядком; на порожньому вона панелі (I-6.17, SPEC key-place
        // KP-5.1).
        if mc_widget::input_command(keystroke).is_some() {
            return !self.is_empty() && self.typed_key(keystroke);
        }
        let editing = matches!(keystroke.key.as_str(), "backspace" | "delete") || typed_motion || (printable && !m.control && !m.alt && !m.platform);
        editing && self.typed_key(keystroke)
    }
}

/// Останнє слово запису історії — для Alt-. (`yank-last-arg`, SPEC
/// prompt-commitment PC-4.5): клавіша readline, а не розширення історії.
fn last_word(line: &str) -> Option<String> {
    words(line).pop()
}

/// Слова запису історії, як їх ділить readline: пробіли поза лапками.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            word.push(c);
            escaped = false;
            continue;
        }
        match (quote, c) {
            (_, '\\') if quote != Some('\'') => {
                escaped = true;
                word.push(c);
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                word.push(c);
            }
            (Some(q), c) if c == q => {
                quote = None;
                word.push(c);
            }
            (None, c) if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Дія readline Prompt.
enum PromptOp {
    Edit(mc_widget::Readline),
    Undo,
    YankLastArg,
    Search,
}

impl McShell {
    /// Чи Prompt зараз відмовиться від дії, і її клавіша піде панелям: під
    /// Panels порожній рядок не бере ні правок readline (`prompt_readline`), ні
    /// руху, ні Tab, ні Enter.
    pub(crate) fn prompt_passes(&self, action: &dyn gpui::Action) -> bool {
        let name = action.name().rsplit("::").next().unwrap_or_default();
        self.input_layer().screen() == Some(crate::input::InputLayer::Panels)
            && self.prompt.is_empty()
            && self.prompt.search.is_none()
            && (name.starts_with("Prompt") || matches!(name, "Complete" | "CommandRun"))
    }

    /// Клавіша readline (B-120, SL-5.10). Під Panels її займає команда MC:
    /// діє, лише коли в Prompt щось набрано (чи йде Ctl-r), як Tab, інакше —
    /// команда MC тієї самої клавіші (SH-7.11). У Runs і на screen Shell
    /// команд MC на ній нема: там — як рядок bash у subshell MC, і на
    /// порожньому рядку теж (Ctl-r — пошук в історії, R-20).
    fn prompt_readline(&mut self, op: PromptOp, cx: &mut Context<Self>) {
        let layer = self.input_layer();
        let empty = self.prompt.is_empty() && self.prompt.search.is_none() && !(matches!(op, PromptOp::Undo) && self.prompt.can_undo());
        if !self.prompt_writable() || (empty && layer.screen() == Some(crate::input::InputLayer::Panels)) {
            cx.propagate();
            return;
        }
        // Посеред Ctl-r інша клавіша приймає пошук і діє над знайденим
        // рядком, як у bash (SL-5.10, `search_key`).
        if !matches!(op, PromptOp::Search) {
            self.prompt.search_accept();
        }
        match op {
            PromptOp::Edit(op) => self.prompt.readline(op),
            PromptOp::Undo => self.prompt.undo(),
            PromptOp::YankLastArg => self.prompt.yank_last_arg(),
            PromptOp::Search => self.prompt.search_history(),
        }
        cx.notify();
    }

    /// ←, →, Home, End (SL-5.10, SL-7.3): курсор рядка Prompt. Під Panels на
    /// порожньому рядку — відмова, і клавіша йде панелям (курсор панелі,
    /// Lynx-like `cd`); ←/→ відмова ще й тоді, коли панель у кілька колонок,
    /// — як у MC, де колонки рухаються раніше за командний рядок. У Runs і на
    /// screen Shell господареві ці клавіші не потрібні — Prompt бере їх
    /// завжди, тож вони не провалюються до bash. Посеред Ctl-r — пошук
    /// прийнято, далі рух, як у bash (`search_key`).
    pub(crate) fn prompt_motion(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let layer = self.input_layer();
        let empty = self.prompt.is_empty() && self.prompt.search.is_none();
        let panels = layer.screen() == Some(crate::input::InputLayer::Panels);
        let columns = matches!(key, "left" | "right") && panels && self.panels_take_arrows(window);
        if !self.prompt_writable() || (panels && empty) || columns {
            cx.propagate();
            return;
        }
        self.prompt.search_accept();
        if let Ok(keystroke) = gpui::Keystroke::parse(key) {
            self.prompt.line_mut().handle_key(&keystroke);
        }
        cx.notify();
    }

    /// ↑, ↓ (SH-7.13): у тексті з переводами рядка — курсор на рядок вище чи
    /// нижче. На крайньому рядку й у тексті без переводів, хоч і перенесеному, —
    /// відмова: клавіша йде історії (Runs, Shell) чи панелі, як завжди.
    pub(crate) fn prompt_step(&mut self, down: bool, cx: &mut Context<Self>) {
        if !self.prompt_writable() || self.prompt.search.is_some() || !self.prompt.line.rows_step(down) {
            cx.propagate();
            return;
        }
        cx.notify();
    }

    pub(crate) fn prompt_kill_line(&mut self, _: &PromptKillLine, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Edit(mc_widget::Readline::UnixLineDiscard), cx);
    }

    pub(crate) fn prompt_word_rubout(&mut self, _: &crate::PromptWordRubout, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Edit(mc_widget::Readline::UnixWordRubout), cx);
    }

    pub(crate) fn prompt_undo(&mut self, _: &crate::PromptUndo, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Undo, cx);
    }

    pub(crate) fn prompt_history_search(&mut self, _: &PromptHistorySearch, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Search, cx);
    }

    pub(crate) fn prompt_transpose_chars(&mut self, _: &PromptTransposeChars, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Edit(mc_widget::Readline::TransposeChars), cx);
    }

    pub(crate) fn prompt_transpose_words(&mut self, _: &PromptTransposeWords, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Edit(mc_widget::Readline::TransposeWords), cx);
    }

    pub(crate) fn prompt_upcase_word(&mut self, _: &PromptUpcaseWord, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Edit(mc_widget::Readline::UpcaseWord), cx);
    }

    pub(crate) fn prompt_downcase_word(&mut self, _: &PromptDowncaseWord, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Edit(mc_widget::Readline::DowncaseWord), cx);
    }

    pub(crate) fn prompt_capitalize_word(&mut self, _: &PromptCapitalizeWord, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Edit(mc_widget::Readline::CapitalizeWord), cx);
    }

    pub(crate) fn prompt_yank_last_arg(&mut self, _: &PromptYankLastArg, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::YankLastArg, cx);
    }

    /// Enter у Prompt (SH-7.5): простий `cd` виконує панель, решта — Run.
    pub(crate) fn command_run(&mut self, _: &CommandRun, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_enter(cx);
    }

    fn prompt_enter(&mut self, cx: &mut Context<Self>) {
        // Порожньому Prompt і питанню програми нема чого робити: команда
        // відмовляється, і Enter іде господареві місця — дія панелі,
        // відповідь на питання (SL-5.10, §35.2; R-03).
        if (self.prompt.line.value().trim().is_empty() && self.prompt.search.is_none()) || self.question().is_some() {
            cx.propagate();
            return;
        }
        // Enter посеред Ctl-r виконує знайдене, як у bash.
        self.prompt.search_accept();
        // Бекенд Prompt — Shell: у порядку MC (`command.c:189–211`) — спершу
        // перехоплення простого `cd` (функція каталогу, не в історію, SL-9.4),
        // потім відмова на нелокальній ФС (SL-8.1), лише тоді команда мостом;
        // розширення історії й повноту рядка робить bash (SL-5.4).
        if let Some(crate::shelllayer::Backend::Shell(id)) = self.session.shell.holder() {
            let line = self.prompt.line.value().trim().to_string();
            // Синтаксис shell розбирає bash: Pult бере собі лише `cd`, якого
            // bash не зробить, чи очевидно простий (SL-9.4); решта йде мостом,
            // а каталог прийде подією запрошення (SL-9.5).
            if self.pult_takes_shell_cd(&line) && self.prompt_cd(&line, cx) {
                if let Some(given) = self.prompt.give() {
                    self.prompt.done(given);
                }
            } else if self.prompt_at() != Some(crate::shelllayer::PromptAt::Panels) || self.here_dir().is_some() {
                // Нелокальна панель відмовляє лише рядку під Panels: на screen
                // Shell рядок — у bash, де людина його й набрала (R-55).
                self.shell_enter(id, cx);
            }
            cx.notify();
            return;
        }
        // Рядок розбирає bash Parent shell (SPEC prompt-commitment PC-4.3):
        // розширення історії (`!!`, `!$`, `^старе^нове`) і повноту (SL-5.4,
        // SL-5.6, PT-4.8). Неповний лишається в Prompt нерозширеним, з
        // переводом рядка: розширення — один раз, над повним рядком (R-482).
        // Parent не стартував чи не відповів — Enter іде далі з рядком як є, і
        // запуск Run покаже причину й поверне рядок (PC-1.3).
        let line = self.prompt.line.value().to_string();
        let Some(parse) = self.quiet().and_then(|session| session.runner()).map(|runner| runner.parse(&line)) else {
            self.prompt_take_run(None, cx);
            return;
        };
        // Доповнення, що рахує, Enter не чекає: задача кидається, а з нею й
        // форк (PT-4.4).
        self.prompt.completion_task = None;
        let link = self.link_target();
        self.prompt.enter_task = Some(cx.spawn(async move |this, cx| {
            let parsed = parse.await;
            this.update(cx, |this, cx| {
                // Рядок змінився, поки чекали, — Enter був для іншого тексту.
                if !this.still(&link) || this.prompt.line.value() != line {
                    return;
                }
                use mc_session::run::Parsed;
                match parsed {
                    // Курсор — у кінець, після переводу: рядок продовжується
                    // з нового рядка, як у bash, хоч би Enter був посередині.
                    Ok(Parsed::Incomplete(_)) => {
                        let at = line.chars().count() + 1;
                        this.prompt.line.set_value_at(format!("{line}\n"), at);
                    }
                    // `:p` — лише показати розширений рядок, як у bash.
                    Ok(Parsed::Print(expanded)) => this.prompt.line.set_value(expanded),
                    // Помилка розширення — повідомлення bash, рядок лишається.
                    Ok(Parsed::Failed(text)) => {
                        this.modals.error(text);
                    }
                    Ok(Parsed::Complete(expanded)) => this.prompt_take_run(Some(expanded), cx),
                    Err(_) => this.prompt_take_run(None, cx),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Enter над Parent shell з повним рядком: `exit`, простий `cd` чи Run.
    /// `expanded` — рядок після розширення історії: віддається він.
    fn prompt_take_run(&mut self, expanded: Option<String>, cx: &mut Context<Self>) {
        if let Some(expanded) = expanded.filter(|expanded| expanded != self.prompt.line.value()) {
            self.prompt.line.set_value(expanded);
        }
        let Some(given) = self.prompt.give() else { return };
        // `exit` і `logout` у Parent shell закривають Runs (SL-5.9, SL-10.2);
        // у Shell вони — звичайні команди мостом.
        if is_exit(given.trimmed()) {
            self.prompt.done(given);
            self.close_runs_screen(cx);
            return;
        }
        // Перехоплений `cd` в історію не йде (SL-9.4).
        let line = given.trimmed().to_string();
        if self.prompt_cd(&line, cx) {
            self.prompt.done(given);
            return;
        }
        // Run: кінець рядка — за відповіддю запуску (PC-1.3).
        self.run_prompt(given, cx);
        cx.notify();
    }

    /// F-6.4, SH-7.6: `cd` без `;`, `|`, `&`, `$(` і зворотних лапок виконує
    /// панель — зокрема в архів чи на `sftp://`. `~` і `$ЗМІННА` розкриваються,
    /// як `examine_cd` MC; значення змінної — середовище хоста, те саме, що в
    /// діалогах (змінні Parent shell, SPEC §43.4). `true` — це був такий `cd`.
    fn prompt_cd(&mut self, line: &str, cx: &mut Context<Self>) -> bool {
        let Some(rest) = cd_argument(line).filter(|_| !has_unquoted_metacharacters(line)) else {
            return false;
        };
        // Лапки, `\`, `~` і змінні — один прохід `cd_word` (PC-5.1): вставлене
        // Alt-Enter `My\ Docs` і набране в лапках ведуть у той самий каталог,
        // а `\$` лишається знаком.
        self.cd_to(rest, cx);
        true
    }

    /// SL-9.4, бекенд Shell: чи `cd` робить Pult. Перехід у VFS — ціль-адреса
    /// чи панель в архіві або на сервері — bash не зробить, тож такий рядок
    /// бере Pult за правилом MC (`command.c:189`). З решти Pult бере лише
    /// очевидно простий рядок, якому не треба розбору shell; усе інше — лапки,
    /// `\`, змінні, `!`, шаблони, кілька слів — виконує bash сам.
    ///
    /// Відносне слово при заданому `CDPATH` bash шукає спершу там, а не в
    /// каталозі панелі, — такий рядок теж виконує bash (R-146).
    fn pult_takes_shell_cd(&self, line: &str) -> bool {
        let Some(arg) = cd_argument(line).map(str::trim) else { return false };
        if self.list(self.active).cwd.command_dir().is_none() || crate::paths::is_address(arg) {
            return true;
        }
        is_plain_cd_word(arg) && !(cdpath_applies(arg) && self.host_var("CDPATH").is_some_and(|cdpath| !cdpath.is_empty()))
    }

    /// Рядок `cd`, набраний людиною (Prompt, Quick cd), — у панель: розкрито
    /// один раз (`paths::cd_word`, SPEC prompt-commitment PC-5.1), далі —
    /// адреса без повторного розкриття. `~` без відомої домівки — помилка, а
    /// не каталог `~` (PF-2.5).
    pub(crate) fn cd_to(&mut self, typed: &str, cx: &mut Context<Self>) {
        let home = self.host_facts().home();
        match crate::paths::cd_word(typed, home.as_deref(), &|name| self.host_var(name)) {
            Some(target) => self.cd_address(&target, cx),
            None => {
                self.modals.error(format!("Cannot change directory to\n{}", typed.trim()));
                cx.notify();
            }
        }
    }

    /// Збережене місце (hotlist, список VFS) — у панель; `None` — місця не
    /// вийшло, `shown` — як його назвати людині.
    pub(crate) fn cd_place(&mut self, path: Option<mc_vfs::VfsPath>, shown: &str, cx: &mut Context<Self>) {
        let failure = format!("Cannot change directory to\n{shown}");
        match path {
            Some(path) => self.navigate(self.active, crate::panelload::Nav::Cd(path, failure), cx),
            None => {
                self.modals.error(failure);
            }
        }
        cx.notify();
    }

    /// Адреса, набрана людиною, — у панель: один каскад «сервер → `-` →
    /// шлях» для Prompt і Quick cd (archReview261122 П2, `UserAddress`).
    pub(crate) fn cd_address(&mut self, target: &str, cx: &mut Context<Self>) {
        // `cd sftp://…` — сервер SFTP (`vfs_path_from_str`), `cd ops://…` —
        // хост з Opsbox.
        if crate::sftp::remote_link(target) {
            self.sftp_cd(self.active, target, None, cx);
            return;
        }
        // `cd -` — попередній каталог панелі (`panel.c:3367`, I-9.4 `lwd`).
        if target == "-" {
            if let Some(previous) = self.list(self.active).lwd.clone() {
                let failure = format!("Cannot change directory to\n{}", previous.display());
                self.navigate(self.active, crate::panelload::Nav::Cd(previous, failure), cx);
            }
            cx.notify();
            return;
        }
        let path = if target.is_empty() {
            mc_vfs::VfsPath::Local(self.host_facts().home().unwrap_or_default())
        } else {
            // Відносно каталогу панелі — і в архіві, і на сервері; шлях VFS у
            // синтаксисі MC (`sub/a.tar/utar://x`, `~/d.md/md://01 A`) — теж:
            // файл архіву чи документа розгортається, як звичайний шлях.
            match self.resolve_word_in_panel(target, self.active) {
                Ok(path) => path,
                Err(bad) => {
                    self.modals.error(bad.to_string());
                    cx.notify();
                    return;
                }
            }
        };
        // Чи це каталог, скаже Opsbox, читаючи його. Відносний шлях, що не
        // відкрився, шукається ще в каталогах `CDPATH` хоста, як `cd_to` MC
        // (`cd.c:280`, R-146), — за розгорнутим шляхом (R-479).
        let failure = format!("Cannot change directory to\n{}", path.display());
        let mut paths = vec![path];
        if !target.is_empty() && !std::path::Path::new(target).is_absolute() && !crate::paths::is_address(target) {
            let cdpath = self.host_var("CDPATH").unwrap_or_default();
            for base in cdpath.split(':').filter(|base| !base.is_empty()) {
                if let Ok(path) = self.resolve_word_in_panel(&format!("{}/{target}", base.trim_end_matches('/')), self.active) {
                    paths.push(path);
                }
            }
        }
        self.navigate(self.active, crate::panelload::Nav::CdSearch(paths, failure), cx);
        cx.notify();
    }

    /// Чи може команда писати в рядок Prompt (SPEC prompt-commitment
    /// PC-2.1): Prompt бере набір, а питання програми на його місці нема —
    /// питання володіє клавішами набору (DC-3.3, R-34).
    pub(crate) fn prompt_writable(&self) -> bool {
        let layer = self.input_layer();
        layer.prompt() && !layer.question()
    }

    /// Ім'я — у Prompt ([`Prompt::insert_name`]); під питанням програми — у
    /// відповідь текстом, як вставка (PC-2.2, EN-11.3).
    pub(crate) fn put_into_prompt(&mut self, name: &std::ffi::OsStr, extra_space: bool, cx: &mut Context<Self>) {
        if self.input_layer().question() {
            self.prompt.answer_mut().insert(&name.to_string_lossy());
        } else {
            self.prompt.insert_name(name, extra_space);
        }
        cx.notify();
    }

    /// `midnight_put_panel_path`: повний шлях каталогу панелі зі слешем у
    /// кінці, без пробілу. `~` в екранованому шляху shell не розгорнув би.
    fn put_panel_path(&mut self, side: Side, cx: &mut Context<Self>) {
        let list = self.list(side);
        let mut path = list.cwd.to_os_string();
        if !path.as_encoded_bytes().ends_with(b"/") {
            path.push("/");
        }
        self.put_into_prompt(&path, false, cx);
    }

    pub(crate) fn put_current_selected(
        &mut self,
        _: &PutCurrentSelected,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.list(self.active).selected() {
            let name = entry.name.clone();
            self.put_into_prompt(&name, true, cx);
        }
    }

    pub(crate) fn put_current_full_selected(
        &mut self,
        _: &PutCurrentFullSelected,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.list(self.active).selected() {
            let path = entry.path().to_os_string();
            self.put_into_prompt(&path, true, cx);
        }
    }

    pub(crate) fn put_current_path(&mut self, _: &PutCurrentPath, _w: &mut Window, cx: &mut Context<Self>) {
        self.put_panel_path(self.active, cx);
    }

    pub(crate) fn put_other_path(&mut self, _: &PutOtherPath, _w: &mut Window, cx: &mut Context<Self>) {
        self.put_panel_path(self.active.other(), cx);
    }

    pub(crate) fn put_current_tagged(
        &mut self,
        _: &PutCurrentTagged,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for name in self.tagged_names(self.active) {
            self.put_into_prompt(&name, true, cx);
        }
    }

    /// Імена для Ctl-x t / Ctl-x Ctl-t (`put_tagged`, `filemanager.c:759`):
    /// позначені, а без них — запис під курсором. Панель не в режимі списку
    /// (Info, Quick view) — нічого: її списку не видно (`filemanager.c:790`).
    pub(crate) fn tagged_names(&self, side: Side) -> Vec<std::ffi::OsString> {
        if self.mode(side) != crate::PanelMode::Listing {
            return Vec::new();
        }
        let list = self.list(side);
        if list.marked.is_empty() {
            return list.selected().filter(|e| !e.is_parent).map(|e| e.name.clone()).into_iter().collect();
        }
        let mut marked: Vec<usize> = list.marked.iter().copied().collect();
        marked.sort_unstable();
        marked.into_iter().filter_map(|i| list.entries().get(i)).map(|e| e.name.clone()).collect()
    }

    /// Tab, Alt-Tab, Esc Tab у Prompt (SH-7.2): варіанти дає bash. Порожній
    /// Prompt — клавіша далі, панелям (Tab перемикає панелі, як у MC).
    pub(crate) fn complete(&mut self, _: &Complete, window: &mut Window, cx: &mut Context<Self>) {
        // Tab посеред Ctl-r приймає пошук і доповнює знайдений рядок.
        self.prompt.search_accept();
        if self.prompt.line.value().trim().is_empty() {
            cx.propagate();
            return;
        }
        // Бекенд Prompt — Shell: доповнення мостом (SL-5.5).
        if let Some(crate::shelllayer::Backend::Shell(id)) = self.session.shell.holder() {
            self.shell_complete(id, window, cx);
            return;
        }
        let list = self.list(self.active);
        let Some(dir) = list.cwd.command_dir().map(std::path::Path::to_path_buf) else {
            return;
        };
        let line = self.prompt.line.value().to_string();
        let cursor = self.prompt.line.cursor();
        let asked = line.clone();
        // Runner ще не стартував — доповнення нема.
        let work = move |session: mc_session::Session| async move {
            match session.runner() {
                Some(runner) => runner.complete(&asked, cursor, &dir).await.map(Some),
                None => Ok(None),
            }
        };
        // Подальший набір чи Esc кидає задачу — і запит: Opsbox убиває форк
        // (SH-7.4). Доповнення — того самого зв'язку й рядка.
        self.prompt.completion_task = self.call_owned_in(self.link_target(), crate::call::Call::action(), work, move |this, found, window, cx| {
            let found = found.or(|err| match err {
                // Parent не стартував — причина повідомленням, як невдалий
                // запуск Run (PT-4.7).
                mc_vfs::VfsError::NotStarted(reason) => {
                    this.modals.error(reason);
                    cx.notify();
                    crate::call::Handled::Shown
                }
                err => {
                    log::warn!("completion: {err}");
                    crate::call::Handled::Logged
                }
            });
            let Some(Some(completion)) = found else { return };
            if this.prompt.line.value() == line && this.prompt.line.cursor() == cursor {
                this.complete_with(line, cursor, completion, window, cx);
            }
        }, window, cx);
    }

    /// Вставка доповнення (SH-7.3): один — вставити, кілька — спільний
    /// початок і список над Prompt.
    pub(crate) fn complete_with(&mut self, line: String, cursor: usize, mut completion: mc_session::run::Completion, window: &mut Window, cx: &mut Context<Self>) {
        let ignore_case = false;
        completion.candidates.sort_by(|a, b| if ignore_case { a.to_lowercase().cmp(&b.to_lowercase()) } else { a.cmp(b) });
        completion.candidates.dedup();
        let candidates = completion.candidates.clone();
        if candidates.is_empty() {
            return;
        }
        if candidates.len() == 1 {
            self.apply_completion(&line, cursor, &completion, &candidates[0], true, cx);
            return;
        }
        let common = candidates.iter().skip(1).fold(candidates[0].clone(), |acc, c| {
            acc.chars().zip(c.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a).collect()
        });
        // Слово під курсором — як у варіантах: без відкритої лапки й
        // екранування, інакше `"fo` чи `My\ Do` не дадуть спільного початку
        // (SH-7.3).
        let current = typed_word(&line, cursor, &completion);
        let tabbed = self.prompt.completion_tabbed.take() == Some((line.clone(), cursor));
        if common.chars().count() > current.chars().count() {
            self.apply_completion(&line, cursor, &completion, &common, false, cx);
        }
        let (line, cursor) = (self.prompt.line.value().to_string(), self.prompt.line.cursor());
        // `input_complete`: без `show_all_if_ambiguous` перший Tab лише
        // вставляє спільний початок, список — на другому.
        if !self.conf.config().options.complete_show_all && !tabbed {
            self.prompt.completion_tabbed = Some((line, cursor));
            cx.notify();
            return;
        }
        let lines = self.screen_rows(window);
        let columns = self.window_columns(window);
        let count = candidates.len();
        // Список стоїть над Prompt, хоч би на скільки рядків той був.
        let start_y = self.prompt_list_row(window).unwrap_or(lines.saturating_sub(1));
        let h = (count + 2).min(start_y.max(3));
        let y = start_y.saturating_sub(h);
        let maxlen = candidates.iter().map(|c| mc_text::display_width(c)).max().unwrap_or(0);
        let w = (maxlen + 4).min(columns);
        // Ліворуч — на початку слова: у кількох рядках його колонку знає курсор.
        let word_width: usize = line.chars().take(cursor).skip(completion.word_start).map(mc_text::char_width).sum();
        let word_x = if self.prompt_block(window).is_some() {
            self.prompt.line.cursor_column().saturating_sub(word_width)
        } else {
            let prefix: String = line.chars().take(completion.word_start).collect();
            (mc_text::display_width(&self.displayed_prompt(columns)) + mc_text::display_width(&prefix)).saturating_sub(self.prompt.line.first_shown())
        };
        let mut x = word_x.saturating_sub(2);
        if x + w > columns {
            x = columns.saturating_sub(w);
        }
        let word = typed_word(&line, cursor, &completion);
        let filter = crate::chooser::CompletionFilter { base: word.chars().count(), word, all: candidates.clone(), shown: (0..candidates.len()).collect() };
        let names = candidates.clone();
        // Доповнення — без заголовка (`dlg_create (…, NULL)`). Вибраний рядок
        // — підпис зі звуженого списку, тож продовження бере саме його.
        self.modals.show(
            crate::chooser::ChooserDialog::new("Completion", candidates, move |this, end, _, cx| {
                if let crate::chooser::ChooserEnd::Chosen(index) = end
                    && let Some(chosen) = names.get(index)
                {
                    this.completion_chosen(&completion, chosen, cx);
                }
            })
            .keys(crate::chooser::ChooserKeys::Completion(filter))
            .placed(crate::modal::ListPlace { x, y, cols: w, rows: h }, "", 0)
            .boxed(),
        );
        cx.notify();
    }

    /// Варіант зі списку доповнення.
    /// Рядок міг змінитися набором у списку — вставка йде в поточний.
    pub(crate) fn completion_chosen(&mut self, completion: &mc_session::run::Completion, chosen: &str, cx: &mut Context<Self>) {
        let (line, cursor) = (self.prompt.line.value().to_string(), self.prompt.line.cursor());
        self.apply_completion(&line, cursor, completion, chosen, true, cx);
    }

    /// Слово від `word_start` до курсора — на `text`, як readline: ім'я файла
    /// екранується (у відкритій лапці — лапка закривається), каталог отримує
    /// `/`, повний варіант — пробіл, якщо не `nospace`.
    fn apply_completion(&mut self, line: &str, cursor: usize, completion: &mc_session::run::Completion, text: &str, full: bool, cx: &mut Context<Self>) {
        let filenames = completion.filenames();
        let mut inserted = if filenames && !completion.has("noquote") {
            if completion.quote.is_empty() { mc_ext::macros::name_quote(text) } else { text.to_string() }
        } else {
            text.to_string()
        };
        // Каталог позначає `/` драйвер доповнення на хості табору: диск машини
        // Pult про віддалений табір нічого не знає (codeReview261008 #33).
        let is_dir = filenames && full && text.ends_with('/');
        if full {
            if is_dir {
                if !inserted.ends_with('/') {
                    inserted.push('/');
                }
            } else {
                if !completion.quote.is_empty() {
                    inserted.push_str(&completion.quote);
                }
                if !completion.has("nospace") {
                    inserted.push(' ');
                }
            }
        }
        let start = completion.word_start.min(cursor);
        let quote_len = completion.quote.chars().count();
        // Відкрита лапка лишається на місці, перед вставкою.
        let prefix: String = line.chars().take(start + quote_len).collect();
        let suffix: String = line.chars().skip(cursor).collect();
        let value = format!("{prefix}{inserted}{suffix}");
        let at = prefix.chars().count() + inserted.chars().count();
        self.prompt.line.set_value_at(value, at);
        cx.notify();
    }

    /// Історія командного рядка (`input_history_show`): над рядком, бо той
    /// унизу екрана; прив'язка — початок поля після запрошення.
    pub(crate) fn command_history_list(
        &mut self,
        _: &CommandHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Під питанням програми список історії не відкривається: вибране
        // лягло б у схований рядок і погасило питання (PC-2.1).
        if self.input_layer().question() {
            cx.propagate();
            return;
        }
        // Набране в Prompt фільтрує записи, як grep по історії (SL-5.7);
        // порожній Prompt — уся історія з поточною позицією.
        let typed = self.prompt.line.value().to_string();
        let (items, current) = if typed.trim().is_empty() {
            let items = self.prompt.history.clone();
            let current = (self.prompt.history_pos < items.len()).then_some(self.prompt.history_pos);
            (items, current)
        } else {
            (self.prompt.history.iter().filter(|entry| entry.contains(typed.as_str())).cloned().collect(), None)
        };
        let columns = self.window_columns(window);
        let anchor = (
            self.prompt_list_row(window).unwrap_or(self.screen_rows(window).saturating_sub(1)),
            mc_text::display_width(&self.displayed_prompt(columns)),
        );
        self.show_history("Command history", crate::chooser::ChooserKeys::Plain, items, current, anchor, window, |this, end, chosen, _, _| {
            if let crate::chooser::ChooserEnd::Chosen(_) = end {
                this.prompt.line_mut().set_value(chosen);
            }
        });
        cx.notify();
    }

    pub(crate) fn command_history_prev(
        &mut self,
        _: &CommandHistoryPrev,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // На screen Shell стрілка вгору — історія, лише коли Prompt активний
        // (Shell вільний); зайнятому — клавіша йде програмі. Під питанням
        // програми — клавіша далі, рядок не чіпається (PC-2.1).
        if !self.prompt_writable() {
            cx.propagate();
            return;
        }
        self.prompt.search_accept();
        self.prompt.history_prev();
        cx.notify();
    }

    pub(crate) fn command_history_next(
        &mut self,
        _: &CommandHistoryNext,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.prompt_writable() {
            cx.propagate();
            return;
        }
        self.prompt.search_accept();
        self.prompt.history_next();
        cx.notify();
    }
}

/// `exit` чи `logout` верхнього рівня, з кодом виходу чи без: вихід bash,
/// а не команда для Run.
fn is_exit(line: &str) -> bool {
    let mut words = line.split_whitespace();
    let first = words.next();
    let code = words.next();
    matches!(first, Some("exit" | "logout")) && words.next().is_none() && code.is_none_or(|code| code.parse::<i32>().is_ok())
}

/// `command_has_unquoted_metacharacters` (`command.c:112`): `;`, `|`, `&` поза
/// лапками, `$(` і зворотні лапки скрізь, крім одинарних лапок.
fn has_unquoted_metacharacters(command: &str) -> bool {
    let (mut single, mut double) = (false, false);
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if single {
            single = c != '\'';
            continue;
        }
        if c == '\\' && chars.peek().is_some() {
            chars.next();
            continue;
        }
        if c == '`' || (c == '$' && chars.peek() == Some(&'(')) {
            return true;
        }
        if double {
            double = c != '"';
            continue;
        }
        match c {
            '\'' => single = true,
            '"' => double = true,
            ';' | '|' | '&' | '\n' => return true,
            _ => {}
        }
    }
    false
}

/// Аргумент рядка `cd` (`command.c:189`): `cd`, далі кінець чи пробіл.
fn cd_argument(line: &str) -> Option<&str> {
    line.strip_prefix("cd").filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

/// Чи шукає bash слово `cd` у `CDPATH`: відносне, і перша частина — не `.`
/// чи `..` (POSIX `cd`, крок 5).
fn cdpath_applies(word: &str) -> bool {
    let first = word.split('/').next().unwrap_or_default();
    !word.is_empty() && word != "-" && !word.starts_with('/') && !word.starts_with('~') && first != "." && first != ".."
}

/// Аргумент `cd`, який bash зрозумів би так само, як панель: нічого, `-` чи
/// одне слово без знаків, що їх розбирає shell. `~` — лише сама чи перед `/`
/// на початку (`~user` розгортає bash); слово з `-` на початку — ключ `cd`.
fn is_plain_cd_word(word: &str) -> bool {
    let rest = match word.strip_prefix('~') {
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') => return false,
        Some(rest) => rest,
        None => word,
    };
    (word == "-" || !word.starts_with('-'))
        && !rest.chars().any(|c| c.is_whitespace() || "'\"\\$!`*?[]{}()<>;&|~#".contains(c))
}

#[cfg(test)]
mod paste_tests {
    use super::Prompt;

    fn key(name: &str) -> gpui::Keystroke {
        gpui::Keystroke::parse(name).unwrap()
    }

    /// R-122: Esc прибирає вставку кількох рядків — рядок як до неї, — а
    /// продовження неповної команди, однорядкову вставку і вставку, після
    /// якої рядок правили, не чіпає; Ctl-_ повертає прибране.
    #[test]
    fn esc_прибирає_лише_вставку() {
        let mut prompt = Prompt::default();
        prompt.line_mut().set_value("for f in *; do\n");
        assert!(!prompt.escape_paste(&key("escape")), "продовження — не вставка");
        prompt.paste("echo a\necho b");
        assert!(prompt.escape_paste(&key("escape")));
        assert_eq!(prompt.line().value(), "for f in *; do\n");
        prompt.paste("x");
        assert!(!prompt.escape_paste(&key("escape")), "однорядкова вставка");
        prompt.paste("a\nb");
        let edited = format!("{}z", prompt.line().value());
        prompt.line_mut().set_value(edited);
        assert!(!prompt.escape_paste(&key("escape")), "рядок правили після вставки");
    }

    /// Esc під Ctl-r закриває пошук, а вставка за ним лишається.
    #[test]
    fn esc_під_пошуком_вставки_не_чіпає() {
        let mut prompt = Prompt::default();
        prompt.paste("echo a\necho b");
        prompt.search_history();
        assert!(!prompt.escape_paste(&key("escape")) && prompt.command_key(&key("escape")));
        assert_eq!((prompt.search_line(), prompt.line().value()), (None, "echo a\necho b"));
        assert!(prompt.escape_paste(&key("escape")), "наступний Esc — уже вставці");
    }
}

#[cfg(test)]
mod metacharacter_tests {
    use super::has_unquoted_metacharacters as meta;

    #[test]
    fn складені_команди_як_у_mc() {
        assert!(meta("cd /tmp && ls"));
        assert!(meta("cd build; make"));
        assert!(meta("cd $(git rev-parse --show-toplevel)"));
        assert!(meta("cd \"`pwd`\""));
        assert!(meta("cd \"$(pwd)\""));
        assert!(!meta("cd 'a;b'"));
        assert!(!meta("cd \"a&b\""));
        assert!(!meta("cd a\\;b"));
        assert!(!meta("cd '$(x)'"));
        assert!(!meta("cd ~/src"));
    }

    /// SL-9.4: у бекенді Shell Pult бере лише простий `cd`; лапки,
    /// екранування, змінні, історію (`!$`) і шаблони розбирає bash.
    #[test]
    fn простий_cd_для_shell() {
        use super::is_plain_cd_word as plain;
        for word in ["", "-", "..", "~", "~/src", "/tmp", "src/zed-mc_1.2", "Документи", "a=b,c:d+@%"] {
            assert!(plain(word), "{word}");
        }
        for word in [
            "!$", "!!:1", "\"!$\"", "'!$'", "a\\ b", "\"My Docs\"", "My Docs", "$HOME", "${PROJ}/x",
            "~user", "~user/x", "D*", "a?", "[ab]", "{a,b}", "-P", "--", "#x", "a;b", "a|b", "a&b", "`pwd`",
            "$(pwd)", "a<b", "(x)", "a~b",
        ] {
            assert!(!plain(word), "{word}");
        }
        assert_eq!(super::cd_argument("cd"), Some(""));
        assert_eq!(super::cd_argument("cd  !$"), Some("  !$"));
        assert_eq!(super::cd_argument("cdx"), None);
        assert_eq!(super::cd_argument("echo cd"), None);
    }

    /// SL-5.9: `exit` і `logout` у Parent shell закривають Runs, решта — Run.
    #[test]
    fn exit_і_logout() {
        assert!(super::is_exit("exit"));
        assert!(super::is_exit("logout"));
        assert!(super::is_exit("exit 0"));
        assert!(!super::is_exit("exit; ls"));
        assert!(!super::is_exit("exit 1 2"));
        assert!(!super::is_exit("exiting"));
        assert!(!super::is_exit("echo exit"));
    }
}

/// Слово доповнення до курсора так, як його бачать варіанти: без
/// відкритої лапки й без екранування (`CompletionFilter`, SH-7.3).
pub(crate) fn typed_word(line: &str, cursor: usize, completion: &mc_session::run::Completion) -> String {
    let start = completion.word_start + completion.quote.chars().count();
    let word: String = line.chars().skip(start).take(cursor.saturating_sub(start)).collect();
    unescape(&word)
}

/// Слово рядка без екранування `\`: з ним порівнюються варіанти bash.
fn unescape(word: &str) -> String {
    let mut out = String::new();
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Alt-. бере останнє слово запису історії з лапками, як readline.
    #[test]
    fn останнє_слово_запису() {
        assert_eq!(last_word("git commit -m 'one two'").as_deref(), Some("'one two'"));
        assert_eq!(last_word("cp a\\ b /tmp").as_deref(), Some("/tmp"));
        assert_eq!(last_word("ls My\\ Docs").as_deref(), Some("My\\ Docs"));
        assert_eq!(last_word("   "), None);
    }

    #[test]
    fn слово_без_екранування() {
        assert_eq!(unescape(r"with\ sp"), "with sp");
        assert_eq!(unescape(r"a\\b"), r"a\b");
        assert_eq!(unescape("$HO"), "$HO");
    }

    /// SL-5.8, SL-17.1 (R-65): набране наперед — лише текст на початок рядка;
    /// стрілки, звіти миші й керуючі знаки викинуто, CR і LF — переводи
    /// рядка, кінцевий перевід відкинуто.
    #[test]
    fn фільтр_набраного_наперед() {
        let mut prompt = Prompt::default();
        prompt.line_mut().set_value("tail");
        prompt.prepend_typeahead(b"ls\x1b[A -l\x07\r\n");
        assert_eq!(prompt.line().value(), "ls -ltail", "стрілка, BEL і кінцевий перевід геть");
        let mut prompt = Prompt::default();
        prompt.prepend_typeahead(b"one\rtwo\x1b[<0;3;4Mthree");
        assert_eq!(prompt.line().value(), "one\ntwothree", "CR — перевід, звіт миші геть");
        let mut prompt = Prompt::default();
        prompt.prepend_typeahead(b"\x1b[A\x1b[B\n");
        assert!(prompt.is_empty(), "лише керуюче — нічого");
        let mut prompt = Prompt::default();
        prompt.prepend_typeahead(b"\x1b[3~ls\x1b[200~ -la\x1b[201~\x1b[9871~\x1bOPx\x1b.y");
        assert_eq!(prompt.line().value(), "ls -laxy", "послідовності на ~, SS3 і Alt-знак — лише вони геть (R-159)");
    }

    /// R-103: дві події того самого запрошення — набране до мітки `B` і
    /// набране вільному Shell, поки Pult про нього ще не знав, — стають у
    /// порядку набору, а набране в Prompt після них лишається в кінці.
    #[test]
    fn дві_події_набраного_наперед_по_порядку() {
        let mut prompt = Prompt::default();
        prompt.prepend_typeahead(b"echo typed");
        prompt.line_mut().insert("!");
        prompt.prepend_typeahead(b"-ahead");
        assert_eq!(prompt.line().value(), "echo typed-ahead!");
        assert_eq!(prompt.line().cursor(), "echo typed-ahead".chars().count());
        // Рядок, що вже не починається з набраного наперед, — новий текст на
        // початок, як для першої події.
        prompt.line_mut().set_value("ls");
        prompt.prepend_typeahead(b"x");
        assert_eq!(prompt.line().value(), "xls");
    }

    /// PC-1 (R-29, R-56): відданий рядок — як набраний, з пробілом
    /// попереду; відмова повертає його в порожній Prompt і не затирає
    /// набраного за цей час; виконаний — не вертається.
    #[test]
    fn відданий_рядок_має_два_кінці() {
        let mut prompt = Prompt::default();
        prompt.line_mut().set_value(" export TOKEN=x");
        let given = prompt.give().unwrap();
        assert_eq!((given.line(), given.trimmed()), (" export TOKEN=x", "export TOKEN=x"));
        assert!(prompt.is_empty());
        prompt.refused(given);
        assert_eq!(prompt.line().value(), " export TOKEN=x", "відмова — рядок назад");
        let given = prompt.give().unwrap();
        prompt.line_mut().set_value("ls");
        prompt.refused(given);
        assert_eq!(prompt.line().value(), "ls", "нове набране не затерто");
        prompt.line_mut().set_value("date");
        let given = prompt.give().unwrap();
        prompt.done(given);
        assert!(prompt.is_empty());
        prompt.line_mut().set_value("   ");
        assert!(prompt.give().is_none(), "порожній рядок не віддається");
    }

    fn key(prompt: &mut Prompt, key: &str) -> bool {
        prompt.command_key(&gpui::Keystroke::parse(key).unwrap())
    }

    /// Клавіші `[input]` на порожньому Prompt — панелі, на набраному —
    /// правка рядка (I-6.17, SPEC key-place KP-5.1, R-249).
    #[test]
    fn клавіші_input_лише_над_набраним() {
        mc_widget::set_input_keys(vec![
            ("ctrl-k".into(), mc_widget::InputCommand::DeleteToEnd),
            ("alt-backspace".into(), mc_widget::InputCommand::DeleteToWordBegin),
            ("ctrl-d".into(), mc_widget::InputCommand::Delete),
        ]);
        let mut prompt = Prompt::default();
        assert!(!key(&mut prompt, "ctrl-k"));
        assert!(!key(&mut prompt, "alt-backspace"));
        assert!(!key(&mut prompt, "ctrl-d"));
        prompt.line_mut().set_value("echo one");
        assert!(key(&mut prompt, "ctrl-d"));
        prompt.line_mut().set_value("echo one");
        assert!(key(&mut prompt, "alt-backspace"));
        assert_eq!(prompt.line().value(), "echo ");
        assert!(key(&mut prompt, "ctrl-k"));
        mc_widget::set_input_keys(Vec::new());
    }

    #[test]
    fn набраний_рядок_бере_home_end_і_слова() {
        let mut prompt = Prompt::default();
        // Порожній рядок — клавіші панелі.
        assert!(!key(&mut prompt, "home"));
        assert!(!key(&mut prompt, "ctrl-left"));
        prompt.line_mut().set_value("echo one");
        assert!(key(&mut prompt, "home"));
        prompt.line_mut().insert("x");
        assert!(key(&mut prompt, "end"));
        assert!(key(&mut prompt, "ctrl-left"));
        prompt.line_mut().insert("y");
        assert_eq!(prompt.line().value(), "xecho yone");
        // Sht-Home — позначення набраного (B-189); набране заміняє
        // позначене.
        assert!(key(&mut prompt, "shift-home"));
        assert_eq!(prompt.line().marked_text().as_deref(), Some("xecho y"));
        prompt.line_mut().insert("z");
        assert_eq!(prompt.line().value(), "zone");
    }

    /// Команда, дістана Alt-p і виконана, віддається через `give`: нова
    /// історія з Opsbox застає позицію в кінці, і Alt-p дає саме цю команду,
    /// а не передостанню.
    #[test]
    fn alt_p_після_команди_з_історії_дає_останню() {
        let mut prompt = Prompt::default();
        let history = |lines: &[&str]| lines.iter().map(|line| line.to_string()).collect::<Vec<_>>();
        prompt.set_history(history(&["ls", "pwd", "date"]));
        prompt.history_prev();
        prompt.history_prev();
        assert_eq!(prompt.line().value(), "pwd");
        let given = prompt.give().unwrap();
        assert_eq!(given.line(), "pwd");
        prompt.done(given);
        prompt.set_history(history(&["ls", "pwd", "date", "pwd"]));
        prompt.history_prev();
        assert_eq!(prompt.line().value(), "pwd");
        prompt.history_prev();
        assert_eq!(prompt.line().value(), "date");
    }
}


