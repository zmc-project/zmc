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
    /// Набране до першого Alt+P: Alt+N за останнім записом повертає.
    typed: String,
    /// Доповнення, що чекає вибору зі списку, і запит, що йде (SH-7.2).
    completion: Option<(String, usize, mc_session::run::Completion)>,
    completion_task: Option<gpui::Task<()>>,
    /// Enter над Parent shell, що чекає відповіді про повноту рядка (PT-4.8):
    /// новий Enter кидає попередній, тож рядок не запускається двічі.
    enter_task: Option<gpui::Task<()>>,
    /// Рядок і курсор після першого Tab без `complete_show_all`: другий Tab
    /// на тому самому рядку показує список (`input_complete`, DO_QUERY).
    completion_tabbed: Option<(String, usize)>,
    /// Поле відповіді на питання Run на місці Prompt і питання, для якого
    /// воно (Run, текст, secret).
    answer: Input,
    answer_key: Option<(u64, String, bool)>,
    /// Стани рядка до правок — для Ctrl+_ (`undo` readline, B-120).
    undo: Vec<(String, usize)>,
    /// Останній Alt+.: запис історії, звідки вставлено слово, і де воно в
    /// рядку (початок і довжина в знаках) — повтор бере ранішу команду.
    yank_arg: Option<(usize, usize, usize)>,
    /// Ctrl+R, що йде (`reverse-search-history`).
    search: Option<HistorySearch>,
    /// Набране наперед, уже поставлене на початок рядка: наступна подія
    /// `typeahead` (набране, поки Pult ще не знав про вільний Shell) стає
    /// після нього, а не перед ним (R-103).
    typeahead: String,
}

/// Пошук в історії Ctrl+R: що шукаємо, знайдений запис і рядок до пошуку.
struct HistorySearch {
    query: String,
    found: Option<usize>,
    failed: bool,
    saved: (String, usize),
}

/// Скільки станів рядка пам'ятає Ctrl+_.
const UNDO_LIMIT: usize = 100;

