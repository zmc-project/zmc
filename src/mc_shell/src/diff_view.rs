//! Переглядач різниць (§20) — `ydiff.c` MC.
//!
//! Файли лежать на хості Opsbox, як у MC на диску: злиття одразу переписує
//! файл, а перед першою зміною робить резервну копію `ім'я~~~`
//! (`do_merge_hunk`). `Save` прибирає копії, вихід без збереження повертає
//! файли з них (`dview_ok_to_exit`). Тому редактор, відкритий з переглядача,
//! бачить той самий вміст, а `Redo` просто перечитує файли. Читає, пише й
//! звіряє файли Opsbox (P-6.5).

use super::*;
use mc_diff::{Ch, LEFT, RIGHT};

/// Суфікс резервної копії злиття (`"~~~"` у `do_merge_hunk`).
const BACKUP_SUFFIX: &str = "~~~";

/// Файл половини на мить читання (bigjob opsbox-protocol PT-6.17): його
/// вузол і відбиток (TS-7.1). Злиття пишеться `rewrite` з `unchanged` на
/// цьому вузлі: файл, підмінений чи змінений після читання, Opsbox не
/// перепише (`Changed`). Після переприв'язки вузол мертвий, і половина
/// перечитується.
#[derive(Clone)]
pub(crate) struct Seen {
    node: mc_session::Node,
    stamp: mc_vfs::Stamp,
}

/// Прочитане для порівняння: рядки обох файлів, зведення, файли половин.
pub(crate) type DiffRead = ([Vec<mc_diff::FileLine>; 2], mc_diff::Diff, [Option<Seen>; 2]);

pub(crate) struct DiffState {
    /// Обидві половини — справжні місця (SPEC §45.6): файл сервера чи
    /// архіву читається з самого місця, без копії.
    pub(crate) paths: [mc_vfs::VfsPath; 2],
    files: [Vec<mc_diff::FileLine>; 2],
    pub(crate) diff: mc_diff::Diff,
    /// Перший показаний рядок зведення (`skip_rows`).
    skip_rows: usize,
    /// Скільки знакомісць сховано ліворуч (`skip_cols`).
    skip_cols: usize,
    /// Колонка символів стану (`ShowSymbols`).
    display_symbols: bool,
    /// Колонка номерів рядків (`ShowNumbers`).
    display_numbers: bool,
    tab_size: usize,
    /// Який файл у лівій половині (`ord`, `Swap`).
    ord: usize,
    /// Одна половина на весь екран (`SplitFull`).
    full: bool,
    /// Зсув межі половин (`bias`, `SplitMore`/`SplitLess`).
    bias: isize,
    /// Файл змінено злиттям, і є резервна копія (`merged`).
    pub(crate) merged: [bool; 2],
    /// Довгі рядки переносяться за шириною половини (Ctrl+W, як у
    /// редакторі; у MC переносу нема). Типово ввімкнено.
    wrap: bool,
    /// Порівняння буфера редактора з його файлом (B-079): праворуч —
    /// тимчасова копія буфера.
    pub(crate) buffer: Option<BufferDiff>,
    /// Злиття, що лишились після `Save` (переглядач закрився зі змінами).
    pub(crate) kept: [bool; 2],
    /// Файли перечитуються у фоні: нове злиття чекає, щоб не рахуватись
    /// від старого змісту, закриття — щоб не лишити файл напівзаписаним.
    pub(crate) busy: bool,
    /// Файли на хості, яким відповідають `files`.
    seen: [Option<Seen>; 2],
}

/// Ліва половина — файл редактора на диску, права — копія його буфера.
/// F5 переносить шматок буфера у файл (зберегти лише вибрані зміни), F15 —
/// шматок файла в буфер; буфер бере копію, коли переглядач закривається.
pub(crate) struct BufferDiff {
    /// Файл, відкритий у редакторі, — шлях екрана (B-123), для підписів.
    pub(crate) file: mc_vfs::VfsPath,
    /// Пункт списку сесії редактора, з якого порівнюють (bigjob screen-cache
    /// EK-3.2): за ним злите знаходить свій буфер.
    pub(crate) entry: Option<u64>,
    /// Копія буфера (права половина) — копія вікна на хості, а не місце
    /// (EN-4.4): її відпускає закриття екрана, лишає людині — `keep`.
    pub(crate) copy: mc_session::CopyGuard,
    /// Буфер байтами файла, з яких знято копію: якщо в редакторі його
    /// відтоді змінили, злите в копію не заміняє буфер мовчки.
    pub(crate) original: Vec<u8>,
}

/// Команди переглядача (`dview_execute_cmd`, `ydiff.c:3001`).
#[derive(Debug, Clone, Copy)]
pub(crate) enum DiffCmd {
    ShowSymbols,
    ShowNumbers,
    SplitFull,
    SplitEqual,
    SplitMore,
    SplitLess,
    Tab(usize),
    Swap,
    Redo,
    HunkNext,
    HunkPrev,
    Merge,
    MergeOther,
    Top,
    Bottom,
    Up,
    Down,
    PageUp,
    PageDown,
    Left,
    Right,
    LeftQuick,
    RightQuick,
    Home,
    /// Колесо миші: ±2 рядки (`dview_mouse_callback`).
    Scroll(isize),
    /// Перенос рядків (Ctrl+W).
    Wrap,
}

impl DiffState {
    pub(crate) fn new(paths: [mc_vfs::VfsPath; 2], (files, diff, seen): DiffRead) -> Self {
        Self {
            paths,
            files,
            diff,
            skip_rows: 0,
            skip_cols: 0,
            display_symbols: false,
            display_numbers: false,
            tab_size: 8,
            ord: LEFT,
            full: false,
            bias: 0,
            merged: [false, false],
            wrap: true,
            buffer: None,
            kept: [false, false],
            busy: false,
            seen,
        }
    }

