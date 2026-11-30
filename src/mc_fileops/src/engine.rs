//! Копіювання і переміщення одним рушієм над провайдером `mc_vfs` (SPEC
//! §39.3–§39.5 і §12.2–§12.7): локальна ФС, архів,
//! SFTP і `ops://` — лише різні провайдери, правила MC (`file.c`,
//! `filegui.c`) — в одному місці.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;


use futures::channel::{mpsc::UnboundedSender, oneshot};
use mc_vfs::{Attributes, FileType, Meta, ModeMasks, Space, Times, Transfer, TransferOptions, VfsError, VfsPath, WriteMode};

use crate::{Cancel, FileInfo, Masks, Mode, OnError, Options, Overwrite, Paced, Progress, Request};

/// Шлях для показу в діалогах і прогресі.
pub(crate) fn shown(path: &VfsPath) -> PathBuf {
    path.as_local().map_or_else(|| PathBuf::from(path.display()), Path::to_path_buf)
}

/// Текст питання про помилку, як його складає `files_error` (`file.c:1117`):
/// дія, шлях і помилка окремими рядками.
pub(crate) fn error_text(format: &str, path: &VfsPath, err: &VfsError) -> String {
    format!("{format}\n{}\n{err}", path.display())
}

/// Ключ запису для жорстких посилань (VO-3.4): `(dev, inode)` у провайдера,
/// що їх знає, інакше — канонічний шлях; разом із простором (OP-7.1).
/// Жорсткі посилання — в одній файловій системі, тож простору досить; «той
/// самий файл» між просторами вирішує `same_file` за машиною.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Ident {
    Inode(Space, u64, u64),
    Path(Space, String),
}

async fn identity(path: &VfsPath, meta: &Meta) -> Ident {
    let host = path.space();
    if mc_vfs::caps(path).inodes && meta.inode != 0 {
        return Ident::Inode(host, meta.dev, meta.inode);
    }
    // SFTP не дає inode, а жорсткий лінк на джерело `realpath` не видає:
    // тотожність — через `stat` на сервері, де він є (SPEC §45.3).
    if let Some((dev, inode)) = mc_vfs::server_identity(path).await {
        return Ident::Inode(host, dev, inode);
    }
    let canonical = mc_vfs::canonicalize(path).await.map_or_else(|_| path.display(), |path| path.display());
    Ident::Path(host, canonical)
}

/// `(dev, inode)` запису, де їх можна знати: у провайдера з inode, на
/// сервері — `stat` там (SPEC §45.3).
async fn inode_of(path: &VfsPath, meta: &Meta) -> Option<(u64, u64)> {
    if mc_vfs::caps(path).inodes && meta.inode != 0 {
        return Some((meta.dev, meta.inode));
    }
    mc_vfs::server_identity(path).await
}

/// Канонічний шлях на машині: з шляху варіанта, а не з `display()`.
async fn canonical_on_machine(path: &VfsPath) -> String {
    let canonical = mc_vfs::canonicalize(path).await.unwrap_or_else(|_| path.clone());
    mc_vfs::path_on_machine(&canonical).map_or_else(|| canonical.display(), |path| path.to_string_lossy().into_owned())
}

/// Ціль — той самий файл, що й джерело (EN-7.2): та сама машина і рівні
/// `(dev, inode)`, якщо обидва їх мають, а інакше рівні канонічні шляхи на
/// машині — `sftp://h/a` і `ops://h/a` той самий файл. Дивимось за симлінком
/// цілі, бо ціль-посилання на джерело обрізала б саме джерело (261006 #2):
/// пункт-файл читає ціль за ним (`decide`).
/// `target_meta` — метадані цілі, які рушій уже прочитав у `decide`
/// (PT-6.18): ціль читається один раз.
async fn same_file(source: &VfsPath, source_meta: &Meta, target: &VfsPath, target_meta: &Meta) -> bool {
    if mc_vfs::machine(source).await != mc_vfs::machine(target).await {
        return false;
    }
    match (inode_of(source, source_meta).await, inode_of(target, target_meta).await) {
        (Some(a), Some(b)) => a == b,
        _ => canonical_on_machine(source).await == canonical_on_machine(target).await,
    }
}

/// `inner` усередині каталогу `outer` чи він сам: та сама машина й шлях на
/// ній з тим самим початком (EN-7.3).
fn inside(inner: &VfsPath, outer: &VfsPath) -> bool {
    mc_vfs::inside(inner, outer)
}

/// Метадані джерела такими, під якими запис виходить зі свого місця
/// (`mc_vfs::export_meta`): розділ документа — файл.
async fn source_meta(path: &VfsPath, follow: bool) -> Result<Meta, VfsError> {
    mc_vfs::metadata(path, follow).await.map(|meta| mc_vfs::export_meta(path, meta))
}

/// Рішення про наявну ціль, прийняте до плану (переміщення, що не
/// перейменувалося).
#[derive(Clone, Copy, PartialEq)]
struct Decided {
    how: WriteMode,
    /// Ціль лише для читання, яку людина погодилась замінити: між ФС вона
    /// видаляється перед записом, як у `mv` (SPEC §45.3).
    over_read_only: bool,
}

impl Decided {
    fn new(how: WriteMode) -> Self {
        Self { how, over_read_only: false }
    }
}

/// Відповідь `may_replace`.
enum Replace {
    No,
    Yes,
    /// Так, і ціль лише для читання (`Decided::over_read_only`).
    OverReadOnly,
}

/// Чим закінчилося перейменування верхнього запису при переміщенні.
enum MoveStep {
    /// Перейменовано або пропущено: більше нічого робити не треба.
    Done,
    /// Перенести копіюванням; перезапис уже вирішено, якщо `Some`.
    Copy(Option<Decided>),
    Abort,
}

/// Чим закінчився один запис плану.
#[derive(PartialEq)]
enum Outcome {
    /// Перенесено: при переміщенні джерело можна видаляти.
    Done,
    /// Перенесено цілком, разом із вмістом, і джерела вже нема
    /// (перейменування каталогу, `mv` на сервері): видаляти нічого, у
    /// піддерево не заходити.
    Moved,
    /// Не перенесено (відмова, пропуск, помилка): джерело лишається.
    Skipped,
    Abort,
}

enum DirOutcome {
    /// Створено або вже був (злиття).
    Created,
    /// Переміщено перейменуванням разом із вмістом.
    Renamed,
    Failed,
    Abort,
}

enum ItemKind {
    Dir,
    File,
    Symlink,
    /// FIFO, пристрій чи сокет: не читається як файл (FIFO заблокував би
    /// операцію назавжди, `/dev/zero` — заповнив би диск).
    Special,
    /// Каталог за посиланням, що веде в одного з предків (з «Follow links»).
    Cyclic,
    /// Каталог цілком командою на сервері (`cp -R` чи `mv`, VO-4.7) —
    /// маршрут, який план вибирає, коли провайдер уміє дерево на місці
    /// (`mc_vfs::tree_on_server`); `Item::entries` і `Item::bytes` — з
    /// `tree_size`.
    ServerCopy,
}

