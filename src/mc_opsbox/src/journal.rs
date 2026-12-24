//! Журнал документа (bigjob doc-journal DJ-1): історія Undo/Redo і чернетка
//! на диску. Уся механіка — тут: кроки з мітками Pult, злиття заднім
//! числом, межа розміру, файл чернетки з записами й контрольними сумами,
//! перезапис і відновлення. Документ (`docs::Doc`) говорить із журналом
//! дієсловами й отримує назад правки для буфера; полів історії й формату
//! чернетки він не знає.
//!
//! Чернетка — один файл `<номер>.draft`: на початку стан документа (текст,
//! історія), далі записи, дописані в кінець по одному на дієслово. Файл є,
//! лише поки в документі є незбережене.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mc_vfs::Stamp;
use uuid::Uuid;

/// Мітка кроку від Pult (DJ-2.1): репліка й номер транзакції Zed.
pub type Tag = (u16, u32);

/// Зміна — заміна одного діапазону. Місце — байтовий зсув у тексті, де
/// попередні зміни того самого кроку вже застосовані (DJ-0.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub at: usize,
    pub old: String,
    pub new: String,
}

impl Change {
    fn size(&self) -> usize {
        self.old.len() + self.new.len()
    }

    fn inverse(&self) -> Change {
        Change { at: self.at, old: self.new.clone(), new: self.old.clone() }
    }
}

/// Формат файла документа: сторінка ("" — UTF-8) і переноси (1 — LF, 2 —
/// CR LF, 3 — CR, як `TextFormat::with_line_breaks`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Format {
    pub charset: String,
    pub breaks: u8,
}

/// Правки Undo чи Redo для буфера: застосовуються по черзі, кожна — у тексті
/// після попередніх; `cursor` — місце курсора вікна, що попросило (DJ-1.6).
#[derive(Debug, PartialEq, Eq)]
pub struct Replay {
    pub edits: Vec<Change>,
    pub cursor: usize,
}

/// Дія з файлом чернетки. Виконує її той, хто дав журналу виконавця: у
/// документі — черга чернеток, у тестах — одразу.
pub enum Disk {
    /// Файл заново, атомарно (перезапис).
    Write { path: PathBuf, bytes: Vec<u8>, broken: Broken },
    /// Дописати в кінець.
    Append { path: PathBuf, bytes: Vec<u8>, broken: Broken },
    Remove { path: PathBuf },
}

/// Файл чернетки зламаний: запис чи дописування не вдались (R-11). Ставить
/// виконавець, знімає вдалий перезапис; поки стоїть, дописування не
/// пишуться — запис після пропуску лягав би не на той текст, — а журнал
/// на наступній правці пише чернетку цілком.
pub type Broken = std::sync::Arc<std::sync::atomic::AtomicBool>;

impl Disk {
    /// Виконати тут і зараз.
    pub fn run(self) {
        use std::sync::atomic::Ordering::SeqCst;
        let (result, broken) = match self {
            Disk::Write { path, bytes, broken } => {
                let written = ensure_dir(&path).and_then(|()| mc_paths::atomic::write_private(&path, &bytes));
                // Перезапис — цілий файл: зламане позаду.
                if written.is_ok() {
                    broken.store(false, SeqCst);
                }
                (written, Some(broken))
            }
            Disk::Append { path, broken, .. } if broken.load(SeqCst) => (Err(std::io::Error::other(format!("{} is broken: waiting for a rewrite", path.display()))), None),
            // Файла нема (перезапис не вдався) — записи без стану на початку
            // були б сміттям: не дописуємо.
            Disk::Append { path, bytes, broken } if path.exists() => (mc_paths::append::open(&path).and_then(|mut file| file.write_all(&bytes)), Some(broken)),
            Disk::Append { path, broken, .. } => (Err(std::io::Error::other(format!("{} is gone", path.display()))), Some(broken)),
            Disk::Remove { path } => (
                match std::fs::remove_file(&path) {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    other => other,
                },
                None,
            ),
        };
        if let Err(err) = result {
            log::warn!("draft: {err}");
            if let Some(broken) = broken {
                broken.store(true, SeqCst);
            }
        }
    }
}

fn ensure_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    match path.parent() {
        Some(dir) => std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir),
        None => Ok(()),
    }
}

/// Виконавець дій з файлом.
pub type DiskSink = Rc<dyn Fn(Disk)>;

/// Розширення файла чернетки.
pub const DRAFT_EXT: &str = "draft";

/// Межа записів у кінці файла, після якої чернетка перезаписується, —
/// нижня; верхня — довжина тексту (DJ-1.10).
const REWRITE_FLOOR: usize = 1024 * 1024;
/// Межа розміру історії — менша з «10× текст» і цієї (PRD 2.9).
const HISTORY_CAP: usize = 64 * 1024 * 1024;
/// Підпис і версія формату чернетки.
const MAGIC: &[u8; 8] = b"ZMCDRFT1";

#[derive(Clone, Debug)]
struct Step {
    number: u64,
    /// Мітка Pult; після відновлення з чернетки її нема (DJ-4.2).
    tag: Option<Tag>,
    changes: Vec<Change>,
    /// Довжина тексту до кроку: межа історії рахується від найдовшого
    /// тексту, який історія ще може повернути (DJ-1.9, R-03).
    before: usize,
}

/// Запис журналу: те, що змінює історію. Живі дієслова й відновлення
/// застосовують ті самі записи (`History::apply`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Record {
    Step(u64),
    Change(Change),
    Join(u64),
    Undo,
    Redo,
    Format(Format),
}

const KIND_STATE: u8 = 0;
const KIND_STEP: u8 = 1;
const KIND_CHANGE: u8 = 2;
const KIND_JOIN: u8 = 3;
const KIND_UNDO: u8 = 4;
const KIND_REDO: u8 = 5;
const KIND_FORMAT: u8 = 6;

