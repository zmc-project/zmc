//! Переглядач різниць (§20) — `ydiff.c` MC.
//!
//! Файли лежать на хості Opsbox, як у MC на диску: злиття одразу переписує
//! файл, а перед першою зміною робить резервну копію `ім'я~~~`
//! (`do_merge_hunk`). `Save` прибирає копії, вихід без збереження повертає
//! файли з них (`dview_ok_to_exit`). Тому редактор, відкритий з переглядача,
//! бачить той самий вміст, а `Redo` просто перечитує файли. Читає, пише й
//! звіряє файли Opsbox (P-6.5).

use super::*;
use crate::scrolling::{Hand, Paces, Shift, above, paces};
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

/// Звідки взято показаний текст половини (bigjob diff-side DS-1.2).
#[derive(Clone)]
pub(crate) enum Source {
    /// Файл на хості: вузол і відбиток на мить читання; `None` — метаданих
    /// не було (файла нема).
    Disk(Option<Seen>),
    /// Буфер редактора, відкритого на цьому файлі (FL-6.3).
    Buffer,
}

/// Половина порівняння (DS-1.1): місце, показаний текст, звідки він і що з
/// ним зробило злиття.
pub(crate) struct DiffSide {
    /// Справжнє місце (SPEC §45.6): файл сервера чи архіву читається з
    /// самого місця, без копії.
    path: mc_vfs::VfsPath,
    lines: Vec<mc_diff::FileLine>,
    source: Source,
    /// Злиття переписало файл, і копію `~~~` записано (DS-1.4): вихід без
    /// збереження повертає файл із неї.
    merged: bool,
    /// Злиття збережено F2 (копію прибрано): кінець порівняння буфера бере
    /// злите в копію буфера.
    saved: bool,
}

impl DiffSide {
    pub(crate) fn path(&self) -> &mc_vfs::VfsPath {
        &self.path
    }

    pub(crate) fn merged(&self) -> bool {
        self.merged
    }

    /// Показаний текст байтами.
    pub(crate) fn shown(&self) -> Vec<u8> {
        self.lines.concat()
    }

    /// Чи показаний текст уже не той, що є (DS-1.3), за буфером редактора на
    /// цьому місці зараз. Джерело з диска без буфера тут не вирішується —
    /// його вирішує відбиток (`DiffState::is_stale`).
    pub(crate) fn stale_now(&self, buffer: Option<&[u8]>) -> bool {
        match (&self.source, buffer) {
            (_, Some(bytes)) => bytes != self.shown(),
            // Редактор закрили без запису: показано відкинуті правки (R-22).
            (Source::Buffer, None) => true,
            (Source::Disk(_), None) => false,
        }
    }

    fn disk_seen(&self) -> Option<Seen> {
        match &self.source {
            Source::Disk(seen) => seen.clone(),
            Source::Buffer => None,
        }
    }

    /// Робота злиття сказала, чи записала копію (DS-1.4).
    fn merge_landed(&mut self, backup: bool) {
        self.merged |= backup;
    }

    /// F2: злите лишається, копія — геть.
    fn save(&mut self) -> Option<mc_vfs::VfsPath> {
        if !self.merged {
            return None;
        }
        self.merged = false;
        self.saved = true;
        Some(backup_path(&self.path))
    }

    /// Без збереження: файл — з копії.
    fn discard(&mut self) -> Option<(mc_vfs::VfsPath, mc_vfs::VfsPath)> {
        if !self.merged {
            return None;
        }
        self.merged = false;
        Some((self.path.clone(), backup_path(&self.path)))
    }
}

/// Прочитане для порівняння: рядки обох файлів, зведення, джерела половин.
pub(crate) type DiffRead = ([Vec<mc_diff::FileLine>; 2], mc_diff::Diff, [Source; 2]);

pub(crate) struct DiffState {
    sides: [DiffSide; 2],
    pub(crate) diff: mc_diff::Diff,
    /// Місце: рядок зведення, що згори (`skip_rows`).
    skip_rows: usize,
    glide: mc_scroll::Glide,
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
    /// Довгі рядки переносяться за шириною половини (Ctl-w, як у
    /// редакторі; у MC переносу нема). Типово ввімкнено.
    wrap: bool,
    /// Порівняння буфера редактора з його файлом (B-079): праворуч —
    /// тимчасова копія буфера.
    pub(crate) buffer: Option<BufferDiff>,
    /// Що переглядач робить у фоні (EN-14.2): поки щось робить, нове
    /// злиття, F2 і Redo чекають; закриття й вихід — лише поки пише злиття.
    pub(crate) work: DiffWork,
}

/// Як закінчується порівняння (DS-2.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Finish {
    /// Злите лишається, копії — геть: Yes на «Quit», Keep виходу.
    Save,
    /// Файли — з копій: No на «Quit».
    Discard,
    /// Quit виходу: файли — з копій, а буфер не чіпається — сесія
    /// закривається без збереження, і він теж.
    Abandon,
}

/// Що зробити, закінчуючи порівняння (DS-2.1): виконує одна задача
/// `run_diff_end`.
#[derive(Default)]
pub(crate) struct DiffEnd {
    /// Копії злиттів, які прибрати.
    pub(crate) removes: Vec<mc_vfs::VfsPath>,
    /// Які файли повернути з яких копій.
    pub(crate) restores: Vec<(mc_vfs::VfsPath, mc_vfs::VfsPath)>,
    /// Кінець порівняння буфера.
    pub(crate) buffer: Option<BufferEnd>,
}