struct Item {
    source: VfsPath,
    target: VfsPath,
    kind: ItemKind,
    meta: Meta,
    /// Перезапис, уже вирішений до плану (переміщення, що не перейменувалося).
    decided: Option<Decided>,
    /// Скільки записів операції покриває пункт плану: дерево на сервері —
    /// усі свої.
    entries: usize,
    /// Скільки байтів він переносить: для загальної шкали.
    bytes: u64,
}

struct State {
    options: Options,
    cancel: Cancel,
    /// Хід у вікно — з темпом (OP-8.1).
    progress: Paced,
    requests: UnboundedSender<Request>,
    /// Вибране правило «для всіх наступних конфліктів».
    overwrite_all: Option<Overwrite>,
    ignore_all: bool,
    errors: usize,
    done: usize,
    /// Скільки байтів уже перенесено за всю операцію: для загальної шкали.
    bytes_done: u64,
    /// I-12.20, п.3: таблиця жорстких лінків живе рівно одну операцію.
    hardlinks: HashMap<Ident, VfsPath>,
    mode: Mode,
    /// Правило «для всіх» у питанні про ціль лише для читання.
    read_only_all: Option<bool>,
    /// Каталоги цілі, які створила ця операція (PT-6.18): їхні діти — нові
    /// цілі, і перевіряти їх нема чого, як `new_dst` coreutils
    /// (`coreutils/src/copy.c:1724`; каталог передає ознаку дітям,
    /// `copy.c:420`).
    fresh: std::collections::HashSet<VfsPath>,
}

/// Копіює або переміщує `sources` у каталог `target_dir`.
///
/// Переміщення — як `move_file_file` і `do_move_dir_dir` MC (`file.c:1213`,
/// `:1614`): кожен верхній запис спершу перейменовується; наявна ціль —
/// питання про перезапис (файл) або злиття (каталог); копіювання — лише коли
/// перейменувати не вийшло. Після копіювання видаляється лише те, що справді
/// перенесено (`erase_list`).
#[allow(clippy::too_many_arguments)]
pub async fn copy(
    sources: Vec<VfsPath>,
    target_dir: VfsPath,
    mode: Mode,
    masks: Masks,
    options: Options,
    cancel: Cancel,
    progress: UnboundedSender<Progress>,
    requests: UnboundedSender<Request>,
) {
    let mut state = State {
        options,
        cancel,
        progress: Paced::new(progress),
        requests,
        overwrite_all: None,
        bytes_done: 0,
        ignore_all: false,
        errors: 0,
        done: 0,
        hardlinks: HashMap::new(),
        mode,
        read_only_all: None,
        fresh: std::collections::HashSet::new(),
    };
    // «Follow links» — лише для копіювання (`file.c:2080`, VO-4.4).
    if mode == Mode::Move {
        state.options.follow_links = false;
    }
    // Ключі машин — на початку: «каталог у самого себе» (`inside`)
    // питає їх без мережі (EN-7.1).
    for path in sources.iter().chain([&target_dir]) {
        mc_vfs::machine(path).await;
    }
    // Місце, куди копій не кладуть (документ Markdown, MD-6.4), — відмова
    // до всього.
    if let Err(err) = mc_vfs::prepare_target(&target_dir).await {
        let text = error_text("Cannot create target file", &target_dir, &err);
        state.ask(text, &target_dir, &err).await;
        state.finish(false);
        return;
    }
    // Переміщення — копія й видалення: джерело, якого провайдер не дасть
    // забрати (розділ документа, зміненого після входу, MD-6.3, MD-9.2), не
    // чіпається зовсім, і копії теж нема.
    let mut sources = sources;
    // Знімки документів, з яких забирають розділи: їх звіряє кінець
    // переміщення (TS-7.2).
    let mut tickets = mc_vfs::Joint::default();
    if mode == Mode::Move {
        let mut kept = Vec::with_capacity(sources.len());
        for source in sources {
            match mc_vfs::prepare_move(&source).await {
                Ok(ticket) => {
                    tickets.join(ticket);
                    kept.push(source);
                }
                Err(err) => {
                    let text = error_text("Cannot move file", &source, &err);
                    if state.ask(text, &source, &err).await == OnError::Abort {
                        state.finish(true);
                        return;
                    }
                }
            }
        }
        sources = kept;
    }

    let tops = state.top_level(&sources, &target_dir, &masks).await;
    let mut to_copy: Vec<(VfsPath, VfsPath, Option<Decided>)> = Vec::new();
    let mut aborted = false;
    for (source, target) in tops {
        if state.cancel.is_cancelled() {
            aborted = true;
            break;
        }
        match state.check_into_itself(&source, &target, mode).await {
            Some(true) => continue,
            Some(false) => {}
            None => {
                aborted = true;
                break;
            }
        }
        if mode == Mode::Copy {
            to_copy.push((source, target, None));
            continue;
        }
        match state.move_top(&source, &target).await {
            MoveStep::Done => {}
            MoveStep::Copy(write) => to_copy.push((source, target, write)),
            MoveStep::Abort => {
                aborted = true;
                break;
            }
        }
    }

    let plan = if aborted { None } else { state.build_plan(to_copy).await };
    let plan = match plan {
        Some(plan) => plan,
        None => {
            aborted = true;
            Vec::new()
        }
    };
    let entries: usize = plan.iter().map(|item| item.entries).sum();
    state.progress.send(Progress::Total(state.done + entries));
    let bytes: u64 = plan.iter().map(|item| item.bytes).sum();
    state.progress.send(Progress::TotalBytes(bytes));

    let mut created_dirs: Vec<(VfsPath, Meta)> = Vec::new();
    // Каталоги, в чиє піддерево вже не треба заходити: перейменовані цілком
    // або ті, що не вдалося створити (MC тоді теж не копіює вміст).
    let mut skip_under: Vec<VfsPath> = Vec::new();
    // Перенесене — для видалення після переміщення (`erase_list`).
    let mut moved: Vec<(VfsPath, bool)> = Vec::new();

    for item in &plan {
        if state.cancel.is_cancelled() {
            aborted = true;
            break;
        }
        if skip_under.iter().any(|dir| item.source != *dir && inside(&item.source, dir)) {
            continue;
        }
        // Skip стосується файла, що передається; натиснутий поза передачею
        // (підрахунок, `cp -R` на сервері) мовчки пропустив би наступний.
        state.cancel.next_item();
        let outcome = match item.kind {
            ItemKind::Dir => match state.make_dir(item, mode, &mut created_dirs).await {
                DirOutcome::Created => Outcome::Done,
                DirOutcome::Renamed => Outcome::Moved,
                DirOutcome::Failed => {
                    skip_under.push(item.source.clone());
                    Outcome::Skipped
                }
                DirOutcome::Abort => Outcome::Abort,
            },
            ItemKind::Symlink => state.copy_symlink(item).await,
            ItemKind::Special => state.copy_special(item).await,
            ItemKind::Cyclic => {
                // `copy_dir_dir`: «Cannot copy cyclic symbolic link».
                state.notice(&item.source, format!("Cannot copy cyclic symbolic link\n\"{}\"", item.source.display()));
                Outcome::Skipped
            }
            ItemKind::ServerCopy => state.server_copy(item, mode).await,
            ItemKind::File => state.copy_file(item).await,
        };
        match outcome {
            Outcome::Abort => {
                aborted = true;
                break;
            }
            Outcome::Done => moved.push((item.source.clone(), matches!(item.kind, ItemKind::Dir))),
            Outcome::Moved => skip_under.push(item.source.clone()),
            Outcome::Skipped => {}
        }
        state.advance(&item.target, item.entries);
    }

    // Права створених каталогів — у зворотному порядку, від глибших до
    // верхніх; з «Preserve» — власник і часи, як `copy_dir_dir`
    // (`file.c:3325`). Час — останнім: копіювання вмісту його міняло.
    // Без «Preserve» — `0777 & ~umask`, як MC (`file.c:3328`): каталог
    // копії з носія лише для читання має бути звичайним каталогом людини.
    // Один виклик на каталог (PT-6.18): порядок кроків тримає сам
    // `set_attributes`.
    for (path, meta) in created_dirs.iter().rev() {
        let attributes = if state.options.preserve {
            preserved(path, meta)
        } else {
            Attributes { mode: Some(ModeMasks::exact(0o777 & !umask())), ..Attributes::default() }
        };
        let _ = mc_vfs::set_attributes(path, attributes).await;
    }

    // I-12.6: джерело видаляється лише після успішного копіювання, і лише
    // те, що перенесено. Діти йдуть перед батьками; каталог видаляється,
    // тільки якщо спорожнів (`erase_dir_iff_empty`).
    if mode == Mode::Move && !aborted && !state.cancel.is_cancelled() {
        // Записи, які провайдер видаляє лише разом (розділи документа —
        // одним записом документа, MD-7.3), — одним викликом.
        let (joint, moved) = mc_vfs::split_joint(moved, |(source, _)| source);
        if !joint.is_empty() {
            let joint: Vec<VfsPath> = joint.into_iter().map(|(source, _)| source).collect();
            if let Err(err) = mc_vfs::remove_joint(&joint, &tickets).await {
                let text = error_text("Cannot remove file", &joint[0], &err);
                state.ask(text, &joint[0], &err).await;
            }
        }
        for (source, is_dir) in moved.iter().rev() {
            if *is_dir {
                // Непорожній: у ньому лишилося те, що не перенесено.
                if mc_vfs::read_dir(source).await.is_ok_and(|entries| !entries.is_empty()) {
                    continue;
                }
                if let Err(err) = mc_vfs::remove_dir(source).await {
                    let text = error_text("Cannot remove directory", source, &err);
                    if state.ask(text, source, &err).await == OnError::Abort {
                        break;
                    }
                }
            } else if let Err(err) = mc_vfs::remove_file(source).await {
                let text = error_text("Cannot remove file", source, &err);
                if state.ask(text, source, &err).await == OnError::Abort {
                    break;
                }
            }
        }
    }

    state.finish(aborted);
}