/// Позиція в історії (bigjob state-owners SO-6.4) — номером кроку, а не
/// індексом: обрізання й злиття її не зсувають.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Saved {
    /// Нуль кроків, історію не обрізано.
    Base,
    /// Після кроку з цим номером.
    Step(u64),
}

#[derive(Clone, Debug, Default)]
struct History {
    steps: Vec<Step>,
    /// Позиція: скільки кроків застосовано.
    applied: usize,
    /// Позиція збереження; `None` — текст файла поза історією.
    saved_at: Option<Saved>,
    next_number: u64,
    /// Сума довжин старих і нових текстів усіх змін.
    size: usize,
    /// Номер останнього обрізаного кроку (`trim`): нуль застосованих кроків
    /// — це вже стан після нього, а не `Base`.
    trimmed: Option<u64>,
}

impl History {
    /// Позиція `applied` кроків.
    fn position_at(&self, applied: usize) -> Saved {
        match applied.checked_sub(1) {
            Some(index) => Saved::Step(self.steps[index].number),
            None => self.trimmed.map_or(Saved::Base, Saved::Step),
        }
    }

    /// Поточна позиція.
    fn position(&self) -> Saved {
        self.position_at(self.applied)
    }

    fn dirty(&self) -> bool {
        self.saved_at != Some(self.position())
    }

    /// Індекс позиції `saved` (скільки кроків застосовано); `None` — її
    /// вже нема.
    fn index_of(&self, saved: Saved) -> Option<usize> {
        if self.position_at(0) == saved {
            return Some(0);
        }
        let Saved::Step(number) = saved else { return None };
        self.steps.iter().position(|step| step.number == number).map(|index| index + 1)
    }

    /// Позиція `saved` досі є серед кроків; ні — `None`.
    fn reachable(&self, saved: Option<Saved>) -> Option<Saved> {
        saved.filter(|saved| self.index_of(*saved).is_some())
    }

    /// Застосовує запис до історії; `text_len` — довжина тексту для межі
    /// розміру (DJ-1.9).
    fn apply(&mut self, record: &Record, text_len: usize) {
        match record {
            Record::Step(number) => {
                // Нова правка після Undo обриває Redo — разом із позицією
                // збереження, якщо вона була на обірваному кроці.
                self.steps.truncate(self.applied);
                self.saved_at = self.reachable(self.saved_at);
                self.steps.push(Step { number: *number, tag: None, changes: Vec::new(), before: text_len });
                self.applied = self.steps.len();
                self.next_number = self.next_number.max(number + 1);
                self.size = self.steps.iter().map(|step| step.changes.iter().map(Change::size).sum::<usize>()).sum();
                self.trim(text_len);
            }
            Record::Change(change) => {
                if let Some(step) = self.steps.last_mut() {
                    self.size += change.size();
                    step.changes.push(change.clone());
                }
            }
            Record::Join(number) => {
                let Some(index) = self.steps.iter().position(|step| step.number == *number) else {
                    return;
                };
                let top = self.steps.last().map(|step| step.number);
                let target = self.steps[index].number;
                let merging = index + 1 < self.steps.len();
                let merged: Vec<Change> = self.steps.drain(index + 1..).flat_map(|step| step.changes).collect();
                self.steps[index].changes.extend(merged);
                // Збережено на останньому злитому — тепер це злитий крок;
                // проміжні стани злитого кроку, і стан до злитих змін теж,
                // більше недосяжні.
                self.saved_at = match self.saved_at {
                    Some(Saved::Step(number)) if Some(number) == top => Some(Saved::Step(target)),
                    Some(Saved::Step(number)) if number == target && merging => None,
                    other => other,
                };
                self.saved_at = self.reachable(self.saved_at);
                self.applied = self.steps.len();
            }
            Record::Undo => self.applied = self.applied.saturating_sub(1),
            Record::Redo => self.applied = (self.applied + 1).min(self.steps.len()),
            Record::Format(_) => {}
        }
    }

    /// Найстаріші кроки — геть, доки історія не вкладеться в межу; верхній
    /// лишається завжди. Межа — від найдовшого тексту, який історія може
    /// повернути: крок, що видалив майже весь текст, не викидається тому,
    /// що текст тепер короткий (R-03).
    fn trim(&mut self, text_len: usize) {
        let cap = |steps: &[Step]| steps.iter().map(|step| step.before).fold(text_len, usize::max).saturating_mul(10).min(HISTORY_CAP);
        while self.size > cap(&self.steps) && self.steps.len() > 1 {
            let step = self.steps.remove(0);
            self.size -= step.changes.iter().map(Change::size).sum::<usize>();
            self.applied -= 1;
            // `Base` після обрізання недосяжна: нуль кроків — уже стан після
            // обрізаного; позиція на обрізаному кроці, крім останнього, —
            // теж (SO-6.4).
            if self.saved_at == Some(Saved::Base) || self.trimmed.is_some_and(|last| self.saved_at == Some(Saved::Step(last))) {
                self.saved_at = None;
            }
            self.trimmed = Some(step.number);
        }
    }
}

/// Мітка знімка тексту для запису (`Journal::mark`): позиція історії і
/// чим вона була, щоб після запису впізнати, чи історія нижче не мінялась.
pub struct SaveMark {
    /// Позиція знімка.
    at: Saved,
    /// Скільки змін у кроці під позицією: злиття заднім числом додає зміни
    /// до того самого номера.
    changes: Option<usize>,
    resets: u64,
}

/// Відновлений документ: журнал, текст і те, що каже про файл початок
/// чернетки.
pub struct Recovered {
    pub journal: Journal,
    pub text: String,
}