impl DiffEnd {
    fn is_empty(&self) -> bool {
        self.removes.is_empty() && self.restores.is_empty() && self.buffer.is_none()
    }
}

/// Робота переглядача різниць у фоні.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DiffWork {
    Idle,
    /// Перечитує файли й порівнює.
    Reading,
    /// Пише злиття в половину, а потім перечитує.
    Writing,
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
    /// Колесо миші: два рядки за клацання (`dview_mouse_callback`).
    Scroll(Shift),
    /// Перенос рядків (Ctl-w).
    Wrap,
}

impl DiffState {
    pub(crate) fn new(paths: [mc_vfs::VfsPath; 2], (files, diff, sources): DiffRead) -> Self {
        let [left, right] = paths;
        let [lines_left, lines_right] = files;
        let [source_left, source_right] = sources;
        let side = |path, lines, source| DiffSide { path, lines, source, merged: false, saved: false };
        Self {
            sides: [side(left, lines_left, source_left), side(right, lines_right, source_right)],
            diff,
            skip_rows: 0,
            glide: Default::default(),
            skip_cols: 0,
            display_symbols: false,
            display_numbers: false,
            tab_size: 8,
            ord: LEFT,
            full: false,
            bias: 0,
            wrap: true,
            buffer: None,
            work: DiffWork::Idle,
        }
    }