impl State {
    /// Кінець операції: помилки й «перервано» — Abort у питанні (його
    /// рушій бачить сам) чи Kill ззовні.
    fn finish(&mut self, aborted: bool) {
        self.progress.send(Progress::Finished { errors: self.errors, aborted: aborted || self.cancel.is_cancelled() });
    }

    /// Пройдено `entries` записів операції; `path` — останній.
    fn advance(&mut self, path: &VfsPath, entries: usize) {
        self.done += entries;
        self.progress.send(Progress::Item { path: shown(path), done: self.done });
    }

    /// Помилка без питання: лічиться й іде в журнал вікна.
    fn fail(&mut self, path: &VfsPath, error: String) {
        self.errors += 1;
        self.progress.send(Progress::Failed { path: shown(path), error });
    }

    /// Повідомлення MC (`message (D_ERROR, …)`): помилка без вибору.
    fn notice(&mut self, path: &VfsPath, text: String) {
        self.fail(path, text);
    }

    /// Помилка з питанням, як `file_error` MC: після «Ignore all» уже не
    /// питає. Повертає рішення; `Retry` — повторити крок. Помилкою операції
    /// лічиться лише та, після якої крок не повторюють: вдалий повтор
    /// (людина звільнила місце, дала права) не робить операцію невдалою, а
    /// невдалий спитає знову.
    async fn ask(&mut self, text: String, path: &VfsPath, err: &VfsError) -> OnError {
        if self.ignore_all {
            self.fail(path, err.to_string());
            return OnError::Skip;
        }
        let answer = crate::ask_error(&self.requests, &self.cancel, text).await;
        if answer == OnError::IgnoreAll {
            self.ignore_all = true;
        }
        if answer != OnError::Retry {
            self.fail(path, err.to_string());
        }
        answer
    }

    /// Пари «джерело — ціль» верхнього рівня. Маски діють лише тут: вміст
    /// каталогів копіюється як є, як у MC. «Dive into subdir if exists»
    /// (`copy_dir_dir`, `toplevel && dive_into_subdirs`): каталог, для якого
    /// в цілі вже є каталог, іде на рівень глибше; без нього — злиття.
    async fn top_level(&self, sources: &[VfsPath], target_dir: &VfsPath, masks: &Masks) -> Vec<(VfsPath, VfsPath)> {
        let mut tops = Vec::new();
        for source in sources {
            let lmeta = mc_vfs::metadata(source, false).await.ok();
            // Ім'я в цілі дає провайдер: розділ виходить із документа файлом
            // без номера (MD-6.1, MD-6.2).
            let Some(original) = mc_vfs::export_name(source, lmeta.as_ref().is_some_and(Meta::is_dir)) else { continue };
            let name = original.to_string_lossy().into_owned();
            let Some(renamed) = crate::rename_with(&masks.source, &masks.target, &name, self.options.shell_patterns) else {
                continue;
            };
            // Ім'я, яке маска лишила як було, береться байтами оригіналу:
            // ім'я не в UTF-8 через `to_string_lossy` стало б іншим файлом.
            let mut target = if renamed == name { target_dir.join(&original) } else { target_dir.join(&renamed) };
            let is_dir = match lmeta.map(|meta| mc_vfs::export_meta(source, meta)) {
                Some(meta) if meta.is_dir() => true,
                Some(meta) if meta.is_symlink() && self.options.follow_links => source_meta(source, true).await.is_ok_and(|meta| meta.is_dir()),
                _ => false,
            };
            if self.options.dive_into_existing && is_dir && mc_vfs::metadata(&target, true).await.is_ok_and(|meta| meta.is_dir()) {
                target = target.join(&original);
            }
            tops.push((source.clone(), target));
        }
        tops
    }

    /// Каталог у себе чи у свій підкаталог (VO-4.2): відмова з питанням.
    /// `Some(true)` — пропустити запис, `Some(false)` — можна, `None` —
    /// скасовано.
    async fn check_into_itself(&mut self, source: &VfsPath, target: &VfsPath, mode: Mode) -> Option<bool> {
        let follow = self.options.follow_links;
        let Ok(meta) = source_meta(source, follow).await else {
            return Some(false);
        };
        if !meta.is_dir() {
            return Some(false);
        }
        let canonical = |path: VfsPath| async move { mc_vfs::canonicalize(&path).await.unwrap_or(path) };
        let source_real = canonical(source.clone()).await;
        let Some(parent) = target.parent() else {
            return Some(false);
        };
        let Some(name) = target.file_name() else {
            return Some(false);
        };
        let target_real = canonical(parent).await.join(name);
        if !inside(&target_real, &source_real) {
            return Some(false);
        }
        let format = if mode == Mode::Move { "Cannot move directory into itself" } else { "Cannot copy directory into itself" };
        let err = VfsError::Io("Invalid argument (22)".into());
        match self.ask(format!("{format}\n{}", source.display()), source, &err).await {
            OnError::Abort => None,
            _ => Some(true),
        }
    }