    /// `dview_reread`: файли з хоста (Opsbox) і нове зведення; зведення
    /// рахується у фоні — великі файли рахуються секундами. Мітка — до
    /// читання: зміна посеред читання покажеться як застарілість.
    /// `buffers` — половина, відкрита в редакторі, читається з його буфера:
    /// бік різниць — той самий документ (SPEC §45.6).
    pub(crate) async fn read(
        host: mc_session::Session,
        paths: [mc_vfs::VfsPath; 2],
        buffers: [Option<Vec<u8>>; 2],
        background: gpui::BackgroundExecutor,
    ) -> Result<DiffRead, String> {
        // Вузол і читання на ньому — конвеєром (PT-6.17): дані вузла — з
        // мить знаходження, до читання.
        let mut bytes = Vec::new();
        let mut seen = [None, None];
        for (side, (path, buffer)) in paths.iter().zip(buffers).enumerate() {
            let mc_session::Found { object, reply } = host.files().node(path, true);
            let (meta, data) = match buffer {
                Some(buffer) => (reply.await, Ok(buffer)),
                None => futures::join!(reply, object.read_all()),
            };
            bytes.push(data.map_err(|err| format!("Cannot read file\n{}\n{err}", path.display()))?);
            seen[side] = meta.ok().map(|meta| Seen { node: object, stamp: mc_vfs::Stamp::of(&meta) });
        }
        let (files, diff) = background
            .spawn(async move {
                let files = [mc_diff::lines(&bytes[LEFT]), mc_diff::lines(&bytes[RIGHT])];
                let diff = mc_diff::compare(&files[LEFT], &files[RIGHT]);
                (files, diff)
            })
            .await;
        Ok((files, diff, seen))
    }

    /// Файл на диску вже не той, що показано: його змінив редактор чи хтось
    /// інший, підмінили, або вузол мертвий після переприв'язки.
    pub(crate) async fn is_stale(seen: [Option<Seen>; 2]) -> bool {
        for seen in seen.into_iter().flatten() {
            if !seen.node.metadata().await.is_ok_and(|meta| mc_vfs::Stamp::of(&meta) == seen.stamp) {
                return true;
            }
        }
        false
    }

    pub(crate) fn seen(&self) -> [Option<Seen>; 2] {
        self.seen.clone()
    }

    /// Межі прокрутки з `dview_update`: не далі останнього рядка.
    fn clamp(&mut self) {
        self.skip_rows = self.skip_rows.min(self.diff.len().saturating_sub(1));
    }

    /// `dview_compute_split`: межа не ближче двох знакомісць до краю.
    fn compute_split(&mut self, delta: isize, columns: usize) {
        let half1 = (columns / 2) as isize;
        let half2 = columns as isize - half1;
        self.bias = (self.bias + delta).clamp(2 - half1, half2 - 2);
    }

    /// Ширини половин (`dview_update`).
    fn widths(&self, columns: usize) -> (usize, usize) {
        if self.full {
            return (columns, 0);
        }
        let half1 = (columns / 2) as isize;
        let half2 = columns as isize - half1;
        (
            (half1 + self.bias).max(0) as usize,
            (half2 - self.bias).max(0) as usize,
        )
    }

    /// Ширина колонки номерів (`display_numbers` у MC — кількість цифр).
    fn number_width(&self) -> usize {
        if self.display_numbers {
            self.diff.nwidth()
        } else {
            0
        }
    }

    /// `do_merge_hunk`: новий зміст файла тієї половини, куди йде шматок.
    fn merge_plan(&self, direction: mc_diff::Direction) -> Option<(usize, Vec<u8>)> {
        let files = [self.files[LEFT].as_slice(), self.files[RIGHT].as_slice()];
        mc_diff::merge_hunk(&self.diff, self.skip_rows, direction, files).map(|(side, content)| (side, content.concat()))
    }

    /// `dview_save`: зміни лишаються, копії йдуть геть. Повертає, які
    /// половини мали незбережені злиття, і копії, які прибрати.
    pub(crate) fn save(&mut self) -> ([bool; 2], Vec<mc_vfs::VfsPath>) {
        let saved = self.merged;
        let mut backups = Vec::new();
        for side in [LEFT, RIGHT] {
            if self.merged[side] {
                backups.push(backup_path(&self.paths[side]));
                self.merged[side] = false;
                self.kept[side] = true;
            }
        }
        (saved, backups)
    }

    /// Вихід без збереження: які файли повернути з яких копій.
    pub(crate) fn discard(&mut self) -> Vec<(mc_vfs::VfsPath, mc_vfs::VfsPath)> {
        let mut restores = Vec::new();
        for side in [LEFT, RIGHT] {
            if self.merged[side] {
                restores.push((self.paths[side].clone(), backup_path(&self.paths[side])));
                self.merged[side] = false;
            }
        }
        restores
    }

    pub(crate) fn is_merged(&self) -> bool {
        self.merged[LEFT] || self.merged[RIGHT]
    }

    /// Номер рядка файлу `side` у верхньому рядку показу (`get_line_numbers`).
    pub(crate) fn top_line(&self, side: usize) -> usize {
        self.diff.line_numbers(side, self.skip_rows).0
    }

    pub(crate) fn ord(&self) -> usize {
        self.ord
    }
}

/// Резервна копія злиття поруч із файлом, на тому самому місці.
fn backup_path(path: &mc_vfs::VfsPath) -> mc_vfs::VfsPath {
    let mut name = path.file_name().unwrap_or_default();
    name.push(BACKUP_SUFFIX);
    match path.parent() {
        Some(dir) => dir.join(&name),
        None => path.clone(),
    }
}

