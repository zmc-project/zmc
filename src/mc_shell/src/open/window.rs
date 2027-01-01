//! Вікно файла (SPEC instant-open розділ 2): шматок тексту файла навколо
//! позиції, який Pult тримає в маленькому буфері редактора Zed лише для
//! читання. На ньому стоять F3 тексту за будь-якого розміру й перший етап F4.
//! Межі — зміщення у файлі; текст — байти `[start, end)`, декодовані однією
//! сторінкою вікна. Свого переносу вікно не має: переносник ставить той, хто
//! будує вигляд (FO-9.5).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gpui::Entity;
use mc_session::{FileWindow, Probe, ViewFile};
use mc_textfile::chunk::{self, ByteCount};
use mc_textfile::place::{self, ColumnUnit, FilePlace};
use mc_textfile::search::SearchOptions;
use mc_textfile::{Charset, fileoffset};
use mc_vfs::viewtext::TextBytes;
use mc_vfs::{VfsPath, VfsResult};

use super::*;
use super::aim::{Aim, Fail};
use crate::viewerlink::ViewOrigin;

/// Ріст за раз (FO-2.5).
const GROW: u64 = 256 << 10;
/// Запас росту: межа вікна ближче до видимого — читати ще.
const MARGIN: u64 = 64 << 10;
/// Стеля буфера вікна.
const CEILING: usize = 2 << 20;
/// Скільки байтів після позиції досить на екран: менше в першій сторінці —
/// перше вікно читається від позиції (R-277).
const SCREEN_AHEAD: u64 = 16 << 10;

/// Номер наступного вікна (FQ-3.3).
static SERIAL: AtomicU64 = AtomicU64::new(0);

/// Ціль переходу поза вікно, що йде (SPEC file-screen-query FQ-3.1). Бере
/// її рівно один кінець: нове вікно, тіло, що стало замість вікна (підміна
/// першого етапу, простий переглядач, двійник), чи новіший перехід із того
/// самого вікна, що кидає старий. Збій читання — «Cannot read».
pub(crate) struct Landing {
    pub(crate) aim: Aim,
    /// Ціль приніс перехід: нового переходу вона не починає (FQ-1.2).
    jumped: bool,
    /// Виділення зміщеннями у файлі — новому вікну (FO-4.3).
    selection: Option<std::ops::Range<u64>>,
    /// F4 з простого переглядача — коли вигляд вікна з верхом переглядача
    /// став на екран (FS-4.8, R-45).
    after: Option<OpenRequest>,
}

impl Landing {
    /// Ціль, яку застосують, коли вікно стане на екран, — без переходу, якщо
    /// вона в ньому (відкриття з колонкою запиту, FQ-2.3).
    pub(crate) fn fresh(aim: Aim) -> Self {
        Self { aim, jumped: false, selection: None, after: None }
    }
}

/// Перехід, що йде: його ціль, поки її ніхто не взяв.
pub(crate) type Jump = Rc<RefCell<Option<Landing>>>;

/// Файл, знайдений наново (PT-6.24), разом із першою сторінкою.
type Refound = Option<(ViewFile, Probe)>;

/// Відповідь джерела тексту вікна і, якщо файл переглядача знайдено наново
/// (PT-6.24), — знайдений файл із його першою сторінкою.
pub(crate) type Asked<T> = futures::future::LocalBoxFuture<'static, (VfsResult<T>, Option<(ViewFile, Probe)>)>;

/// Чим вікно питає своє джерело: сесія — знайти файл наново (PT-6.24); фон —
/// рахувати текст репліки не на головному потоці.
#[derive(Clone)]
pub(crate) struct Asker {
    host: Option<mc_session::Session>,
    executor: gpui::BackgroundExecutor,
}

/// Звідки вікно бере текст — увесь текст, з якого воно показує шматок
/// (FO-2.1, FO-2.7, FO-8.2). Зміщення в ньому — зміщення у файлі.
#[derive(Clone)]
pub(crate) enum WinText {
    /// Файл переглядача в Opsbox (PT-6.23): з диска чи знімок буфера в таборі
    /// (FO-2.7). `origin` — чим знайти файл наново, коли його підмінено чи
    /// об'єкт помер з обривом (PT-6.24); у знімка його нема: за шляхом
    /// знайшовся б файл на диску, без незбережених правок, а знімок сам не
    /// міняється. `page` — сторінка знімка (`Viewed.codepage`); сторінку файла
    /// з диска вікно бере з тексту (FO-2.3). `modified` — документ знімка має
    /// незбережене (`Viewed.modified`): «M» кожного вікна над знімком, а не
    /// лише першого (FO-2.7, SB-3.2, R-146).
    /// `entry` — пункт, з якого файл: ним документ Markdown питає теперішній
    /// текст (`WinText::live`).
    File { file: ViewFile, origin: Option<ViewOrigin>, page: Option<Option<Charset>>, modified: bool, entry: Option<Rc<EntrySource>> },
    /// Текст репліки в Pult, закодований форматом документа (FO-8.2): як
    /// знімок буфера, лише без читання — увесь текст уже тут.
    Replica { text: Arc<TextBytes>, page: Option<Charset> },
}

/// Пункт екрана як джерело тексту: файл, його адреса і сторінка, якщо
/// документ її не знає.
pub(crate) struct EntrySource {
    entry: mc_session::document::EntryView,
    path: VfsPath,
    fallback: String,
}

impl WinText {
    /// Файл з диска: знаходиться наново за шляхом.
    pub(crate) fn disk(file: ViewFile, path: &VfsPath) -> Self {
        WinText::File { file, origin: Some(ViewOrigin::Path(path.clone())), page: None, modified: false, entry: None }
    }

    /// Текст із пункту `key`.
    pub(crate) fn of_entry(mut self, key: Option<mc_session::document::EntryView>, of: &VfsPath, page: &str) -> Self {
        if let WinText::File { entry, .. } = &mut self {
            *entry = key.map(|entry| Rc::new(EntrySource { entry, path: of.clone(), fallback: page.to_string() }));
        }
        self
    }

    /// Питання теперішньому тексту документа Markdown (MR-7.6) і текст, з
    /// якого прийшла відповідь: він і стає текстом вигляду. Файл з диска
    /// помічає зміну сам, а знімок буфера не міняється — тож текст буфера
    /// щоразу береться з пункту наново, конвеєром, без зайвого очікування.
    pub(crate) fn live<T: 'static>(&self, act: impl FnOnce(&WinText) -> Asked<T>) -> futures::future::LocalBoxFuture<'static, (VfsResult<T>, WinText)> {
        let mut text = self.clone();
        let fresh = match self {
            WinText::File { page, modified, entry: Some(source), .. } if self.buffered() => {
                source.entry.view().map(|mc_session::Found { object, reply }| (object, reply, source.clone(), page.clone(), *modified))
            }
            _ => None,
        };
        let Some((file, reply, source, page, modified)) = fresh else {
            let asked = act(self);
            return Box::pin(async move {
                let (answer, refound) = asked.await;
                if let Some((file, _)) = refound {
                    text.refound(file);
                }
                (answer, text)
            });
        };
        let asked = act(&WinText::File { file: file.clone(), origin: None, page, modified, entry: None });
        Box::pin(async move {
            match reply.await {
                // Файла зараз нема: текст лишається тим, що був, — з'явиться
                // файл, і наступне питання його знайде.
                Ok(viewed) if viewed.probe.missing => (Err(mc_vfs::VfsError::NotFound), text),
                Ok(viewed) => {
                    let mut fresh = WinText::viewed(file, &source.path, &viewed, &source.fallback);
                    if let WinText::File { entry, .. } = &mut fresh {
                        *entry = Some(source);
                    }
                    (asked.await.0, fresh)
                }
                Err(err) => (Err(err), text),
            }
        })
    }

    /// Файл пункту для перегляду (`Entry.view`): знімок буфера — зі сторінкою
    /// документа, без повторного знаходження; інакше — файл з диска.
    pub(crate) fn viewed(file: ViewFile, path: &VfsPath, viewed: &mc_session::document::Viewed, fallback: &str) -> Self {
        if !viewed.buffered {
            return Self::disk(file, path);
        }
        let page = match viewed.codepage.as_str() {
            "" => None,
            name => Charset::named(name).ok().flatten().or_else(|| Charset::named(fallback).ok().flatten()),
        };
        WinText::File { file, origin: None, page: Some(page), modified: viewed.modified, entry: None }
    }

    /// Документ тексту має незбережене — «M» вигляду над знімком буфера іншого
    /// вікна (FO-2.7): буфер вікна сам не змінений ніколи.
    pub(crate) fn modified(&self) -> bool {
        matches!(self, WinText::File { modified: true, .. })
    }

    /// Текст — знімок буфера чи текст репліки (FO-2.7, FO-8.2): буфер файла
    /// вже в таборі, і поріг «File is too large» його не стосується (P-6.3,
    /// SB-3.4, R-133).
    pub(crate) fn buffered(&self) -> bool {
        self.page().is_some()
    }

    /// Сторінка тексту, якщо джерело її знає (знімок, репліка): тоді вікно
    /// декодується нею, а не сторінкою, яку дав би його власний текст.
    pub(crate) fn page(&self) -> Option<Option<Charset>> {
        match self {
            WinText::File { page, .. } => page.clone(),
            WinText::Replica { page, .. } => Some(page.clone()),
        }
    }

    /// Файл переглядача, якщо текст — у ньому: простий переглядач (FO-4.8)
    /// стає над ним.
    pub(crate) fn view_file(&self) -> Option<&ViewFile> {
        match self {
            WinText::File { file, .. } => Some(file),
            WinText::Replica { .. } => None,
        }
    }

    /// Файл знайдено наново — він стає файлом тексту.
    pub(crate) fn refound(&mut self, found: ViewFile) {
        if let WinText::File { file, .. } = self {
            *file = found;
        }
    }

    fn ask<T, F>(&self, asker: &Asker, remote: impl Fn(&ViewFile) -> F + 'static, local: impl FnOnce(&TextBytes) -> VfsResult<T> + Send + 'static) -> Asked<T>
    where
        T: Send + 'static,
        F: std::future::Future<Output = VfsResult<T>> + 'static,
    {
        match self {
            WinText::File { file, origin: Some(origin), .. } => Box::pin(crate::viewerlink::on_view_file(asker.host.clone(), origin.clone(), file.clone(), remote)),
            WinText::File { file, origin: None, .. } => {
                let sent = remote(file);
                Box::pin(async move { (sent.await, None) })
            }
            WinText::Replica { text, .. } => {
                let text = text.clone();
                let task = asker.executor.spawn(async move { local(&text) });
                Box::pin(async move { (task.await, None) })
            }
        }
    }

    /// Байти `[offset, offset + count)` — на них чекає людина.
    pub(crate) fn read(&self, asker: &Asker, offset: u64, count: u64) -> Asked<Vec<u8>> {
        self.ask(asker, move |file| file.read(offset, count), move |text| Ok(text.read(offset, count)))
    }

    /// Те саме у фоні — ріст вікна (FO-2.5, R-69).
    pub(crate) fn read_ahead(&self, asker: &Asker, offset: u64, count: u64) -> Asked<Vec<u8>> {
        self.ask(asker, move |file| file.read_ahead(offset, count), move |text| Ok(text.read(offset, count)))
    }

    /// Номер рядка (з нуля), у якому лежить `offset`.
    pub(crate) fn line_of(&self, asker: &Asker, offset: u64) -> Asked<u64> {
        self.ask(asker, move |file| file.line_of(offset), move |text| text.line_of(offset))
    }

    /// Зсув початку рядка `line` (з одиниці).
    pub(crate) fn line_offset(&self, asker: &Asker, line: u64) -> Asked<u64> {
        self.ask(asker, move |file| file.line_offset(line), move |text| text.line_offset(line))
    }

    /// Рядків у тексті (FO-11.1).
    pub(crate) fn lines(&self, asker: &Asker) -> Asked<u64> {
        self.ask(asker, |file| file.lines(), |text| text.lines())
    }

    /// Частини документа Markdown навколо місця (MR-4.4); `ahead` — запас
    /// для гортання, якого ніхто не чекає.
    pub(crate) fn markdown(&self, asker: &Asker, at: mc_markdown::At, before: u32, after: u32, known: u64, ahead: bool) -> Asked<mc_markdown::Answer> {
        let place = at.clone();
        self.ask(
            asker,
            move |file| file.markdown(&place, before, after, known, ahead),
            move |text| {
                let bytes = text.read(0, text.size());
                let Some(outline) = mc_markdown::Outline::of(&bytes) else { return Ok(mc_markdown::Answer::Plain) };
                outline.parts(|from, to| Ok(bytes[from as usize..to as usize].to_vec()), &at, before.into(), after.into(), known)
            },
        )
    }