    /// Верхній запис переміщення: `move_file_file` / `do_move_dir_dir`.
    async fn move_top(&mut self, source: &VfsPath, target: &VfsPath) -> MoveStep {
        let meta = loop {
            match source_meta(source, false).await {
                Ok(meta) => break meta,
                Err(err) => {
                    let text = error_text("Cannot stat file", source, &err);
                    match self.ask(text, source, &err).await {
                        OnError::Retry => continue,
                        OnError::Abort => return MoveStep::Abort,
                        _ => return MoveStep::Done,
                    }
                }
            }
        };
        let is_dir = meta.is_dir();
        let mut decided = None;
        if !is_dir {
            // Конфлікт питається до перейменування (260927 #3) — тим самим
            // рішенням, що й при копіюванні (SPEC §41.4).
            match self.decide(source, &meta, target, None, true).await {
                Decision::Write(WriteMode::Replace, _) => decided = Some(Decided::new(WriteMode::Replace)),
                Decision::Write(how, _) => return MoveStep::Copy(Some(Decided::new(how))),
                Decision::Abort => return MoveStep::Abort,
                // Відмова: і ціль, і джерело лишаються як є.
                Decision::Skip => return MoveStep::Done,
            }
        }
        match self.target_meta(target, false).await {
            Err(()) => return MoveStep::Done,
            Ok(Some(target_meta)) if !is_dir && decided.is_some_and(|decided| decided.how == WriteMode::Replace) => match self.may_replace(target, &target_meta).await {
                None => return MoveStep::Abort,
                Some(Replace::No) => return MoveStep::Done,
                Some(Replace::Yes) => {}
                Some(Replace::OverReadOnly) => decided = Some(Decided { how: WriteMode::Replace, over_read_only: true }),
            },
            Ok(Some(target_meta)) if is_dir => {
                // I-12.20, п.2: переміщення в себе самого — за симлінком цілі.
                let followed = mc_vfs::metadata(target, true).await.ok();
                if let Some(followed) = &followed
                    && same_file(source, &meta, target, followed).await
                {
                    self.notice(target, format!("\"{}\"\nand\n\"{}\"\nare the same file", source.display(), target.display()));
                    return MoveStep::Done;
                }
                {
                    // Каталог у наявний каталог — злиття (`move_over`).
                    if !self.options.dive_into_existing && followed.is_some_and(|meta| meta.is_dir()) {
                        return MoveStep::Copy(None);
                    }
                    let format = if target_meta.is_dir() { "Cannot overwrite directory" } else { "Cannot overwrite file" };
                    let text = format!("{format}\n{}", target.display());
                    return match self.ask(text, target, &VfsError::AlreadyExists).await {
                        OnError::Abort => MoveStep::Abort,
                        _ => MoveStep::Done,
                    };
                }
            }
            Ok(_) => {}
        }
        // Симлінк зі «Stable symlinks» переписується, а не перейменовується
        // (`move_file_file`, `file.c:1276`; 261006 #31).
        if meta.is_symlink() && self.options.stable_symlinks {
            return MoveStep::Copy(decided);
        }
        // SFTP `rename` (OpenSSH: спершу `link()`) на наявну ціль падає
        // `EEXIST`; людина погодилась на заміну — ціль видаляється на самому
        // сервері, і `rename` повторюється, а не копіювання через Pult.
        let mut target_removed = false;
        loop {
            match mc_vfs::rename(source, target).await {
                Ok(()) => {
                    self.advance(target, 1);
                    return MoveStep::Done;
                }
                Err(_)
                    if !target_removed
                        && !is_dir
                        && decided.is_some_and(|decided| decided.how == WriteMode::Replace)
                        && matches!((source, target), (VfsPath::Sftp { server: a, .. }, VfsPath::Sftp { server: b, .. }) if a == b)
                        && mc_vfs::remove_file(target).await.is_ok() =>
                {
                    target_removed = true;
                }
                // Каталог копіюється лише через межу ФС чи провайдера.
                // Інша помилка — наприклад, переміщення каталогу в його ж
                // підкаталог (`EINVAL`) — не привід копіювати й видаляти.
                Err(err) if is_dir && !matches!(err, VfsError::CrossDevice | VfsError::Unsupported | VfsError::Protocol(_)) => {
                    let text = format!("Cannot move directory\n{}\nto\n{}\n{err}", source.display(), target.display());
                    match self.ask(text, source, &err).await {
                        OnError::Retry => continue,
                        OnError::Abort => return MoveStep::Abort,
                        _ => return MoveStep::Done,
                    }
                }
                // Файл, що не перейменувався, копіюється (MC так робить за
                // будь-якої помилки: NFS замість `EXDEV` дає `EIO`).
                Err(_) => return MoveStep::Copy(decided),
            }
        }
    }

    /// Метадані цілі: `lstat`, а з `follow` — за симлінком (`stat`, як
    /// `mc_stat` у `copy_file_file`, `file.c:2320`). `Ok(None)` — її нема;
    /// помилка, що не `NotFound`, — питання, а не тихий перезапис (261006
    /// #83); `Err(())` — пропустити чи скасовано.
    async fn target_meta(&mut self, target: &VfsPath, follow: bool) -> Result<Option<Meta>, ()> {
        loop {
            match mc_vfs::metadata(target, follow).await {
                Ok(meta) => return Ok(Some(meta)),
                Err(VfsError::NotFound) => return Ok(None),
                Err(err) => {
                    let text = error_text("Cannot stat target file", target, &err);
                    // Abort `ask` перериває сам: `cancel` тоді скасований.
                    match self.ask(text, target, &err).await {
                        OnError::Retry => continue,
                        _ => return Err(()),
                    }
                }
            }
        }
    }