pub struct Journal {
    id: Uuid,
    dir: PathBuf,
    /// Місце документа (`DocPlace::display`); порожньо — без імені.
    place: mc_vfs::Stored,
    format: Format,
    /// Відбиток файла на момент читання чи запису; `None` — файла нема.
    stamp: Option<Stamp>,
    history: History,
    /// Файл чернетки є.
    file: bool,
    /// Байтів записів після стану у файлі.
    appended: usize,
    disk: DiskSink,
    /// Виконавець не зміг записати чи дописати (R-11).
    broken: Broken,
    /// Знято мітку запису: наступна правка відкриває новий крок, щоб
    /// набране під час запису не лягло в знятий крок.
    sealed: bool,
    /// Скільки разів історію починали заново (`reloaded`).
    resets: u64,
}

impl Journal {
    /// Журнал документа, прочитаного з файла: історія порожня, текст
    /// збережений.
    pub fn new(id: Uuid, place: mc_vfs::Stored, format: Format, stamp: Option<Stamp>, dir: PathBuf, disk: DiskSink) -> Self {
        let history = History { saved_at: Some(Saved::Base), ..History::default() };
        Self { id, dir, place, format, stamp, history, file: false, appended: 0, disk, broken: Broken::default(), sealed: false, resets: 0 }
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn place(&self) -> &mc_vfs::Stored {
        &self.place
    }

    pub fn format(&self) -> &Format {
        &self.format
    }

    pub fn stamp(&self) -> Option<Stamp> {
        self.stamp
    }

    /// У документі є незбережене.
    pub fn dirty(&self) -> bool {
        self.history.dirty()
    }

    /// Файл чернетки документа `id` у каталозі `dir`.
    pub fn file_of(dir: &Path, id: Uuid) -> PathBuf {
        dir.join(format!("{id}.{DRAFT_EXT}"))
    }

    fn path(&self) -> PathBuf {
        Self::file_of(&self.dir, self.id)
    }

    /// Правка Pult застосована до буфера (DJ-1.5): `changes` — її зміни,
    /// `tag` — мітка кроку, `text` — текст після правки (для перезапису).
    pub fn edited(&mut self, changes: Vec<Change>, tag: Tag, text_len: usize, text: impl FnOnce() -> String) {
        if changes.is_empty() {
            return;
        }
        let h = &self.history;
        // Позиція збереження — над верхнім кроком: правка, дописана в нього,
        // змінила б збережений стан, тож вона завжди відкриває новий крок.
        let all_applied = h.applied == h.steps.len() && h.saved_at != Some(h.position()) && !self.sealed;
        let mut records = Vec::with_capacity(changes.len() + 1);
        let top = h.steps.last().filter(|_| all_applied);
        let new_tag = if top.is_some_and(|step| step.tag == Some(tag)) {
            None
        } else if let Some(index) = all_applied.then(|| h.steps.iter().rposition(|step| step.tag == Some(tag))).flatten()
            && h.steps[index + 1..].iter().all(|step| step.tag.is_some_and(|other| other.0 == tag.0))
        {
            // Злиття заднім числом (IME, доповнення): правка з міткою
            // раннішого кроку тієї самої репліки.
            records.push(Record::Join(h.steps[index].number));
            None
        } else {
            records.push(Record::Step(h.next_number));
            Some(tag)
        };
        // Межа історії рахується на записі `Step` від довжини до змін кроку:
        // так його бачить і `replay`, тож відновлення обрізає там само
        // (codeReview261017 R-02).
        let delta: isize = changes.iter().map(|change| change.new.len() as isize - change.old.len() as isize).sum();
        let before = text_len.saturating_add_signed(-delta);
        records.extend(changes.into_iter().map(Record::Change));
        for record in &records {
            self.history.apply(record, before);
        }
        if let Some(tag) = new_tag
            && let Some(step) = self.history.steps.last_mut()
        {
            step.tag = Some(tag);
        }
        self.sealed = false;
        self.persist(&records, text_len, text);
    }

    /// Undo (DJ-1.6): правки для буфера або `None` — скасовувати нічого.
    /// `text` — текст до Undo; журнал сам застосовує до нього правки, коли
    /// чернетку треба писати цілком.
    pub fn undo(&mut self, text_len: usize, text: impl FnOnce() -> String) -> Option<Replay> {
        let applied = self.history.applied;
        if applied == 0 {
            return None;
        }
        let edits: Vec<Change> = self.history.steps[applied - 1].changes.iter().rev().map(Change::inverse).collect();
        // Перша зміна кроку застосована останньою: її початок і є місцем.
        let cursor = edits.last().map_or(0, |change| change.at);
        self.play(Record::Undo, &edits, text_len, text);
        Some(Replay { edits, cursor })
    }

    /// Redo: зміни кроку в прямому порядку.
    pub fn redo(&mut self, text_len: usize, text: impl FnOnce() -> String) -> Option<Replay> {
        let applied = self.history.applied;
        if applied == self.history.steps.len() {
            return None;
        }
        let edits = self.history.steps[applied].changes.clone();
        let cursor = edits.first().map_or(0, |first| edits[1..].iter().fold(first.at, shift));
        self.play(Record::Redo, &edits, text_len, text);
        Some(Replay { edits, cursor })
    }

    fn play(&mut self, record: Record, edits: &[Change], text_len: usize, text: impl FnOnce() -> String) {
        let delta: isize = edits.iter().map(|change| change.new.len() as isize - change.old.len() as isize).sum();
        let after = text_len.saturating_add_signed(delta);
        self.history.apply(&record, after);
        self.persist(&[record], after, || {
            let mut text = text();
            for change in edits {
                apply_change(&mut text, change);
            }
            text
        });
    }

    /// Знімок тексту для запису: межа кроку й мітка позиції. Набране,
    /// поки файл пишеться, відкриває новий крок і в збережене не входить.
    pub fn mark(&mut self) -> SaveMark {
        self.sealed = true;
        let h = &self.history;
        let changes = h.applied.checked_sub(1).map(|index| h.steps[index].changes.len());
        SaveMark { at: h.position(), changes, resets: self.resets }
    }

    /// Позиція мітки зараз; `None` — історія нижче за неї змінилась
    /// (Undo з новою правкою, злиття, обрізання, перечитування).
    fn position(&self, mark: &SaveMark) -> Option<Saved> {
        let h = &self.history;
        if mark.resets != self.resets {
            return None;
        }
        let index = h.index_of(mark.at)?;
        // Крок обрізано після знімка, і він останній обрізаний: стан той
        // самий, змін не порівняти.
        if index == 0 {
            return Some(mark.at);
        }
        (Some(h.steps[index - 1].changes.len()) == mark.changes).then_some(mark.at)
    }

    /// F2 чи Save As записали файл (DJ-1.2): позиція збереження — мітка
    /// знімка `mark`, місце — `place`. Незбереженого нема — чернетку геть;
    /// є (набране під час запису) — чернетка цілком з новим станом.
    /// `text` — поточний текст.
    pub fn saved(&mut self, place: mc_vfs::Stored, stamp: Option<Stamp>, mark: SaveMark, text: impl FnOnce() -> String) {
        self.place = place;
        self.stamp = stamp;
        self.history.saved_at = self.position(&mark);
        if self.history.dirty() {
            self.rewrite(text());
        } else {
            self.persist(&[], 0, String::new);
        }
    }

    /// Текст перечитано з диска (DJ-1.8): історія починається заново;
    /// `dirty` — після зведення трьома сторонами лишились незбережені
    /// правки.
    pub fn reloaded(&mut self, stamp: Option<Stamp>, dirty: bool, text: impl FnOnce() -> String) {
        self.stamp = stamp;
        self.resets += 1;
        self.history = History { saved_at: (!dirty).then_some(Saved::Base), next_number: self.history.next_number, ..History::default() };
        if dirty {
            self.rewrite(text());
        } else {
            self.persist(&[], 0, String::new);
        }
    }

    /// Файл на диску переписано тим самим текстом (DJ-1.8): історія й
    /// позиція збереження лишаються, міняється лише відбиток — і в чернетці,
    /// бо відновлення бере його звідти. `text` — поточний текст.
    pub fn restamped(&mut self, stamp: Option<Stamp>, text: impl FnOnce() -> String) {
        if stamp == self.stamp {
            return;
        }
        self.stamp = stamp;
        if self.history.dirty() {
            self.rewrite(text());
        }
    }

    /// Змінились сторінка чи переноси.
    pub fn formatted(&mut self, format: Format) {
        if format == self.format {
            return;
        }
        self.format = format.clone();
        if self.file {
            self.append(&[Record::Format(format)]);
        }
    }

    /// Документ закривається (DJ-4.3): `discard` — людина відмовилась від
    /// змін, чернетку геть; інакше вона вже на диску.
    pub fn closed(&mut self, discard: bool) {
        if discard && self.file {
            (self.disk)(Disk::Remove { path: self.path() });
            self.file = false;
        }
    }

    /// Новий журнал під номером `id` з копією історії (Save As спільного
    /// документа, DJ-4.8); файла чернетки в нього ще нема.
    pub fn fork(&self, id: Uuid, dir: PathBuf) -> Journal {
        Journal {
            id,
            dir,
            place: self.place.clone(),
            format: self.format.clone(),
            stamp: self.stamp,
            history: self.history.clone(),
            file: false,
            appended: 0,
            disk: self.disk.clone(),
            broken: Broken::default(),
            sealed: self.sealed,
            resets: self.resets,
        }
    }

    /// Файл чернетки за станом історії: незбереженого нема — файла нема;
    /// з'явилось — файл цілком; є — записи в кінець, а завеликі — перезапис.
    fn persist(&mut self, records: &[Record], text_len: usize, text: impl FnOnce() -> String) {
        if !self.history.dirty() {
            if self.file {
                (self.disk)(Disk::Remove { path: self.path() });
                self.file = false;
            }
            return;
        }
        // Запис чи дописування не вдались (повний диск): файл чернетки вже не
        // той, що в журналі, — наступна дія пише його цілком (DJ-1.10, R-11).
        if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
            self.file = false;
        }
        if !self.file {
            self.rewrite(text());
            return;
        }
        self.append(records);
        if self.appended > REWRITE_FLOOR.max(text_len) {
            self.rewrite(text());
        }
    }