/// `cvt_mget` / `cvt_mgeta`: табуляції розгорнуті, `skip` знакомісць
/// сховано, кінцевий `\r` показаний як `^M`, недруковані — `.`. Кожне
/// знакомісце несе індекс символу вихідного рядка — для горизонтальної
/// відмінності.
fn cvt_line(text: &str, skip: usize, width: usize, tab_size: usize) -> Vec<(char, usize)> {
    let mut out = Vec::new();
    let mut skip = skip;
    let mut used = 0;
    let chars: Vec<char> = text.chars().collect();
    let mut column = 0;
    for (k, &ch) in chars.iter().enumerate() {
        if used >= width {
            break;
        }
        if ch == '\t' {
            let spaces = tab_size - column % tab_size;
            column += spaces;
            for _ in 0..spaces {
                if skip > 0 {
                    skip -= 1;
                } else if used < width {
                    out.push((' ', k));
                    used += 1;
                }
            }
            continue;
        }
        if ch == '\r' && k + 1 == chars.len() {
            if skip == 0 {
                if width - used > 1 {
                    out.push(('^', k));
                    out.push(('M', k));
                } else {
                    out.push(('.', k));
                }
            }
            break;
        }
        column += 1;
        if skip > 0 {
            skip -= 1;
            continue;
        }
        let ch = if ch.is_control() { '.' } else { ch };
        let w = mc_text::char_width(ch).max(1);
        if used + w > width {
            break;
        }
        out.push((ch, k));
        used += w;
    }
    out
}