    /// Обхід у ширину, без рекурсії (I-12.19, VO-4.3): батьки перед дітьми,
    /// щоб каталог створювався раніше за свій вміст. `None` — скасовано.
    async fn build_plan(&mut self, tops: Vec<(VfsPath, VfsPath, Option<Decided>)>) -> Option<Vec<Item>> {
        let follow = self.options.follow_links;
        let mut plan = Vec::new();
        // Кожен запис черги несе тотожності предків-каталогів (`parent_dirs`
        // MC): так «Follow links» бачить петлю, а не копіює її без кінця.
        type Ancestors = std::rc::Rc<Vec<Ident>>;
        let mut queue: Vec<(VfsPath, VfsPath, Option<Decided>, Ancestors)> =
            tops.into_iter().map(|(source, target, decided)| (source, target, decided, Ancestors::default())).collect();
        let mut index = 0;
        while index < queue.len() {
            if self.cancel.is_cancelled() {
                return None;
            }
            let (source, target, decided, ancestors) = queue[index].clone();
            index += 1;
            let lmeta = loop {
                match source_meta(&source, false).await {
                    Ok(meta) => break Some(meta),
                    Err(err) => {
                        let text = error_text("Cannot stat source file", &source, &err);
                        match self.ask(text, &source, &err).await {
                            OnError::Retry => continue,
                            OnError::Abort => return None,
                            _ => break None,
                        }
                    }
                }
            };
            let Some(lmeta) = lmeta else { continue };
            let item = |kind: ItemKind, meta: Meta| {
                let bytes = if matches!(kind, ItemKind::File) { meta.size } else { 0 };
                Item { source: source.clone(), target: target.clone(), kind, meta, decided, entries: 1, bytes }
            };
            // «Follow links»: далі дивимось на ціль посилання; бите посилання
            // лишається посиланням.
            let meta = if lmeta.is_symlink() && follow {
                match source_meta(&source, true).await {
                    Ok(meta) => meta,
                    Err(_) => {
                        plan.push(item(ItemKind::Symlink, lmeta));
                        continue;
                    }
                }
            } else {
                lmeta
            };
            match meta.file_type {
                FileType::Symlink => plan.push(item(ItemKind::Symlink, meta)),
                FileType::Dir => {
                    // Петлю дає лише перехід за посиланнями; без нього тотожність
                    // каталогу без `inode` не варта звертання до сервера.
                    let key = if mc_vfs::caps(&source).inodes || follow { Some(identity(&source, &meta).await) } else { None };
                    if let Some(key) = &key
                        && ancestors.contains(key)
                    {
                        plan.push(item(ItemKind::Cyclic, meta));
                        continue;
                    }
                    // Маршрут дерева на сервері вибирається тут, у плані: далі
                    // це звичайний пункт головного циклу.
                    if let Some((entries, bytes)) = mc_vfs::tree_on_server(&source, &target, &self.cancel).await {
                        plan.push(Item { entries, bytes, ..item(ItemKind::ServerCopy, meta) });
                        continue;
                    }
                    let entries = loop {
                        match mc_vfs::read_dir(&source).await {
                            Ok(entries) => break Some(entries),
                            // Каталог, що не читається, — не тиша (261006 #24).
                            Err(err) => {
                                let text = error_text("Cannot read source directory", &source, &err);
                                match self.ask(text, &source, &err).await {
                                    OnError::Retry => continue,
                                    OnError::Abort => return None,
                                    _ => break None,
                                }
                            }
                        }
                    };
                    plan.push(item(ItemKind::Dir, meta));
                    let Some(entries) = entries else { continue };
                    let mut inner = (*ancestors).clone();
                    inner.extend(key);
                    let inner = Ancestors::new(inner);
                    // Наявний каталог цілі — злиття: вміст іде в нього (F-3.7).
                    for entry in entries {
                        queue.push((source.join(&entry.name), target.join(&entry.name), None, inner.clone()));
                    }
                }
                FileType::Fifo | FileType::Socket | FileType::BlockDev | FileType::CharDev => plan.push(item(ItemKind::Special, meta)),
                FileType::File => plan.push(item(ItemKind::File, meta)),
            }
        }
        Some(plan)
    }

    /// `cp -R` на сервері: дані не йдуть через цю машину; конфліктів нема —
    /// цілі не було. Move — `mv`: він і між файловими системами сервера
    /// переносить дерево цілком, а джерело прибирає сам (`Outcome::Moved`).
    async fn server_copy(&mut self, item: &Item, mode: Mode) -> Outcome {
        let bytes = item.bytes;
        let how = match mode {
            Mode::Move => mc_vfs::TreeCopy::Move,
            Mode::Copy => mc_vfs::TreeCopy::Copy { follow_links: self.options.follow_links, preserve: self.options.preserve },
        };
        // Шкали для команди нема — хоча б видно, що саме копіюється.
        self.progress.send(Progress::Started { source: shown(&item.source), target: shown(&item.target), bytes });
        loop {
            match mc_vfs::copy_tree_on_server(&item.source, &item.target, how, &self.cancel).await {
                Ok(()) => {
                    self.bytes_done += bytes;
                    self.progress.send(Progress::Bytes { file: bytes, overall: self.bytes_done });
                    return if mode == Mode::Move { Outcome::Moved } else { Outcome::Done };
                }
                Err(VfsError::Cancelled) if self.cancel.take_skipped() => return Outcome::Skipped,
                Err(VfsError::Cancelled) => return Outcome::Abort,
                Err(err) => {
                    let text = error_text("Cannot copy", &item.source, &err);
                    match self.ask(text, &item.source, &err).await {
                        OnError::Retry => continue,
                        OnError::Abort => return Outcome::Abort,
                        _ => return Outcome::Skipped,
                    }
                }
            }
        }
    }

    /// Каталог плану: створити, злити з наявним або, при переміщенні,
    /// перейменувати цілком.
    async fn make_dir(&mut self, item: &Item, mode: Mode, created_dirs: &mut Vec<(VfsPath, Meta)>) -> DirOutcome {
        // Каталог у щойно створеному цієї операції — нова ціль: без `stat`.
        let fresh = self.fresh_target(&item.target);
        loop {
            let existing = if fresh { Err(VfsError::NotFound) } else { mc_vfs::metadata(&item.target, true).await };
            match existing {
                // Наявний каталог — злиття (`do_mkdir = FALSE`).
                Ok(meta) if meta.is_dir() => return DirOutcome::Created,
                Ok(_) => {
                    let text = format!("Destination\n{}\nmust be a directory", item.target.display());
                    match self.ask(text, &item.target, &VfsError::NotADirectory).await {
                        OnError::Retry => continue,
                        OnError::Abort => return DirOutcome::Abort,
                        _ => return DirOutcome::Failed,
                    }
                }
                Err(VfsError::NotFound) => {}
                Err(err) => {
                    let text = error_text("Cannot stat target directory", &item.target, &err);
                    match self.ask(text, &item.target, &err).await {
                        OnError::Retry => continue,
                        OnError::Abort => return DirOutcome::Abort,
                        _ => return DirOutcome::Failed,
                    }
                }
            }
            // `move_over && mc_rename`: каталогу в цілі нема — переносимо
            // цілком, без копіювання вмісту.
            if mode == Mode::Move && mc_vfs::rename(&item.source, &item.target).await.is_ok() {
                return DirOutcome::Renamed;
            }
            match mc_vfs::create_dir(&item.target).await {
                Ok(()) => {
                    // I-12.24: права каталогу — після копіювання вмісту.
                    created_dirs.push((item.target.clone(), item.meta.clone()));
                    self.fresh.insert(item.target.clone());
                    return DirOutcome::Created;
                }
                Err(err) => {
                    let text = error_text("Cannot create target directory", &item.target, &err);
                    match self.ask(text, &item.target, &err).await {
                        OnError::Retry => continue,
                        OnError::Abort => return DirOutcome::Abort,
                        _ => return DirOutcome::Failed,
                    }
                }
            }
        }
    }