    fn append(&mut self, records: &[Record]) {
        if records.is_empty() {
            return;
        }
        let mut bytes = Vec::new();
        for record in records {
            encode_record(&mut bytes, record);
        }
        self.appended += bytes.len();
        (self.disk)(Disk::Append { path: self.path(), bytes, broken: self.broken.clone() });
    }

    /// Перезапис: файл зі станом документа без записів.
    fn rewrite(&mut self, text: String) {
        let mut bytes = MAGIC.to_vec();
        frame(&mut bytes, KIND_STATE, &self.encode_state(&text));
        (self.disk)(Disk::Write { path: self.path(), bytes, broken: self.broken.clone() });
        self.file = true;
        self.appended = 0;
    }

    fn encode_state(&self, text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        put_str(&mut out, self.place.as_str());
        put_str(&mut out, &self.format.charset);
        out.push(self.format.breaks);
        match self.stamp {
            Some(stamp) => {
                out.push(1);
                out.extend(stamp.size.to_le_bytes());
                out.extend(stamp.mtime.to_le_bytes());
                out.extend(stamp.nsec.to_le_bytes());
            }
            None => out.push(0),
        }
        put_str(&mut out, text);
        let h = &self.history;
        out.extend(h.next_number.to_le_bytes());
        out.extend((h.applied as u64).to_le_bytes());
        // У файлі позиція — індекс, як і раніше (формат чернетки не мінявся).
        out.extend(h.saved_at.and_then(|saved| h.index_of(saved)).map_or(-1i64, |saved| saved as i64).to_le_bytes());
        out.extend((h.steps.len() as u32).to_le_bytes());
        for step in &h.steps {
            out.extend(step.number.to_le_bytes());
            out.extend((step.changes.len() as u32).to_le_bytes());
            for change in &step.changes {
                put_change(&mut out, change);
            }
        }
        out
    }