    /// Поточний розмір: файл міг вирости (FS-4.7).
    pub(crate) fn size(&self, asker: &Asker) -> Asked<u64> {
        self.ask(
            asker,
            |file| {
                let probe = file.probe();
                async move { probe.await.map(|probe| probe.size) }
            },
            |text| Ok(text.size()),
        )
    }

    /// Перше читання вікна навколо `pos` (FO-2.4, FO-11.5).
    pub(crate) fn window(&self, asker: &Asker, pos: u64, after: u32) -> Asked<FileWindow> {
        self.ask(asker, move |file| file.window(pos, after), move |text| text.window(pos, u64::from(after)))
    }

    /// Пошук по тексту сторінкою `codepage` (FO-3.4); `cancel` — Abort.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn search(&self, asker: &Asker, pattern: String, options: SearchOptions, from: u64, to: u64, codepage: String, cancel: Arc<AtomicBool>) -> Asked<Option<std::ops::Range<u64>>> {
        let (remote_pattern, remote_options, remote_codepage) = (pattern.clone(), options, codepage.clone());
        self.ask(
            asker,
            move |file| file.search(&remote_pattern, &remote_options, from, to, &remote_codepage),
            move |text| {
                let charset = Charset::named(&codepage).map_err(mc_vfs::VfsError::Io)?;
                text.search(&pattern, &options, from, to, &cancel, charset.as_ref())
            },
        )
    }
}

/// Сторінка простого переглядача — та сама, що в тексту вигляду (R-149):
/// індекс у `mc_viewer::CODEPAGES`; UTF-8 і сторінка поза переліком —
/// без перекодування.
pub(super) fn viewer_codepage(charset: Option<&Charset>) -> Option<usize> {
    let name = &charset?.name;
    mc_viewer::CODEPAGES.iter().position(|(page, _)| page.eq_ignore_ascii_case(name))
}

/// Вікно файла екрана.
pub(crate) struct FileWin {
    pub(crate) text: WinText,
    pub(crate) path: VfsPath,
    pub(crate) buffer: Entity<language::Buffer>,
    pub(crate) start: u64,
    /// Байти файла `[start, start + bytes.len())`.
    pub(crate) bytes: Vec<u8>,
    pub(crate) size: u64,
    /// Сторінка вікна; `None` — UTF-8 (FO-2.3).
    pub(crate) charset: Option<Charset>,
    /// `start` посеред рядка: довжина рядка перед ним — знаки й байти файла
    /// (FO-3.2; байти — стовпець запитів lscode, SPEC lscode LC-5.1).
    pub(crate) cut: Option<(u64, u64)>,
    /// Номер рядка файла на `start` (FO-2.6).
    pub(crate) base: Option<u64>,
    /// Рядків у файлі (FO-2.6).
    pub(crate) lines: Option<u64>,
    /// Виділення — зміщеннями у файлі (FO-4.3): вікно росте й обрізається, а в
    /// буфері видно лише ту частину, що в ньому лежить.
    pub(crate) selection: Option<std::ops::Range<u64>>,
    /// Частина виділення, яку вікно саме поклало в буфер: позначка, що
    /// від неї не відрізняється, — не дія людини, і виділення лишається.
    shown: Option<std::ops::Range<usize>>,
    /// Звідки шукати далі — зміщенням у файлі, а не байтом буфера: вікно
    /// росте, обрізається й переходить, а місце пошуку лишається тим самим
    /// (FS-4.3, R-72).
    pub(crate) search_from: u64,
    /// Файл переглядача знайдено наново (PT-6.24): текст вікна — зі старого
    /// файла, і в ньому нічого не лежить; вікно перебудовується навколо свого
    /// верху (FO-4.5).
    stale: bool,
    /// Перехід із цього вікна не прочитав файла (FQ-3.2): старе вікно не
    /// перебудовується саме на кожному такті — людина вже бачила «Cannot
    /// read», а наново питає її наступна дія.
    unreadable: bool,
    /// Шматок, що сторінкою вікна не декодується, трапився на рості (FO-5.2).
    undecodable: bool,
    /// Запити `base` і числа рядків належать вікну: закриття екрана кидає їх
    /// разом із ним (FS-4.9, R-123).
    asking_base: Option<gpui::Task<()>>,
    asking_lines: Option<gpui::Task<()>>,
    growing: bool,
    /// Номер вікна (FQ-3.3): перехід і запит, що паркує вікно, звіряють, чи
    /// тіло екрана — досі вікно, з якого вони почались.
    serial: u64,
    /// Перехід поза вікно, що йде (FO-4.5, FQ-3.1): копію тримає задача
    /// переходу, і вона зникає з нею — і на успіху, і на збої. Ціль усередині
    /// бере той, хто стає замість вікна: нове вікно, репліка (B-191),
    /// простий переглядач, двійник.
    jump: Option<Jump>,
    /// У той бік шматок не декодується сторінкою вікна: росту нема (FO-2.5).
    stuck_up: bool,
    stuck_down: bool,
    /// Повний вигляд, що вантажиться на місце вікна (FO-8.3): зникло вікно —
    /// кинуто й завантаження (FO-7.8).
    full: Option<gpui::Task<()>>,
}

impl FileWin {
    /// Текст вікна — зі старого файла (PT-6.24): нове вікно зміряє все наново;
    /// файл тепер `size` байтів.
    fn outdate(&mut self, size: u64) {
        self.size = size;
        self.stale = true;
        self.base = None;
        self.lines = None;
        self.asking_base = None;
        self.asking_lines = None;
        self.stuck_up = false;
        self.stuck_down = false;
    }

    /// Файл вікна відкрито наново (Refresh).
    pub(super) fn reread(&mut self, text: WinText, size: u64) {
        self.text = text;
        self.unreadable = false;
        self.outdate(size);
    }

    /// Верх показаного як рядок файла (з одиниці) й байт у ньому — місце, що
    /// переживає перечитування. Номер рядка ще не порахований — `None`.
    pub(super) fn line_at(&self, row: u32, col: usize) -> Option<(u64, u64)> {
        let line = self.base? + u64::from(row) + 1;
        Some((line, (self.cut_of(row).1 + col) as u64))
    }

    /// Номер вікна (FQ-3.3, SB-2.7).
    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }

    /// Завантаження повного вигляду — вікну, замість якого він стане.
    pub(super) fn loading_full(&mut self, task: gpui::Task<()>) {
        self.full = Some(task);
    }

    /// Вікно сховано разом зі своїм виглядом (SB-2.2): його запити кидаються,
    /// а перша дія після повернення питає наново — інакше прапорці «запит
    /// іде» лишились би назавжди (R-140). Ціль переходу, що йшов, — тілу, яке
    /// стало замість вигляду (FQ-3.1).
    pub(crate) fn hide(&mut self) -> Option<Landing> {
        self.asking_base = None;
        self.asking_lines = None;
        self.growing = false;
        self.take_jump()
    }

    /// Перехід із цього вікна йде (FQ-3.2): такт не починає ще одного.
    pub(crate) fn jumping(&self) -> bool {
        self.jump.as_ref().is_some_and(|jump| Rc::strong_count(jump) > 1 && jump.borrow().is_some())
    }

    /// Ціль переходу, що йде, — тілу, яке стає замість вікна (FQ-3.1, B-191).
    pub(crate) fn take_jump(&mut self) -> Option<Landing> {
        let jump = self.jump.take()?;
        if Rc::strong_count(&jump) == 1 {
            return None;
        }
        jump.borrow_mut().take()
    }

    /// Зміщення у вікні (FQ-2.1): вікно не старе, зміщення не раніше за його
    /// початок і раніше за кінець — або вікно дійшло до кінця файла.
    pub(crate) fn covers(&self, offset: u64) -> bool {
        !self.stale && offset >= self.start && (offset < self.end() || self.end() >= self.size && offset <= self.end())
    }

    /// Рядок буфера, у якому лежить місце (FQ-2.3): за `base`, якщо рядок
    /// файла у вікні цілий, інакше за зміщенням початку його рядка `start` —
    /// у вікні чи рівно відрізаним початком першого рядка.
    fn place_row(&self, place: &FilePlace, start: Option<u64>, rows: u32) -> Option<u32> {
        if let Some(row) = self.row_of_line(place.line, rows) {
            return Some(row);
        }
        let start = start?;
        if self.covers(start) {
            return self.point_of(start).map(|(row, _)| row);
        }
        let cut_start = self.cut.map(|(_, bytes)| self.start - bytes);
        (!self.stale && cut_start == Some(start)).then_some(0)
    }

    /// Підвантаження тексту вікна в буфер — читання файла, а не правка:
    /// єдиний шлях, яким вікно міняє свій буфер. В історію Ctl-z не йде;
    /// точку збереження редакторів зсуває `McShell::window_load`.
    fn load_edit<S: Into<std::sync::Arc<str>>>(&self, range: std::ops::Range<usize>, text: S, cx: &mut Context<McShell>) {
        self.buffer.update(cx, |buffer, cx| {
            buffer.finalize_last_transaction();
            buffer.start_transaction();
            buffer.edit([(range, text)], None, cx);
            if let Some(transaction) = buffer.end_transaction(cx) {
                buffer.forget_transaction(transaction);
            }
        });
    }

    pub(crate) fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }

    /// Зміщення у файлі точки буфера (FO-3.2).
    pub(crate) fn offset_of(&self, row: u32, col: usize) -> u64 {
        self.start + fileoffset::offset_of_point(&self.bytes, self.charset.as_ref(), row, col) as u64
    }

    /// Точка буфера зміщення у файлі; поза вікном чи у вікні зі старого
    /// файла — `None`.
    pub(crate) fn point_of(&self, offset: u64) -> Option<(u32, usize)> {
        (!self.stale && offset >= self.start && offset <= self.end()).then(|| fileoffset::point_of_offset(&self.bytes, self.charset.as_ref(), (offset - self.start) as usize))
    }

    /// Зміщення у файлі байта буфера.
    pub(crate) fn file_of_buffer(&self, offset: usize, cx: &gpui::App) -> u64 {
        let snapshot = self.buffer.read(cx).snapshot();
        let point = snapshot.offset_to_point(offset.min(snapshot.len()));
        self.offset_of(point.row, point.column as usize)
    }

    /// Байт буфера зміщення у файлі; поза вікном — `None`.
    pub(crate) fn buffer_of_file(&self, offset: u64, cx: &gpui::App) -> Option<usize> {
        let (row, col) = self.point_of(offset)?;
        let snapshot = self.buffer.read(cx).snapshot();
        Some(snapshot.point_to_offset(language::Point::new(row, col as u32)))
    }

    /// Відрізаний початок рядка буфера `row` — знаки й байти (лише перший
    /// рядок вікна посеред рядка файла, FO-3.2).
    pub(crate) fn cut_of(&self, row: u32) -> (usize, usize) {
        match (row, self.cut) {
            (0, Some((chars, bytes))) => (chars as usize, bytes as usize),
            _ => (0, 0),
        }
    }

    /// Рядок буфера, у якому лежить рядок файла `line`, якщо вікно його
    /// має цілим чи з відомим початком: рядок, обрізаний знизу, — лише в
    /// кінці файла.
    fn row_of_line(&self, line: u64, rows: u32) -> Option<u32> {
        if self.stale {
            return None;
        }
        let row = u32::try_from(line.checked_sub(self.base?)?).ok()?;
        (row + 1 < rows || row + 1 == rows && self.end() >= self.size).then_some(row)
    }

    fn count(&self) -> ByteCount {
        if self.charset.is_some() { ByteCount::SingleByte } else { ByteCount::Utf8 }
    }
}

/// Режим простого переглядача, у який переходить вигляд вікна (FO-4.8, FO-5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewerMode {
    Hex,
    Nroff,
    /// Шматок, що не декодується (FO-5.2).
    Plain,
    /// Вибір кодової сторінки (R-80).
    Codepage,
}

/// Місце каретки у файлі (SPEC first-stage-edit FS-1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Placed {
    At(FilePlace),
    /// Вікно ще не знає свого `base` (FO-2.6).
    Unknown,
}

/// Байт `offset` тексту буфера — рядок і байт у рядку.
fn point_in(text: &str, offset: usize) -> (u32, u32) {
    let offset = offset.min(text.len());
    let start = text.as_bytes()[..offset].iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
    let row = text.as_bytes()[..offset].iter().filter(|b| **b == b'\n').count();
    (row as u32, (offset - start) as u32)
}

impl crate::views::FileScreen {
    /// Текст усього файла, якщо екран його тримає: редактор — над реплікою, а
    /// не над вікном першого етапу (FS-1.2). Над вікном — `None`: буфер —
    /// шматок, і його рядок — не рядок файла (AS-3.4).
    pub(crate) fn whole_text(&self, cx: &Context<McShell>) -> Option<String> {
        match self.doc_body()? {
            Doc::Editor(editor) => Some(editor.text(cx)),
            Doc::Stage { .. } => None,
        }
    }