    /// `dview_reread`: файли з хоста (Opsbox) і нове зведення; зведення
    /// рахується у фоні — великі файли рахуються секундами. Мітка — до
    /// читання: зміна посеред читання покажеться як застарілість.
    /// `buffers` — половина, відкрита в редакторі, читається з його буфера:
    /// бік різниць — той самий документ (SPEC §45.6), джерело — `Buffer`.
    pub(crate) async fn read(
        host: mc_session::Session,
        paths: [mc_vfs::VfsPath; 2],
        buffers: [Option<Vec<u8>>; 2],
        background: gpui::BackgroundExecutor,
    ) -> Result<DiffRead, String> {
        // Вузол і читання на ньому — конвеєром (PT-6.17): дані вузла — з
        // мить знаходження, до читання.
        let mut bytes = Vec::new();
        let mut sources = [Source::Buffer, Source::Buffer];
        for (side, (path, buffer)) in paths.iter().zip(buffers).enumerate() {
            let data = match buffer {
                Some(buffer) => Ok(buffer),
                None => {
                    let mc_session::Found { object, reply } = host.files().node(path, true);
                    let (meta, data) = futures::join!(reply, object.read_all());
                    sources[side] = Source::Disk(meta.ok().map(|meta| Seen { node: object, stamp: mc_vfs::Stamp::of(&meta) }));
                    data
                }
            };
            bytes.push(data.map_err(|err| format!("Cannot read file\n{}\n{err}", path.display()))?);
        }
        let (files, diff) = background
            .spawn(async move {
                let files = [mc_diff::lines(&bytes[LEFT]), mc_diff::lines(&bytes[RIGHT])];
                let diff = mc_diff::compare(&files[LEFT], &files[RIGHT]);
                (files, diff)
            })
            .await;
        Ok((files, diff, sources))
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

    /// Відбитки половин, прочитаних із диска (DS-1.3).
    pub(crate) fn disk_seen(&self) -> [Option<Seen>; 2] {
        [self.sides[LEFT].disk_seen(), self.sides[RIGHT].disk_seen()]
    }

    /// Чи якась половина застаріла за буферами редакторів зараз (DS-1.3).
    pub(crate) fn stale_now(&self, buffers: &[Option<Vec<u8>>; 2]) -> bool {
        self.sides.iter().zip(buffers).any(|(side, buffer)| side.stale_now(buffer.as_deref()))
    }

    pub(crate) fn side(&self, side: usize) -> &DiffSide {
        &self.sides[side]
    }

    /// Місця обох половин.
    pub(crate) fn paths(&self) -> [mc_vfs::VfsPath; 2] {
        [self.sides[LEFT].path.clone(), self.sides[RIGHT].path.clone()]
    }

    /// Нове прочитане — у половини.
    fn land_read(&mut self, (files, diff, sources): DiffRead) {
        for ((side, lines), source) in self.sides.iter_mut().zip(files).zip(sources) {
            side.lines = lines;
            side.source = source;
        }
        self.diff = diff;
        self.clamp();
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
        let files = [self.sides[LEFT].lines.as_slice(), self.sides[RIGHT].lines.as_slice()];
        mc_diff::merge_hunk(&self.diff, self.skip_rows, direction, files).map(|(side, content)| (side, content.concat()))
    }

    /// `dview_save` (F2): зміни лишаються, копії йдуть геть. Повертає копії,
    /// які прибрати.
    pub(crate) fn save(&mut self) -> Vec<mc_vfs::VfsPath> {
        self.sides.iter_mut().filter_map(DiffSide::save).collect()
    }

    /// Кінець порівняння (DS-2.1): що прибрати, що повернути і кінець
    /// порівняння буфера. Після нього злитого нема, а буфер забрано.
    pub(crate) fn finish(&mut self, how: Finish) -> DiffEnd {
        let mut end = DiffEnd::default();
        match how {
            Finish::Save => end.removes = self.save(),
            Finish::Discard | Finish::Abandon => end.restores = self.sides.iter_mut().filter_map(DiffSide::discard).collect(),
        }
        let buffer = self.buffer.take();
        if how != Finish::Abandon
            && let Some(BufferDiff { entry, copy, original, .. }) = buffer
        {
            end.buffer = Some(BufferEnd { entry, copy, original, file_saved: self.sides[LEFT].saved, saved: self.sides[RIGHT].saved });
        }
        end
    }

    pub(crate) fn is_merged(&self) -> bool {
        self.sides.iter().any(DiffSide::merged)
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
    // Знаки — по одному, без копії рядка: з `width` береться лише видиме
    // (мініфікований рядок на мегабайти — R-91).
    let mut chars = text.chars().enumerate().peekable();
    let mut column = 0;
    while let Some((k, ch)) = chars.next() {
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
        if ch == '\r' && chars.peek().is_none() {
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
/// один рядок від `skip_cols`, з переносом — рядок шматками по `text_width`,
/// не більше `limit` шматків (більше екран не покаже). Заповнювач і рядок за
/// кінцем — один порожній.
fn line_rows(state: &DiffState, side: usize, index: usize, text_width: usize, limit: usize) -> Vec<Vec<(char, usize)>> {
    let Some(line) = state.diff.sides[side].get(index) else {
        return vec![Vec::new()];
    };
    if line.line == 0 {
        return vec![Vec::new()];
    }
    if !state.wrap {
        return vec![cvt_line(&line.text, state.skip_cols, text_width, state.tab_size)];
    }
    let width = text_width.max(1);
    let mut rows = wrap_cells(cvt_line(&line.text, 0, width.saturating_mul(limit.max(1)), state.tab_size), width);
    rows.truncate(limit.max(1));
    rows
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
    pub hand: Hand,
    pub paces: Paces,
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

    /// Рядків екрана в парі рядків `index`: довша з двох половин, як у показі
    /// (`render_diff`); не більше `limit`.
    fn pair_rows(&self, index: usize, columns: usize, limit: usize) -> usize {
        if !self.wrap {
            return 1;
        }
        let (width1, width2) = self.widths(columns);
        let mut xwidth = self.number_width() + usize::from(self.display_symbols);
        if xwidth != 0 {
            xwidth += 1;
        }
        [(width1, self.ord), (width2, self.ord ^ 1)]
            .into_iter()
            .filter(|(width, _)| *width > 2)
            .map(|(width, side)| line_rows(self, side, index, (width - 2).saturating_sub(xwidth), limit).len())
            .max()
            .unwrap_or(1)
            .max(1)
    }

    /// Веде місце на `by` рядків екрана: на останню пару рядків, що не далі, але
    /// щонайменше на сусідню — пара буває вища за крок і за екран. Пальці
    /// (`nearest`) ведуть до найближчої (GL-3.4). Повертає, на скільки рядків екрана
    /// воно зсунулося.
    fn lead(&mut self, by: i64, nearest: bool, columns: usize, height: usize) -> i64 {
        let want = by.unsigned_abs() as usize;
        // Вища пара рахується не далі екрана: довше лічити нема для чого.
        let limit = want.max(height);
        let mut moved = 0;
        while moved < want {
            let next = if by > 0 { (self.skip_rows + 1 < self.diff.len()).then_some(self.skip_rows) } else { self.skip_rows.checked_sub(1) };
            let Some(passed) = next else { break };
            let take = self.pair_rows(passed, columns, limit);
            let left = want - moved;
            if left < take && if nearest { left * 2 < take } else { moved > 0 } {
                break;
            }
            moved += take;
            self.skip_rows = if by > 0 { passed + 1 } else { passed };
        }
        moved as i64 * by.signum()
    }

    /// Показане: пара рядків, що згори, і скільки її рядків екрана вже за краєм;
    /// `up` — на скільки рядків вище за місце.
    fn shown_from(&self, up: i64, columns: usize, height: usize) -> (usize, usize) {
        let mut index = self.skip_rows;
        let mut left = up;
        while left > 0 && index > 0 {
            index -= 1;
            left -= self.pair_rows(index, columns, height) as i64;
        }
        let mut part = (-left).max(0) as usize;
        while index + 1 < self.diff.len() {
            let rows = self.pair_rows(index, columns, height);
            if part < rows {
                break;
            }
            part -= rows;
            index += 1;
        }
        (index, part)
    }

    pub(crate) fn glide(&mut self) -> &mut mc_scroll::Glide {
        &mut self.glide
    }

    /// Команда переглядача.
    pub(crate) fn cmd(&mut self, cmd: DiffCmd, scx: &mut ScreenCx) {
        let (columns, height, id) = (scx.columns, scx.height, scx.id);
        // Рядків файлів на екрані — без рамки згори й знизу; сторінка лишає рядок
        // попередньої (GL-3.3).
        let rows = height.saturating_sub(2).max(1);
        let page = rows.saturating_sub(1).max(1);
        let shift = match cmd {
            DiffCmd::Up => Some(Shift::Rows(-1, scx.paces.line)),
            DiffCmd::Down => Some(Shift::Rows(1, scx.paces.line)),
            DiffCmd::PageUp => Some(scx.hand.page(false, page, rows, &scx.paces)),
            DiffCmd::PageDown => Some(scx.hand.page(true, page, rows, &scx.paces)),
            DiffCmd::Scroll(shift) => Some(shift),
            _ => None,
        };
        if let Some(shift) = shift {
            let mut glide = std::mem::take(&mut self.glide);
            let nearest = matches!(shift, Shift::Fingers(..));
            shift.apply(&mut glide, |by| self.lead(by, nearest, columns, rows));
            // За краями зведення показувати нема чого.
            let edge = |at: bool| if at { 0. } else { f64::INFINITY };
            glide.limit(edge(self.skip_rows == 0), edge(self.skip_rows + 1 >= self.diff.len()));
            self.glide = glide;
            return;
        }
        // Решта ставить на назване місце чи міняє самі рядки.
        self.glide.stop();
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
                if self.work == DiffWork::Idle
                    && let Some(plan) = self.merge_plan(direction)
                {
                    scx.after(move |shell, _, cx| shell.diff_refresh(id, Some(plan), true, cx));
                }
            }
            DiffCmd::Top => self.skip_rows = 0,
            DiffCmd::Bottom => self.skip_rows = self.diff.len().saturating_sub(1),
            DiffCmd::Up | DiffCmd::Down | DiffCmd::PageUp | DiffCmd::PageDown | DiffCmd::Scroll(_) => {}
            DiffCmd::Left => self.skip_cols = self.skip_cols.saturating_sub(1),
            DiffCmd::Right => self.skip_cols += 1,
            DiffCmd::LeftQuick => self.skip_cols = self.skip_cols.saturating_sub(8),
            DiffCmd::RightQuick => self.skip_cols += 8,
            DiffCmd::Home => self.skip_cols = 0,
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
            None => self.sides[side].path.clone(),
        };
        let at = crate::open::At::Caret(mc_textfile::place::FilePlace::at_line(u64::from(line), 0));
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
            hand: std::mem::take(&mut self.hand),
            paces: paces(cx),
            after: Vec::new(),
        };
        let result = match self.screen_mut() {
            Screen::Diff(state) => Some(call(state, &mut scx)),
            _ => None,
        };
        self.hand = scx.hand;
        let result = result?;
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
        // Одне правило «зайнятий» для всього, що пише чи перечитує (R-154):
        // друге перечитування поруч із першим скинуло б ознаку раніше, ніж
        // запис скінчився. Перечитування, що йде, і так дасть свіжий стан.
        if state.work != DiffWork::Idle {
            if action && state.work == DiffWork::Writing {
                self.modals.message("Diff", crate::screens::BUSY_TEXT);
                cx.notify();
            }
            return;
        }
        // Місце, що не дає запису (архів): злиття нікуди б не пішло.
        if let Some((side, _)) = &merge
            && !mc_vfs::caps(state.side(*side).path()).write
        {
            self.modals.error("Cannot merge into a file inside an archive");
            cx.notify();
            return;
        }
        // Злиття рахується від показаного тексту обох половин. Половина вже
        // не та (буфер змінили без запису; редактор, з буфера якого її
        // прочитано, закрили без запису — R-22): злиття відкотило б правки
        // чи записало відкинуті. Не зливати — перечитати, і людина бачить,
        // що злиття дає тепер (DS-1.3).
        let compares_files = state.buffer.is_none();
        if merge.is_some() && compares_files {
            let buffers = self.diff_buffers(id, cx);
            if self.diff_by_id(id).is_some_and(|state| state.stale_now(&buffers)) {
                self.diff_refresh(id, None, action, cx);
                return;
            }
        }
        // Половина, відкрита в редакторі (Compare files): злиття — правка
        // його документа, видна одразу; файл пише лише документ, F2 (SPEC
        // §45.6).
        let merge = match merge {
            Some((side, content)) if compares_files => match self.merge_into_editor(id, side, &content, cx) {
                Merge::NoEditor => Some((side, content)),
                Merge::Done => None,
                // Редактор є, а злите — не текст його формату: файл пише лише
                // документ (FL-6.3), тож на диск не йде нічого (R-14).
                Merge::NotText => {
                    self.modals.error("The merged text is not valid UTF-8\nThe buffer is not changed");
                    cx.notify();
                    return;
                }
            },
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
        let paths = state.paths();
        let seen = merge.as_ref().and_then(|(side, _)| state.side(*side).disk_seen());
        // Перше злиття в половину робить копію `~~~`; ознаку «злито» ставить
        // відповідь, лише якщо копію записано (DS-1.4).
        let backup = merge.as_ref().map(|(side, _)| *side).filter(|side| !state.side(*side).merged());
        let merged_side = merge.as_ref().map(|(side, _)| *side);
        state.work = if merge.is_some() { DiffWork::Writing } else { DiffWork::Reading };
        // Відповідь — цьому переглядачеві, хоч би він був уже й не згори.
        let target = crate::targets::Target::Screen(id);
        let background = cx.background_executor().clone();
        let work = {
            let paths = paths.clone();
            move |host: mc_session::Session| async move {
                let mut done = MergeDone::default();
                if let Some((side, content)) = &merge {
                    done = merge_write(&host, &paths[*side], seen, backup.is_some(), content.clone()).await;
                }
                // Після будь-якої спроби злиття половини перечитуються: файл
                // міг змінитися й тоді, коли запис упав (DS-1.5, R-324).
                match DiffState::read(host, paths, buffers, background).await {
                    Ok(read) => Ok((done, read)),
                    Err(err) => Err(MergeFailed { backup: done.backup, body: done.failed.unwrap_or(err) }),
                }
            }
        };
        let call = if action { crate::call::Call::action() } else { crate::call::Call::service() };
        self.call_result(target, call, work, move |this, result, _| {
                // Помилку людина бачить, хоч би переглядач уже закрили.
                let mut backup = false;
                let result = result.or(|failed| {
                    backup = failed.backup;
                    this.modals.error(failed.body);
                    crate::call::Handled::Shown
                });
                // Той самий переглядач може вже бути не згори — шукаємо за
                // номером екрана; закритий — відповідь нікому.
                let Some(Screen::Diff(state)) = this.screen_by_id_mut(id) else {
                    return;
                };
                state.work = DiffWork::Idle;
                if let Some((done, _)) = &result {
                    backup = done.backup;
                }
                if let Some(side) = merged_side {
                    state.sides[side].merge_landed(backup);
                }
                if let Some((done, read)) = result {
                    state.land_read(read);
                    if let Some(failed) = done.failed {
                        this.modals.error(failed);
                    } else if let Some(path) = done.changed {
                        this.modals.message(
                            "Merge",
                            format!(
                                "The file has been changed on disk\n{}\nThe comparison is refreshed; merge again",
                                path.display()
                            ),
                        );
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
            Some(buffer) if side == RIGHT => format!("{} (buffer)", self.host_facts().tilde(&buffer.file).display()),
            _ => self.host_facts().tilde(state.side(side).path()).display(),
        };
        let name = mc_text::trim_left(&path, name_width);
        let tail = if side == LEFT {
            format!("Col {:<4} ", state.skip_cols)
        } else {
            format!("Dif {:<4} ", state.diff.ndiff)
        };
        let line = format!(
            "{}{} {linenum:>6}+{lineofs:<4} {tail}",
            if state.side(side).merged() { "* " } else { "  " },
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
        // Малюється показане: воно відстає від місця, і рядків на один більше,
        // ніж уміщує рамка (GL-4.3).
        let (up, over) = above(&state.glide, &self.metrics);
        let (first, mut hidden) = state.shown_from(up, columns, rows);
        let drawn = rows + 1;
        let mut bodies: Vec<_> = shown.iter().map(|_| div().flex().flex_col()).collect();
        let mut filled = 0;
        let mut index = first;
        while filled < drawn {
            let parts: Vec<_> = shown
                .iter()
                .map(|(_, width, side)| line_rows(state, *side, index, (width - 2).saturating_sub(xwidth), hidden + drawn - filled))
                .collect();
            let count = parts.iter().map(Vec::len).max().unwrap_or(1).min(hidden + drawn - filled);
            for ((body, (_, width, side)), cells) in bodies.iter_mut().zip(&shown).zip(parts) {
                let mut cells = cells.into_iter().skip(hidden);
                for part in hidden..count {
                    // Доповнення коротшого — тлом того самого рядка.
                    let row = cells.next().unwrap_or_default();
                    let element = self.diff_row(state, *side, index, width - 2, part, row);
                    *body = std::mem::replace(body, div()).child(element);
                }
            }
            filled += count.saturating_sub(hidden);
            hidden = 0;
            index += 1;
        }
        for ((x, width, side), body) in shown.iter().zip(bodies) {
            root = root.child(at(
                *x,
                0,
                self.text(self.diff_status(state, *side, *width), self.theme.status_bar, Some(*width)),
            ));
            let body = div()
                .relative()
                .w(m.width_of(width - 2))
                .h(m.line_height * rows as f32)
                .overflow_hidden()
                .child(body.absolute().left_0().top(-over));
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
    /// скасовує).
    fn merge_into_editor(&mut self, id: u64, side: usize, content: &[u8], cx: &mut Context<Self>) -> Merge {
        let Some(state) = self.diff_by_id(id) else { return Merge::NoEditor };
        let path = state.side(side).path().clone();
        let Some(editor) = self.all_screens_mut().find_map(|screen| match screen {
            Screen::File(file) if file.named() == Some(&path) => file.editor_mut(),
            _ => None,
        }) else {
            return Merge::NoEditor;
        };
        // Злите вже не текст файла (не UTF-8) — буфер не чіпаємо: знаки
        // заміни наступне F2 записало б у файл.
        let Ok(decoded) = mc_textfile::decode(content.to_vec(), mc_textfile::Reading::As(&editor.format(cx))) else {
            return Merge::NotText;
        };
        editor.load_file_text(&decoded, cx);
        Merge::Done
    }

    /// Редактор екрана пункту `entry` списку сесії.
    fn entry_editor_mut(&mut self, entry: Option<u64>) -> Option<&mut mc_editor::McEditor> {
        let screen = entry.and_then(|entry| self.screen_of_entry(entry))?;
        self.file_by_id_mut(screen)?.editor_mut()
    }

    /// Половини, відкриті в редакторі, — байтами його буфера.
    pub(crate) fn diff_buffers(&self, id: u64, cx: &mut Context<Self>) -> [Option<Vec<u8>>; 2] {
        let Some(state) = self.diff_by_id(id) else { return [None, None] };
        if state.buffer.is_some() {
            return [None, None];
        }
        self.open_buffers(state.paths(), cx)
    }

    /// Буфери редакторів, відкритих на `paths`: половина, відкрита в
    /// редакторі, порівнюється з буфера — і першим показом, і кожним
    /// перечитуванням (R-90).
    pub(crate) fn open_buffers(&self, paths: [mc_vfs::VfsPath; 2], cx: &mut Context<Self>) -> [Option<Vec<u8>>; 2] {
        paths.map(|path| {
            self.all_screens().find_map(|screen| match screen {
                Screen::File(file) if file.named() == Some(&path) => file.editor().map(|editor| editor.file_bytes(cx)),
                _ => None,
            })
        })
    }

    /// Кінець порівняння `id` (DS-2.1): стан кінця знімається з переглядача
    /// синхронно, до закриття екрана, і виконується однією задачею.
    pub(crate) fn diff_finish(&mut self, id: u64, how: Finish, cx: &mut Context<Self>) {
        let Some(state) = self.diff_by_id_mut(id) else {
            return;
        };
        let end = state.finish(how);
        self.run_diff_end(end, cx);
    }

    /// F2 переглядача `id` (`dview_save`): копії злиттів геть. Злите вже на
    /// місці, і на сервері теж: половини — справжні файли (SPEC §45.6).
    pub(crate) fn diff_save(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(state) = self.diff_by_id_mut(id) else {
            return;
        };
        // Злиття ще пишеться: прибрати копію зараз — або лишити її назавжди,
        // або лишитись без неї, якщо запис упаде (R-154).
        if state.work == DiffWork::Writing {
            self.modals.message("Save", crate::screens::BUSY_TEXT);
            cx.notify();
            return;
        }
        let removes = state.save();
        self.run_diff_end(DiffEnd { removes, ..DiffEnd::default() }, cx);
    }

    /// Виконує кінець порівняння однією задачею (DS-2.2): копії злиттів —
    /// геть; файли — з копій (вміст копії на місце файла, той самий inode:
    /// жорсткі лінки лишаються), по черзі; потім — копія буфера, лише коли її
    /// повернуто (call-order CO-3.1, R-20). Злите в копію буфера — у буфер
    /// (правкою, яку скасовує Undo), злите у файл — редактор бачить новий час
    /// зміни. Вихід чекає задачі: сесія не закривається посеред неї, а
    /// невдале повернення скасовує вихід (quit-debts QD-1.3, R-13).
    pub(crate) fn run_diff_end(&mut self, end: DiffEnd, cx: &mut Context<Self>) {
        if end.is_empty() {
            return;
        }
        let DiffEnd { removes, restores, buffer } = end;
        // Файл, записаний злиттям і збереженим F2, — «змінено тим часом» у
        // редакторі тут не про чужі зміни (прапорець документа, SS-2.1).
        if let Some(buffer) = buffer.as_ref().filter(|buffer| buffer.file_saved)
            && let Some(doc) = buffer.entry.and_then(|entry| self.screen_of_entry(entry)).and_then(|screen| self.file_by_id_mut(screen)).and_then(|file| file.doc_mut())
        {
            doc.skip_mtime_check = true;
        }
        let names: Vec<(std::path::PathBuf, String)> = restores.iter().map(|(file, backup)| (crate::views::name_of(file), backup.display())).collect();
        let read = buffer.as_ref().and_then(BufferEnd::read);
        // Вузол копії, читання на ньому і, після успішного запису,
        // `remove` на тому самому вузлі: прибирається саме та копія, яку
        // прочитано (bigjob opsbox-protocol PT-6.17).
        let work = move |host: mc_session::Session| async move {
            let mut removed = Vec::with_capacity(removes.len());
            for backup in removes {
                let result = host.files().remove(&backup).await;
                removed.push((backup, result));
            }
            let mut restored = Vec::with_capacity(restores.len());
            for (file, backup) in restores {
                let mc_session::Found { object: copy, reply } = host.files().node(&backup, true);
                let (_, bytes) = futures::join!(reply, copy.read_all());
                let result = match bytes {
                    Ok(bytes) => host.files().write_all(&file, &bytes).await,
                    Err(err) => Err(err),
                };
                if result.is_ok() {
                    let _ = copy.remove().await;
                }
                restored.push(result);
            }
            let read = match read {
                Some(read) => host.files().read_all(&read).await.map(Some),
                None => Ok(None),
            };
            Ok::<_, std::convert::Infallible>((removed, restored, read))
        };
        self.call_result(crate::targets::Target::Window, crate::call::Call::action().debt(), work, move |this, reply, cx| {
            let (removed, restored, read) = reply.value();
            // Копія, що не прибралась, — у журнал: злите вже на місці.
            for (backup, result) in removed {
                if let Err(err) = result {
                    log::warn!("Cannot remove the merge backup {}\n{err}", backup.display());
                }
            }
            for ((path, shown), result) in names.into_iter().zip(restored) {
                // Людина відповіла «не зберігати», а файл лишився злитим:
                // сказати, де лежить оригінал (R-81).
                if let Err(err) = result {
                    this.debts.failed();
                    this.modals.error(format!("Cannot restore the file from the merge backup\n{shown}\n{err}"));
                    continue;
                }
                // Повернення з копії міняє час зміни файла: наступне F2
                // редактора не про чужі зміни (codeReview260929 WGF #83).
                for screen in this.all_screens_mut() {
                    if let Screen::File(screen) = screen
                        && screen.doc_editor().is_some_and(|editor| editor.path == path)
                        && let Some(doc) = screen.doc_mut()
                    {
                        doc.skip_mtime_check = true;
                    }
                }
            }
            if let Some(buffer) = buffer {
                this.land_buffer_end(buffer, read, cx);
            }
        }, cx);
    }

    /// Кінець порівняння буфера з прочитаною копією `bytes` (`None` — злитого
    /// в копію нема).
    fn land_buffer_end(&mut self, end: BufferEnd, bytes: mc_vfs::VfsResult<Option<Vec<u8>>>, cx: &mut Context<Self>) {
        let BufferEnd { entry, copy, original, .. } = end;
        let this = self;
        // Злите не прочиталось — не мовчки: копія лишається людині (CE-3.1).
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(err) => {
                let kept = copy.keep();
                this.modals.error(format!("Cannot read the merged text\n{err}\nThe merged text is kept in\n{}", kept.display()));
                return;
            }
        };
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
    }
}

/// Кінець порівняння буфера (DS-2.1), знятий із переглядача до закриття
/// екрана: злите в копію буфера стає буфером, коли копію прочитано, — після
/// повернень із копій злиттів (call-order CO-3.1). Буфер, змінений у
/// редакторі після відкриття порівняння, не заміняється без питання;
/// редактор, якого вже нема, — злите лишається в копії, про яку сказано.
pub(crate) struct BufferEnd {
    entry: Option<u64>,
    copy: mc_session::CopyGuard,
    original: Vec<u8>,
    /// Злите у файл (ліва половина) збережено: файл редактора записано.
    file_saved: bool,
    /// Злите в копію буфера збережено (F2 переглядача): її треба прочитати.
    saved: bool,
}

impl BufferEnd {
    /// Що прочитати з хоста: копію буфера, якщо в неї збережено злите.
    fn read(&self) -> Option<mc_vfs::VfsPath> {
        self.saved.then(|| mc_vfs::VfsPath::Local(self.copy.path().to_path_buf()))
    }
}

/// Чим скінчилось злиття в половину, відкриту в редакторі (R-14).
enum Merge {
    /// Редактора на цьому файлі нема: злите пише файл.
    NoEditor,
    /// Злите — правка буфера.
    Done,
    /// Редактор є, а злите — не текст його формату: не пишеться нікуди.
    NotText,
}

/// Що зробило злиття в половину (DS-1.4, DS-1.5).
#[derive(Default)]
struct MergeDone {
    /// Копію `~~~` записано: від цього — і лише від цього — ознака «злито».
    backup: bool,
    /// Файл змінився після читання чи зник: нічого не записано, порівняння
    /// перечитується.
    changed: Option<mc_vfs::VfsPath>,
    /// Запис не вдався — повідомлення людині.
    failed: Option<String>,
}

/// Запис злиття в половину `path` (`do_merge_hunk`): `rewrite` з
/// `unchanged` на вузлі прочитаного файла (PT-6.17) — файл, змінений чи
/// підмінений після читання, — `Changed`, і нічого не пишеться. Ціль
/// відкриває перший шматок, тож копія `~~~` (`backup` — перше злиття в
/// половину) встигає між відповіддю і вмістом.
async fn merge_write(host: &mc_session::Session, path: &mc_vfs::VfsPath, seen: Option<Seen>, backup: bool, content: Vec<u8>) -> MergeDone {
    let mut done = MergeDone::default();
    let cannot_write = |err: mc_vfs::VfsError| format!("Cannot write file\n{}\n{err}", path.display());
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
        // Вузол мертвий після переприв'язки чи файла вже нема — теж
        // «змінився»: порівняння перечитується.
        Err(mc_vfs::VfsError::Changed(_) | mc_vfs::VfsError::Lost(_) | mc_vfs::VfsError::NotFound) if seen.is_some() => done.changed = Some(path.clone()),
        Err(err) => done.failed = Some(cannot_write(err)),
        Ok(_) => {
            if backup {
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
                    done.failed = Some(format!("Cannot create backup file\n{}{BACKUP_SUFFIX}", path.display()));
                    return done;
                }
                done.backup = true;
            }
            if let Err(err) = writer.send_all(content, Box::pin(async move { ready })).await {
                done.failed = Some(cannot_write(err));
            }
        }
    }
    done
}

/// Перечитування після злиття не вдалось: повідомлення людині й чи злиття
/// встигло записати копію `~~~` (DS-1.4).
struct MergeFailed {
    backup: bool,
    body: String,
}

impl std::fmt::Display for MergeFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.body)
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

    fn state(left: &[u8], right: &[u8], sources: [Source; 2]) -> DiffState {
        let files = [mc_diff::lines(left), mc_diff::lines(right)];
        let diff = mc_diff::compare(&files[LEFT], &files[RIGHT]);
        let paths = [mc_vfs::VfsPath::Local("/d/a".into()), mc_vfs::VfsPath::Local("/d/b".into())];
        DiffState::new(paths, (files, diff, sources))
    }

    #[test]
    fn половина_з_буфера_без_буфера_застаріла() {
        // R-22: редактор закрили без запису — показано відкинуті правки.
        let state = state(b"x\n", b"y\n", [Source::Buffer, Source::Disk(None)]);
        assert!(state.stale_now(&[None, None]));
        assert!(!state.stale_now(&[Some(b"x\n".to_vec()), None]));
        assert!(state.stale_now(&[Some(b"z\n".to_vec()), None]));
    }

    #[test]
    fn половина_з_диска_застаріла_лише_за_іншим_буфером() {
        let state = state(b"x\n", b"y\n", [Source::Disk(None), Source::Disk(None)]);
        assert!(!state.stale_now(&[None, None]));
        assert!(!state.stale_now(&[None, Some(b"y\n".to_vec())]));
        assert!(state.stale_now(&[None, Some(b"edited\n".to_vec())]));
        assert!(state.disk_seen().iter().all(Option::is_none));
    }

    #[test]
    fn злито_лише_з_копією() {
        // R-121, R-431: ознака — факт запису копії, а не вид помилки.
        let mut state = state(b"x\n", b"y\n", [Source::Disk(None), Source::Disk(None)]);
        state.sides[LEFT].merge_landed(false);
        assert!(!state.is_merged());
        assert!(state.finish(Finish::Discard).restores.is_empty());
        state.sides[RIGHT].merge_landed(true);
        // Друге злиття копії не робить, а ознаки не знімає.
        state.sides[RIGHT].merge_landed(false);
        assert!(state.is_merged() && !state.side(LEFT).merged());
    }

    #[test]
    fn кінець_порівняння_кожного_виду() {
        let merged = || {
            let mut state = state(b"x\n", b"y\n", [Source::Disk(None), Source::Disk(None)]);
            state.sides[RIGHT].merge_landed(true);
            state
        };
        let backup = mc_vfs::VfsPath::Local("/d/b~~~".into());
        let mut saved = merged();
        let end = saved.finish(Finish::Save);
        assert_eq!(end.removes, vec![backup.clone()]);
        assert!(end.restores.is_empty() && end.buffer.is_none());
        assert!(!saved.is_merged() && saved.side(RIGHT).saved);
        for how in [Finish::Discard, Finish::Abandon] {
            let mut state = merged();
            let end = state.finish(how);
            assert_eq!(end.restores, vec![(mc_vfs::VfsPath::Local("/d/b".into()), backup.clone())]);
            assert!(end.removes.is_empty() && !state.is_merged());
        }
        // F2, потім вихід: прибрано вже все, кінець порожній.
        let mut state = merged();
        assert_eq!(state.save(), vec![backup]);
        assert!(state.finish(Finish::Discard).is_empty());
    }

    /// Місце йде парами рядків, лишок — рядками екрана.
    #[test]
    fn місце_і_показане_з_переносом() {
        // Третій рядок — на кілька рядків екрана.
        let text = format!("a\nb\n{}\nd\ne\nf\n", "x".repeat(100));
        let mut state = state(text.as_bytes(), text.as_bytes(), [Source::Disk(None), Source::Disk(None)]);
        let (columns, height) = (60, 10);
        state.wrap = false;
        assert_eq!(state.lead(3, false, columns, height), 3, "без переносу пара — рядок");
        assert_eq!(state.skip_rows, 3);
        assert_eq!(state.lead(-100, false, columns, height), -3);
        assert_eq!(state.lead(100, false, columns, height) as usize, state.diff.len() - 1, "верхнім стає й останній рядок");
        state.skip_rows = 0;
        state.wrap = true;
        let tall = state.pair_rows(2, columns, height) as i64;
        assert!(tall > 2);
        // Висока пара не ділиться: місце стає перед нею, а з неї — за неї.
        assert_eq!((state.lead(3, false, columns, height), state.skip_rows), (2, 2));
        assert_eq!((state.lead(1, false, columns, height), state.skip_rows), (tall, 3));
        // Показане — вище за місце, посеред високої пари; нижче — за ним.
        assert_eq!(state.shown_from(1, columns, height), (2, tall as usize - 1));
        assert_eq!(state.shown_from(tall + 1, columns, height), (1, 0));
        assert_eq!(state.shown_from(0, columns, height), (3, 0));
        state.skip_rows = 1;
        assert_eq!(state.shown_from(-2, columns, height), (2, 1));
        assert_eq!((state.lead(-5, false, columns, height), state.skip_rows), (-1, 0));
        // Пальці ведуть до найближчої пари: у високій місце міняється посередині.
        state.skip_rows = 2;
        assert_eq!((state.lead(1, true, columns, height), state.skip_rows), (0, 2));
        assert_eq!((state.lead(tall - 1, true, columns, height), state.skip_rows), (tall, 3));
        assert_eq!((state.lead(-1, true, columns, height), state.skip_rows), (0, 3));
    }
}