    /// Відновлення з файла чернетки (DJ-1.11): стан, далі записи по черзі;
    /// запис з неправильною довжиною чи CRC і все після нього відкидаються.
    /// Обірваний хвіст — файл одразу перезаписується, щоб нові записи не
    /// лягли за сміттям.
    pub fn recover(path: &Path, disk: DiskSink) -> Option<Recovered> {
        let id = path.file_stem().and_then(|stem| stem.to_str()).and_then(|stem| Uuid::parse_str(stem).ok())?;
        let dir = path.parent()?.to_path_buf();
        let bytes = std::fs::read(path).ok()?;
        let body = bytes.strip_prefix(MAGIC.as_slice())?;
        let mut reader = Frames { bytes: body };
        let (kind, state) = reader.next()?;
        if kind != KIND_STATE {
            return None;
        }
        let mut journal = Journal::new(id, mc_vfs::Stored::default(), Format::default(), None, dir, disk);
        let mut text = journal.decode_state(state)?;
        let mut clean = true;
        while !reader.bytes.is_empty() {
            let Some(record) = reader.next().and_then(|(kind, data)| decode_record(kind, data)) else {
                clean = false;
                break;
            };
            if !journal.replay(&record, &mut text) {
                clean = false;
                break;
            }
        }
        journal.file = true;
        journal.appended = body.len() - reader.bytes.len();
        if !clean {
            journal.rewrite(text.clone());
        }
        Some(Recovered { journal, text })
    }

    /// Запис із файла — до історії й тексту; `false` — запис не лягає на
    /// текст (зіпсований файл).
    fn replay(&mut self, record: &Record, text: &mut String) -> bool {
        match record {
            Record::Change(change) => {
                if !apply_change(text, change) {
                    return false;
                }
            }
            Record::Undo => {
                let Some(step) = self.history.applied.checked_sub(1).map(|index| &self.history.steps[index]) else {
                    return false;
                };
                for change in step.changes.iter().rev() {
                    if !apply_change(text, &change.inverse()) {
                        return false;
                    }
                }
            }
            Record::Redo => {
                let Some(step) = self.history.steps.get(self.history.applied) else {
                    return false;
                };
                for change in &step.changes {
                    if !apply_change(text, change) {
                        return false;
                    }
                }
            }
            Record::Format(format) => self.format = format.clone(),
            Record::Step(_) | Record::Join(_) => {}
        }
        self.history.apply(record, text.len());
        true
    }

    fn decode_state(&mut self, data: &[u8]) -> Option<String> {
        let mut r = Reader(data);
        self.place = mc_vfs::Stored::read(r.str()?);
        self.format = Format { charset: r.str()?, breaks: r.u8()? };
        self.stamp = match r.u8()? {
            0 => None,
            _ => Some(Stamp { size: r.u64()?, mtime: r.u64()? as i64, nsec: r.u32()? }),
        };
        let text = r.str()?;
        let next_number = r.u64()?;
        let applied = r.u64()? as usize;
        let saved_at = r.u64()? as i64;
        let count = r.u32()?;
        let mut steps = Vec::new();
        let mut size = 0;
        for _ in 0..count {
            let number = r.u64()?;
            let changes = r.u32()?;
            let mut step = Step { number, tag: None, changes: Vec::new(), before: 0 };
            for _ in 0..changes {
                let change = r.change()?;
                size += change.size();
                step.changes.push(change);
            }
            steps.push(step);
        }
        if applied > steps.len() {
            return None;
        }
        // Довжини до кроків чернетка не пише: їх дає текст на позиції
        // `applied` і зміни кроків — назад до початку й уперед до верху.
        let delta = |step: &Step| step.changes.iter().map(|c| c.new.len() as isize - c.old.len() as isize).sum::<isize>();
        let mut len = text.len();
        for step in steps[..applied].iter_mut().rev() {
            len = len.saturating_add_signed(-delta(step));
            step.before = len;
        }
        let mut len = text.len();
        for step in steps[applied..].iter_mut() {
            step.before = len;
            len = len.saturating_add_signed(delta(step));
        }
        let mut history = History { steps, applied, saved_at: None, next_number, size, trimmed: None };
        history.saved_at = usize::try_from(saved_at).ok().filter(|index| *index <= history.steps.len()).map(|index| history.position_at(index));
        self.history = history;
        Some(text)
    }
}

/// Місце `at` після зміни `change` (вона застосована після нього).
fn shift(at: usize, change: &Change) -> usize {
    if change.at + change.old.len() <= at {
        at - change.old.len() + change.new.len()
    } else if change.at <= at {
        change.at
    } else {
        at
    }
}

/// Застосовує зміну до тексту; `false` — вона на нього не лягає.
fn apply_change(text: &mut String, change: &Change) -> bool {
    let end = change.at + change.old.len();
    if end > text.len() || !text.is_char_boundary(change.at) || !text.is_char_boundary(end) || text.get(change.at..end) != Some(change.old.as_str()) {
        return false;
    }
    text.replace_range(change.at..end, &change.new);
    true
}