    /// Редактор документа екрана й вікно, над яким він стоїть: першого етапу
    /// — його вікно, редактор над реплікою — без вікна: його точки — уже місця
    /// у файлі (FS-1.2).
    pub(super) fn doc_and_win(&self) -> Option<(&mc_editor::McEditor, Option<&FileWin>)> {
        match self.doc_body()? {
            Doc::Stage { editor, win, .. } => Some((editor, Some(win))),
            Doc::Editor(editor) => Some((editor, None)),
        }
    }

    /// Редактор, що показує екран, і його вікно: показаний вигляд над вікном
    /// чи перший етап, інакше — редактор документа.
    fn shown_editor_and_win(&self) -> Option<(&mc_editor::McEditor, Option<&FileWin>)> {
        match self.window_editor() {
            Some(editor) => Some((editor, self.win())),
            None => self.doc_and_win(),
        }
    }
}

/// Точка буфера → місце у файлі: без вікна — тотожно, у вікні — від `base`,
/// у першому рядку — з відрізаним початком (FS-1.2).
fn place_of(win: Option<&FileWin>, row: u32, column: usize, text: &str, unit: ColumnUnit) -> Placed {
    let Some(win) = win else {
        return Placed::At(FilePlace { line: u64::from(row), column: place::column_of(text, column, unit, 0, 0) });
    };
    let Some(base) = win.base else { return Placed::Unknown };
    let (cut, cut_bytes) = win.cut_of(row);
    Placed::At(FilePlace { line: base + u64::from(row), column: place::column_of(text, column, unit, cut, cut_bytes) })
}

/// Байти вікна — текстом буфера: сторінкою вікна, переноси — `\n`. Перший
/// рядок, що починається посеред рядка файла, — пробілами замість табуляції
/// (FO-2.2). `None` — у UTF-8 не складається.
pub(crate) fn window_text(bytes: &[u8], charset: Option<&Charset>, cut: bool) -> Option<String> {
    let mut text = match charset {
        Some(charset) => charset.decode(bytes),
        None => std::str::from_utf8(bytes).ok()?.to_string(),
    };
    text::LineEnding::normalize(&mut text);
    if cut {
        let first = text.find('\n').unwrap_or(text.len());
        let line = text.get(..first).unwrap_or_default();
        if line.contains('\t') {
            let line = line.replace('\t', " ");
            text.replace_range(..first, &line);
        }
    }
    Some(text)
}

/// Кінець прочитаного не стоїть між `\r` і `\n` і не ріже знак UTF-8
/// (FO-2.2): обрізаний хвіст відкидається, якщо файл далі є.
fn clean_tail(mut bytes: Vec<u8>, at_eof: bool) -> Vec<u8> {
    if at_eof {
        return bytes;
    }
    bytes.truncate(chunk::complete_utf8_len(&bytes));
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    bytes
}

/// Початок першого рядка в `bytes`, що стоять перед `start` (FO-2.5): позиція
/// після останнього переносу, а з початку файла — нуль.
fn first_line_start(bytes: &[u8], from_file_start: bool) -> Option<usize> {
    if from_file_start {
        return Some(0);
    }
    bytes.iter().enumerate().position(|(i, b)| *b == b'\n' || *b == b'\r' && bytes.get(i + 1) != Some(&b'\n')).map(|i| i + 1)
}

impl McShell {
    /// Місце каретки редактора екрана `id` у файлі (FS-1.2): одне місце
    /// переведення для всіх, хто виносить позицію з редактора назовні.
    /// `None` — у екрана нема редактора.
    pub(crate) fn caret_place(&self, id: u64, unit: ColumnUnit, cx: &mut Context<Self>) -> Option<Placed> {
        let (editor, win) = self.file_by_id(id)?.doc_and_win()?;
        let pos = editor.caret_pos(cx);
        let text = editor.line_text(pos.row, cx);
        Some(place_of(win, pos.row, pos.column.get(), &text, unit))
    }

    /// Каретка й верх видимого редактора першого етапу екрана `id` —
    /// зміщеннями у файлі (FQ-4.1): так їх переносить підміна, поки `base`
    /// невідомий.
    pub(crate) fn window_spots(&self, id: u64, cx: &mut Context<Self>) -> Option<(u64, u64)> {
        let (editor, win) = self.file_by_id(id)?.doc_and_win()?;
        let win = win?;
        let caret = editor.caret_pos(cx);
        let text = editor.line_text(caret.row, cx);
        let byte = text.char_indices().nth(caret.column.get()).map_or(text.len(), |(at, _)| at);
        let ((top_row, top_col), _) = editor.visible_points(cx);
        Some((win.offset_of(caret.row, byte), win.offset_of(top_row, top_col as usize)))
    }

    /// Точка буфера `row`/`column` редактора екрана `id` — місцем у файлі.
    pub(crate) fn point_place(&self, id: u64, row: u32, column: usize, unit: ColumnUnit, cx: &mut Context<Self>) -> Option<Placed> {
        let (editor, win) = self.file_by_id(id)?.shown_editor_and_win()?;
        let text = editor.line_text(row, cx);
        Some(place_of(win, row, column, &text, unit))
    }

    /// Каретка редактора екрана `id` — на місце у файлі (FS-1.2): над усім
    /// текстом — одразу; у вікні — на його точку, якщо там і рядок, і
    /// колонка (FQ-2.3); інакше — ціль `Caret` запитом зміщення рядка від
    /// Opsbox (FQ-1.4): вона дійде й до тіла, що стане тим часом.
    pub(crate) fn place_caret(&mut self, id: u64, place: FilePlace, window: &mut Window, cx: &mut Context<Self>) {
        let Some((editor, win)) = self.file_by_id(id).and_then(FileScreen::shown_editor_and_win) else { return };
        let Some(win) = win else {
            caret_in_text(editor, place, window, cx);
            return;
        };
        let rows = editor.line_count(cx);
        if let Some(row) = win.place_row(&place, None, rows)
            && place_fits(win, editor, row, &place, cx)
        {
            place_in_window(self, id, row, place, window, cx);
            return;
        }
        let asked = win.text.line_offset(&self.win_asker(cx), place.line + 1);
        let asked: Asked<Aim> = Box::pin(async move {
            let (start, refound) = asked.await;
            (start.map(|start| Aim::Caret { place, start }), refound)
        });
        // Збій запиту — сказати, а не стати на початок (R-995).
        self.query_aim(id, Fail::Titled("Goto"), asked, window, cx);
    }