    /// Наявна ціль, яку можна замінити: питання про перезапис і видалення.
    /// `Some(outcome)` — далі не йти.
    async fn replace_target(&mut self, item: &Item) -> Option<Outcome> {
        // Рішення, уже прийняте до перейменування, не питається вдруге (WGF #51).
        match self.decide(&item.source, &item.meta, &item.target, item.decided.map(|decided| decided.how), false).await {
            Decision::Write(_, None) => return None,
            Decision::Write(_, Some(_)) => {}
            Decision::Skip => return Some(Outcome::Skipped),
            Decision::Abort => return Some(Outcome::Abort),
        }
        if let Err(err) = mc_vfs::remove_file(&item.target).await {
            self.fail(&item.target, err.to_string());
            return Some(Outcome::Skipped);
        }
        None
    }

    /// Симлінк: наявна ціль — те саме питання про перезапис, що й для файлу
    /// (`copy_file_file` → `query_replace` до `make_symlink`).
    async fn copy_symlink(&mut self, item: &Item) -> Outcome {
        let dest = match mc_vfs::read_link(&item.source).await {
            Ok(dest) => dest,
            Err(err) => {
                self.fail(&item.source, err.to_string());
                return Outcome::Skipped;
            }
        };
        if let Some(outcome) = self.replace_target(item).await {
            return outcome;
        }
        // «Stable symlinks» (`make_symlink`, `file.c:531`): лише між локальними
        // ФС; інакше вимикається для решти операції з повідомленням MC.
        if self.options.stable_symlinks && !(mc_vfs::caps(&item.source).local && mc_vfs::caps(&item.target).local) {
            self.options.stable_symlinks = false;
            self.notice(&item.source, "Cannot make stable symlinks across non-local filesystems:\n\nOption Stable Symlinks will be disabled".into());
        }
        let dest = match (item.source.as_local(), item.target.as_local()) {
            (Some(source), Some(target)) if self.options.stable_symlinks => stable_target(source, target, &dest),
            _ => dest,
        };
        loop {
            match mc_vfs::symlink(&dest, &item.target).await {
                Ok(()) => return Outcome::Done,
                Err(err) => {
                    let text = error_text("Cannot create target symlink", &item.target, &err);
                    match self.ask(text, &item.target, &err).await {
                        OnError::Retry => continue,
                        OnError::Abort => return Outcome::Abort,
                        _ => return Outcome::Skipped,
                    }
                }
            }
        }
    }

    /// FIFO, пристрій чи сокет: відтворюється `mknod`, де провайдер уміє; де
    /// ні — помилка з вибором, а не тихий пропуск (VO-5.3).
    async fn copy_special(&mut self, item: &Item) -> Outcome {
        if let Some(outcome) = self.replace_target(item).await {
            return outcome;
        }
        loop {
            let made = if mc_vfs::caps(&item.target).special {
                mc_vfs::mknod(&item.target, item.meta.mode, item.meta.rdev).await
            } else {
                Err(VfsError::Unsupported)
            };
            match made {
                Ok(()) => break,
                Err(err) => {
                    let text = error_text("Cannot create special file", &item.target, &err);
                    match self.ask(text, &item.target, &err).await {
                        OnError::Retry => continue,
                        OnError::Abort => return Outcome::Abort,
                        _ => return Outcome::Skipped,
                    }
                }
            }
        }
        if self.options.preserve {
            self.preserve(&item.target, &item.meta).await;
        }
        Outcome::Done
    }

    /// I-12.23: власник і група, потім права, потім часи — одним викликом
    /// (PT-6.18); збої — мовчки (свідоме розходження з MC, VO-5.8).
    async fn preserve(&self, target: &VfsPath, meta: &Meta) {
        let _ = mc_vfs::set_attributes(target, preserved(target, meta)).await;
    }

    /// Файл.
    async fn copy_file(&mut self, item: &Item) -> Outcome {
        let (source, target, meta) = (&item.source, &item.target, &item.meta);
        // Перезапис вирішується до всього іншого, зокрема до жорсткого
        // лінка: відмова лишає ціль недоторканою; той самий файл — і через
        // симлінк цілі — не знищується (261006 #2).
        let decided = item.decided.map(|decided| decided.how);
        // Метадані цілі — ті, що прочитав `decide` (PT-6.18).
        let (how, target_meta) = match self.decide(source, meta, target, decided, true).await {
            Decision::Write(how, target_meta) => (how, target_meta),
            Decision::Skip => return Outcome::Skipped,
            Decision::Abort => return Outcome::Abort,
        };

        // I-12.20, п.3 (`check_hardlinks`, `file.c:360`): другий жорсткий
        // лінк у межах операції — це посилання. Не вийшло (vfat, CIFS, межа
        // ФС) — копія вмісту, а не пропуск (261006 #10).
        let link_key = if meta.nlink > 1 && mc_vfs::caps(source).inodes { Some(identity(source, meta).await) } else { None };
        if how == WriteMode::Replace
            && let Some(first) = link_key.as_ref().and_then(|key| self.hardlinks.get(key).cloned())
        {
            if target_meta.is_some() {
                let _ = mc_vfs::remove_file(target).await;
            }
            match mc_vfs::hard_link(&first, target).await {
                Ok(()) => return Outcome::Done,
                // Ціль за симлінком не видно (бите посилання): ім'я зайняте
                // самим посиланням.
                Err(VfsError::AlreadyExists) if target_meta.is_none() => {
                    if mc_vfs::remove_file(target).await.is_ok() && mc_vfs::hard_link(&first, target).await.is_ok() {
                        return Outcome::Done;
                    }
                }
                Err(_) => {}
            }
        }

        self.progress.send(Progress::Started { source: shown(source), target: shown(target), bytes: meta.size });
        let before = self.bytes_done;
        // Нова ціль — з правами джерела від створення (R-28), але лише `rwx`,
        // як `dst_mode_bits & S_IRWXUGO` coreutils (`copy.c:2505`): setuid,
        // setgid і sticky без «Preserve attributes» не переносяться, а з ним
        // їх ставить `preserved` після закриття, на дописаний файл. Біти групи
        // й інших відкладаються, поки під root переноситься власник, як
        // `omitted_permissions` (`copy.c:2298`).
        let omitted = if self.options.preserve && may_chown(target) { 0o077 } else { 0 };
        // Власник, права й час — атрибутами в кінець запису (PT-6.18), а не
        // окремими викликами після нього. Дописування (Append, Reget) прав і
        // власника наявного файла не чіпає: `dst_status == DEST_FULL &&
        // !appending` (`file.c:2936`, R-29); час зміни MC ставить завжди
        // (`file.c:3025`): без нього копія виглядала б щойно зміненим файлом.
        let attributes = if self.options.preserve && how == WriteMode::Replace { preserved(target, meta) } else { Attributes::times(Times::of(meta)) };
        let opts = TransferOptions { clone: self.options.cloning, preallocate: self.options.preallocate, create_mode: Some(meta.mode & 0o777 & !omitted), attributes };
        // Move поверх файла лише для читання між ФС, на який людина
        // погодилась: ціль видаляється раз, як у `mv`.
        let mut over_read_only = item.decided.is_some_and(|decided| decided.over_read_only);
        loop {
            self.bytes_done = before;
            // Колбек лише рахує байти; пауза, Skip і Abort — у маршруті, між
            // шматками, у його власному потоці (SPEC §41.2).
            let progress: mc_vfs::Progress = {
                let progress = self.progress.clone();
                Arc::new(move |file| {
                    progress.send(Progress::Bytes { file, overall: before + file });
                })
            };
            let mut transfer = Transfer::new(progress, self.cancel.clone());
            // Move між ФС видаляє джерело лише після `fsync` цілі: інакше збій
            // живлення міг би втратити обидва файли (SPEC §45.2).
            transfer.sync = self.mode == Mode::Move;
            match mc_vfs::copy_file(source, target, how, opts, &transfer).await {
                Ok(done) => {
                    self.bytes_done = before + done;
                    break;
                }
                // Право писати перевіряє сам запис до відкриття цілі
                // (PT-6.18; `writable_destination`, `copy.c:1408`): певна
                // відмова лишає ціль недоторканою.
                Err(err) if over_read_only && err.error == VfsError::PermissionDenied && err.target == mc_vfs::TargetState::Untouched => {
                    over_read_only = false;
                    let _ = mc_vfs::remove_file(target).await;
                }
                Err(err) => {
                    // Пропущений файл не лічиться помилкою, Abort посеред файла
                    // — не помилка файла: обидва без питання про помилку.
                    let outcome = if self.cancel.take_skipped() {
                        Outcome::Skipped
                    } else if self.cancel.is_cancelled() {
                        Outcome::Abort
                    } else {
                        let shown_path = if err.step.on_source() { source } else { target };
                        let text = error_text(err.step.format(), shown_path, &err.error);
                        match self.ask(text, target, &err.error).await {
                            // Повтор Append дописує джерело від нуля: дописаний
                            // шматок спершу знімається — з того самого файла,
                            // у який дописано (R-01), інакше він лишився б
                            // перед повним джерелом.
                            OnError::Retry if how != WriteMode::Append => continue,
                            OnError::Retry => match err.appended {
                                None => continue,
                                Some(anchor) => match self.undo_append(target, anchor).await {
                                    Some(()) => continue,
                                    None if self.cancel.is_cancelled() => Outcome::Abort,
                                    None => Outcome::Skipped,
                                },
                            },
                            OnError::Abort => Outcome::Abort,
                            _ => Outcome::Skipped,
                        }
                    };
                    // Недописану ціль рушій сам не видаляє: вирішує людина
                    // (SPEC §45.2, `file.c:2927`).
                    if err.incomplete() {
                        self.incomplete(target, how, err.appended.map_or(0, |anchor| anchor.size)).await;
                    }
                    return outcome;
                }
            }
        }
        if let Some(key) = link_key
            && how == WriteMode::Replace
        {
            self.hardlinks.insert(key, target.clone());
        }
        Outcome::Done
    }