/// CRC-32 (IEEE, як у zlib).
fn crc32(parts: &[&[u8]]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (n, entry) in table.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *entry = c;
        }
        table
    });
    let mut crc = !0u32;
    for part in parts {
        for byte in *part {
            crc = table[((crc ^ u32::from(*byte)) & 0xff) as usize] ^ (crc >> 8);
        }
    }
    !crc
}

/// Запис у файлі: довжина (u32 LE) виду й даних, вид, дані, CRC-32
/// довжини, виду й даних.
fn frame(out: &mut Vec<u8>, kind: u8, data: &[u8]) {
    let len = (data.len() as u32 + 1).to_le_bytes();
    out.extend(len);
    out.push(kind);
    out.extend(data);
    out.extend(crc32(&[&len[..], &[kind][..], data]).to_le_bytes());
}

struct Frames<'a> {
    bytes: &'a [u8],
}

impl<'a> Frames<'a> {
    /// Наступний цілий запис; `None` — обірваний чи зіпсований.
    fn next(&mut self) -> Option<(u8, &'a [u8])> {
        let len_bytes = self.bytes.get(..4)?;
        let len = u32::from_le_bytes(len_bytes.try_into().ok()?) as usize;
        if len == 0 {
            return None;
        }
        let body = self.bytes.get(4..4 + len)?;
        let crc = u32::from_le_bytes(self.bytes.get(4 + len..8 + len)?.try_into().ok()?);
        if crc32(&[len_bytes, body]) != crc {
            return None;
        }
        self.bytes = &self.bytes[8 + len..];
        Some((body[0], &body[1..]))
    }
}

fn encode_record(out: &mut Vec<u8>, record: &Record) {
    let mut data = Vec::new();
    let kind = match record {
        Record::Step(number) => {
            data.extend(number.to_le_bytes());
            KIND_STEP
        }
        Record::Change(change) => {
            put_change(&mut data, change);
            KIND_CHANGE
        }
        Record::Join(number) => {
            data.extend(number.to_le_bytes());
            KIND_JOIN
        }
        Record::Undo => KIND_UNDO,
        Record::Redo => KIND_REDO,
        Record::Format(format) => {
            put_str(&mut data, &format.charset);
            data.push(format.breaks);
            KIND_FORMAT
        }
    };
    frame(out, kind, &data);
}

fn decode_record(kind: u8, data: &[u8]) -> Option<Record> {
    let mut r = Reader(data);
    let record = match kind {
        KIND_STEP => Record::Step(r.u64()?),
        KIND_CHANGE => Record::Change(r.change()?),
        KIND_JOIN => Record::Join(r.u64()?),
        KIND_UNDO => Record::Undo,
        KIND_REDO => Record::Redo,
        KIND_FORMAT => Record::Format(Format { charset: r.str()?, breaks: r.u8()? }),
        _ => return None,
    };
    r.0.is_empty().then_some(record)
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    out.extend((text.len() as u32).to_le_bytes());
    out.extend(text.as_bytes());
}