/// Шматки рядка по `width` знакомісць: широкий знак не розрізається.
/// Порожній рядок — один порожній шматок.
fn wrap_cells(cells: Vec<(char, usize)>, width: usize) -> Vec<Vec<(char, usize)>> {
    let mut rows = vec![Vec::new()];
    let mut used = 0;
    for cell in cells {
        let w = mc_text::char_width(cell.0).max(1);
        if used + w > width && used > 0 {
            rows.push(Vec::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push(cell);
        }
        used += w;
    }
    rows
}

/// Знакомісця рядка `index` половини `side` по рядках екрана: без переносу —
/// один рядок від `skip_cols`, з переносом — увесь рядок шматками по
/// `text_width`. Заповнювач і рядок за кінцем — один порожній.
fn line_rows(state: &DiffState, side: usize, index: usize, text_width: usize) -> Vec<Vec<(char, usize)>> {
    let Some(line) = state.diff.sides[side].get(index) else {
        return vec![Vec::new()];
    };
    if line.line == 0 {
        return vec![Vec::new()];
    }
    if !state.wrap {
        return vec![cvt_line(&line.text, state.skip_cols, text_width, state.tab_size)];
    }
    wrap_cells(cvt_line(&line.text, 0, usize::MAX, state.tab_size), text_width.max(1))
}

/// Що екран просить у вікна (EN-14.3): послуги з номером свого екрана,
/// виконані після того, як екран віддав керування.
pub(crate) type ScreenAfter = Box<dyn FnOnce(&mut McShell, &mut Window, &mut Context<McShell>)>;

/// Що екран бачить під час дії: свій номер, розмір вікна й чергу послуг.
pub(crate) struct ScreenCx {
    pub id: u64,
    pub columns: usize,
    /// `dview->height` — рядки рамки: екран без рядка стану.
    pub height: usize,
    after: Vec<ScreenAfter>,
}

impl ScreenCx {
    pub(crate) fn after(&mut self, f: impl FnOnce(&mut McShell, &mut Window, &mut Context<McShell>) + 'static) {
        self.after.push(Box::new(f));
    }
}

impl DiffState {
    /// Дія над переглядачем (`dview_execute_cmd`, `ydiff.c:3001`): `false` —
    /// не його, дія йде далі звичайним шляхом.
    pub(crate) fn action(&mut self, action: &dyn gpui::Action, scx: &mut ScreenCx) -> bool {
        let any = action.as_any();
        let cmd = if any.is::<ShowSymbols>() {
            DiffCmd::ShowSymbols
        } else if any.is::<ShowNumbers>() {
            DiffCmd::ShowNumbers
        } else if any.is::<SplitFull>() {
            DiffCmd::SplitFull
        } else if any.is::<SplitEqual>() {
            DiffCmd::SplitEqual
        } else if any.is::<SplitMore>() {
            DiffCmd::SplitMore
        } else if any.is::<SplitLess>() {
            DiffCmd::SplitLess
        } else if any.is::<Tab2>() {
            DiffCmd::Tab(2)
        } else if any.is::<Tab3>() {
            DiffCmd::Tab(3)
        } else if any.is::<Tab4>() {
            DiffCmd::Tab(4)
        } else if any.is::<Tab8>() {
            DiffCmd::Tab(8)
        } else if any.is::<Swap>() {
            DiffCmd::Swap
        } else if any.is::<Redo>() {
            DiffCmd::Redo
        } else if any.is::<HunkNext>() {
            DiffCmd::HunkNext
        } else if any.is::<HunkPrev>() {
            DiffCmd::HunkPrev
        } else if any.is::<Merge>() {
            DiffCmd::Merge
        } else if any.is::<MergeOther>() {
            DiffCmd::MergeOther
        } else if any.is::<Top>() {
            DiffCmd::Top
        } else if any.is::<Bottom>() {
            DiffCmd::Bottom
        } else if any.is::<Up>() {
            DiffCmd::Up
        } else if any.is::<Down>() {
            DiffCmd::Down
        } else if any.is::<PageUp>() {
            DiffCmd::PageUp
        } else if any.is::<PageDown>() {
            DiffCmd::PageDown
        } else if any.is::<Left>() {
            DiffCmd::Left
        } else if any.is::<Right>() {
            DiffCmd::Right
        } else if any.is::<LeftQuick>() {
            DiffCmd::LeftQuick
        } else if any.is::<RightQuick>() {
            DiffCmd::RightQuick
        } else if any.is::<Home>() {
            DiffCmd::Home
        } else if any.is::<WrapMode>() {
            DiffCmd::Wrap
        } else if any.is::<Save>() {
            // F2 (`dview_save`): копії злиттів геть.
            let id = scx.id;
            scx.after(move |shell, _, cx| shell.diff_save(id, cx));
            return true
        } else if any.is::<Edit>() || any.is::<EditOther>() {
            self.edit(any.is::<EditOther>(), scx);
            return true;
        } else {
            return false;
        };
        self.cmd(cmd, scx);
        true
    }

    /// Команда переглядача.
    pub(crate) fn cmd(&mut self, cmd: DiffCmd, scx: &mut ScreenCx) {
        let (columns, height, id) = (scx.columns, scx.height, scx.id);
        match cmd {
            DiffCmd::ShowSymbols => self.display_symbols = !self.display_symbols,
            DiffCmd::ShowNumbers => self.display_numbers = !self.display_numbers,
            DiffCmd::SplitFull => self.full = !self.full,
            DiffCmd::SplitEqual if !self.full => self.bias = 0,
            DiffCmd::SplitMore if !self.full => self.compute_split(1, columns),
            DiffCmd::SplitLess if !self.full => self.compute_split(-1, columns),
            DiffCmd::SplitEqual | DiffCmd::SplitMore | DiffCmd::SplitLess => {}
            DiffCmd::Tab(size) => self.tab_size = size,
            DiffCmd::Swap => self.ord ^= 1,
            DiffCmd::Redo => scx.after(move |shell, _, cx| shell.diff_refresh(id, None, true, cx)),
            DiffCmd::HunkNext => self.skip_rows = self.diff.find_next_hunk(self.skip_rows),
            DiffCmd::HunkPrev => self.skip_rows = self.diff.find_prev_hunk(self.skip_rows),
            DiffCmd::Merge | DiffCmd::MergeOther => {
                let direction = if matches!(cmd, DiffCmd::Merge) {
                    mc_diff::Direction::FromLeftToRight
                } else {
                    mc_diff::Direction::FromRightToLeft
                };
                if !self.busy
                    && let Some(plan) = self.merge_plan(direction)
                {
                    scx.after(move |shell, _, cx| shell.diff_refresh(id, Some(plan), true, cx));
                }
            }
            DiffCmd::Top => self.skip_rows = 0,
            DiffCmd::Bottom => self.skip_rows = self.diff.len().saturating_sub(1),
            DiffCmd::Up => self.skip_rows = self.skip_rows.saturating_sub(1),
            DiffCmd::Down => self.skip_rows += 1,
            DiffCmd::PageUp if height > 2 => self.skip_rows = self.skip_rows.saturating_sub(height - 2),
            DiffCmd::PageDown if height > 2 => self.skip_rows += height - 2,
            DiffCmd::PageUp | DiffCmd::PageDown => {}
            DiffCmd::Left => self.skip_cols = self.skip_cols.saturating_sub(1),
            DiffCmd::Right => self.skip_cols += 1,
            DiffCmd::LeftQuick => self.skip_cols = self.skip_cols.saturating_sub(8),
            DiffCmd::RightQuick => self.skip_cols += 8,
            DiffCmd::Home => self.skip_cols = 0,
            DiffCmd::Scroll(delta) => self.skip_rows = self.skip_rows.saturating_add_signed(delta),
            DiffCmd::Wrap => {
                self.wrap = !self.wrap;
                self.skip_cols = 0;
            }
        }
        self.clamp();
    }

    /// F4 / F14 у переглядачі: редактор на файлі тієї половини, з
    /// верхнього рядка показу (`dview_edit`); після нього зведення
    /// перечитується. Порівняння буфера з диском: обидві половини — це файл
    /// редактора, під яким відкрито переглядач, тож F4 і F14 ведуть у сам
    /// редактор, а не в тимчасову копію, чиї правки зникли б разом із нею.
    fn edit(&self, other: bool, scx: &mut ScreenCx) {
        let side = if other { self.ord() ^ 1 } else { self.ord() };
        let line = self.top_line(side).max(1) as u32;
        // Справжній файл, і з сервера чи архіву теж (SPEC §45.6).
        let path = match &self.buffer {
            Some(buffer) => buffer.file.clone(),
            None => self.paths[side].clone(),
        };
        let at = crate::open::At::Caret(mc_text::column::TextPos::at_line(line, mc_text::column::CharCol::new(0)));
        scx.after(move |shell, window, cx| shell.open_file(crate::open::OpenRequest::edit(path).at(at), window, cx));
    }
}

impl McShell {
    /// Переглядач різниць `id` за номером екрана.
    pub(crate) fn diff_by_id(&self, id: u64) -> Option<&DiffState> {
        match self.screen_by_id(id) {
            Some(Screen::Diff(state)) => Some(state),
            _ => None,
        }
    }

    pub(crate) fn diff_by_id_mut(&mut self, id: u64) -> Option<&mut DiffState> {
        match self.screen_by_id_mut(id) {
            Some(Screen::Diff(state)) => Some(state),
            _ => None,
        }
    }

    /// Виклик активного переглядача різниць; його послуги вікна —
    /// після. `None` — активний екран не він.
    pub(crate) fn with_active_diff<R>(&mut self, window: &mut Window, cx: &mut Context<Self>, call: impl FnOnce(&mut DiffState, &mut ScreenCx) -> R) -> Option<R> {
        let mut scx = ScreenCx {
            id: self.active_screen(),
            columns: self.metrics.columns_in(window.viewport_size().width),
            height: self.file_rows(window),
            after: Vec::new(),
        };
        let Screen::Diff(state) = self.screen_mut() else {
            return None;
        };
        let result = call(state, &mut scx);
        for after in scx.after {
            after(self, window, cx);
        }
        cx.notify();
        Some(result)
    }

    /// Дія вікна — спершу активному екрану-об'єкту (пілот Diff, EN-14.3):
    /// на шарі екрана, без діалогу й меню над ним. `true` — екран узяв.
    pub(crate) fn screen_action(&mut self, action: &dyn gpui::Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.input_layer().top() != crate::input::InputLayer::DiffViewer {
            return false;
        }
        self.with_active_diff(window, cx, |state, scx| state.action(action, scx)).unwrap_or(false)
    }
}

impl McShell {
    /// Розмір поділу панелей; у переглядачі різниць ці дії бере він сам.
    pub(crate) fn split_equal(&mut self, _: &SplitEqual, window: &mut Window, cx: &mut Context<Self>) {
        self.panels_split(0, window, cx);
    }

    pub(crate) fn split_more(&mut self, _: &SplitMore, window: &mut Window, cx: &mut Context<Self>) {
        self.panels_split(1, window, cx);
    }

    pub(crate) fn split_less(&mut self, _: &SplitLess, window: &mut Window, cx: &mut Context<Self>) {
        self.panels_split(-1, window, cx);
    }

    /// Перечитати файли активного переглядача різниць і порівняти наново —
    /// у фоні (B-053): великі файли рахуються секундами. `merge` — спершу
    /// записати в половину новий зміст (`do_merge_hunk`: першого разу — з
    /// копією `~~~`). Також після редактора, відкритого з переглядача
    /// (`dview_edit` → `dview_redo`). `action` — дія людини (Redo, злиття):
    /// без зв'язку — пояснення, помилка — повідомленням (SO-1.4); інакше —
    /// службове перечитування, що мовчить.
    pub(crate) fn diff_refresh(&mut self, id: u64, merge: Option<(usize, Vec<u8>)>, action: bool, cx: &mut Context<Self>) {
        let Some(state) = self.diff_by_id_mut(id) else {
            return;
        };
        // Місце, що не дає запису (архів): злиття нікуди б не пішло.
        if let Some((side, _)) = &merge
            && !mc_vfs::caps(&state.paths[*side]).write
        {
            self.modals.error("Cannot merge into a file inside an archive");
            cx.notify();
            return;
        }
        // Буфер половини, відкритої в редакторі, змінився після порівняння
        // (правка без запису, повернення в Diff): злиття, пораховане від
        // показаного тексту, відкотило б правки. Не зливати — перечитати
        // порівняння з буфера, і людина бачить, що злиття дає тепер.
        let compares_files = state.buffer.is_none();
        if let Some((side, _)) = &merge
            && compares_files
        {
            let side = *side;
            let shown = state.files[side].concat();
            if self.diff_buffers(id, cx)[side].as_ref().is_some_and(|bytes| *bytes != shown) {
                self.diff_refresh(id, None, action, cx);
                return;
            }
        }
        // Половина, відкрита в редакторі (Compare files): злиття — правка
        // його документа, видна одразу; файл пише лише документ, F2 (SPEC
        // §45.6).
        let merge = match merge {
            Some((side, content)) if compares_files && self.merge_into_editor(id, side, &content, cx) => None,
            other => other,
        };
        let buffers = self.diff_buffers(id, cx);
        // Сесія потрібна до того, як переглядач стане «зайнятим»: виклик
        // без неї не почався б, і `busy` лишився б назавжди.
        let ready = if action { self.session_ready(cx) } else { self.quiet().is_some() };
        if !ready {
            return;
        }
        let Some(state) = self.diff_by_id_mut(id) else {
            return;
        };
        let paths = state.paths.clone();
        let seen = merge.as_ref().and_then(|(side, _)| state.seen[*side].clone());
        // Перше злиття в половину: ознака ставиться до запису — вихід
        // спитає «Quit», навіть якщо запис ще йде чи впав після копії.
        let backup = merge.as_ref().map(|(side, _)| *side).filter(|side| !state.merged[*side]);
        if let Some(side) = backup {
            state.merged[side] = true;
        }
        state.busy = true;
        // Відповідь — цьому переглядачеві, хоч би він був уже й не згори.
        let target = crate::targets::Target::Screen(id);
        let background = cx.background_executor().clone();
        let work = {
            let paths = paths.clone();
            move |host: mc_session::Session| async move {
                // `Err((копії нема, повідомлення))`.
                let mut changed = None;
                if let Some((side, content)) = &merge {
                    let path = &paths[*side];
                    let cannot_write = |err: mc_vfs::VfsError| (false, format!("Cannot write file\n{}\n{err}", path.display()));
                    // Запис — `rewrite` з `unchanged` на вузлі прочитаного
                    // файла (PT-6.17): файл, змінений чи підмінений після
                    // читання, — `Changed`, і нічого не пишеться. Ціль
                    // відкриває перший шматок, тож резервна копія встигає
                    // між відповіддю і вмістом.
                    let (writer, started, read_backup) = match &seen {
                        Some(seen) => {
                            let mc_session::Found { object, reply } = seen.node.rewrite(mc_vfs::WriteMode::Replace, true, false, true);
                            (object, reply.await, Some(seen.node.clone()))
                        }
                        // Файла при читанні не було: пишеться за шляхом.
                        None => {
                            let mc_session::Found { object, reply } = host.files().write(path, mc_vfs::WriteMode::Replace, true, false, None);
                            (object, reply.await, None)
                        }
                    };
                    let ready = started.clone();
                    match started {
                        // Вузол мертвий після переприв'язки чи файла вже нема —
                        // теж «змінився»: порівняння перечитується.
                        Err(mc_vfs::VfsError::Changed(_) | mc_vfs::VfsError::Lost(_) | mc_vfs::VfsError::NotFound) if seen.is_some() => changed = Some(path.clone()),
                        Err(err) => return Err(cannot_write(err)),
                        Ok(_) => {
                            if backup.is_some() {
                                let bytes = match &read_backup {
                                    Some(node) => node.read_all().await,
                                    None => host.files().read_all(path).await,
                                };
                                let copy = match bytes {
                                    Ok(bytes) => host.files().write_all(&backup_path(path), &bytes).await,
                                    Err(err) => Err(err),
                                };
                                if copy.is_err() {
                                    let _ = writer.abort().await;
                                    return Err((true, format!("Cannot create backup file\n{}{BACKUP_SUFFIX}", path.display())));
                                }
                            }
                            writer.send_all(content.clone(), Box::pin(async move { ready })).await.map_err(cannot_write)?;
                        }
                    }
                }
                DiffState::read(host, paths, buffers, background).await.map(|read| (changed, read)).map_err(|err| (false, err))
            }
        };
        let call = if action { crate::call::Call::action() } else { crate::call::Call::service() };
        self.call_result(target, call, work, move |this, result, _| {
                // Той самий переглядач може вже бути не згори — шукаємо за
                // номером екрана; закритий — відповідь нікому.
                let Some(Screen::Diff(state)) = this.screen_by_id_mut(id) else {
                    return;
                };
                state.busy = false;
                let no_backup = match &result {
                    Ok((changed, _)) => changed.is_some(),
                    Err((no_backup, _)) => *no_backup,
                };
                if let Some(side) = backup.filter(|_| no_backup) {
                    state.merged[side] = false;
                }
                match result {
                    Ok((changed, (files, diff, seen))) => {
                        state.files = files;
                        state.diff = diff;
                        state.seen = seen;
                        state.clamp();
                        if let Some(path) = changed {
                            this.modals.message(
                                "Merge",
                                format!(
                                    "The file has been changed on disk\n{}\nThe comparison is refreshed; merge again",
                                    path.display()
                                ),
                            );
                        }
                    }
                    Err((_, body)) => {
                        this.modals.error(body);
                    }
                }
            },
            cx,
        );
    }

    /// Рядок стану половини (`dview_status`, `ydiff.c:2680`).
    fn diff_status(&self, state: &DiffState, side: usize, width: usize) -> String {
        let (linenum, lineofs) = state.diff.line_numbers(side, state.skip_rows);
        let name_width = width.saturating_sub(24).max(8);
        let path = match &state.buffer {
            // Права половина — не файл, а буфер редактора.
            Some(buffer) if side == RIGHT => format!("{} (buffer)", self.host_facts().tilde(&buffer.file.display())),
            _ => self.host_facts().tilde(&state.paths[side].display()),
        };
        let name = mc_text::trim_left(&path, name_width);
        let tail = if side == LEFT {
            format!("Col {:<4} ", state.skip_cols)
        } else {
            format!("Dif {:<4} ", state.diff.ndiff)
        };
        let line = format!(
            "{}{} {linenum:>6}+{lineofs:<4} {tail}",
            if state.merged[side] { "* " } else { "  " },
            pad_right(&name, name_width),
        );
        pad_right(&truncate_right(&line, width), width)
    }

    /// Рядок екрана половини (`dview_display_file`, `ydiff.c:2475`): шматок
    /// `part` рядка `index`, знакомісця `cells`. Продовження перенесеного
    /// рядка — без номера й символу стану.
    fn diff_row(
        &self,
        state: &DiffState,
        side: usize,
        index: usize,
        width: usize,
        part: usize,
        cells: Vec<(char, usize)>,
    ) -> AnyElement {
        let theme = &self.theme;
        let normal = theme.panel;
        let nwidth = state.number_width();
        let mut xwidth = nwidth + usize::from(state.display_symbols);
        if xwidth != 0 {
            xwidth += 1;
        }
        let text_width = width.saturating_sub(xwidth);
        let mut row = div().flex().flex_none().h(self.metrics.line_height);
        let Some(line) = state.diff.sides[side].get(index) else {
            return row
                .child(self.text(" ".repeat(width), normal, Some(width)))
                .into_any_element();
        };
        if xwidth != 0 {
            // Номер праворуч вирівняний (`%*d`), у заповнювача — пропуски;
            // символ стану — перед лінією.
            let mut prefix = if nwidth == 0 {
                String::new()
            } else if line.line != 0 && part == 0 {
                format!("{:>nwidth$}", line.line)
            } else {
                " ".repeat(nwidth)
            };
            if state.display_symbols {
                prefix.push(if part == 0 { line.ch.symbol() } else { ' ' });
            }
            // Знакомісце під вертикальною лінією лишається порожнім.
            prefix.push(' ');
            row = row.child(self.text(prefix, normal, Some(xwidth)));
        }
        if line.line == 0 {
            let style = match line.ch {
                Ch::Del => theme.diff_removed,
                Ch::Chg => theme.diff_changed,
                _ => normal,
            };
            return row
                .child(self.text(" ".repeat(text_width), style, Some(text_width)))
                .into_any_element();
        }
        let hdiff = state.diff.hdiff.get(index).and_then(|h| h.as_ref());
        let base = match line.ch {
            Ch::Add => theme.diff_added,
            // Змінений рядок без горизонтальної відмінності — увесь
            // `changednew`; з нею — `changedline`, а змінені знаки `changednew`.
            Ch::Chg if hdiff.is_none() => theme.diff_changed_new,
            Ch::Chg => theme.diff_changed_line,
            _ => normal,
        };
        let style_of = |k: usize| match hdiff {
            Some(h) if mc_diff::is_inside(k, h, side) => theme.diff_changed_new,
            _ => base,
        };
        // Сусідні знакомісця одного кольору — один шматок тексту.
        let mut used = 0;
        let mut piece = String::new();
        let mut piece_style = base;
        let mut piece_width = 0;
        for (ch, k) in cells {
            let style = style_of(k);
            if style != piece_style && !piece.is_empty() {
                row = row.child(self.text(std::mem::take(&mut piece), piece_style, Some(piece_width)));
                piece_width = 0;
            }
            piece_style = style;
            piece.push(ch);
            let w = mc_text::char_width(ch).max(1);
            piece_width += w;
            used += w;
        }
        if !piece.is_empty() {
            row = row.child(self.text(piece, piece_style, Some(piece_width)));
        }
        let rest = text_width.saturating_sub(used);
        if rest > 0 {
            row = row.child(self.text(" ".repeat(rest), base, Some(rest)));
        }
        row.into_any_element()
    }

    /// `dview_update` (`ydiff.c:2729`): рядок стану кожної половини, рамки,
    /// рядки файлів. Кнопкового рядка нема (PRD V-2.2) — рамка йде до низу.
    pub(crate) fn render_diff(&self, state: &DiffState, window: &Window) -> AnyElement {
        let m = &self.metrics;
        let columns = m.columns_in(window.viewport_size().width);
        let height = self.file_rows(window);
        let (width1, width2) = state.widths(columns);
        let nwidth = state.number_width();
        let mut xwidth = nwidth + usize::from(state.display_symbols);
        if xwidth != 0 {
            xwidth += 1;
        }
        let at = |x: usize, y: usize, child: AnyElement| {
            div()
                .absolute()
                .left(m.width_of(x))
                .top(m.line_height * y as f32)
                .child(child)
        };
        let mut root = div()
            .relative()
            .size_full()
            .bg(self.theme.panel.bg);
        let halves = [(0, width1, state.ord), (width1, width2, state.ord ^ 1)];
        let shown: Vec<(usize, usize, usize)> = halves.into_iter().filter(|(_, width, _)| *width > 2).collect();
        // Рядки екрана кожної половини: пара рядків файлів займає стільки
        // рядків, скільки довша з двох, коротша доповнюється порожніми.
        let rows = height.saturating_sub(2);
        let mut bodies: Vec<_> = shown.iter().map(|_| div().flex().flex_col()).collect();
        let mut filled = 0;
        let mut index = state.skip_rows;
        while filled < rows {
            let parts: Vec<_> = shown
                .iter()
                .map(|(_, width, side)| line_rows(state, *side, index, (width - 2).saturating_sub(xwidth)))
                .collect();
            let count = parts.iter().map(Vec::len).max().unwrap_or(1).min(rows - filled);
            for ((body, (_, width, side)), cells) in bodies.iter_mut().zip(&shown).zip(parts) {
                let mut cells = cells.into_iter();
                for part in 0..count {
                    // Доповнення коротшого — тлом того самого рядка.
                    let row = cells.next().unwrap_or_default();
                    let element = self.diff_row(state, *side, index, width - 2, part, row);
                    *body = std::mem::replace(body, div()).child(element);
                }
            }
            filled += count;
            index += 1;
        }
        for ((x, width, side), body) in shown.iter().zip(bodies) {
            root = root.child(at(
                *x,
                0,
                self.text(self.diff_status(state, *side, *width), self.theme.status_bar, Some(*width)),
            ));
            root = root.child(at(x + 1, 2, body.into_any_element()));
        }
        // Рамки поверх рядків, як `tty_draw_box` у `new_frame`.
        for (x, width, _) in halves {
            if width > 1 {
                root = root.child(at(x, 1, mc_widget::draw_box(width, height, self.theme.border, m)));
                if xwidth != 0 && xwidth < width - 1 {
                    root = root.child(at(x + xwidth, 1, mc_widget::vline(height, self.theme.border, m)));
                }
            }
        }
        root.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(cells: &[(char, usize)]) -> String {
        cells.iter().map(|(c, _)| c).collect()
    }

    #[test]
    fn табуляція_розгортається_до_кратного() {
        assert_eq!(text(&cvt_line("a\tb", 0, 20, 8)), "a       b");
        assert_eq!(text(&cvt_line("a\tb", 0, 20, 4)), "a   b");
    }

    #[test]
    fn прокрутка_вбік_і_кінцевий_cr() {
        assert_eq!(text(&cvt_line("abcdef", 2, 20, 8)), "cdef");
        assert_eq!(text(&cvt_line("ab\r", 0, 20, 8)), "ab^M");
        assert_eq!(text(&cvt_line("abcdef", 0, 3, 8)), "abc");
    }
}

impl McShell {
    /// «Compare with disk» (B-079): переглядач різниць між файлом на диску
    /// (ліворуч) і тим, що зараз у буфері (праворуч). Файл із сервера —
    /// його свіжа копія з сервера: чужі зміни там теж видно.
    pub(crate) fn editor_compare_disk(&mut self, _: &EditorCompareDisk, window: &mut Window, cx: &mut Context<Self>) {
        let Some((place, entry, state)) = self.file().and_then(|f| Some((f.path().clone(), f.entry(), f.editor()?))) else {
            return;
        };
        let mc_vfs::DocPlace::Path(file) = place else {
            self.modals.error("The file has no name yet");
            cx.notify();
            return;
        };
        let original = state.file_bytes(cx);
        let bytes = original.clone();
        let name = file.file_name().unwrap_or_else(|| "buffer".into());
        // Документ — у документі (ліва половина — його файл на місці, і на
        // сервері теж), буфер — у чернетці на хості (права).
        let disk = self.active_document().and_then(|doc| doc.path().path().cloned()).unwrap_or_else(|| file.clone());
        let background = cx.background_executor().clone();
        let work = move |host: mc_session::Session| async move {
            let copy = host.temp_copy(&name, &bytes, false).await.map_err(|err| err.to_string())?;
            let paths = [disk, mc_vfs::VfsPath::Local(copy.path().to_path_buf())];
            let read = DiffState::read(host.clone(), paths.clone(), [None, None], background).await?;
            let mut state = DiffState::new(paths, read);
            state.buffer = Some(BufferDiff { file, entry, copy, original });
            Ok::<_, String>(state)
        };
        // Переглядач відкривається над редактором, з якого його просили;
        // редактор тим часом закрито — порівнювати вже нема з чим, копії геть
        // (копію відпускає її запобіжник разом зі станом). Клавіші —
        // переглядачу, а не редакторові під ним.
        self.call_in(self.screen_target(), crate::call::Call::action(), work, |this, state, window, cx| {
            this.push_screen(Screen::Diff(Box::new(state)));
            this.focus_active(window, cx);
        }, window, cx);
    }

    /// Злиття в половину, відкриту в редакторі: правка буфера (Undo її
    /// скасовує). `false` — редактора на цьому файлі нема.
    fn merge_into_editor(&mut self, id: u64, side: usize, content: &[u8], cx: &mut Context<Self>) -> bool {
        let Some(state) = self.diff_by_id(id) else { return false };
        let path = state.paths[side].clone();
        let Some(editor) = self.all_screens_mut().find_map(|screen| match screen {
            Screen::File(file) if file.named() == Some(&path) => file.editor_mut(),
            _ => None,
        }) else {
            return false;
        };
        // Злите вже не текст файла (не UTF-8) — буфер не чіпаємо: знаки
        // заміни наступне F2 записало б у файл.
        let Ok(decoded) = mc_textfile::decode(content.to_vec(), mc_textfile::Reading::As(&editor.format(cx))) else {
            return false;
        };
        editor.load_file_text(&decoded, cx);
        true
    }

    /// Редактор екрана пункту `entry` списку сесії.
    fn entry_editor_mut(&mut self, entry: Option<u64>) -> Option<&mut mc_editor::McEditor> {
        let screen = entry.and_then(|entry| self.screen_of_entry(entry))?;
        self.file_by_id_mut(screen)?.editor_mut()
    }

    /// Половини, відкриті в редакторі, — байтами його буфера.
    fn diff_buffers(&self, id: u64, cx: &mut Context<Self>) -> [Option<Vec<u8>>; 2] {
        let Some(state) = self.diff_by_id(id) else { return [None, None] };
        if state.buffer.is_some() {
            return [None, None];
        }
        state.paths.clone().map(|path| {
            self.all_screens().find_map(|screen| match screen {
                Screen::File(file) if file.named() == Some(&path) => file.editor().map(|editor| editor.file_bytes(cx)),
                _ => None,
            })
        })
    }

    /// Переглядач порівняння буфера закривається: злите в копію буфера —
    /// у буфер (правкою, яку скасовує Undo), злите у файл — редактор бачить
    /// новий час зміни; злиття у файл сервера вже пішло на сервер. Буфер,
    /// змінений у редакторі після відкриття порівняння, не заміняється без
    /// питання; редактор, якого вже нема, — злите лишається у файлі, про
    /// який сказано.
    pub(crate) fn finish_buffer_diff(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(state) = self.diff_by_id_mut(id) else {
            return;
        };
        let Some(buffer) = state.buffer.take() else {
            return;
        };
        let kept = state.kept;
        let BufferDiff { entry, copy, original, .. } = buffer;
        if kept[LEFT]
            && let Some(editor) = self.entry_editor_mut(entry)
        {
            // Файл щойно записало злиття — «змінено тим часом» тут не про
            // чужі зміни.
            editor.skip_mtime_check = true;
        }
        // Злите в копію буфера — у буфер, коли її прочитано з хоста. Відповідь
        // — вікну: інакше злите пропало б разом із копією.
        let read = kept[RIGHT].then(|| mc_vfs::VfsPath::Local(copy.path().to_path_buf()));
        self.call_result(crate::targets::Target::Window, crate::call::Call::action(),
            move |host| async move {
                match read {
                    Some(read) => host.files().read_all(&read).await.ok(),
                    None => None,
                }
            },
            move |this, bytes, cx| {
                let editor = this.entry_editor_mut(entry);
                match (editor, bytes) {
                    (Some(editor), Some(bytes)) => match mc_textfile::decode(bytes, mc_textfile::Reading::As(&editor.format(cx))) {
                        // Злите вже не UTF-8: знаки заміни в буфері наступне F2
                        // записало б у файл (codeReview260929 WGF #87).
                        Err(_) => {
                            let kept = copy.keep();
                            this.modals.error(format!("The merged text is not valid UTF-8\nThe buffer is not changed\nThe merged text is kept in\n{}", kept.display()));
                        }
                        Ok(decoded) => {
                            if editor.file_bytes(cx) == original {
                                editor.load_file_text(&decoded, cx);
                            } else {
                                this.modals.show(crate::query::QueryDialog::new("Compare with disk", "The buffer has been edited since the comparison started.\n\
                                           Replace it with the merged text?"
                                        .into(), &["&Yes", "&No"], 1, false, {
                                    let text = decoded;
                                    move |this, answer, _, cx| {
                                        // Yes — буфер файла стає злитим текстом (Undo повертає).
                                        let editor = this.entry_editor_mut(entry);
                                        if answer == Some(0)
                                            && let Some(editor) = editor
                                        {
                                            editor.load_file_text(&text, cx);
                                        }
                                    }
                                }).boxed());
                            }
                        }
                    },
                    (None, Some(_)) => {
                        let kept = copy.keep();
                        this.modals.message("Compare with disk", format!("The editor has been closed\nThe merged text is kept in\n{}", kept.display()));
                    }
                    // Решту копії відпускає запобіжник.
                    _ => {}
                }
            },
            cx,
        );
    }
}