impl Default for Prompt {
    fn default() -> Self {
        Self {
            line: Input::new("", 200),
            history: Vec::new(),
            history_pos: 0,
            typed: String::new(),
            completion: None,
            completion_task: None,
            enter_task: None,
            completion_tabbed: None,
            answer: Input::new("", 200),
            answer_key: None,
            undo: Vec::new(),
            yank_arg: None,
            search: None,
            typeahead: String::new(),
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
                // Керуючі послідовності (стрілки, звіти миші) і керуючі знаки.
                '\x1b' => {
                    while chars.peek().is_some_and(|n| !n.is_ascii_alphabetic() && *n != '\x1b') {
                        chars.next();
                    }
                    chars.next();
                }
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

    /// Рядок змінився — його попередній стан стає кроком Ctrl+_.
    fn remember(&mut self, before: (String, usize)) {
        if before.0 != self.line.value() {
            self.undo.push(before);
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
        }
    }

    /// Правка рядка readline (B-120): Ctrl+W, Ctrl+U, Ctrl+T, Alt+T,
    /// Alt+U, Alt+L, Alt+C.
    pub(crate) fn readline(&mut self, op: mc_widget::Readline) {
        let before = self.snapshot();
        if self.line.readline(op) {
            self.completion_task = None;
            self.remember(before);
        }
        self.yank_arg = None;
    }

    /// Ctrl+_ (`undo`): рядок до останньої правки.
    fn undo(&mut self) {
        if let Some((value, cursor)) = self.undo.pop() {
            self.line.set_value_at(value, cursor);
            self.completion_task = None;
        }
        self.yank_arg = None;
    }

    /// Alt+. (`yank-last-arg`): останнє слово попередньої команди на місце
    /// курсора; повтор одразу після — слово ще ранішої замість вставленого.
    pub(crate) fn yank_last_arg(&mut self) {
        let cursor = self.line.cursor();
        let (from, start, len) = match self.yank_arg {
            Some((index, start, len)) if start + len == cursor => (index, start, len),
            _ => (self.history.len(), cursor, 0),
        };
        let Some((index, word)) = (0..from).rev().find_map(|index| crate::histexpand::last_word(&self.history[index]).map(|word| (index, word))) else {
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

    /// Ctrl+R: початок пошуку чи наступний, ранішій збіг.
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

    /// Пошук Ctrl+R на екрані: підпис і знайдений рядок.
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

    /// Клавіша під час Ctrl+R. `Some(true)` — взята пошуком, `None` — пошук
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
    pub(crate) fn insert_name(&mut self, text: &str, extra_space: bool) {
        if text.is_empty() {
            return;
        }
        self.line.insert(&mc_ext::macros::name_quote(text));
        if extra_space {
            self.line.insert(" ");
        }
    }

    /// Enter: рядок — команда, історія — на кінець.
    /// Рядок забрано командою: Prompt порожній, позиція історії — за
    /// останнім записом, як після Enter у readline. Так для будь-якого
    /// бекенду: Run, Shell, перехоплений `cd`.
    pub(crate) fn take_command(&mut self) -> Option<String> {
        let line = self.line.value().trim().to_string();
        if line.is_empty() {
            return None;
        }
        self.completion_task = None;
        self.history_pos = self.history.len();
        self.line.set_value("");
        self.undo.clear();
        self.yank_arg = None;
        Some(line)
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
        // історію (`input.c:600`); Alt+N за останнім записом його повертає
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
        self.completion = None;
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
    pub(crate) fn escape_paste(&mut self, keystroke: &gpui::Keystroke) -> bool {
        if keystroke.key != "escape" || !self.line.value().contains('\n') {
            return false;
        }
        self.line.set_value("");
        true
    }

    /// I-15.3: друковані символи належать рядку, стрілки — панелі; рядок бере
    /// лише те, що він вставить, і команди `[input]` з Ctrl і Alt, яких
    /// панель не бере. Набраний рядок бере ще Ctrl+← / Ctrl+→ (`WordLeft`,
    /// `WordRight` `[input]` MC) і Home / End (SH-7.10). Подальший набір
    /// скасовує доповнення (SH-7.4).
    pub(crate) fn command_key(&mut self, keystroke: &gpui::Keystroke) -> bool {
        if let Some(taken) = self.search_key(keystroke) {
            return taken;
        }
        // Клавіші readline (B-120): тут — ті, яких не взяв keymap (Main log,
        // і Ctrl+W, Ctrl+_ під Panels); зайняті під Panels клавіші MC доходять
        // сюди діями `Prompt*`, лише коли в рядку щось набрано.
        if let Some(op) = readline_key(keystroke) {
            match op {
                PromptOp::Edit(op) => self.readline(op),
                PromptOp::Undo => self.undo(),
                PromptOp::YankLastArg => self.yank_last_arg(),
                PromptOp::Search => self.search_history(),
            }
            return true;
        }
        let printable = keystroke.key_char.as_deref().is_some_and(|c| c.chars().count() == 1 && !c.chars().next().is_some_and(char::is_control));
        let m = &keystroke.modifiers;
        let input_command = (m.control || m.alt) && !m.shift && matches!(keystroke.key.as_str(), "a" | "e" | "b" | "f" | "h" | "d" | "k" | "y" | "backspace") && !(m.control && m.alt);
        let plain = !m.control && !m.alt && !m.shift && !m.platform;
        let typed_motion = !self.is_empty()
            && ((m.control && !m.alt && !m.shift && matches!(keystroke.key.as_str(), "left" | "right")) || (plain && matches!(keystroke.key.as_str(), "home" | "end")));
        let editing = matches!(keystroke.key.as_str(), "backspace" | "delete") || input_command || typed_motion || (printable && !m.control && !m.alt && !m.platform);
        editing && self.typed_key(keystroke)
    }
}

/// Дія readline Prompt.
enum PromptOp {
    Edit(mc_widget::Readline),
    Undo,
    YankLastArg,
    Search,
}

/// Клавіша readline (B-120): Ctrl+W, Ctrl+U, Ctrl+T, Alt+T, Alt+U, Alt+L,
/// Alt+C, Ctrl+_, Alt+., Ctrl+R.
fn readline_key(keystroke: &gpui::Keystroke) -> Option<PromptOp> {
    use mc_widget::Readline as R;
    let m = &keystroke.modifiers;
    if m.platform {
        return None;
    }
    Some(match (m.control, m.alt, m.shift, keystroke.key.as_str()) {
        (true, false, false, "w") => PromptOp::Edit(R::UnixWordRubout),
        (true, false, false, "u") => PromptOp::Edit(R::UnixLineDiscard),
        (true, false, false, "t") => PromptOp::Edit(R::TransposeChars),
        (false, true, false, "t") => PromptOp::Edit(R::TransposeWords),
        (false, true, false, "u") => PromptOp::Edit(R::UpcaseWord),
        (false, true, false, "l") => PromptOp::Edit(R::DowncaseWord),
        (false, true, false, "c") => PromptOp::Edit(R::CapitalizeWord),
        // Ctrl+_ — це Ctrl+Shift+-: як прийде, залежить від розкладки.
        (true, false, _, "_") | (true, false, true, "-") => PromptOp::Undo,
        (false, true, false, ".") => PromptOp::YankLastArg,
        (true, false, false, "r") => PromptOp::Search,
        _ => return None,
    })
}

impl McShell {
    /// Клавіша readline (B-120, SL-5.10). Під Panels її займає команда MC:
    /// діє, лише коли в Prompt щось набрано (чи йде Ctrl+R), як Tab, інакше —
    /// команда MC тієї самої клавіші (SH-7.11). У Runs і на screen Shell
    /// команд MC на ній нема: там — як рядок bash у subshell MC, і на
    /// порожньому рядку теж (Ctrl+R — пошук в історії, R-20).
    fn prompt_readline(&mut self, op: PromptOp, cx: &mut Context<Self>) {
        let layer = self.input_layer();
        let empty = self.prompt.is_empty() && self.prompt.search.is_none();
        if !layer.prompt() || (empty && layer.screen() == Some(crate::input::InputLayer::Panels)) {
            cx.propagate();
            return;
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
    /// завжди, тож вони не провалюються до bash. Посеред Ctrl+R — пошук
    /// прийнято, далі рух, як у bash (`search_key`).
    pub(crate) fn prompt_motion(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let layer = self.input_layer();
        let empty = self.prompt.is_empty() && self.prompt.search.is_none();
        let panels = layer.screen() == Some(crate::input::InputLayer::Panels);
        let columns = matches!(key, "left" | "right") && panels && self.panels_take_arrows(window);
        if !layer.prompt() || (panels && empty) || columns {
            cx.propagate();
            return;
        }
        self.prompt.search_accept();
        if let Ok(keystroke) = gpui::Keystroke::parse(key) {
            self.prompt.line_mut().handle_key(&keystroke);
        }
        cx.notify();
    }

    pub(crate) fn prompt_kill_line(&mut self, _: &PromptKillLine, _: &mut Window, cx: &mut Context<Self>) {
        self.prompt_readline(PromptOp::Edit(mc_widget::Readline::UnixLineDiscard), cx);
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
        // Enter посеред Ctrl+R виконує знайдене, як у bash.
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
                self.prompt.take_command();
            } else if self.here_dir().is_some() {
                self.shell_enter(id, cx);
            }
            cx.notify();
            return;
        }
        // Розширення історії (`!!`, `!$`, `^старе^нове`) — до запуску:
        // Run іде неінтерактивним bash, де воно вимкнене (B-120, DR-269).
        match crate::histexpand::expand(self.prompt.line.value(), &self.prompt.history) {
            // `:p` — лише показати розширений рядок, як у bash, без запуску.
            Ok(Some(expanded)) if expanded.print => {
                self.prompt.line.set_value(expanded.line);
                cx.notify();
                return;
            }
            Ok(Some(expanded)) => self.prompt.line.set_value(expanded.line),
            Ok(None) => {}
            Err(err) => {
                self.modals.error(err);
                cx.notify();
                return;
            }
        }
        // Повноту рядка каже Parent shell (SL-5.4, SL-5.6, PT-4.8): неповний
        // лишається в Prompt з переводом рядка, як у Shell. Parent не
        // стартував чи не відповів — Enter іде далі, і Run покаже ту саму
        // причину.
        let line = self.prompt.line.value().to_string();
        let Some(parse) = self.quiet().and_then(|session| session.runner()).map(|runner| runner.parse(&line)) else {
            self.prompt_take_run(cx);
            return;
        };
        // Доповнення, що рахує, Enter не чекає: задача кидається, а з нею й
        // форк (PT-4.4).
        self.prompt.completion_task = None;
        let link = self.link_target();
        self.prompt.enter_task = Some(cx.spawn(async move |this, cx| {
            let complete = parse.await;
            this.update(cx, |this, cx| {
                // Рядок змінився, поки чекали, — Enter був для іншого тексту.
                if !this.still(&link) || this.prompt.line.value() != line {
                    return;
                }
                if let Ok(false) = complete {
                    let at = this.prompt.line.cursor();
                    this.prompt.line.set_value_at(format!("{line}\n"), at + 1);
                    cx.notify();
                    return;
                }
                this.prompt_take_run(cx);
            })
            .ok();
        }));
    }

    /// Enter над Parent shell з повним рядком: `exit`, простий `cd` чи Run.
    fn prompt_take_run(&mut self, cx: &mut Context<Self>) {
        let Some(line) = self.prompt.take_command() else { return };
        // `exit` і `logout` у Parent shell закривають Runs (SL-5.9, SL-10.2);
        // у Shell вони — звичайні команди мостом.
        if is_exit(&line) {
            self.close_runs_screen(cx);
            return;
        }
        // Перехоплений `cd` в історію не йде (SL-9.4).
        if self.prompt_cd(&line, cx) {
            return;
        }
        if !self.run_prompt(&line, cx) {
            self.prompt.line.set_value(&line);
        }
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
        // `cd.c:91`: `str_shell_unescape` — вставлене Alt+Enter `My\ Docs`
        // і набране в лапках ведуть у той самий каталог.
        let target = mc_ext::shell_unescape(rest.trim());
        let values: Vec<(String, String)> = variable_names(&target)
            .into_iter()
            .map(|name| {
                let value = self.host_var(&name).unwrap_or_default();
                (name, value)
            })
            .collect();
        self.cd_to(&expand_variables(&target, &values), cx);
        true
    }

    /// SL-9.4, бекенд Shell: чи `cd` робить Pult. Перехід у VFS — ціль-адреса
    /// чи панель в архіві або на сервері — bash не зробить, тож такий рядок
    /// бере Pult за правилом MC (`command.c:189`). З решти Pult бере лише
    /// очевидно простий рядок, якому не треба розбору shell; усе інше — лапки,
    /// `\`, змінні, `!`, шаблони, кілька слів — виконує bash сам.
    fn pult_takes_shell_cd(&self, line: &str) -> bool {
        let Some(arg) = cd_argument(line).map(str::trim) else { return false };
        !self.list(self.active).cwd.is_local() || crate::paths::is_address(arg) || is_plain_cd_word(arg)
    }

    pub(crate) fn cd_to(&mut self, target: &str, cx: &mut Context<Self>) {
        // `cd sftp://…` — сервер SFTP (`vfs_path_from_str`), `cd ops://…` —
        // хост з Opsbox.
        if crate::sftp::remote_link(target) {
            self.sftp_cd(self.active, target, cx);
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
            match self.resolve_in_panel(target, self.active, crate::paths::Absolute::Local) {
                Ok(path) => path,
                Err(bad) => {
                    self.modals.error(bad.to_string());
                    cx.notify();
                    return;
                }
            }
        };
        // Чи це каталог, скаже Opsbox, читаючи його.
        let failure = format!("Cannot change directory to\n{}", path.display());
        self.navigate(self.active, crate::panelload::Nav::Cd(path, failure), cx);
        cx.notify();
    }

    /// Ім'я — у Prompt ([`Prompt::insert_name`]).
    pub(crate) fn put_into_prompt(&mut self, text: &str, extra_space: bool, cx: &mut Context<Self>) {
        self.prompt.insert_name(text, extra_space);
        cx.notify();
    }

    /// `midnight_put_panel_path`: повний шлях каталогу панелі зі слешем у
    /// кінці, без пробілу. `~` в екранованому шляху shell не розгорнув би.
    fn put_panel_path(&mut self, side: Side, cx: &mut Context<Self>) {
        let list = self.list(side);
        let mut path = list.cwd.display();
        if !path.ends_with('/') {
            path.push('/');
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
            let name = entry.display_name();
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
            let path = entry.path().display();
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

    /// Імена для Ctrl+X T / Ctrl+X Ctrl+T (`put_tagged`, `filemanager.c:759`):
    /// позначені, а без них — запис під курсором. Панель не в режимі списку
    /// (Info, Quick view) — нічого: її списку не видно (`filemanager.c:790`).
    pub(crate) fn tagged_names(&self, side: Side) -> Vec<String> {
        if self.mode(side) != crate::PanelMode::Listing {
            return Vec::new();
        }
        let list = self.list(side);
        if list.marked.is_empty() {
            return list.selected().filter(|e| !e.is_parent).map(|e| e.display_name()).into_iter().collect();
        }
        let mut marked: Vec<usize> = list.marked.iter().copied().collect();
        marked.sort_unstable();
        marked.into_iter().filter_map(|i| list.entries().get(i)).map(|e| e.display_name()).collect()
    }

    /// Tab, Alt+Tab, Esc Tab у Prompt (SH-7.2): варіанти дає bash. Порожній
    /// Prompt — клавіша далі, панелям (Tab перемикає панелі, як у MC).
    pub(crate) fn complete(&mut self, _: &Complete, window: &mut Window, cx: &mut Context<Self>) {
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
        let Some(dir) = list.cwd.as_local().map(std::path::Path::to_path_buf).filter(|_| list.cwd.is_local()) else {
            return;
        };
        let line = self.prompt.line.value().to_string();
        let cursor = self.prompt.line.cursor();
        let asked = line.clone();
        let work = move |session: mc_session::Session| async move {
            match session.runner() {
                Some(runner) => Some(runner.complete(&asked, cursor, &dir).await),
                None => None,
            }
        };
        // Подальший набір чи Esc кидає задачу — і запит: Opsbox убиває форк
        // (SH-7.4). Доповнення — того самого зв'язку й рядка.
        self.prompt.completion_task = self.call_owned_in(self.link_target(), crate::call::Call::action(), work, move |this, found, window, cx| {
            let completion = match found {
                Some(Ok(completion)) => completion,
                // Parent не стартував — причина повідомленням, як невдалий
                // запуск Run (PT-4.7).
                Some(Err(mc_vfs::VfsError::NotStarted(reason))) => {
                    this.modals.error(reason);
                    cx.notify();
                    return;
                }
                Some(Err(err)) => {
                    log::warn!("completion: {err}");
                    return;
                }
                None => return,
            };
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
        let current: String = line.chars().skip(completion.word_start).take(cursor.saturating_sub(completion.word_start)).collect();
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
        let start_x = mc_text::display_width(&self.displayed_prompt(columns));
        let prefix: String = line.chars().take(completion.word_start).collect();
        let count = candidates.len();
        let start_y = lines.saturating_sub(1);
        let h = (count + 2).min(start_y.max(3));
        let y = start_y.saturating_sub(h);
        let maxlen = candidates.iter().map(|c| mc_text::display_width(c)).max().unwrap_or(0);
        let w = (maxlen + 4).min(columns);
        let mut x = (start_x + mc_text::display_width(&prefix)).saturating_sub(self.prompt.line.first_shown() + 2);
        if x + w > columns {
            x = columns.saturating_sub(w);
        }
        let word: String = line.chars().skip(completion.word_start + completion.quote.chars().count()).take(cursor.saturating_sub(completion.word_start + completion.quote.chars().count())).collect();
        let word = unescape(&word);
        let filter = crate::chooser::CompletionFilter { base: word.chars().count(), word, all: candidates.clone(), shown: (0..candidates.len()).collect() };
        let names = candidates.clone();
        self.prompt.completion = Some((line, cursor, completion));
        // Доповнення — без заголовка (`dlg_create (…, NULL)`). Вибраний рядок
        // — підпис зі звуженого списку, тож продовження бере саме його.
        self.modals.show(
            crate::chooser::ChooserDialog::new("Completion", candidates, move |this, end, _, cx| {
                match end {
                    crate::chooser::ChooserEnd::Chosen(index) => {
                        if let Some(chosen) = names.get(index) {
                            this.completion_chosen(chosen, cx);
                        }
                    }
                    _ => this.prompt.completion = None,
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
    pub(crate) fn completion_chosen(&mut self, chosen: &str, cx: &mut Context<Self>) {
        if let Some((_, _, completion)) = self.prompt.completion.take() {
            let (line, cursor) = (self.prompt.line.value().to_string(), self.prompt.line.cursor());
            self.apply_completion(&line, cursor, &completion, chosen, true, cx);
        }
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
        let items = self.prompt.history.clone();
        let current = (self.prompt.history_pos < items.len()).then_some(self.prompt.history_pos);
        let columns = self.window_columns(window);
        let anchor = (
            self.screen_rows(window).saturating_sub(1),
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
        // (Shell вільний); зайнятому — клавіша йде програмі.
        if !self.input_layer().prompt() {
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
        if !self.input_layer().prompt() {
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

/// Імена змінних `$X` і `${X}` у шляху `cd`.
fn variable_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some((_, after)) = rest.split_once('$') {
        rest = after;
        let body = rest.strip_prefix('{').unwrap_or(rest);
        let name: String = body.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// `$X` і `${X}` — значеннями; `~` на початку лишається для панелі.
fn expand_variables(text: &str, values: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (name, value) in values {
        out = out.replace(&format!("${{{name}}}"), value).replace(&format!("${name}"), value);
    }
    out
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
mod metacharacter_tests {
    use super::has_unquoted_metacharacters as meta;

    #[test]
    fn змінні_в_cd() {
        assert_eq!(super::variable_names("$HOME/x/${PROJ}"), vec!["HOME", "PROJ"]);
        let values = [("HOME".to_string(), "/h".to_string()), ("PROJ".to_string(), "p".to_string())];
        assert_eq!(super::expand_variables("$HOME/x/${PROJ}", &values), "/h/x/p");
    }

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

    fn key(prompt: &mut Prompt, key: &str) -> bool {
        prompt.command_key(&gpui::Keystroke::parse(key).unwrap())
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
        // Shift+Home — виділення панелі, не рядка.
        assert!(!key(&mut prompt, "shift-home"));
    }

    /// Команда, дістана Alt+P і виконана, забирає рядок через
    /// `take_command`: нова історія з Opsbox застає позицію в кінці, і Alt+P
    /// дає саме цю команду, а не передостанню.
    #[test]
    fn alt_p_після_команди_з_історії_дає_останню() {
        let mut prompt = Prompt::default();
        let history = |lines: &[&str]| lines.iter().map(|line| line.to_string()).collect::<Vec<_>>();
        prompt.set_history(history(&["ls", "pwd", "date"]));
        prompt.history_prev();
        prompt.history_prev();
        assert_eq!(prompt.line().value(), "pwd");
        assert_eq!(prompt.take_command().as_deref(), Some("pwd"));
        prompt.set_history(history(&["ls", "pwd", "date", "pwd"]));
        prompt.history_prev();
        assert_eq!(prompt.line().value(), "pwd");
        prompt.history_prev();
        assert_eq!(prompt.line().value(), "date");
    }
}