    /// Зняти дописаний шматок перед повтором Append (R-01). Не вийшло —
    /// питання про помилку лише з Skip і Abort: обрізати навмання не можна.
    /// `None` — пропустити чи скасовано (тоді `cancel` скасований).
    async fn undo_append(&mut self, target: &VfsPath, anchor: mc_vfs::Anchor) -> Option<()> {
        let Err(err) = mc_vfs::undo_append(target, anchor).await else { return Some(()) };
        let text = error_text("Cannot truncate target file", target, &err);
        self.fail(target, err.to_string());
        if !self.ignore_all && self.query(crate::QueryKind::Failed, text).await != Some(0) {
            self.cancel.cancel();
        }
        None
    }

    /// Запис обірвався, ціль недописана (SPEC §45.2). Переписана — питання
    /// MC «Incomplete file was retrieved» (`file.c:2927`): Delete видаляє її
    /// на прямий запит, Keep лишає. Дописана (Append, Reget) не видаляється
    /// ніколи — там старий вміст; повідомлення каже, скільки дописано.
    async fn incomplete(&mut self, target: &VfsPath, how: WriteMode, size_before: u64) {
        if how != WriteMode::Replace {
            let now = mc_vfs::metadata(target, true).await.map_or(size_before, |m| m.size);
            let added = now.saturating_sub(size_before);
            self.notice(target, format!("Incomplete file\n{}\n{added} bytes appended", target.display()));
            return;
        }
        if self.query(crate::QueryKind::Incomplete, format!("Incomplete file was retrieved\n{}", target.display())).await == Some(0) {
            let _ = mc_vfs::remove_file(target).await;
        }
    }

    /// Питання з текстом задачі (SPEC §45.3); `None` — UI не відповів.
    async fn query(&self, kind: crate::QueryKind, text: String) -> Option<usize> {
        let (reply, answer) = oneshot::channel();
        self.requests.unbounded_send(Request::Query { kind, text, reply }).ok()?;
        answer.await.ok()
    }

    /// Move поверх наявного файла, як `mv` (`copy.c:1405–1440`, SPEC §45.3):
    /// спершу право на каталог цілі (без нього заміни не буде — відмова до
    /// питання), потім — чи можна писати саму ціль; ні — окреме питання з
    /// «для всіх». `None` — скасовано.
    async fn may_replace(&mut self, target: &VfsPath, target_meta: &Meta) -> Option<Replace> {
        if target_meta.is_symlink() {
            return Some(Replace::Yes);
        }
        if let Some(dir) = target.parent()
            && mc_vfs::writable(&dir).await == mc_vfs::Writable::No
        {
            let text = error_text("Cannot move file", target, &VfsError::PermissionDenied);
            return match self.ask(text, target, &VfsError::PermissionDenied).await {
                OnError::Abort => None,
                _ => Some(Replace::No),
            };
        }
        if mc_vfs::writable(target).await != mc_vfs::Writable::No {
            return Some(Replace::Yes);
        }
        let answer = match self.read_only_all {
            Some(all) => all,
            None => {
                let mode = target_meta.mode & 0o7777;
                let text = format!("Replace \"{}\",\noverriding mode {mode:04o} ({})?", target.display(), symbolic_mode(target_meta.mode));
                match self.query(crate::QueryKind::ReadOnly, text).await {
                    Some(0) => true,
                    Some(2) => {
                        self.read_only_all = Some(true);
                        true
                    }
                    Some(3) => {
                        self.read_only_all = Some(false);
                        false
                    }
                    Some(1) => false,
                    _ => return None,
                }
            }
        };
        Some(if answer { Replace::OverReadOnly } else { Replace::No })
    }

    /// Ціль лежить у каталозі, який створила ця операція (PT-6.18).
    fn fresh_target(&self, target: &VfsPath) -> bool {
        !self.fresh.is_empty() && target.parent().is_some_and(|dir| self.fresh.contains(&dir))
    }