    /// Перше вікно навколо `pos` (FO-2.4): з першої сторінки, якщо позиція в
    /// ній, інакше — одним викликом `window`. Готове — редактор над буфером
    /// вікна стає на місце через `place`; `edit` — перший етап F4 (переносник
    /// редактора) і, може, каретка `filepos`: зміщення початку її рядка й
    /// знакомісце; `None` — вигляд F3 (переносник перегляду). `landing` —
    /// ціль, яку вікно бере, щойно стало на екран: ціль переходу поза вікно
    /// (FQ-3.1) чи колонка запиту відкриття (FQ-2.3).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_window(&mut self, path: VfsPath, text: WinText, probe: mc_session::Probe, pos: u64, edit: Option<Option<super::stages::CaretAt>>, place: view::Place, landing: Option<Jump>, window: &mut Window, cx: &mut Context<Self>) {
        let is_edit = edit.is_some();
        let (caret, edit) = (edit.flatten(), is_edit);
        let fallback = mc_editor::Charset::named(&self.fallback_codepage()).ok().flatten();
        let wrap = self.conf.config().editor.wrap;
        let first_line = String::from_utf8_lossy(probe.head.split(|b| *b == b'\n').next().unwrap_or_default()).into_owned();
        let mut size = probe.size;
        let pos = pos.min(size);
        // Позиція в першій сторінці — перший кадр з неї (FO-2.4), але лише
        // коли після неї в сторінці ще є екран: інакше перший кадр обірвався б
        // посеред поля (R-277).
        let head_len = probe.head.len() as u64;
        let head = (head_len >= size || pos + SCREEN_AHEAD <= head_len).then(|| {
            let at_eof = probe.head.len() as u64 >= size;
            clean_tail(probe.head.clone(), at_eof)
        });
        let read = head.is_none().then(|| text.window(&self.win_asker(cx), pos, 64 << 10));
        let probe_copy = probe.clone();
        let load_path = path.clone();
        let mut text = text;
        cx.spawn_in(window, async move |this, cx| {
            let first = match (head, read) {
                (Some(head), _) => Ok(FileWindow { start: 0, end: head.len() as u64, utf8: std::str::from_utf8(&head).is_ok(), data: head, ..Default::default() }),
                (None, Some(read)) => {
                    let (first, refound) = read.await;
                    // Файл знайдено наново (PT-6.24): вікно — над ним.
                    if let Some((found, probe)) = refound {
                        text.refound(found);
                        size = probe.size;
                    }
                    first
                }
                (None, None) => return,
            };
            let first = match first {
                Ok(first) => first,
                Err(err) => {
                    this.update(cx, |this, cx| this.view_open_error(&load_path, err, cx)).ok();
                    return;
                }
            };
            // Зміщення рядка каретки йшло разом із вікном (R-280).
            let caret = match caret {
                Some((asked, column)) => asked.await.ok().map(|offset| (offset, column)),
                None => None,
            };
            let mut data = first.data;
            if first.end < size && data.last() == Some(&b'\r') {
                data.pop();
            }
            // Сторінка: відома джерелу (знімок буфера, репліка) — вона;
            // посеред рядка — від Opsbox, інакше — з тексту вікна (FO-2.3).
            let known = text.page();
            let utf8 = match &known {
                Some(page) => page.is_none(),
                None if first.cut => first.utf8,
                None => std::str::from_utf8(&data).is_ok(),
            };
            // F3: вікно з поламаним UTF-8 — `mc_viewer` з того самого місця
            // (FO-2.3, FO-5.2); F4 бере запасну сторінку. Простий переглядач
            // стає замість вигляду вікна без вікна (SB-2.1, R-89), а ціль
            // переходу, що привів сюди, — йому (FQ-3.1).
            if !utf8 && !edit && known.is_none() {
                let Some(file) = text.view_file().cloned() else { return };
                this.update_in(cx, |this, window, cx| {
                    let id = this.place_text_view(path, file, probe_copy, pos, place, window, cx)?;
                    let landing = landing.and_then(|jump| jump.borrow_mut().take())?;
                    this.jump_landed(id, landing, window, cx);
                    Some(())
                })
                .ok();
                return;
            }
            let charset = match known {
                Some(page) => page,
                None if utf8 => None,
                None => fallback.clone(),
            };
            // Не декодується (нема запасної сторінки) — відкриття скінчилось
            // без екрана: набір наперед кидається разом із `place` (FO-6.3).
            let Some(shown) = window_text(&data, charset.as_ref(), first.cut) else {
                return;
            };
            let Ok(loaded) = this.update(cx, |_, cx| mc_editor::McEditor::load_window(&crate::views::name_of(&path), shown, first_line, cx)) else {
                return;
            };
            let Ok(loaded) = loaded.await else {
                return;
            };
            // Ширина переносу — до першого показу (FO-9.1), і на екран вікно
            // стає лише перенесеним (FO-9.2): доти лишається попередній кадр.
            let Ok((state, buffer, wait)) = this.update_in(cx, |this, window, cx| {
                let mut state = mc_editor::McEditor::open_loaded(loaded, window, cx);
                let buffer = state.buffer_entity(cx);
                state.set_read_only(cx);
                if edit {
                    // Як поставить `attach_editor`: та сама ширина — без
                    // нового переносу на показі.
                    this.setup_editor(&mut state, window, cx);
                } else {
                    this.make_window_view(&mut state, wrap, cx);
                    state.prepare(window.viewport_size().width, this.file_rows(window), window, cx);
                }
                let wait = state.wrap_done(cx);
                (state, buffer, wait)
            }) else {
                return;
            };
            let Some(buffer) = buffer else { return };
            wait.await;
            this.update_in(cx, |this, window, cx| {
                let state = state;
                let win = FileWin {
                    text,
                    path,
                    buffer,
                    start: first.start,
                    bytes: data,
                    size,
                    charset,
                    cut: first.cut.then_some((first.chars, first.bytes)),
                    base: (first.start == 0).then_some(0),
                    lines: None,
                    selection: None,
                    shown: None,
                    // Вихід вікна на екран — пошук від верху видимого, а
                    // низ файла — від його кінця (`mcview_moveto_bottom`).
                    search_from: if pos >= size { size } else { pos },
                    stale: false,
                    unreadable: false,
                    undecodable: false,
                    asking_base: None,
                    asking_lines: None,
                    full: None,
                    growing: false,
                    serial: SERIAL.fetch_add(1, Ordering::Relaxed) + 1,
                    jump: None,
                    stuck_up: false,
                    stuck_down: false,
                };
                state.set_line_number_base(win.base, cx);
                if let Some((row, col)) = win.point_of(pos) {
                    // Каретка `filepos` у вікні: верх — `pos`, каретка — свій
                    // рядок і знакомісце, у межах екрана, як `place_editor`.
                    let caret = caret.and_then(|(offset, column)| win.point_of(offset).map(|(caret_row, _)| (caret_row, column)));
                    match (edit, caret) {
                        (true, Some((caret_row, column))) => {
                            let (cut, cut_bytes) = win.cut_of(caret_row);
                            let text = state.line_text(caret_row, cx);
                            let column = FilePlace { line: 0, column }.char_in(&text, cut, cut_bytes, state.tab_size(cx));
                            let rows = state.page_rows(cx).floor() as u32;
                            let top = if caret_row < row {
                                caret_row
                            } else if rows > 1 && caret_row >= row + rows {
                                caret_row + 1 - rows
                            } else {
                                row
                            };
                            state.goto_pos(mc_textfile::column::TextPos { row: caret_row, column: mc_textfile::column::CharCol::new(column) }, window, cx);
                            // Верх — точкою зміщення, а не початком рядка
                            // буфера (FO-2.4, SS-2.5, R-65).
                            if top == row {
                                state.show_byte_at_top(row, col as u32, window, cx);
                            } else {
                                state.show_line_at_top(top, window, cx);
                            }
                        }
                        (true, None) => {
                            let text = state.line_text(row, cx);
                            let column = mc_textfile::column::CharCol::new(text.char_indices().take_while(|(i, _)| *i < col).count());
                            state.goto_pos(mc_textfile::column::TextPos { row, column }, window, cx);
                            state.show_byte_at_top(row, col as u32, window, cx);
                        }
                        (false, _) => state.show_byte_at_top(row, col as u32, window, cx),
                    }
                }
                // Текст репліки рахується в Pult: номери рядка стану — одразу
                // (FO-8.2), без чекання першої дії.
                let local = matches!(win.text, WinText::Replica { .. });
                let view = FileView::Window { editor: Box::new(state), win: Box::new(win), coming: None };
                let Some(id) = place(this, view, None, window, cx) else { return };
                if local {
                    this.window_base(id, cx);
                    this.window_lines(id, cx);
                }
                // F4: `base` — одразу (номери рядків, FO-2.6).
                if edit {
                    this.window_base(id, cx);
                }
                // Ціль, з якою вікно стало (FQ-3.1, FQ-2.3).
                let landing = landing.and_then(|jump| jump.borrow_mut().take());
                if let Some(landing) = landing {
                    this.jump_landed(id, landing, window, cx);
                }
                this.editor_observed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Ціль у вікні (FQ-2): чи показати її тут, а не переходом поза вікно.
    pub(super) fn window_holds(&self, id: u64, aim: &Aim, cx: &mut Context<Self>) -> bool {
        let Some(file) = self.file_by_id(id) else { return false };
        let (Some(win), Some(editor)) = (file.win(), file.window_editor()) else { return false };
        match aim {
            Aim::Around(offset) | Aim::CaretAt(offset) | Aim::Top(offset) | Aim::Line { offset, .. } => win.covers(*offset),
            // Знахідка — коли у вікні її початок (FQ-2.2).
            Aim::Hit(hit) => win.covers(hit.start),
            Aim::Edge { bottom, .. } => !win.stale && if *bottom { win.end() >= win.size } else { win.start == 0 },
            Aim::Caret { place, start } => {
                let rows = editor.line_count(cx);
                win.place_row(place, Some(*start), rows).is_some_and(|row| place_fits(win, editor, row, place, cx))
            }
        }
    }

    /// Новий розмір файла від Opsbox — вікну (FS-4.7): файл міг вирости.
    pub(super) fn window_size(&mut self, id: u64, size: u64) {
        if let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) {
            win.size = if win.stale { size } else { size.max(win.end()) };
            win.search_from = win.size;
        }
    }

    /// Ціль — у вікно екрана `id` (FQ-1.2). Що не лежить у вікні (ціль, яку
    /// приніс перехід, а в нове вікно вона не влізла), — на найближче.
    pub(super) fn aim_in_window(&mut self, id: u64, aim: Aim, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = self.file_by_id_mut(id) else { return };
        let edit = screen.mode() == crate::views::FileMode::Edit;
        let Some(win) = screen.win_mut() else { return };
        let near = |win: &FileWin, offset: u64| offset.clamp(win.start, win.end());
        match aim {
            Aim::Around(_) => {}
            // Goto (F5): у вигляді рядок стає верхнім, з початку, і звідти ж
            // іде наступний пошук (`mcview_bol`, `dialogs.c:205-229`); у
            // першому етапі — `goto_line`, як редактор MC. Рядок, обрізаний
            // вікном згори, починається з початку вікна (FS-4.9, R-82, R-148).
            Aim::Line { offset, lines } => {
                win.lines = win.lines.or(lines);
                let Some((row, _)) = win.point_of(near(win, offset)) else { return };
                if !edit {
                    win.search_from = win.offset_of(row, 0);
                }
                let Some(state) = screen.window_editor() else { return };
                if edit {
                    state.goto_line(row + 1, window, cx);
                } else {
                    state.show_line_at_top(row, window, cx);
                }
            }
            Aim::Caret { place, start } => {
                let Some(editor) = screen.window_editor() else { return };
                let Some(win) = screen.win() else { return };
                let rows = editor.line_count(cx);
                let row = win.place_row(&place, Some(start), rows).or_else(|| win.point_of(near(win, start)).map(|(row, _)| row)).unwrap_or(0);
                place_in_window(self, id, row, place, window, cx);
            }
            Aim::CaretAt(offset) => {
                let Some(at) = win.buffer_of_file(near(win, offset), cx) else { return };
                if let Some(editor) = screen.window_editor() {
                    editor.goto_offset(at, window, cx);
                }
            }
            // Знахідка (FO-4.2): рядок збігу першим, збіг позначено; кінець,
            // що вийшов за вікно, — до кінця вікна (FQ-2.2, R-543).
            Aim::Hit(hit) => {
                let found = crate::editsearch::found_style(&self.theme);
                let Some(screen) = self.file_by_id_mut(id) else { return };
                let Some(win) = screen.win_mut() else { return };
                let first = near(win, hit.start);
                let last = hit.end.clamp(first, win.end());
                let (Some(start), Some(end)) = (win.buffer_of_file(first, cx), win.buffer_of_file(last, cx)) else { return };
                win.search_from = hit.start + 1;
                let Some(state) = screen.window_editor_mut() else { return };
                // Редактор першого етапу ставить каретку на знахідку, як
                // редактор MC (`editsearch.c:503`, AS-3.3, R-141).
                if edit {
                    state.goto_offset(start, window, cx);
                }
                state.view_search_start = start + 1;
                // Знахідка — у першому рядку екрана своєю точкою: посеред
                // довгого рядка її видно (FO-4.2, SS-2.5, R-65).
                let (line, byte) = point_in(&state.text(cx), start);
                state.show_byte_at_top(line, byte, window, cx);
                state.show_found(Some(start..end), found, cx);
            }
            // Край — сторінкою до краю, як `edit_move_to_bottom` (останній
            // рядок унизу екрана), у редакторі — ще й каретка на край.
            Aim::Edge { bottom, .. } => {
                let Some(state) = screen.window_editor() else { return };
                state.scroll_edge(bottom, window, cx);
                if edit {
                    state.move_plain(if bottom { mc_editor::Motion::Bottom } else { mc_editor::Motion::Top }, window, cx);
                }
            }
            Aim::Top(offset) => {
                let Some(at) = win.buffer_of_file(near(win, offset), cx) else { return };
                win.search_from = offset;
                if let Some(state) = screen.window_editor() {
                    let (line, byte) = point_in(&state.text(cx), at);
                    state.show_byte_at_top(line, byte, window, cx);
                }
            }
        }
    }

    /// Перехід на рядок у вікні файла (FO-4.2): початок рядка — від Opsbox
    /// (`lineOffset`); від кінця — ще й рядків у файлі (`lines`). Відповідь —
    /// ціль `Line` (FQ-1.4); збій — «Goto», а не перший рядок (R-995).
    pub(crate) fn window_goto(&mut self, goto: crate::goto::Goto, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_screen();
        let asker = self.win_asker(cx);
        let Some(win) = self.file().and_then(FileScreen::win) else { return };
        let text = win.text.clone();
        let known = win.lines;
        // Число рядків — лише для номера від кінця: звичайний номер не чекає
        // підрахунку всього файла (FS-4.5, R-287).
        let counted = (known.is_none() && matches!(goto, crate::goto::Goto::FromEnd(_))).then(|| text.lines(&asker));
        let asked: Asked<Aim> = Box::pin(async move {
            let mut text = text;
            let mut found = None;
            let lines = match (known, counted) {
                (Some(lines), _) => Some(lines),
                (None, Some(asked)) => match asked.await {
                    (Ok(lines), refound) => {
                        // Знайдений наново файл питається далі (PT-6.24).
                        if let Some((file, probe)) = refound {
                            text.refound(file.clone());
                            found = Some((file, probe));
                        }
                        Some(lines)
                    }
                    (Err(err), refound) => return (Err(err), refound),
                },
                (None, None) => None,
            };
            let line = goto.line_in(lines.unwrap_or(1).saturating_sub(1)).unwrap_or(1);
            let (offset, refound) = text.line_offset(&asker, line).await;
            (offset.map(|offset| Aim::Line { offset, lines }), refound.or(found))
        });
        self.query_aim(id, Fail::Titled("Goto"), asked, window, cx);
    }

    /// Перехід Goto (F5) у вікні на рядок, у якому лежить `offset` (FS-4.9):
    /// ціль `Line`. `lines` — число рядків, якщо його вже порахував номер від
    /// кінця.
    pub(crate) fn window_goto_offset(&mut self, offset: u64, lines: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_screen();
        self.aim_screen(id, Aim::Line { offset, lines }, false, window, cx);
    }

    /// На кінець файла, що міг вирости за час перегляду: спершу новий
    /// розмір від Opsbox, як `mcview_moveto_bottom` (`move.c:248`), далі ціль
    /// `Edge` (FS-4.10, R-76); збій — «Cannot read» (R-15).
    pub(crate) fn window_to_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_screen();
        let Some(win) = self.file().and_then(FileScreen::win) else { return };
        let shown = win.path.display();
        let asked = win.text.size(&self.win_asker(cx));
        let asked: Asked<Aim> = Box::pin(async move {
            let (size, refound) = asked.await;
            (size.map(|size| Aim::Edge { bottom: true, size: Some(size) }), refound)
        });
        self.query_aim(id, Fail::Read(shown), asked, window, cx);
    }

    /// Home чи End, після яких каретка стоїть на краю буфера вікна, а рядок
    /// файла триває за межею вікна (FO-2.2): каретка — на справжній початок чи
    /// кінець рядка, ціллю `CaretAt` (FO-4.2, FO-4.5, FS-5.4). Початок —
    /// довжина відрізаного початку назад від вікна; кінець — перед переносом,
    /// що починає наступний рядок, а в останнього рядка — кінець файла. Ціль
    /// дійде й до репліки, що стала, поки Opsbox рахував кінець.
    pub(crate) fn window_line_edge(&mut self, home: bool, window: &mut Window, cx: &mut Context<Self>) {
        let asker = self.win_asker(cx);
        let id = self.active_screen();
        let Some(screen) = self.file() else { return };
        let (Some(win), Some(editor)) = (screen.win(), screen.window_editor()) else { return };
        let caret = editor.caret_pos(cx);
        if home {
            let Some((_, cut_bytes)) = win.cut else { return };
            if caret.row == 0 && caret.column.get() == 0 {
                let start = win.start - cut_bytes;
                self.aim_screen(id, Aim::CaretAt(start), false, window, cx);
            }
            return;
        }
        let rows = editor.line_count(cx);
        let continues = win.end() < win.size && !matches!(win.bytes.last(), Some(b'\n' | b'\r'));
        let at_end = caret.column.get() >= editor.line_text(caret.row, cx).chars().count();
        if caret.row + 1 != rows || !continues || !at_end {
            return;
        }
        let (text, from, size) = (win.text.clone(), win.end(), win.size);
        let asked: Asked<Aim> = Box::pin(async move {
            // Файл знайдено наново: кінець рядка старого вікна в ньому нічого
            // не значить — нове вікно на тому самому місці (PT-6.24).
            let (line, refound) = text.line_of(&asker, from).await;
            let line = match line {
                Ok(line) if refound.is_none() => line,
                Ok(_) => return (Ok(Aim::Around(from)), refound),
                Err(err) => return (Err(err), refound),
            };
            // Початок наступного рядка (з одиниці — `line + 2`); за останнім
            // рядком — кінець файла.
            let (next, refound) = text.line_offset(&asker, line + 2).await;
            let next = match next {
                Ok(next) if refound.is_none() => next.min(size),
                Ok(_) => return (Ok(Aim::Around(from)), refound),
                Err(err) => return (Err(err), refound),
            };
            let back = next.saturating_sub(2).max(from);
            let (tail, _) = text.read(&asker, back, next - back).await;
            let end = match tail.as_deref() {
                Ok([.., b'\r', b'\n']) => next - 2,
                Ok([.., b'\n' | b'\r']) => next - 1,
                _ => next,
            };
            (Ok(Aim::CaretAt(end)), None)
        });
        self.query_aim(id, Fail::Titled("End"), asked, window, cx);
    }

    /// Перехід поза вікно екрана `id` з ціллю `aim` (FO-4.5): нове вікно
    /// навколо неї стає замість старого одним кадром, коли текст прочитано й
    /// перенесено; до того — старий вигляд. `after` — F4, що чекає вигляду
    /// вікна (FS-4.8).
    pub(crate) fn window_jump(&mut self, id: u64, aim: Aim, after: Option<OpenRequest>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(jump) = self.jump_begin(id, aim, after) {
            self.jump_go(id, jump, window, cx);
        }
    }

    /// Перехід без вікна GPUI під рукою (такт, перебудова): ставиться одразу
    /// — другий такт до читання вже бачить його (FQ-3.2), — а читає
    /// наступним кроком.
    fn window_jump_later(&mut self, id: u64, aim: Aim, cx: &mut Context<Self>) {
        if let Some(jump) = self.jump_begin(id, aim, None) {
            self.with_window(move |this, window, cx| this.jump_go(id, jump, window, cx), cx);
        }
    }

    /// Перехід стає переходом вікна екрана `id`; новіший перехід із того
    /// самого вікна кидає старий: новіша дія людини його замінила (FQ-3.1).
    fn jump_begin(&mut self, id: u64, aim: Aim, after: Option<OpenRequest>) -> Option<Jump> {
        let win = self.file_by_id_mut(id)?.win_mut()?;
        if let Some(old) = win.jump.take() {
            old.borrow_mut().take();
        }
        let jump: Jump = Rc::new(RefCell::new(Some(Landing { aim, jumped: true, selection: None, after })));
        win.jump = Some(jump.clone());
        Some(jump)
    }

    /// Читання першої сторінки для нового вікна — запит екрана (FQ-1.3):
    /// збій — «Cannot read» з причиною (FS-4.4, CE-6.2, R-15).
    fn jump_go(&mut self, id: u64, jump: Jump, window: &mut Window, cx: &mut Context<Self>) {
        if jump.borrow().is_none() {
            return;
        }
        // Виділення зміщеннями у файлі переходить у нове вікно (FO-4.3).
        self.window_selection_capture(id, cx);
        let asker = self.win_asker(cx);
        let Some(screen) = self.file_by_id(id) else { return };
        let ours = screen.win().filter(|win| win.jump.as_ref().is_some_and(|held| Rc::ptr_eq(held, &jump)));
        let Some(win) = ours else {
            // Вікно змінилось до читання — ціль тілу, яке є.
            self.jump_elsewhere(id, &jump, window, cx);
            return;
        };
        let edit = screen.mode() == crate::views::FileMode::Edit;
        let (text, path, size, serial) = (win.text.clone(), win.path.clone(), win.size, win.serial);
        if let Some(landing) = jump.borrow_mut().as_mut() {
            landing.selection = win.selection.clone();
        }
        let read = text.read(&asker, 0, std::cmp::min(size, mc_viewer::PAGE));
        // Збій теж доходить сюди: вікно, з якого почався перехід, позначається
        // нечитаним, а людині — «Cannot read» (FQ-3.2).
        type Head = Result<(Vec<u8>, Refound), mc_vfs::VfsError>;
        let asked: Asked<Head> = Box::pin(async move {
            let (head, refound) = read.await;
            (Ok(head.map(|head| (head, refound.clone()))), refound)
        });
        self.screen_query(
            id,
            Fail::Read(path.display()),
            asked,
            move |this, id, head: Head, window, cx| match head {
                Ok((head, refound)) => this.jump_open(id, serial, edit, jump, path, text, size, head, refound, window, cx),
                Err(err) => {
                    if let Some(win) = this.file_by_id_mut(id).and_then(FileScreen::win_mut).filter(|win| win.serial == serial) {
                        win.unreadable = true;
                    }
                    Fail::Read(path.display()).say(this, err);
                }
            },
            window,
            cx,
        );
    }

    /// Нове вікно навколо цілі (FO-4.5). Стає воно, лише поки тіло екрана —
    /// досі вікно, з якого почався перехід, і перехід — його останній
    /// (FQ-3.3); інакше ціль — тілу, яке є, якщо її ще ніхто не взяв.
    #[allow(clippy::too_many_arguments)]
    fn jump_open(&mut self, id: u64, serial: u64, edit: bool, jump: Jump, path: VfsPath, mut text: WinText, mut size: u64, head: Vec<u8>, refound: Option<(ViewFile, Probe)>, window: &mut Window, cx: &mut Context<Self>) {
        // Файл знайдено наново (PT-6.24): нове вікно — над ним.
        if let Some((found, probe)) = refound {
            text.refound(found);
            size = probe.size;
        }
        let Some(pos) = jump.borrow().as_ref().map(|landing| landing.aim.target(size)) else { return };
        let probe = mc_session::Probe { size, head, whole: false, mtime: 0, missing: false };
        let target = self.active_screen_target();
        // Перший етап: нове вікно — редактором першого етапу того самого
        // екрана; вигляд — у вигляд (FS-4.1, R-28).
        let inner = if edit { stage_place(target) } else { view::set_place(target) };
        let ours = jump.clone();
        let place: view::Place = Box::new(move |this, view, file, window, cx| {
            let same = this.file_by_id(id).is_some_and(|screen| {
                (screen.mode() == crate::views::FileMode::Edit) == edit
                    && screen.win().is_some_and(|win| win.serial == serial && win.jump.as_ref().is_some_and(|held| Rc::ptr_eq(held, &ours)))
            });
            if !same {
                this.jump_elsewhere(id, &ours, window, cx);
                return None;
            }
            inner(this, view, file, window, cx)
        });
        self.open_window(path, text, probe, pos, edit.then_some(None), place, Some(jump), window, cx);
    }

    /// Ціль переходу, чиє вікно вже не тіло екрана, — тілу, яке є, як нова
    /// дія (FQ-3.1). Взяту (підміна, новіший перехід) — нікому.
    fn jump_elsewhere(&mut self, id: u64, jump: &Jump, window: &mut Window, cx: &mut Context<Self>) {
        let landing = jump.borrow_mut().take();
        if let Some(landing) = landing {
            self.jump_landed(id, Landing { jumped: false, selection: None, ..landing }, window, cx);
        }
    }

    /// Ціль, яку взяв новий вигляд екрана `id`: нове вікно переходу, тіло,
    /// що стало замість вікна, — і F4, що на неї чекав (FQ-3.1).
    pub(crate) fn jump_landed(&mut self, id: u64, landing: Landing, window: &mut Window, cx: &mut Context<Self>) {
        let Landing { aim, jumped, selection, after } = landing;
        if let Some(selection) = selection
            && let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut)
        {
            win.selection = Some(selection);
            self.window_selection_apply(id, cx);
        }
        // Нове вікно замість вікна, яке людина вже бачила з номерами рядків
        // (Refresh, повернення з HEX), — теж із ними.
        let counted = jumped && matches!(aim, Aim::Top(_) | Aim::Edge { .. });
        self.aim_screen(id, aim, jumped, window, cx);
        if counted {
            self.window_base(id, cx);
            self.window_lines(id, cx);
        }
        if let Some(request) = after {
            self.open_edit_now(request, window, cx);
        }
    }

    /// HEX (Sht-F4) чи Format (F9) у вигляді вікна (FO-4.8): `mc_viewer`
    /// над тим самим `ViewFile` з тим самим зміщенням верху; вигляд вікна
    /// чекає повернення. `false` — це не вигляд вікна.
    pub(crate) fn window_to_viewer(&mut self, hex: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.window_to_viewer_as(if hex { ViewerMode::Hex } else { ViewerMode::Nroff }, window, cx)
    }

    /// Шматок, що не декодується, у F3 — простий переглядач (FO-5.2).
    pub(crate) fn window_to_viewer_plain(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.window_to_viewer_as(ViewerMode::Plain, window, cx)
    }

    /// Вибір кодової сторінки у вигляді вікна (FO-4.8, R-80): простий
    /// переглядач тим самим шляхом, що HEX, і вибір — там.
    pub(crate) fn window_to_viewer_codepage(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.window_to_viewer_as(ViewerMode::Codepage, window, cx)
    }

    fn window_to_viewer_as(&mut self, mode: ViewerMode, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(screen) = self.file() else { return false };
        if !matches!(screen.shown_view(), Some(FileView::Window { .. } | FileView::StageWindow(_) | FileView::Whole(_))) {
            return false;
        }
        let (Some(win), Some(state)) = (screen.win(), screen.window_editor()) else {
            return self.buffer_to_viewer_as(mode, window, cx);
        };
        let ((row, col), _) = state.visible_points(cx);
        let top = win.offset_of(row, col as usize);
        // Вікно з тексту репліки: простий переглядач — над знімком буфера, як
        // у вигляду над буфером; вікно чекає повернення (FO-4.8).
        let Some(file) = win.text.view_file().cloned() else {
            return self.buffer_to_viewer_at(mode, top, window, cx);
        };
        let (size, path, serial) = (win.size, win.path.clone(), win.serial);
        let codepage = viewer_codepage(win.charset.as_ref());
        let head = win.text.read(&self.win_asker(cx), 0, std::cmp::min(size, mc_viewer::PAGE));
        let asked: Asked<(Vec<u8>, Refound)> = Box::pin(async move {
            let (head, refound) = head.await;
            (head.map(|head| (head, refound.clone())), refound)
        });
        let id = self.active_screen();
        // Перша сторінка — запитом екрана: збій — «Cannot read» з причиною, а
        // не тихий кінець (FQ-1.5, N-01).
        self.screen_query(
            id,
            Fail::Read(path.display()),
            asked,
            move |this, id, (head, refound), window, cx| {
                // Тіло екрана — досі це вікно? Інакше — та сама команда над
                // тілом, яке зараз на екрані (FQ-1.5).
                let same = this.file_by_id(id).is_some_and(|screen| {
                    matches!(screen.shown_view(), Some(FileView::Window { .. } | FileView::StageWindow(_))) && screen.win().is_some_and(|win| win.serial == serial)
                });
                if !same {
                    this.viewer_mode_again(mode, window, cx);
                    return;
                }
                let (file, size) = match refound {
                    Some((found, probe)) => (found, probe.size),
                    None => (file, size),
                };
                let viewer = mc_viewer::Viewer::new(crate::views::name_of(&path), size, head, false);
                let source = this.view_source(viewer.id, file);
                this.viewer_over_view(id, viewer, mode, codepage, Some(source), top, window, cx);
            },
            window,
            cx,
        );
        true
    }

    /// Простий переглядач замість показаного вигляду (FO-4.8, SB-2.2): у
    /// режимі `mode`, зі сторінкою вигляду (R-149) і з підсвіткою, як у
    /// простого переглядача з відкриття (FO-5.3, R-93); вигляд чекає
    /// повернення разом зі своїм вікном.
    #[allow(clippy::too_many_arguments)]
    fn viewer_over_view(&mut self, id: u64, mut viewer: mc_viewer::Viewer, mode: ViewerMode, codepage: Option<usize>, source: Option<crate::viewerlink::ViewSource>, top: u64, window: &mut Window, cx: &mut Context<Self>) {
        viewer.set_codepage(codepage);
        match mode {
            ViewerMode::Hex => viewer.toggle_mode(),
            ViewerMode::Nroff => viewer.toggle_nroff(),
            ViewerMode::Plain | ViewerMode::Codepage => {}
        }
        let highlight = self.text_view_highlight(&mut viewer);
        let Some(screen) = self.file_by_id_mut(id) else { return };
        // Перехід, що йшов, — простому переглядачеві (FQ-3.1).
        let Some(landing) = screen.show_viewer(viewer, source) else { return };
        if let Some((path, first_line)) = highlight {
            self.highlight_text_view(path, first_line, cx);
        }
        self.viewer_step(move |viewer| viewer.goto_offset(top), cx);
        if let Some(landing) = landing {
            self.jump_landed(id, landing, window, cx);
        }
        self.focus_active(window, cx);
        if mode == ViewerMode::Codepage {
            self.select_codepage(&crate::SelectCodepage, window, cx);
        }
        cx.notify();
    }

    /// Команда режиму простого переглядача — ще раз, над тілом, яке зараз на
    /// екрані (FQ-1.5): вигляд вікна, поки читалась перша сторінка, став
    /// іншим. Шматок, що не декодувався, тіло вже не стосується.
    fn viewer_mode_again(&mut self, mode: ViewerMode, window: &mut Window, cx: &mut Context<Self>) {
        match mode {
            ViewerMode::Hex => self.hex_mode(&crate::HexMode, window, cx),
            ViewerMode::Nroff => self.nroff_mode(&crate::NroffMode, window, cx),
            ViewerMode::Codepage => self.select_codepage(&crate::SelectCodepage, window, cx),
            ViewerMode::Plain => {}
        }
    }

    /// HEX, Format чи сторінка у вигляді над буфером документа (F3 з
    /// редактора, вигляд над реплікою): простий переглядач над знімком буфера
    /// (`Entry.view`, FO-11.2) з тим самим зміщенням верху, а вигляд чекає
    /// повернення, як вигляд вікна (FO-4.8, SS-2.7, R-87). `false` — це не
    /// вигляд над буфером.
    fn buffer_to_viewer_as(&mut self, mode: ViewerMode, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(screen) = self.file() else { return false };
        let Some(FileView::Whole(state)) = screen.shown_view() else { return false };
        let ((row, col), _) = state.visible_points(cx);
        let top = state.file_offset_of(state.line_offset(row, cx) + col as usize, cx);
        self.buffer_to_viewer_at(mode, top, window, cx)
    }

    /// Простий переглядач над знімком буфера документа з верхом `top` —
    /// зміщенням у файлі. Вигляд (і вікно з тексту репліки, якщо воно є)
    /// чекає повернення.
    fn buffer_to_viewer_at(&mut self, mode: ViewerMode, top: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let id = self.active_screen();
        let Some(screen) = self.file() else { return false };
        let Some(view) = screen.shown_view() else { return false };
        // Сторінка — документа: вікна над текстом репліки чи формату повного
        // вигляду (FO-11.2, R-149).
        let charset = match (view, screen.win()) {
            (FileView::Whole(state), _) => state.format(cx).charset,
            (FileView::Window { .. } | FileView::StageWindow(_), Some(win)) => win.charset.clone(),
            _ => return false,
        };
        let codepage = viewer_codepage(charset.as_ref());
        let Some(found) = screen.doc().and(screen.entry_key()).and_then(mc_session::document::EntryKey::view) else { return false };
        let Some(path) = screen.named().cloned() else { return false };
        let target = self.active_screen_target();
        self.call_result_in(target.clone(), crate::call::Call::action(),
            move |_| async move { found.reply.await.map(|viewed| (found.object, viewed)) },
            move |this, opened, window, cx| {
                let Some((file, viewed)) = opened.or(|err| {
                    this.view_open_error(&path, err, cx);
                    crate::call::Handled::Shown
                }) else {
                    return;
                };
                let viewer = mc_viewer::Viewer::new(crate::views::name_of(&path), viewed.probe.size, viewed.probe.head, false);
                let source = this.view_source(viewer.id, file);
                this.viewer_over_view(id, viewer, mode, codepage, Some(source), top, window, cx);
            },
            window,
            cx,
        );
        true
    }

    /// Goto переглядача у вигляді над буфером (I-18.5, SS-2.7, R-87):
    /// рядок, зміщення у файлі (через формат документа) чи відсоток — верхом
    /// екрана, як `mcview_bol`.
    pub(crate) fn buffer_goto(&mut self, goto: crate::goto::Goto, window: &mut Window, cx: &mut Context<Self>) {
        let Some(FileView::Whole(state)) = self.file_mut().and_then(FileScreen::shown_view_mut) else { return };
        let text = state.text(cx);
        let offset = match goto {
            crate::goto::Goto::Line(line) => state.line_offset(line.saturating_sub(1).min(u64::from(u32::MAX)) as u32, cx),
            crate::goto::Goto::Offset(offset) => state.buffer_offset_of(offset, cx),
            crate::goto::Goto::Percent(value) => text.len() * value.min(100) as usize / 100,
            crate::goto::Goto::FromEnd(_) => return,
        };
        let (row, _) = point_in(&text, offset);
        state.show_line_at_top(row, window, cx);
        cx.notify();
    }

    /// `mc_viewer` після HEX чи Format вигляду вікна знову звичайний текст у
    /// сторінці вигляду, що чекає, — назад у вигляд вікна з того самого
    /// зміщення (FO-4.8, R-149).
    pub(crate) fn viewer_back_to_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = self.file() else { return };
        let Some(FileView::Text { viewer, back: Some(back), .. }) = screen.shown_view() else { return };
        let charset = match &**back {
            FileView::Window { win, .. } => win.charset.clone(),
            FileView::StageWindow(_) => match screen.doc_body() {
                Some(Doc::Stage { win, .. }) => win.charset.clone(),
                _ => None,
            },
            FileView::Whole(state) => state.format(cx).charset,
            _ => return,
        };
        let plain = viewer.mode == mc_viewer::Mode::Ascii && !viewer.nroff && viewer.codepage == viewer_codepage(charset.as_ref());
        if plain {
            self.window_unpark(window, cx);
        }
    }