fn put_change(out: &mut Vec<u8>, change: &Change) {
    out.extend((change.at as u64).to_le_bytes());
    put_str(out, &change.old);
    put_str(out, &change.new);
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, tail) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = tail;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)
    }

    fn str(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    fn change(&mut self) -> Option<Change> {
        Some(Change { at: self.u64()? as usize, old: self.str()?, new: self.str()? })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    /// Документ для тестів: текст і журнал над ним, як `Doc` над буфером.
    struct Doc {
        text: String,
        journal: Journal,
    }

    fn sink() -> DiskSink {
        Rc::new(Disk::run)
    }

    /// Каталог журналів тесту: зникає разом зі значенням.
    fn temp() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("journal-").tempdir().unwrap()
    }

    impl Doc {
        fn new(dir: &Path, text: &str) -> Self {
            let journal = Journal::new(Uuid::new_v4(), mc_vfs::Stored::read("/tmp/a.txt"), Format::default(), None, dir.to_path_buf(), sink());
            Doc { text: text.into(), journal }
        }

        /// Правка з мітки `tag`: зміни — у координатах послідовного
        /// застосування.
        fn edit(&mut self, tag: Tag, changes: &[(usize, &str, &str)]) {
            let changes: Vec<Change> = changes.iter().map(|(at, old, new)| Change { at: *at, old: (*old).into(), new: (*new).into() }).collect();
            for change in &changes {
                assert!(apply_change(&mut self.text, change), "зміна {change:?} не лягає на {:?}", self.text);
            }
            let text = self.text.clone();
            self.journal.edited(changes, tag, text.len(), || text);
        }

        fn type_at(&mut self, tag: Tag, at: usize, new: &str) {
            self.edit(tag, &[(at, "", new)]);
        }

        fn play(&mut self, replay: Option<Replay>) -> Option<usize> {
            let replay = replay?;
            for change in &replay.edits {
                assert!(apply_change(&mut self.text, change));
            }
            Some(replay.cursor)
        }

        fn undo(&mut self) -> Option<usize> {
            let text = self.text.clone();
            let replay = self.journal.undo(text.len(), || text);
            self.play(replay)
        }

        fn redo(&mut self) -> Option<usize> {
            let text = self.text.clone();
            let replay = self.journal.redo(text.len(), || text);
            self.play(replay)
        }

        /// F2: знімок і одразу кінець запису.
        fn save(&mut self, place: mc_vfs::Stored, stamp: Option<Stamp>) {
            let mark = self.journal.mark();
            let text = self.text.clone();
            self.journal.saved(place, stamp, mark, || text);
        }

        fn file(&self) -> PathBuf {
            self.journal.path()
        }

        fn recover(&self) -> Recovered {
            Journal::recover(&self.file(), sink()).expect("чернетка відновлюється")
        }
    }

    #[test]
    fn undo_redo_step_with_many_changes() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "abc def ghi");
        // Пачка з кількох діапазонів: місце кожної — після попередніх.
        doc.edit((8, 1), &[(0, "abc", "X"), (2, "def", "YYYY"), (7, "ghi", "")]);
        assert_eq!(doc.text, "X YYYY ");
        assert_eq!(doc.undo(), Some(0));
        assert_eq!(doc.text, "abc def ghi");
        assert!(!doc.journal.dirty());
        doc.redo();
        assert_eq!(doc.text, "X YYYY ");
        assert!(doc.journal.dirty());
        assert_eq!(doc.undo(), Some(0));
        assert_eq!(doc.undo(), None);
    }

    #[test]
    fn new_edit_after_undo_drops_redo() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.type_at((8, 2), 1, "b");
        doc.undo();
        assert_eq!(doc.text, "a");
        doc.type_at((8, 3), 1, "c");
        assert_eq!(doc.redo(), None);
        assert_eq!(doc.text, "ac");
        doc.undo();
        doc.undo();
        assert_eq!(doc.text, "");
    }

    #[test]
    fn same_tag_extends_step_other_replica_splits() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.type_at((8, 1), 1, "b");
        // Чуже вікно між правками того самого кроку — окремі кроки.
        doc.type_at((9, 1), 2, "X");
        doc.type_at((8, 1), 3, "c");
        assert_eq!(doc.text, "abXc");
        doc.undo();
        assert_eq!(doc.text, "abX");
        doc.undo();
        assert_eq!(doc.text, "ab");
        doc.undo();
        assert_eq!(doc.text, "");
    }

    #[test]
    fn earlier_tag_joins_own_steps_only() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.type_at((8, 2), 1, "b");
        // Zed злив крок 2 у 1 (IME): правка з міткою 1 зливає кроки.
        doc.type_at((8, 1), 2, "c");
        doc.undo();
        assert_eq!(doc.text, "");

        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.type_at((9, 1), 1, "X");
        // Між ними крок іншої репліки — не зливається.
        doc.type_at((8, 1), 2, "c");
        doc.undo();
        assert_eq!(doc.text, "aX");
    }

    #[test]
    fn saved_position() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.save(mc_vfs::Stored::read("/tmp/a.txt"), None);
        assert!(!doc.journal.dirty());
        assert!(!doc.file().exists());
        doc.undo();
        assert!(doc.journal.dirty());
        assert!(doc.file().exists());
        doc.redo();
        assert!(!doc.journal.dirty());
        assert!(!doc.file().exists());
    }

    /// Правка тієї самої транзакції Zed одразу після F2 — новий крок:
    /// документ знову змінений, а Undo повертає збережене.
    #[test]
    fn edit_after_save_opens_new_step() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.save(mc_vfs::Stored::read("/tmp/a.txt"), None);
        doc.type_at((8, 1), 1, "b");
        assert!(doc.journal.dirty());
        doc.undo();
        assert_eq!(doc.text, "a");
        assert!(!doc.journal.dirty());
        // Злиття заднім числом теж не зачіпає збереженого кроку.
        doc.type_at((8, 2), 1, "c");
        doc.save(mc_vfs::Stored::read("/tmp/a.txt"), None);
        doc.type_at((8, 1), 2, "d");
        assert!(doc.journal.dirty());
        doc.undo();
        assert_eq!(doc.text, "ac");
    }

    #[test]
    fn reload_clears_history() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.journal.reloaded(None, false, || "z".into());
        doc.text = "z".into();
        assert!(!doc.journal.dirty());
        assert_eq!(doc.undo(), None);
        assert!(!doc.file().exists());
        // Зведення трьома сторонами лишило незбережене.
        doc.type_at((8, 2), 1, "b");
        doc.journal.reloaded(None, true, || "zb!".into());
        doc.text = "zb!".into();
        assert!(doc.journal.dirty());
        assert_eq!(doc.undo(), None);
        assert_eq!(doc.recover().text, "zb!");
    }

    #[test]
    fn history_cap_drops_oldest() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.save(mc_vfs::Stored::read("/tmp/a.txt"), None);
        for n in 0..50u32 {
            // Кожна правка замінює весь текст: історія росте швидше за текст.
            let old = doc.text.clone();
            doc.edit((8, n + 1), &[(0, &old, "0123456789")]);
        }
        assert!(doc.journal.history.size <= 10 * doc.text.len().max(1) + 20);
        assert_eq!(doc.journal.history.saved_at, None);
        assert!(doc.journal.dirty());
    }

    /// Крок, що видалив майже весь текст, лишається в історії після
    /// наступної правки: межа — від найдовшого тексту історії (R-03).
    #[test]
    fn trim_keeps_step_that_deleted_text() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let big = "x".repeat(4096);
        let mut doc = Doc::new(&dir, &big);
        doc.save(mc_vfs::Stored::read("/tmp/a.txt"), None);
        doc.edit((8, 1), &[(0, &big, "")]);
        doc.type_at((8, 2), 0, "y");
        // І з чернетки: довжини кроків виводяться з тексту.
        let recovered = doc.recover();
        let mut back = Doc { text: recovered.text, journal: recovered.journal };
        back.type_at((8, 3), 1, "z");
        for d in [&mut doc, &mut back] {
            while d.undo().is_some() {}
            assert_eq!(d.text, big);
        }
    }

    /// SO-6.4: після обрізання Undo до початку історії лишає документ
    /// зміненим — `Base` недосяжна; збережене на кроці, що лишився в
    /// історії, досяжне й після обрізання старших.
    #[test]
    fn trim_makes_base_unreachable() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.save(mc_vfs::Stored::read("/tmp/a.txt"), None);
        for n in 0..50u32 {
            let old = doc.text.clone();
            doc.edit((8, n + 1), &[(0, &old, "0123456789")]);
        }
        assert!(doc.journal.history.trimmed.is_some());
        while doc.undo().is_some() {}
        assert!(doc.journal.dirty(), "початок обрізаної історії — не збережений текст");
        while doc.journal.redo(doc.text.len(), String::new).is_some() {}
        let old = doc.text.clone();
        doc.edit((8, 100), &[(0, &old, "abc")]);
        doc.save(mc_vfs::Stored::read("/tmp/a.txt"), None);
        assert!(!doc.journal.dirty());
        let old = doc.text.clone();
        doc.edit((8, 101), &[(0, &old, "0123456789")]);
        assert!(doc.journal.dirty());
        doc.undo();
        assert!(!doc.journal.dirty(), "крок, на якому збережено, досяжний");
    }

    #[test]
    fn recover_replays_records() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "hello");
        doc.save(mc_vfs::Stored::read("/tmp/a.txt"), Some(Stamp { size: 5, mtime: 7, nsec: 9 }));
        doc.type_at((8, 1), 5, " world");
        doc.type_at((8, 2), 0, ">");
        // Zed злив крок 2 у 1: запис Join.
        doc.type_at((8, 1), 1, "!");
        doc.type_at((8, 3), 0, "?");
        doc.undo();
        doc.journal.formatted(Format { charset: "CP1251".into(), breaks: 2 });
        assert_eq!(doc.text, ">!hello world");
        let recovered = doc.recover();
        assert_eq!(recovered.text, doc.text);
        let mut back = Doc { text: recovered.text, journal: recovered.journal };
        assert_eq!(back.journal.format(), &Format { charset: "CP1251".into(), breaks: 2 });
        assert_eq!(back.journal.stamp(), Some(Stamp { size: 5, mtime: 7, nsec: 9 }));
        assert_eq!(back.journal.place().as_str(), "/tmp/a.txt");
        back.redo();
        assert_eq!(back.text, "?>!hello world");
        back.undo();
        // Злиття (Join) пережило відновлення: один крок.
        back.undo();
        assert_eq!(back.text, "hello");
        assert!(!back.journal.dirty());
    }

    /// Дописування не вдалось (файл чернетки зник, як на повному диску):
    /// наступна правка пише чернетку цілком, і з неї встає весь текст (R-11).
    #[test]
    fn failed_append_rewrites_draft() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "hello");
        doc.type_at((8, 1), 5, " world");
        let path = doc.journal.path();
        std::fs::remove_file(&path).unwrap();
        doc.type_at((8, 2), 0, ">");
        assert!(!path.exists());
        doc.type_at((8, 3), 0, "!");
        assert_eq!(doc.recover().text, "!>hello world");
    }

    #[test]
    fn torn_tail_is_dropped() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.type_at((8, 2), 1, "b");
        let path = doc.file();
        let len = std::fs::metadata(&path).unwrap().len();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(len - 3).unwrap();
        drop(file);
        let recovered = Journal::recover(&path, sink()).unwrap();
        assert_eq!(recovered.text, "a");
        // Хвіст переписано: нові записи читаються.
        let mut back = Doc { text: recovered.text, journal: recovered.journal };
        back.type_at((8, 3), 1, "c");
        assert_eq!(Journal::recover(&path, sink()).unwrap().text, "ac");
    }

    #[test]
    fn bad_crc_drops_record_and_rest() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        let path = doc.file();
        let before = std::fs::metadata(&path).unwrap().len() as usize;
        doc.type_at((8, 2), 1, "b");
        doc.type_at((8, 3), 2, "c");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[before + 5] ^= 0xff;
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(Journal::recover(&path, sink()).unwrap().text, "a");
    }

    #[test]
    fn rewrite_restarts_records() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        let chunk = "x".repeat(300 * 1024);
        for n in 0..5u32 {
            let at = doc.text.len();
            doc.type_at((8, n + 1), at, &chunk);
        }
        let len = std::fs::metadata(doc.file()).unwrap().len() as usize;
        assert!(len < 2 * doc.text.len() + REWRITE_FLOOR, "файл не росте без меж");
        let recovered = doc.recover();
        assert_eq!(recovered.text, doc.text);
        let mut back = Doc { text: recovered.text, journal: recovered.journal };
        for _ in 0..5 {
            back.undo();
        }
        assert_eq!(back.text, "");
    }

    #[test]
    fn saved_place_goes_to_next_draft() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.save(mc_vfs::Stored::read("/tmp/b.txt"), None);
        doc.type_at((8, 2), 1, "b");
        assert_eq!(doc.recover().journal.place().as_str(), "/tmp/b.txt");
    }

    #[test]
    fn fork_copies_history() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.type_at((8, 2), 1, "b");
        let mut other = Doc { text: doc.text.clone(), journal: doc.journal.fork(Uuid::new_v4(), dir.clone()) };
        other.save(mc_vfs::Stored::read("/tmp/c.txt"), None);
        other.undo();
        assert_eq!(other.text, "a");
        assert!(other.file().exists());
        assert_ne!(other.file(), doc.file());
        doc.undo();
        doc.undo();
        assert_eq!(doc.text, "");
    }

    #[test]
    fn discard_removes_draft() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "");
        doc.type_at((8, 1), 0, "a");
        doc.journal.closed(false);
        assert!(doc.file().exists());
        doc.journal.closed(true);
        assert!(!doc.file().exists());
    }

    #[test]
    fn redo_cursor_follows_later_changes() {
        let tmp = temp();
        let dir = tmp.path().to_path_buf();
        let mut doc = Doc::new(&dir, "....");
        doc.edit((8, 1), &[(2, "", "ab"), (0, "", "XYZ")]);
        assert_eq!(doc.text, "XYZ..ab..");
        doc.undo();
        assert_eq!(doc.text, "....");
        assert_eq!(doc.redo(), Some(5));
    }
}