    /// Одне рішення про наявну ціль (SPEC §41.4): той самий
    /// файл, каталог на місці файла, уже прийняте рішення (`decided`) чи
    /// питання або правило «для всіх». `append` — Append і Reget мають сенс
    /// (вміст файла); для симлінка й спецфайла вони — відмова.
    async fn decide(&mut self, source: &VfsPath, source_meta: &Meta, target: &VfsPath, decided: Option<WriteMode>, append: bool) -> Decision {
        // У каталозі, який створила ця операція, цілі нема (PT-6.18).
        if self.fresh_target(target) {
            return Decision::Write(decided.unwrap_or(WriteMode::Replace), None);
        }
        // Пункт-файл пишеться за посиланням цілі: «File exists», правила й
        // «Cannot overwrite directory» — про файл, а не про посилання (R-01).
        let target_meta = match self.target_meta(target, append).await {
            Ok(Some(meta)) => meta,
            Ok(None) => return Decision::Write(decided.unwrap_or(WriteMode::Replace), None),
            Err(()) => return if self.cancel.is_cancelled() { Decision::Abort } else { Decision::Skip },
        };
        let write = |how| Decision::Write(how, Some(target_meta.clone()));
        // I-12.20, п.2: не знищити файл, копіюючи його сам у себе.
        if same_file(source, source_meta, target, &target_meta).await {
            self.notice(target, format!("\"{}\"\nand\n\"{}\"\nare the same file", source.display(), target.display()));
            return Decision::Skip;
        }
        if target_meta.is_dir() {
            self.notice(target, format!("Cannot overwrite directory \"{}\"", target.display()));
            return Decision::Skip;
        }
        if let Some(how) = decided {
            return write(how);
        }
        // Без `confirm_overwrite` MC питання не ставить (`file.c:1265`).
        if !self.options.confirm_overwrite {
            return write(WriteMode::Replace);
        }
        match self.ask_overwrite(source, source_meta, target, append).await {
            Overwrite::Yes => write(WriteMode::Replace),
            Overwrite::Append if append => write(WriteMode::Append),
            Overwrite::Reget if append => write(WriteMode::Resume),
            Overwrite::Abort => Decision::Abort,
            // Решта — або «ні», або правило, яке вже звелося до «ні».
            _ => Decision::Skip,
        }
    }

    /// Питання чи правило «для всіх» про пару. Джерело — за метаданими
    /// пункту: з «Follow links» це файл за посиланням, а не саме посилання
    /// (його розмір — довжина шляху).
    async fn ask_overwrite(&mut self, source: &VfsPath, source_meta: &Meta, target: &VfsPath, follow: bool) -> Overwrite {
        let (source, target) = (info_of(source, Some(source_meta)), info(target, follow).await);
        // Порожнім файлом не затираємо, якщо так звелено в діалозі.
        if self.options.skip_zero_length && source.size == 0 {
            return Overwrite::No;
        }
        // Раніше вибране правило «для всіх» вирішує без питання.
        if let Some(policy) = self.overwrite_all {
            return policy.decide(&source, &target);
        }
        let (tx, rx) = oneshot::channel();
        let request = Request::Conflict { source: source.clone(), target: target.clone(), reply: tx };
        // Abort перериває операцію тут, у рушії: вікно лише відповідає.
        let answer = match self.requests.unbounded_send(request) {
            Ok(()) => rx.await.ok(),
            Err(_) => None,
        };
        let Some(answer) = answer.filter(|answer| answer.overwrite != Overwrite::Abort) else {
            self.cancel.cancel();
            return Overwrite::Abort;
        };
        self.options.skip_zero_length = answer.skip_zero_length;
        if answer.skip_zero_length && source.size == 0 {
            return Overwrite::No;
        }
        if answer.overwrite.is_policy() {
            self.overwrite_all = Some(answer.overwrite);
        }
        answer.overwrite.decide(&source, &target)
    }
}

/// Що робити з наявною ціллю (SPEC §41.4).
enum Decision {
    /// Писати так; метадані цілі, якщо вона є (`decide` читає її один раз,
    /// PT-6.18).
    Write(WriteMode, Option<Meta>),
    Skip,
    Abort,
}

/// Атрибути «Preserve» запису `meta` для цілі `target` (I-12.23): власник
/// (`may_chown`), права, часи.
fn preserved(target: &VfsPath, meta: &Meta) -> Attributes {
    let (uid, gid) = if may_chown(target) { (Some(meta.uid), Some(meta.gid)) } else { (None, None) };
    Attributes { uid, gid, mode: Some(ModeMasks::exact(meta.mode)), times: Some(Times::of(meta)) }
}

/// Власника переносимо лише як MC — під root (`preserve_uidgid`,
/// `filegui.c:777`) і лише на локальну ціль: числові uid і gid цієї машини на
/// сервері належать іншим людям.
fn may_chown(target: &VfsPath) -> bool {
    // SAFETY: `geteuid` не має передумов.
    mc_vfs::caps(target).same_ids && unsafe { libc::geteuid() } == 0
}

/// Поточна umask процесу — з `/proc/self/status`: `umask(2)` її лише
/// ставить, а підміна на мить зачепила б файли інших потоків.
fn umask() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let value = status.lines().find_map(|line| line.strip_prefix("Umask:"))?;
            u32::from_str_radix(value.trim(), 8).ok()
        })
        .unwrap_or(0o022)
}

async fn info(path: &VfsPath, follow: bool) -> FileInfo {
    info_of(path, mc_vfs::metadata(path, follow).await.ok().as_ref())
}

fn info_of(path: &VfsPath, meta: Option<&Meta>) -> FileInfo {
    FileInfo {
        path: shown(path),
        size: meta.map_or(0, |m| m.size),
        mtime: meta.map_or(0, |m| m.mtime),
        is_dir: meta.is_some_and(|m| m.is_dir()),
    }
}

/// Переписує **відносне** посилання так, щоб після копіювання воно вказувало
/// на той самий файл (`stable_symlinks` у MC). Абсолютне лишається як є:
/// воно й так не залежить від місця посилання.
fn stable_target(source: &Path, target: &Path, link: &Path) -> PathBuf {
    if link.is_absolute() {
        return link.to_path_buf();
    }
    let Some(source_dir) = source.parent() else {
        return link.to_path_buf();
    };
    let Some(target_dir) = target.parent() else {
        return link.to_path_buf();
    };
    // Куди посилання показує зараз — і той самий шлях відносно нового місця.
    let points_at = normalize(&source_dir.join(link));
    relative_to(&normalize(target_dir), &points_at)
}

/// Прибирає `.` і `..` лексично: шлях може вести в неіснуюче місце, тому
/// `canonicalize` тут не годиться.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Шлях від каталогу `from` до файлу `to`.
fn relative_to(from: &Path, to: &Path) -> PathBuf {
    let mut base = from.components().peekable();
    let mut goal = to.components().peekable();
    while base.peek().is_some() && base.peek() == goal.peek() {
        base.next();
        goal.next();
    }
    let mut out = PathBuf::new();
    for _ in base {
        out.push("..");
    }
    out.extend(goal);
    if out.as_os_str().is_empty() { PathBuf::from(".") } else { out }
}

/// Права словом, як у питанні `mv` (`strmode` без типу): `r--r--r--`.
fn symbolic_mode(mode: u32) -> String {
    let bit = |mask: u32, c: char| if mode & mask != 0 { c } else { '-' };
    let special = |exec: char, set: bool, on: char, off: char| match (exec != '-', set) {
        (true, true) => on,
        (false, true) => off,
        _ => exec,
    };
    [
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        special(bit(0o100, 'x'), mode & 0o4000 != 0, 's', 'S'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        special(bit(0o010, 'x'), mode & 0o2000 != 0, 's', 'S'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        special(bit(0o001, 'x'), mode & 0o1000 != 0, 't', 'T'),
    ]
    .iter()
    .collect()
}