    /// Вигляд вікна, що чекав простого переглядача, — назад на екран разом
    /// із вікном, з верху переглядача (FO-4.8, FS-4.11).
    pub(crate) fn window_unpark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_unpark_then(None, window, cx);
    }

    /// `window_unpark` і F4, що чекав вигляду вікна з верхом переглядача:
    /// одразу чи після переходу, якщо верх поза вікном, що чекало (FS-4.8,
    /// SS-2.6, R-45). Верх — ціль `Top` (FQ-1.4).
    pub(crate) fn window_unpark_then(&mut self, after: Option<OpenRequest>, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.active_screen();
        let Some(top) = self.file_mut().and_then(FileScreen::unpark) else { return };
        self.focus_active(window, cx);
        // Вигляд над буфером: верх знімка — зміщення у файлі, яким він був би
        // після запису, тобто в буфері через формат документа (FO-11.2).
        // Вигляд вікна — верх у вікні чи переходом.
        let jumped = self.file_by_id(id).is_some_and(|screen| screen.win().is_some()) && !self.window_holds(id, &Aim::Top(top), cx);
        let after = if jumped {
            self.window_jump(id, Aim::Top(top), after, window, cx);
            None
        } else {
            self.aim_screen(id, Aim::Top(top), false, window, cx);
            after
        };
        // Запити, кинуті при схованні (R-140), — наново.
        self.window_base(id, cx);
        self.window_lines(id, cx);
        cx.notify();
        if let Some(request) = after {
            self.open_edit_now(request, window, cx);
        }
    }

    /// Вигляд F3 над вікном: лише для читання, переносник перегляду
    /// (FO-4.2, FO-9.5), рядок стану — наш.
    pub(super) fn make_window_view(&self, state: &mut mc_editor::McEditor, wrap: bool, cx: &mut Context<Self>) {
        state.set_read_only(cx);
        state.set_reader_wrap(cx);
        state.set_wrap(wrap, cx);
        state.view_wrap = wrap;
        cx.observe(&state.editor, |this, _, cx| this.window_tick(cx)).detach();
    }

    /// Чим питати джерело тексту вікна (PT-6.24, FO-8.2).
    pub(crate) fn win_asker(&self, cx: &mut Context<Self>) -> Asker {
        Asker { host: self.quiet(), executor: cx.background_executor().clone() }
    }

    /// Відповідь джерела принесла файл, знайдений наново (PT-6.24): він стає
    /// файлом вікна екрана `id`, а текст вікна — старим: у ньому нічого не
    /// лежить, і `base`, число рядків і впори скинуто. `rebuild` — нове вікно
    /// навколо верху одразу; дія, що й так іде на ціль (Goto, пошук, Ctl-End),
    /// будує його сама. `true` — файл знайдено наново.
    pub(crate) fn window_refound(&mut self, id: u64, refound: Option<(ViewFile, Probe)>, rebuild: bool, cx: &mut Context<Self>) -> bool {
        let Some((found, probe)) = refound else { return false };
        let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) else { return true };
        win.text.refound(found);
        win.outdate(probe.size);
        if rebuild {
            self.window_rebuild(id, cx);
        }
        true
    }

    /// Refresh (Ctl-l, B-225): `text` — файл, відкритий наново, — стає текстом
    /// вікна екрана `id`, і нове вікно стає верхом на `top`; файл став коротшим
    /// за це місце — на останню сторінку, а не на порожнечу за кінцем. Тіло тим
    /// часом стало виглядом над буфером — він і так теперішній.
    pub(super) fn window_reread(&mut self, id: u64, text: WinText, size: u64, top: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) else { return };
        win.reread(text, size);
        let aim = if top < size { Aim::Top(top) } else { Aim::Edge { bottom: true, size: Some(size) } };
        self.window_jump(id, aim, None, window, cx);
    }

    /// Вікно зі старого файла — нове вікно навколо його верху (FO-4.5,
    /// PT-6.24): на тому самому зміщенні знайденого файла, як простий
    /// переглядач. Екран не згори — перебудова, коли він стане згори. Перехід
    /// ставиться одразу, тож такт до читання другого не почне, а збій
    /// читання вікна не заморожує (FQ-3.2, R-389).
    fn window_rebuild(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.active_screen() != id {
            return;
        }
        let Some(screen) = self.file_by_id(id) else { return };
        let Some(win) = screen.win() else { return };
        let top = match screen.window_editor() {
            Some(state) => {
                let ((row, col), _) = state.visible_points(cx);
                win.offset_of(row, col as usize)
            }
            None => win.start,
        };
        let top = top.min(win.size);
        self.window_jump_later(id, Aim::Around(top), cx);
    }

    /// `base` вікна екрана `id` — `lineOf(start)` (FO-2.6). Номер — не дія
    /// людини: збій — у журнал, а номер питає наступна дія, що його потребує
    /// (клавіша першого етапу, `Get edit-line`, дія вигляду, FQ-4.2).
    pub(crate) fn window_base(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id(id).and_then(FileScreen::win) else { return };
        if win.base.is_some() {
            return;
        }
        if win.asking_base.is_some() {
            return;
        }
        let start = win.start;
        let asked = win.text.line_of(&self.win_asker(cx), start);
        let task = cx.spawn(async move |this, cx| {
            let (line, refound) = asked.await;
            this.update(cx, |this, cx| {
                let Some(win) = this.file_by_id_mut(id).and_then(FileScreen::win_mut) else { return };
                win.asking_base = None;
                if this.window_refound(id, refound, true, cx) {
                    return;
                }
                match line {
                    Ok(line) => this.window_base_known(id, start, line, cx),
                    Err(err) => log::warn!("line number of the window start of screen {id}: {err}"),
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) {
            win.asking_base = Some(task);
        }
    }

    /// Номер рядка на зміщенні `start` прийшов (FO-2.6): він — `base` вікна,
    /// якщо вікно досі починається там. Вікно, поки йшла відповідь, виросло
    /// згори чи обрізалось — питати про новий початок.
    pub(crate) fn window_base_known(&mut self, id: u64, start: u64, line: u64, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) else { return };
        if win.base.is_some() {
            return;
        }
        if win.start != start {
            self.window_base(id, cx);
            return;
        }
        win.base = Some(line);
        self.window_numbers(id, cx);
    }

    /// Номери рядків редакторів вікна екрана `id` — від `base` (FO-7.6):
    /// невідомий — смуга порожня.
    pub(crate) fn window_numbers(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(base) = self.file_by_id(id).and_then(FileScreen::win).map(|win| win.base) else { return };
        self.window_editors(id, cx, |editor, cx| editor.set_line_number_base(base, cx));
    }

    /// Кожен редактор над вікном екрана `id` — той, чий буфер — буфер вікна
    /// (FO-7.6, FO-8.2). Репліка, що лишається на екрані під виглядом з її
    /// тексту, — весь файл: зсув номерів, точка збереження й позначка вікна її
    /// не стосуються (R-139).
    fn window_editors(&mut self, id: u64, cx: &mut Context<Self>, mut each: impl FnMut(&mut mc_editor::McEditor, &mut Context<Self>)) {
        let Some(screen) = self.file_by_id_mut(id) else { return };
        let Some(buffer) = screen.win().map(|win| win.buffer.clone()) else { return };
        for editor in screen.zed_editors_mut() {
            if editor.buffer_entity(cx).as_ref() == Some(&buffer) {
                each(editor, cx);
            }
        }
    }

    /// Рядків у файлі вікна екрана `id` — `lines()` (FO-2.6).
    pub(crate) fn window_lines(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id(id).and_then(FileScreen::win) else { return };
        if win.lines.is_some() {
            return;
        }
        if win.asking_lines.is_some() {
            return;
        }
        let asked = win.text.lines(&self.win_asker(cx));
        let task = cx.spawn(async move |this, cx| {
            let (lines, refound) = asked.await;
            this.update(cx, |this, cx| {
                if let Some(win) = this.file_by_id_mut(id).and_then(FileScreen::win_mut) {
                    win.asking_lines = None;
                }
                if this.window_refound(id, refound, true, cx) {
                    return;
                }
                if let Some(win) = this.file_by_id_mut(id).and_then(FileScreen::win_mut) {
                    win.lines = lines.ok().or(win.lines);
                }
            })
            .ok();
        });
        if let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) {
            win.asking_lines = Some(task);
        }
    }

    /// Ріст і обрізання вікна активного екрана (FO-2.5): межа ближче за
    /// запас до видимого — читати ще у той бік.
    pub(crate) fn window_tick(&mut self, cx: &mut Context<Self>) {
        self.editor_observed(cx);
        let id = self.active_screen();
        let Some(screen) = self.file_by_id(id) else { return };
        let Some(win) = screen.win() else { return };
        if win.growing {
            return;
        }
        // Перехід іде — нове вікно замінить це: ні перебудови, ні переходу за
        // край (FQ-3.2, R-143).
        let jumping = win.jumping();
        // Текст вікна — зі старого файла (PT-6.24): нове вікно навколо верху.
        if win.stale {
            if !jumping && !win.unreadable {
                self.window_rebuild(id, cx);
            }
            return;
        }
        let Some(state) = screen.window_editor() else { return };
        let ((top_row, top_col), (bottom_row, bottom_col)) = state.visible_points(cx);
        let top_offset = win.offset_of(top_row, top_col as usize);
        let bottom_offset = win.offset_of(bottom_row, bottom_col as usize);
        if win.start > 0 && !win.stuck_up && top_offset < win.start + MARGIN {
            self.window_grow(id, true, cx);
        } else if win.end() < win.size && !win.stuck_down && bottom_offset + MARGIN > win.end() {
            self.window_grow(id, false, cx);
        } else if win.start > 0 && win.stuck_up && top_offset <= win.start && !jumping {
            // Вікно в той бік не росте (довгий рядок, шматок не декодується), а
            // людина вперлась у край: нове вікно за ним (FS-4.8, FO-2.5).
            let pos = win.start - 1;
            self.window_jump_later(id, Aim::Around(pos), cx);
        } else if win.end() < win.size && win.stuck_down && bottom_offset >= win.end() && !jumping {
            let pos = win.end();
            self.window_jump_later(id, Aim::Around(pos), cx);
        }
    }

    /// Видиме вікна екрана `id` — верх і низ зміщеннями у файлі.
    fn window_visible(&self, id: u64, cx: &mut Context<Self>) -> Option<(u64, u64)> {
        let screen = self.file_by_id(id)?;
        let win = screen.win()?;
        let ((top_row, top_col), (bottom_row, bottom_col)) = screen.window_editor()?.visible_points(cx);
        Some((win.offset_of(top_row, top_col as usize), win.offset_of(bottom_row, bottom_col as usize)))
    }

    /// Підвантаження вікна екрана `id` (FO-2.5): буфер міняється, а «змінено»
    /// — ні. Редактор, що був без правок, лишається без правок: його точка
    /// збереження йде за підвантаженим; правки людини, якщо вони є, лишаються
    /// правками.
    fn window_load(&mut self, id: u64, cx: &mut Context<Self>, load: impl FnOnce(&mut FileWin, &mut Context<Self>)) {
        // Виділення — у зміщення файла до того, як вікно зсуне буфер.
        self.window_selection_capture(id, cx);
        let mut clean = Vec::new();
        self.window_editors(id, cx, |editor, cx| clean.push(!editor.is_dirty(cx)));
        let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) else { return };
        load(win, cx);
        let mut clean = clean.into_iter();
        self.window_editors(id, cx, |editor, cx| {
            if clean.next() == Some(true) {
                editor.mark_saved(cx);
            }
        });
        // Ріст згори й обрізання зсувають `base`.
        self.window_numbers(id, cx);
        self.window_selection_apply(id, cx);
    }

    /// Виділення редактора, що показує вікно, — у зміщення файла (FO-4.3).
    /// Межа виділення на краю буфера, за яким вікно вже обрізало частину
    /// виділення, лишається своєю, а не краєм вікна.
    pub(crate) fn window_selection_capture(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(screen) = self.file_by_id_mut(id) else { return };
        let Some(win) = screen.win() else { return };
        let Some(state) = screen.window_editor() else { return };
        let len = win.buffer.read(cx).len();
        let marked = state.stream_mark(cx);
        if marked == win.shown {
            return;
        }
        let old = win.selection.clone();
        let selection = marked.clone().map(|range| {
            let mut start = win.file_of_buffer(range.start, cx);
            let mut end = win.file_of_buffer(range.end, cx);
            if let Some(old) = &old {
                if range.start == 0 && old.start < win.start {
                    start = old.start;
                }
                if range.end == len && old.end > win.end() {
                    end = old.end;
                }
            }
            start..end
        });
        if let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) {
            win.selection = selection;
            win.shown = marked;
        }
    }

    /// Видима частина виділення — у буфер вікна (FO-4.3).
    fn window_selection_apply(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(screen) = self.file_by_id_mut(id) else { return };
        let Some(win) = screen.win() else { return };
        let Some(selection) = win.selection.clone() else { return };
        let (start, end) = (selection.start.clamp(win.start, win.end()), selection.end.clamp(win.start, win.end()));
        let shown = match (win.buffer_of_file(start, cx), win.buffer_of_file(end, cx)) {
            (Some(start), Some(end)) if start < end => Some(start..end),
            _ => None,
        };
        if let Some(win) = screen.win_mut() {
            win.shown = shown.clone();
        }
        self.window_editors(id, cx, |editor, cx| editor.set_stream_mark(shown.clone(), cx));
    }

    /// Ctl-Ins над вікном файла — у вигляді й на першому етапі F4 (FO-4.3,
    /// AS-3.2): виділення — з файла через `ViewFile.read`, а не з буфера, де
    /// видно лише його частину; понад поріг — питання. `false` — у вікна
    /// виділення нема.
    pub(crate) fn window_store(&mut self, cx: &mut Context<Self>) -> bool {
        let id = self.active_screen();
        if self.file_by_id(id).is_none_or(|screen| screen.win().is_none()) {
            return false;
        }
        self.window_selection_capture(id, cx);
        let Some(selection) = self.file_by_id(id).and_then(FileScreen::win).and_then(|win| win.selection.clone()) else {
            return false;
        };
        if self.too_large(selection.end - selection.start) {
            self.modals.show(
                crate::query::QueryDialog::new("Warning", "Selection is too large.\nCopy it anyway?".into(), &["&Yes", "&No"], 0, false, move |this, answer, _, cx| {
                    if answer == Some(0) {
                        this.window_copy(id, selection.clone(), cx);
                    }
                })
                .boxed(),
            );
            cx.notify();
            return true;
        }
        self.window_copy(id, selection, cx);
        true
    }

    /// Діапазон файла — у буфер обміну, текстом за сторінкою вікна (FO-2.3).
    fn window_copy(&mut self, id: u64, range: std::ops::Range<u64>, cx: &mut Context<Self>) {
        let Some(win) = self.file_by_id(id).and_then(FileScreen::win) else { return };
        let read = win.text.read(&self.win_asker(cx), range.start, range.end - range.start);
        let charset = win.charset.clone();
        cx.spawn(async move |this, cx| {
            let (read, refound) = read.await;
            // Файл підмінено: виділення — про старий текст, копіювати нічого;
            // вікно перебудовується з тим самим виділенням (PT-6.24, FO-4.3).
            if refound.is_some() {
                this.update(cx, |this, cx| this.window_refound(id, refound, true, cx)).ok();
                return;
            }
            let bytes = match read {
                Ok(bytes) => bytes,
                Err(err) => {
                    this.update(cx, |this, cx| {
                        this.modals.message("Copy", err.to_string());
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let text = window_text(&bytes, charset.as_ref(), false).unwrap_or_else(|| String::from_utf8_lossy(&bytes).replace("\r\n", "\n"));
            this.update(cx, |_, cx| mc_clipboard::write_text(text, cx)).ok();
        })
        .detach();
    }

    fn window_grow(&mut self, id: u64, up: bool, cx: &mut Context<Self>) {
        let asker = self.win_asker(cx);
        let Some(win) = self.file_by_id_mut(id).and_then(FileScreen::win_mut) else { return };
        win.growing = true;
        let (from, len) = if up {
            let from = win.start.saturating_sub(GROW);
            (from, win.start - from)
        } else {
            (win.end(), GROW.min(win.size - win.end()))
        };
        let read = win.text.read_ahead(&asker, from, len);
        let (start, end) = (win.start, win.end());
        cx.spawn(async move |this, cx| {
            let (read, refound) = read.await;
            this.update(cx, |this, cx| {
                // Файл знайдено наново (PT-6.24): прочитане — з нового файла, а
                // вікно — зі старого; доклеювати нічого, вікно перебудовується.
                if refound.is_some() {
                    if let Some(win) = this.file_by_id_mut(id).and_then(FileScreen::win_mut) {
                        win.growing = false;
                    }
                    this.window_refound(id, refound, true, cx);
                    cx.notify();
                    return;
                }
                // Видиме — до росту: його обрізання не чіпає (FO-2.5, R-37).
                let visible = this.window_visible(id, cx);
                this.window_load(id, cx, |win, cx| {
                    win.growing = false;
                    if win.start != start || win.end() != end {
                        return;
                    }
                    // Не прочиталось — у той бік не рости, щоб не питати знову
                    // на кожній прокрутці біля краю (FS-4.9, R-77).
                    let Ok(bytes) = read else {
                        if up {
                            win.stuck_up = true;
                        } else {
                            win.stuck_down = true;
                        }
                        return;
                    };
                    if up {
                        window_prepend(win, from, bytes, cx);
                    } else {
                        window_append(win, bytes, cx);
                    }
                    window_trim(win, up, visible, cx);
                });
                // F3: шматок, що сторінкою вікна не декодується, — простий
                // переглядач з тим самим верхом (FO-5.2, R-121). Ознака —
                // лише цього росту: забирається завжди, а діє лише на показаному
                // вигляді вікна; перший етап її не обробляє, і F3 після нього
                // не бачить старої (R-539).
                let undecodable = this.file_by_id_mut(id).and_then(FileScreen::win_mut).is_some_and(|win| std::mem::take(&mut win.undecodable));
                let viewing = this.file_by_id(id).is_some_and(|screen| matches!(screen.shown_view(), Some(FileView::Window { .. } | FileView::StageWindow(_))));
                if undecodable && viewing && this.active_screen() == id {
                    this.with_window(|this, window, cx| {
                        this.window_to_viewer_plain(window, cx);
                    }, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// Доклеїти прочитане знизу (FO-2.5): кінець — на межі знака, не між `\r` і
/// `\n`; що сторінкою вікна не декодується — не доклеюється.
fn window_append(win: &mut FileWin, bytes: Vec<u8>, cx: &mut Context<McShell>) {
    let at_eof = win.end() + bytes.len() as u64 >= win.size;
    let bytes = clean_tail(bytes, at_eof);
    let Some(text) = window_text(&bytes, win.charset.as_ref(), false) else {
        win.stuck_down = true;
        win.undecodable = true;
        return;
    };
    let end = win.buffer.read(cx).len();
    win.load_edit(end..end, text, cx);
    win.bytes.extend_from_slice(&bytes);
}

/// Доклеїти прочитане згори (FO-2.5): від першого початку рядка в
/// прочитаному; без нього — лише цілі шматки розрізаного рядка, ліком назад
/// від `start`.
fn window_prepend(win: &mut FileWin, from: u64, bytes: Vec<u8>, cx: &mut Context<McShell>) {
    let (glue_at, still_cut) = match first_line_start(&bytes, from == 0) {
        // Єдиний перенос — останній байт прочитаного: усе прочитане лежить
        // усередині попереднього рядка, довшого за ріст, і цілого шматка з
        // нього тут не взяти. Ріст угору стоїть, а рух за край будує нове
        // вікно (FS-4.8, R-118).
        Some(at) if at == bytes.len() => {
            win.stuck_up = true;
            return;
        }
        Some(at) => (at, None),
        None => {
            // Посеред рядка: прочитане може починатися посеред знака.
            let skip = if win.charset.is_none() { bytes.iter().take_while(|b| **b & 0xC0 == 0x80).count() } else { 0 };
            let Some(text) = window_text(&bytes[skip..], win.charset.as_ref(), false) else {
                win.stuck_up = true;
                return;
            };
            let Some(&earliest) = chunk::chunk_starts_back(&text).last() else {
                win.stuck_up = true;
                return;
            };
            // Байт файла, з якого починається знак `earliest` тексту.
            let in_bytes = skip + fileoffset::offset_of_point(&bytes[skip..], win.charset.as_ref(), 0, earliest);
            let glued = &bytes[in_bytes..];
            let chars = chunk::chars(win.count(), glued);
            let cut = win.cut.map(|(c, b)| (c.saturating_sub(chars), b.saturating_sub(glued.len() as u64)));
            (in_bytes, Some(cut))
        }
    };
    let glued = bytes[glue_at..].to_vec();
    let cut_line = still_cut.is_some();
    let Some(text) = window_text(&glued, win.charset.as_ref(), cut_line) else {
        win.stuck_up = true;
        win.undecodable = true;
        return;
    };
    let breaks = text.matches('\n').count() as u64;
    win.load_edit(0..0, text, cx);
    win.start = from + glue_at as u64;
    let mut joined = glued;
    joined.extend_from_slice(&win.bytes);
    win.bytes = joined;
    win.base = win.base.map(|base| base.saturating_sub(breaks));
    win.cut = still_cut.flatten();
}

/// Буфер понад стелю обрізається з протилежного від росту боку (FO-2.5):
/// згори — на початку рядка чи межі шматка, знизу — на початку рядка чи
/// межі знака. `visible` — видиме зміщеннями у файлі: обрізання його не
/// чіпає, навіть коли через це буфер цього разу лишається понад стелею.
fn window_trim(win: &mut FileWin, grew_up: bool, visible: Option<(u64, u64)>, cx: &mut Context<McShell>) {
    let excess = win.bytes.len().saturating_sub(CEILING);
    if excess == 0 {
        return;
    }
    let local = |offset: u64| offset.saturating_sub(win.start).min(win.bytes.len() as u64) as usize;
    if grew_up {
        let below = visible.map_or(0, |(_, bottom)| local(bottom));
        let Some(at) = trim_bottom_at(&win.bytes, win.count(), excess, below) else { return };
        let (row, col) = fileoffset::point_of_offset(&win.bytes, win.charset.as_ref(), at);
        let snapshot = win.buffer.read(cx).snapshot();
        let from = snapshot.point_to_offset(language::Point::new(row, col as u32));
        let end = snapshot.len();
        win.load_edit(from..end, "", cx);
        win.bytes.truncate(at);
        win.stuck_down = false;
        return;
    }
    let above = visible.map_or(win.bytes.len(), |(top, _)| local(top));
    let Some(cut) = trim_top_at(&win.bytes, win.count(), excess, above) else { return };
    let at = cut.at;
    let (row, col) = fileoffset::point_of_offset(&win.bytes, win.charset.as_ref(), at);
    let snapshot = win.buffer.read(cx).snapshot();
    let to = snapshot.point_to_offset(language::Point::new(row, col as u32));
    let breaks = row as u64;
    win.load_edit(0..to, "", cx);
    win.bytes.drain(..at);
    win.start += at as u64;
    win.base = win.base.map(|base| base + breaks);
    win.cut = cut.inside.map(|(line, inside)| {
        // Рядок, у якому ріжемо, — перший у буфері: його початок і так
        // посеред рядка файла, тож довжини додаються.
        let (c, b) = if line == 0 { win.cut.unwrap_or((0, 0)) } else { (0, 0) };
        (c + inside.chars, b + inside.offset)
    });
    win.stuck_up = false;
}

/// Межа обрізання згори: різати до `at`; `inside` — коли `at` посеред рядка,
/// початок цього рядка в байтах і межа шматка від нього.
struct TopCut {
    at: usize,
    inside: Option<(usize, chunk::Cut)>,
}

/// Початки рядків у `bytes` — позиції після переносу: `\n`, `\r\n` чи
/// самотнього `\r`, як у `decode` (FO-3.2).
fn line_starts(bytes: &[u8]) -> impl Iterator<Item = usize> + '_ {
    bytes.iter().enumerate().filter(|&(i, &b)| b == b'\n' || b == b'\r' && bytes.get(i + 1) != Some(&b'\n')).map(|(i, _)| i + 1)
}

/// Межа обрізання згори (FO-2.2, FO-2.5): не раніше за `excess`, щоб буфер
/// уклався в стелю, і не далі за `above` — верх видимого. Початок рядка — якщо
/// він ближче за ріст від `excess`; інакше межа шматка того рядка, у якому
/// лежить `excess`. `None` — до видимого межі нема, цього разу не різати.
fn trim_top_at(bytes: &[u8], count: ByteCount, excess: usize, above: usize) -> Option<TopCut> {
    if excess > above {
        return None;
    }
    let reach = above.min(excess + GROW as usize);
    if let Some(at) = line_starts(bytes).find(|&at| at >= excess).filter(|&at| at <= reach) {
        return Some(TopCut { at, inside: None });
    }
    let line = line_starts(bytes).take_while(|&at| at <= excess).last().unwrap_or(0);
    let line_end = line_starts(bytes).find(|&at| at > line).map_or(bytes.len(), |next| next - 1);
    let mut scan = chunk::LineScan::new();
    scan.feed(&bytes[line..above.min(line_end)]);
    let cut = scan.cuts(count).iter().find(|cut| line + cut.offset as usize >= excess)?;
    Some(TopCut { at: line + cut.offset as usize, inside: Some((line, *cut)) })
}

/// Межа обрізання знизу (FO-2.2, FO-2.5): різати від неї, не вище за `below`
/// — низ видимого. Ціль — довжина під стелею; початок рядка — найближчий
/// перед ціллю в межах росту, інакше межа знака. `None` — різати нічого.
fn trim_bottom_at(bytes: &[u8], count: ByteCount, excess: usize, below: usize) -> Option<usize> {
    let target = (bytes.len() - excess).max(below);
    let near = target.saturating_sub(GROW as usize).max(below);
    let at = match line_starts(bytes).take_while(|&at| at <= target).filter(|&at| at >= near).last() {
        Some(at) => at,
        None => {
            let mut at = target;
            while at > below && at < bytes.len() && !count.starts_char(bytes[at]) {
                at -= 1;
            }
            // Не між `\r` і `\n`.
            if at > 0 && bytes.get(at - 1) == Some(&b'\r') && bytes.get(at) == Some(&b'\n') {
                at += 1;
            }
            at
        }
    };
    (at < bytes.len()).then_some(at)
}

/// Нове вікно першого етапу (FS-4.1): редактор і вікно міняються разом, на
/// тому самому екрані; етап, номер відкриття й черга лишаються, а `base`
/// нового вікна питається наново (`open_window`).
fn stage_place(target: crate::targets::Target) -> view::Place {
    Box::new(move |this, view, _, window, cx| {
        if !this.still(&target) {
            return None;
        }
        let FileView::Window { editor: state, win, .. } = view else { return None };
        let id = this.active_screen();
        cx.observe(&state.editor, |this, _, cx| this.window_tick(cx)).detach();
        cx.observe(&state.editor, |this, _, cx| this.editor_observed(cx)).detach();
        this.file_by_id_mut(id)?.stage_window(state, win).ok()?;
        this.focus_active(window, cx);
        this.editor_observed(cx);
        Some(id)
    })
}

/// Каретка редактора вікна екрана `id` — на рядок буфера `row` і стовпець
/// місця (з відрізаним початком у першому рядку), рядок — на екрані.
fn place_in_window(this: &mut McShell, id: u64, row: u32, place: FilePlace, window: &mut Window, cx: &mut Context<McShell>) {
    let Some(screen) = this.file_by_id(id) else { return };
    let Some(win) = screen.win() else { return };
    let (cut, cut_bytes) = win.cut_of(row);
    let Some(editor) = screen.window_editor() else { return };
    let text = editor.line_text(row, cx);
    let column = mc_text::column::CharCol::new(place.char_in(&text, cut, cut_bytes, editor.tab_size(cx)));
    editor.goto_pos(mc_text::column::TextPos { row, column }, window, cx);
}

/// Каретка редактора над усім текстом — на місце у файлі: рядок буфера тут і
/// є рядок файла (FS-1.2).
pub(super) fn caret_in_text(editor: &mc_editor::McEditor, place: FilePlace, window: &mut Window, cx: &mut Context<McShell>) {
    let row = u32::try_from(place.line).unwrap_or(u32::MAX).min(editor.line_count(cx).saturating_sub(1));
    let text = editor.line_text(row, cx);
    let column = mc_text::column::CharCol::new(place.char_in(&text, 0, 0, editor.tab_size(cx)));
    editor.goto_pos(mc_text::column::TextPos { row, column }, window, cx);
}

/// Колонка місця — у частині його рядка `row`, що є у вікні (FQ-2.3): не в
/// відрізаному початку і не за кінцем вікна, коли рядок триває за ним.
fn place_fits(win: &FileWin, editor: &mc_editor::McEditor, row: u32, place: &FilePlace, cx: &mut Context<McShell>) -> bool {
    let whole = row + 1 < editor.line_count(cx) || win.end() >= win.size;
    let (cut, cut_bytes) = win.cut_of(row);
    place.within(&editor.line_text(row, cx), cut, cut_bytes, editor.tab_size(cx), whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R-37: перенос у кінці довгого рядка лежить нижче за видиме — згори
    /// ріжемо на межі шматка, не далі за верх видимого.
    #[test]
    fn обрізання_згори_не_чіпає_видимого() {
        let mut bytes = vec![b'a'; CEILING + (300 << 10)];
        bytes.push(b'\n');
        let excess = bytes.len() - CEILING;
        let above = bytes.len() - 1000;
        let cut = trim_top_at(&bytes, ByteCount::Utf8, excess, above).expect("межа шматка є");
        assert!(cut.at >= excess && cut.at <= above, "{} поза [{excess}, {above}]", cut.at);
        assert_eq!(cut.at % chunk::CHUNK, 0);
        assert!(cut.inside.is_some());
        // Верх видимого вище за надлишок — не різати зовсім.
        assert!(trim_top_at(&bytes, ByteCount::Utf8, excess, excess - 1).is_none());
    }

    /// R-142: довгий рядок — не перший у буфері; самотній `\r` — теж перенос.
    #[test]
    fn обрізання_згори_в_рядку_надлишку() {
        for head in [&b"/* licence */\n"[..], &b"/* licence */\r"[..]] {
            let mut bytes = head.to_vec();
            bytes.extend(std::iter::repeat_n(b'x', CEILING + (300 << 10)));
            let excess = bytes.len() - CEILING;
            let cut = trim_top_at(&bytes, ByteCount::Utf8, excess, bytes.len()).expect("межа шматка є");
            let (line, inside) = cut.inside.expect("посеред рядка");
            assert_eq!(line, head.len());
            assert_eq!(cut.at, line + inside.offset as usize);
            assert!(cut.at >= excess);
        }
        // Початок рядка за надлишком — він і межа.
        let mut bytes = vec![b'x'; 100];
        bytes.extend(b"\r\nyy");
        assert_eq!(trim_top_at(&bytes, ByteCount::Utf8, 50, bytes.len()).map(|cut| cut.at), Some(102));
    }

    /// Знизу посеред довгого рядка — межа знака, не нижче видимого.
    #[test]
    fn обрізання_знизу_на_межі_знака() {
        let bytes = "ї".repeat(CEILING);
        let bytes = bytes.as_bytes();
        let excess = bytes.len() - CEILING;
        let at = trim_bottom_at(bytes, ByteCount::Utf8, excess + 1, 0).expect("ріжемо");
        assert!(std::str::from_utf8(&bytes[..at]).is_ok());
        assert!(at <= bytes.len() - excess);
        // Низ видимого нижче цілі — не різати вище за нього.
        let at = trim_bottom_at(bytes, ByteCount::Utf8, excess, bytes.len() - 2).expect("ріжемо");
        assert!(at >= bytes.len() - 2);
        assert_eq!(trim_bottom_at(bytes, ByteCount::Utf8, excess, bytes.len()), None);
    }

    #[test]
    fn текст_вікна_посеред_рядка_без_табуляції() {
        assert_eq!(window_text(b"a\tb\nc\td", None, true).as_deref(), Some("a b\nc\td"));
        assert_eq!(window_text(b"a\r\nb\rc", None, false).as_deref(), Some("a\nb\nc"));
        assert_eq!(window_text(b"\xff", None, false), None);
    }

    #[test]
    fn хвіст_прочитаного() {
        assert_eq!(clean_tail("аб".as_bytes()[..3].to_vec(), false), "а".as_bytes());
        assert_eq!(clean_tail(b"x\r".to_vec(), false), b"x");
        assert_eq!(clean_tail(b"x\r".to_vec(), true), b"x\r");
    }

    #[test]
    fn початок_рядка_в_прочитаному() {
        assert_eq!(first_line_start(b"abc\ndef", false), Some(4));
        assert_eq!(first_line_start(b"abc\r\ndef", false), Some(5));
        assert_eq!(first_line_start(b"abc", false), None);
        assert_eq!(first_line_start(b"abc", true), Some(0));
    }
}
