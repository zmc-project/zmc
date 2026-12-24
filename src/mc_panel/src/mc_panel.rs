//! Модель панелі: stat-шар, listing, сортування, курсор (§9 специфікації).
//!
//! Тут немає нічого про GPUI і про малювання: модель нічого не знає про екран.

use std::{
    collections::HashSet,
    ffi::OsString,
    sync::Arc,
    path::{Path, PathBuf},
};

use mc_theme::FileGroup;
use mc_vfs::VfsPath;

pub mod highlight;

pub use highlight::Highlight;

/// Тип запису (I-9.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File,
    Symlink,
    Fifo,
    Socket,
    BlockDev,
    CharDev,
}

/// Що розрізняє записи списку: ім'я, а в панелізованому виводі `grep -n` —
/// ще й позиція (кілька збігів в одному файлі — кілька записів).
type EntryKey = (OsString, Option<(u32, Option<u32>)>);

fn entry_key(entry: &FileEntry) -> EntryKey {
    (entry.name.clone(), entry.position.as_ref().map(|p| (p.line, p.column)))
}

pub use mc_textfile::position::{Position, split_position};

/// Запис каталогу. Поля — мінімум I-9.2, потрібний для формату Full.
#[derive(Clone, Debug)]
pub struct FileEntry {
    /// Ім'я як у ФС: не зобов'язане бути коректним UTF-8.
    pub name: OsString,
    /// Каталог, у якому лежить запис. Спільний на весь список: тримати
    /// повний шлях у кожному записі означало б сто тисяч копій одного
    /// й того самого рядка.
    parent: Arc<VfsPath>,
    pub kind: EntryKind,
    pub size: u64,
    pub mode: u32,
    pub nlink: u64,
    pub uid: u32,
    pub gid: u32,
    /// Імена власника й групи з сервера (SFTP): локальні таблиці для чужих
    /// uid брешуть. Локально — нема, імена з `/etc/passwd`.
    pub user: Option<String>,
    pub group: Option<String>,
    pub mtime: i64,
    /// Час доступу й зміни inode — для сортування (`sort_atime`, `sort_ctime`).
    pub atime: i64,
    pub ctime: i64,
    pub inode: u64,
    /// Номер пристрою спецфайла (`st_rdev`): пара major,minor у колонці
    /// розміру (`panel.c:407`).
    pub rdev: u64,
    /// Ціль симлінка, якщо це симлінк.
    pub link_target: Option<PathBuf>,
    /// Симлінк, ціль якого не читається (I-5.9).
    pub stale_link: bool,
    /// Симлінк на каталог: у MC це окремий символ типу (`~`, не `@`).
    pub link_is_dir: bool,
    /// Симлінк на виконуваний (`if_link_is_exe`, `dir.c:693`).
    pub link_is_exe: bool,
    /// Синтетичний запис `..`.
    pub is_parent: bool,
    /// Порахований розмір каталогу (F-2.17), поки не рахували — `None`.
    pub dir_size: Option<u64>,
    /// Позиція в файлі для панелізованого рядка `файл:рядок:текст`
    /// (CX-5.1): Enter і F4 відкривають редактор на ній.
    pub position: Option<Position>,
    /// Ключ локалі імені в нижньому регістрі (`g_utf8_collate_key` над
    /// `g_utf8_casefold` MC), пораховане один раз при читанні каталогу.
    /// Без цього кожне порівняння під час сортування виділяло б два рядки,
    /// і сортування 100 000 записів коштувало б сотні мілісекунд.
    sort_key: Vec<u8>,
    /// Те саме для розширення.
    extension_key: Vec<u8>,
}

/// Ключ порівняння `text` без урахування регістру за правилами локалі
/// (`LC_COLLATE` людини), як `str_utf8_create_key` MC: розділові знаки
/// на першому рівні локаль пропускає, кирилиця йде абеткою, а не байтами
/// (R-151). Локаль — окрема (`newlocale`), без глобального `setlocale`.
pub fn collate_key(text: &str) -> Vec<u8> {
    use std::sync::OnceLock;
    unsafe extern "C" {
        fn strxfrm_l(dest: *mut libc::c_char, src: *const libc::c_char, n: libc::size_t, locale: libc::locale_t) -> libc::size_t;
    }
    static LOCALE: OnceLock<usize> = OnceLock::new();
    // SAFETY: `newlocale` з порожнім іменем бере локаль з оточення; нуль —
    // не вдалося, тоді ключ — сам текст у нижньому регістрі.
    let locale = *LOCALE.get_or_init(|| unsafe { libc::newlocale(libc::LC_COLLATE_MASK, c"".as_ptr(), std::ptr::null_mut()) as usize });
    let folded = text.to_lowercase();
    let Ok(source) = std::ffi::CString::new(folded.as_bytes()) else { return folded.into_bytes() };
    if locale == 0 {
        return folded.into_bytes();
    }
    let mut out = vec![0u8; folded.len() * 4 + 16];
    loop {
        // SAFETY: `out` — буфер довжини `out.len()`, `source` — рядок з нулем
        // у кінці, `locale` — дійсна локаль з `newlocale`.
        let need = unsafe { strxfrm_l(out.as_mut_ptr().cast(), source.as_ptr(), out.len(), locale as libc::locale_t) };
        if need < out.len() {
            out.truncate(need);
            return out;
        }
        out.resize(need + 1, 0);
    }
}

impl FileEntry {
    /// Повний шлях. Рахується на вимогу: у гарячому шляху (читання і
    /// малювання списку) він не потрібен.
    pub fn path(&self) -> VfsPath {
        self.parent.join(&self.name)
    }

    /// Шлях на локальному диску; з архіву чи сервера — нема.
    pub fn local_path(&self) -> Option<PathBuf> {
        self.parent.as_local().map(|dir| dir.join(&self.name))
    }

    pub fn display_name(&self) -> String {
        self.name.to_string_lossy().into_owned()
    }

    /// Ім'я в колонці панелі: для запису з позицією — ще й
    /// `:рядок[:колонка]: текст`, як у виводі, з якого він узявся.
    /// Керівні знаки імені (перевід рядка, табуляція, ESC) — `.`, як
    /// показує ім'я MC (`str_printable`, R-110): лише для показу, операції
    /// беруть справжнє ім'я.
    pub fn listed_name(&self) -> String {
        let name: String = self.display_name().chars().map(|c| if c.is_control() { '.' } else { c }).collect();
        match &self.position {
            Some(position) => position.suffixed(&name),
            None => name,
        }
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.kind, EntryKind::Dir)
    }

    /// Каталог з точки зору «каталоги першими»: симлінк на каталог теж
    /// каталог (`link_isdir` у MC), тому `~mc` стоїть серед каталогів.
    pub fn sorts_as_dir(&self) -> bool {
        self.is_dir() || self.link_is_dir
    }

    /// Виконуваний файл: `is_exe (mode) && if_link_is_exe (…)`
    /// (`panel.c:2891`). Права самого симлінка завжди `0777`, тож для нього
    /// виконуваність — з цілі (R-10); симлінк на каталог — ні: Enter на ньому
    /// — вхід у каталог.
    pub fn is_executable(&self) -> bool {
        !self.sorts_as_dir() && self.mode & 0o111 != 0 && (!matches!(self.kind, EntryKind::Symlink) || self.link_is_exe)
    }

    /// Символ типу перед іменем (`string_file_type`,
    /// `mc/src/filemanager/panel.c`).
    pub fn type_char(&self) -> char {
        match self.kind {
            EntryKind::Dir => '/',
            EntryKind::Symlink if self.link_is_dir => '~',
            EntryKind::Symlink if self.stale_link => '!',
            EntryKind::Symlink => '@',
            EntryKind::CharDev => '-',
            EntryKind::BlockDev => '+',
            EntryKind::Socket => '=',
            EntryKind::Fifo => '|',
            EntryKind::File if self.is_executable() => '*',
            EntryKind::File => ' ',
        }
    }

    /// Група підсвітки (`mc_fhl_get_color`).
    pub fn group(&self, highlight: &Highlight) -> FileGroup {
        highlight.group(self)
    }

    #[cfg(test)]
    pub(crate) fn for_test(name: &str, kind: EntryKind) -> Self {
        Self {
            sort_key: collate_key(name),
            extension_key: Vec::new(),
            name: OsString::from(name),
            parent: Arc::new(VfsPath::Local(PathBuf::new())),
            kind,
            size: 0,
            mode: 0,
            nlink: 1,
            uid: 0,
            gid: 0,
            user: None,
            group: None,
            mtime: 0,
            atime: 0,
            ctime: 0,
            inode: 0,
            rdev: 0,
            link_target: None,
            stale_link: false,
            link_is_dir: false,
            link_is_exe: false,
            is_parent: false,
            dir_size: None,
            position: None,
        }
    }
}

/// Запис панелі з запису провайдера (`handle_dirent`).
fn entry_of(parent: Arc<VfsPath>, entry: mc_vfs::DirEntry) -> FileEntry {
    let kind = match entry.meta.file_type {
        mc_vfs::FileType::Dir => EntryKind::Dir,
        mc_vfs::FileType::File => EntryKind::File,
        mc_vfs::FileType::Symlink => EntryKind::Symlink,
        mc_vfs::FileType::Fifo => EntryKind::Fifo,
        mc_vfs::FileType::Socket => EntryKind::Socket,
        mc_vfs::FileType::BlockDev => EntryKind::BlockDev,
        mc_vfs::FileType::CharDev => EntryKind::CharDev,
    };
    let display = entry.name.to_string_lossy().into_owned();
    let meta = entry.meta;
    FileEntry {
        parent,
        sort_key: collate_key(&display),
        extension_key: display.rsplit_once('.').map(|(_, ext)| collate_key(ext)).unwrap_or_default(),
        name: entry.name,
        kind,
        size: meta.size,
        mode: meta.mode,
        nlink: meta.nlink,
        uid: meta.uid,
        gid: meta.gid,
        user: meta.user,
        group: meta.group,
        mtime: meta.mtime,
        atime: meta.atime,
        ctime: meta.ctime,
        inode: meta.inode,
        rdev: meta.rdev,
        link_target: entry.link_target,
        stale_link: entry.stale_link,
        link_is_dir: entry.link_is_dir,
        link_is_exe: entry.link_is_exe,
        is_parent: false,
        dir_size: None,
        position: None,
    }
}


/// Формат списку (F-1.4 — F-1.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListFormat {
    Full,
    Brief,
    Long,
    /// `DEFAULT_USER_FORMAT` MC: `half type name | size | perm`.
    User,
}

impl ListFormat {
    /// Порядок `Alt-t` — `(list_format + 1) % LIST_FORMATS` (`panel.c:2948`).
    pub fn next(self) -> Self {
        match self {
            ListFormat::Full => ListFormat::Brief,
            ListFormat::Brief => ListFormat::Long,
            ListFormat::Long => ListFormat::User,
            ListFormat::User => ListFormat::Full,
        }
    }
}

/// Поле сортування (I-9.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortField {
    Name,
    Extension,
    Size,
    MTime,
    Unsorted,
    Version,
    ATime,
    CTime,
    Inode,
}

impl SortField {
    /// Поля, за якими можна сортувати, у порядку `panel_fields` MC.
    pub const ALL: [SortField; 9] = [
        SortField::Unsorted,
        SortField::Name,
        SortField::Version,
        SortField::Extension,
        SortField::Size,
        SortField::MTime,
        SortField::ATime,
        SortField::CTime,
        SortField::Inode,
    ];

    /// Підпис у діалозі «Sort order» (`title_hotkey`).
    pub fn title_hotkey(self) -> &'static str {
        match self {
            SortField::Unsorted => "&Unsorted",
            SortField::Name => "&Name",
            SortField::Version => "&Version",
            SortField::Extension => "E&xtension",
            SortField::Size => "&Size",
            SortField::MTime => "&Modify time",
            SortField::ATime => "&Access time",
            SortField::CTime => "C&hange time",
            SortField::Inode => "&Inode",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SortSpec {
    pub field: SortField,
    pub reverse: bool,
    pub case_sensitive: bool,
    pub dirs_first: bool,
    /// Виконувані файли згори, після каталогів (`exec_first`).
    pub exec_first: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        Self {
            field: SortField::Name,
            reverse: false,
            // MC за замовчуванням сортує з урахуванням регістру:
            // `CLAUDE.md` стоїть перед `Cargo.lock`.
            case_sensitive: true,
            dirs_first: true,
            exec_first: false,
        }
    }
}

/// Стан однієї панелі (I-9.4).
pub struct FileList {
    /// Каталог панелі: на диску, в архіві чи на сервері (I-21.2).
    pub cwd: VfsPath,
    /// Зсув довгих імен у колонці (`content_shift`, Alt-( і Alt-)):
    /// скільки знакомісць сховано ліворуч. Новий каталог — з нуля.
    pub content_shift: usize,
    /// Найбільший надлишок імені над колонкою серед показаних рядків
    /// (`max_shift`): рахує кожен кадр, далі зсув не йде.
    pub max_shift: std::cell::Cell<usize>,
    /// Усе, що є в каталозі, без фільтрів: джерело для `entries`.
    /// `Arc`, бо `entries` — це той самий набір після фільтра, і копіювати
    /// сто тисяч записів на кожне пересортування надто дорого.
    all: Vec<Arc<FileEntry>>,
    /// Видимий список: `all` після фільтра і сортування, з `..` попереду.
    entries: Vec<Arc<FileEntry>>,
    pub cursor: usize,
    pub top: usize,
    /// Скільки записів уміщує панель (`panel_items`): її ставить кожен кадр
    /// через `adjust_top`. Курсор і вікно обрізає одне місце — `fit`.
    rows: usize,
    pub marked: HashSet<usize>,
    pub sort: SortSpec,
    pub format: ListFormat,
    pub show_hidden: bool,
    /// Показувати резервні копії — імена на `~` (`show_backups`,
    /// `panels.conf show_backup_files`).
    pub show_backup: bool,
    /// Маска показу (F-2.20). `None` — показувати все.
    pub filter: Option<Mask>,
    /// Каталог, який не прочитався (I-9.11): показуємо старий вміст і скаргу.
    pub last_error: Option<String>,
    /// Попередній каталог панелі (`lwd`, I-9.4): `cd -` веде туди. Окремо
    /// від історії (I-9.7).
    pub lwd: Option<VfsPath>,
    /// Історія каталогів панелі (F-2.10): список і позиція в ньому.
    history: Vec<VfsPath>,
    history_pos: usize,
    /// Чому каталог не прочитався — типом: з'єднання з сервером вирішує
    /// людина (пароль, ключ машини).
    pub last_failure: Option<mc_vfs::VfsError>,
    /// Що сказати про прочитаний каталог (обрізаний індекс архіву, I-21.19).
    pub notice: Option<String>,
    /// Вільне і загальне місце на ФС каталогу (F-1.12). Оновлюється при
    /// читанні каталогу, а не на кожен кадр: `statvfs` — системний виклик.
    pub free_space: Option<(u64, u64)>,
    /// Список зовнішньої команди чи пошуку (`is_panelized`): імена — шляхи
    /// від `cwd`.
    pub panelized: bool,
    /// Останній панелізований список (`panelized_descr`) — для «Panelize».
    panelize_saved: Option<(VfsPath, Vec<OsString>)>,
    /// stat `..` прочитаного каталогу (колонка дати).
    parent_meta: Option<mc_vfs::Meta>,
}

/// Список зовнішньої команди, підготовлений до панелізації: корінь, імена
/// й записи (`lstat` кожного).
pub struct Panelized {
    root: VfsPath,
    /// Імена — байтами (SPEC path-forms PF-4.2).
    names: Vec<OsString>,
    entries: Vec<Arc<FileEntry>>,
}

impl Panelized {
    /// Список, який підготував Opsbox (`panelize`): корінь, імена, як їх
    /// дали, і записи з позиціями.
    pub fn new(root: VfsPath, names: Vec<OsString>, items: Vec<(mc_vfs::DirEntry, Option<Position>)>) -> Self {
        let entries = panel_entries(&root, items);
        Self { root, names, entries }
    }
}

/// Записи панелізованого списку з того, що прочитав Opsbox.
pub fn panel_entries(root: &VfsPath, items: Vec<(mc_vfs::DirEntry, Option<Position>)>) -> Vec<Arc<FileEntry>> {
    let parent = Arc::new(root.clone());
    items
        .into_iter()
        .map(|(entry, position)| {
            let mut entry = entry_of(parent.clone(), entry);
            entry.position = position;
            Arc::new(entry)
        })
        .collect()
}

/// Прочитаний каталог: записи, stat `..` і вільне місце. Читає його Opsbox
/// (doc/SPEC-zmc.md §30 P-6.1); панель лише розбирає прочитане.
pub struct Listing {
    path: VfsPath,
    entries: Vec<Arc<FileEntry>>,
    parent: Option<mc_vfs::Meta>,
    free_space: Option<(u64, u64)>,
    notice: Option<String>,
}

impl Listing {
    pub fn new(
        path: VfsPath,
        entries: Vec<mc_vfs::DirEntry>,
        parent: Option<mc_vfs::Meta>,
        free_space: Option<(u64, u64)>,
        notice: Option<String>,
    ) -> Self {
        let dir = Arc::new(path.clone());
        let entries = entries.into_iter().map(|e| Arc::new(entry_of(dir.clone(), e))).collect();
        Self {
            path,
            entries,
            parent,
            free_space,
            notice,
        }
    }

    pub fn path(&self) -> &VfsPath {
        &self.path
    }
}

impl FileList {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let mut list = Self {
            cwd: VfsPath::Local(dir.into()),
            all: Vec::new(),
            entries: Vec::new(),
            cursor: 0,
            top: 0,
            marked: HashSet::new(),
            sort: SortSpec::default(),
            format: ListFormat::Full,
            show_hidden: false,
            show_backup: true,
            filter: None,
            last_error: None,
            lwd: None,
            history: Vec::new(),
            history_pos: 0,
            rows: 0,
            last_failure: None,
            notice: None,
            free_space: None,
            panelized: false,
            content_shift: 0,
            max_shift: Default::default(),
            panelize_saved: None,
            parent_meta: None,
        };
        list.resort();
        list
    }

    pub fn entries(&self) -> &[Arc<FileEntry>] {
        &self.entries
    }

    pub fn selected(&self) -> Option<&FileEntry> {
        self.entries.get(self.cursor).map(|e| &**e)
    }

    /// Шлях для заголовка панелі: локальний — з `~`, решта — синтаксис MC
    /// (F-11.10).
    pub fn display_path(&self, host: &Host) -> String {
        host.tilde(&self.cwd).display()
    }

    pub fn in_archive(&self) -> bool {
        matches!(self.cwd, VfsPath::Archive { .. })
    }

    /// Каталог панелі на локальному диску; в архіві чи на сервері — нема.
    pub fn local_cwd(&self) -> Option<&Path> {
        self.cwd.as_local()
    }

    /// Перехід (B-124): прочитаний каталог `listing` стає каталогом панелі,
    /// пишеться в історію (`directory_history_add`), курсор — на початок, а
    /// в батьківському каталозі — на каталог, з якого вийшли (I-11.3).
    pub fn open(&mut self, listing: Listing) {
        self.apply(listing, Applied::Visit);
    }

    /// Каталог історії з номером `position` (I-9.7): історія не дописується,
    /// лише рухається позиція.
    pub fn open_history(&mut self, position: usize, listing: Listing) {
        self.apply(listing, Applied::Replay);
        self.history_pos = position.min(self.history.len().saturating_sub(1));
    }

    /// Каталогу історії з номером `position` нема: позиція переходить на
    /// нього, панель лишається (`directory_history_prev`, `panel.c:3448`).
    pub fn skip_history(&mut self, position: usize) {
        self.history_pos = position.min(self.history.len().saturating_sub(1));
    }

    /// Каталог, у який веде крок історії на `position`, — щоб прочитати його.
    pub fn history_target(&self, position: usize) -> Option<VfsPath> {
        self.history.get(position).cloned()
    }

    /// Прочитаний каталог — у модель. Як: перехід пише історію, повтор із
    /// історії — ні, перечитування — ні, і ще лишає прокрутку
    /// (`panel.c:4857`, `panel.c:4631`).
    fn apply(&mut self, listing: Listing, how: Applied) {
        let path = listing.path.clone();
        self.last_failure = None;
        self.notice = listing.notice;
        // `directory_history_add` → `list_append_unique` (I-9.7): каталог
        // стає останнім записом, давніші такі самі записи зникають.
        if how == Applied::Visit {
            self.history.retain(|p| p != &path);
            self.history.push(path.clone());
            self.history_pos = self.history.len() - 1;
        }
        self.free_space = listing.free_space;
        self.parent_meta = listing.parent;
        // Перехід у батька старого каталогу — курсор на старий, хоч би звідки
        // перехід: `..`, `cd ..`, `cd -`, історія, hotlist (`panel_do_cd_int`,
        // `panel.c:3402`; codeReview261009 #21).
        let came_from = (how != Applied::Refresh && self.cwd.parent().as_ref() == Some(&path)).then(|| self.cwd.file_name()).flatten();
        if self.cwd != path {
            self.content_shift = 0;
            if how != Applied::Refresh {
                self.lwd = Some(self.cwd.clone());
            }
        }
        self.cwd = path;
        self.panelized = false;
        self.all = listing.entries;
        self.last_error = None;
        self.marked.clear();
        self.resort();
        self.cursor = 0;
        self.top = 0;
        if let Some(name) = came_from {
            self.select_by_name(&name);
        }
    }

    /// Панелізований список, підготовлений Opsbox (`Panelized::new`).
    pub fn apply_panelize(&mut self, prepared: Panelized) {
        self.cwd = prepared.root;
        self.all = prepared.entries;
        self.panelized = true;
        self.panelize_saved = Some((self.cwd.clone(), prepared.names));
        self.marked.clear();
        self.resort();
        self.cursor = 0;
        self.top = 0;
    }

    /// «Panelize» (`panel_panelize_restore`): корінь і імена останнього
    /// панелізованого списку. Готує їх `prepare_panelize` — у фоні, бо на
    /// сервері кожне ім'я — запит по мережі (I-21.8a).
    pub fn panelize_saved(&self) -> Option<(VfsPath, Vec<OsString>)> {
        self.panelize_saved.clone()
    }

    /// Перечитування того самого каталогу (`dir_list_reload`, B-124):
    /// позначки й курсор лишаються на тих самих іменах, зниклого файла курсор —
    /// на тому самому місці списку, початок вікна — як був (`panel.c:4631`).
    /// Панелізований список перечитує Opsbox (`restat`) — не сюди.
    pub fn refresh(&mut self, listing: Listing) {
        if self.panelized {
            return;
        }
        let marked = self.marked_names();
        let selected = self.selected().map(|e| e.name.clone());
        let (cursor, top) = (self.cursor, self.top);
        // Пораховані Ctl-Space розміри каталогів переживають перечитування,
        // як позначки (I-9.5): той самий каталог — те саме ім'я, inode і час
        // зміни (R-148).
        let sizes: Vec<(std::ffi::OsString, u64, i64, u64)> = self.all.iter().filter_map(|e| e.dir_size.map(|size| (e.name.clone(), e.inode, e.mtime, size))).collect();
        let mut listing = listing;
        if !sizes.is_empty() {
            for entry in listing.entries.iter_mut() {
                if let Some((_, _, _, size)) = sizes.iter().find(|(name, inode, mtime, _)| *name == entry.name && *inode == entry.inode && *mtime == entry.mtime) {
                    Arc::make_mut(entry).dir_size = Some(*size);
                }
            }
        }
        self.apply(listing, Applied::Refresh);
        self.remark(&marked);
        match selected.and_then(|name| self.entries.iter().position(|e| e.name == name)) {
            Some(index) => self.cursor = index,
            None => self.move_to(cursor),
        }
        self.top = top;
        self.fit();
    }

    /// `panel_content_scroll_left`: на знакомісце назад.
    pub fn scroll_left(&mut self) {
        if self.content_shift != 0 {
            self.content_shift = self.content_shift.min(self.max_shift.get()).saturating_sub(1);
        }
    }

    /// `panel_content_scroll_right`: на знакомісце далі, поки якесь ім'я
    /// ще не видно до кінця.
    pub fn scroll_right(&mut self) {
        if self.content_shift == 0 || self.content_shift < self.max_shift.get() {
            self.content_shift += 1;
        }
    }

    /// `panel_content_scroll_home` / `_end`.
    pub fn scroll_edge(&mut self, end: bool) {
        self.content_shift = if end { self.max_shift.get() } else { 0 };
    }

    /// Імена записів панелізованого списку — перечитати їх у фоні
    /// (`restat_panelized`).
    pub fn panelized_names(&self) -> Vec<(OsString, Option<Position>)> {
        self.all.iter().map(|e| (e.name.clone(), e.position.clone())).collect()
    }

    /// Перечитані записи панелізованого списку: позначки й курсор — на
    /// тих самих іменах.
    pub fn set_panelized_entries(&mut self, entries: Vec<Arc<FileEntry>>) {
        let marked = self.marked_names();
        let selected = self.selected().map(entry_key);
        let cursor = self.cursor;
        self.all = entries;
        self.resort();
        self.remark(&marked);
        match selected.and_then(|key| self.entries.iter().position(|e| entry_key(e) == key)) {
            Some(index) => self.cursor = index,
            None => self.move_to(cursor),
        }
    }

    /// Ключі позначених — позначки переживають пересортування й перечитування
    /// лише за іменами: номер рядка після них — уже інший файл.
    fn marked_names(&self) -> HashSet<EntryKey> {
        self.marked
            .iter()
            .filter_map(|&i| self.entries.get(i))
            .map(|e| entry_key(e))
            .collect()
    }

    fn remark(&mut self, names: &HashSet<EntryKey>) {
        self.marked = if names.is_empty() {
            HashSet::new()
        } else {
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.is_parent && names.contains(&entry_key(e)))
                .map(|(i, _)| i)
                .collect()
        };
    }

    /// Пересортування і перефільтрування (I-9.9, I-10.10).
    pub fn resort(&mut self) {
        let selected_key = self.selected().map(entry_key);
        let marked = self.marked_names();
        let (show_hidden, show_backup) = (self.show_hidden, self.show_backup);
        // I-10.10: фільтр застосовується до повного списку, а не до видимого,
        // інакше приховане зникає назавжди.
        let filter = self.filter.clone();
        // Панелізований список — рівно те, що знайдено: ім'я там — шлях,
        // і MC правил прихованих, резервних і маски до нього не застосовує
        // (`handle_path`, `dir.c:588-596`).
        let raw = self.panelized;
        let mut visible: Vec<Arc<FileEntry>> = self
            .all
            .iter()
            .filter(|e| raw || show_hidden || !e.name.as_encoded_bytes().starts_with(b"."))
            // `handle_dirent` (`dir.c:162`): без `show_backups` імена на `~`
            // не показуються.
            .filter(|e| raw || show_backup || !e.name.as_encoded_bytes().ends_with(b"~"))
            // `handle_dirent`: з `Files only` каталоги й симлінки на них
            // лишаються видимими (`dir.c:188`, `link_to_dir`), інакше фільтр
            // діє й на них.
            .filter(|e| {
                raw || filter.as_ref().is_none_or(|mask| {
                    (mask.flags.files_only && e.sorts_as_dir()) || mask.matches(&e.display_name())
                })
            })
            .cloned()
            .collect();

        let sort = self.sort;
        // `dir_list_sort`: без сортування список лишається в порядку читання.
        if sort.field != SortField::Unsorted {
            visible.sort_by(|a, b| compare(a, b, &sort));
        }

        let mut result: Vec<Arc<FileEntry>> = Vec::with_capacity(visible.len() + 1);
        // I-9.9: `..` завжди перший, незалежно від сортування і реверсу. У
        // корені сервера чи іншого хоста `..` теж є: він виводить туди, звідки
        // підключились (`leaves_root`, OP-7.3).
        if self.cwd.parent().is_some() || self.cwd.leaves_root() {
            // `dir_get_dotdot_stat` (`dir.c:199`): у `..` справжній stat
            // батьківського каталогу — звідси його дата в колонці. Лише
            // локально: на сервері це ще один запит на кожне пересортування.
            // У панелізованому списку `..` — від `dir_list_init`, з нульовим stat.
            let meta = self.parent_meta.as_ref().filter(|_| !self.panelized);
            result.push(Arc::new(FileEntry {
                sort_key: b"..".to_vec(),
                extension_key: Vec::new(),
                name: OsString::from(".."),
                parent: Arc::new(self.cwd.clone()),
                kind: EntryKind::Dir,
                size: meta.map_or(0, |m| m.size),
                mode: meta.map_or(0o40755, |m| m.mode),
                nlink: meta.map_or(0, |m| m.nlink),
                uid: meta.map_or(0, |m| m.uid),
                gid: meta.map_or(0, |m| m.gid),
                user: None,
                group: None,
                mtime: meta.map_or(0, |m| m.mtime),
                atime: meta.map_or(0, |m| m.atime),
                ctime: meta.map_or(0, |m| m.ctime),
                inode: meta.map_or(0, |m| m.inode),
                rdev: 0,
                link_target: None,
                stale_link: false,
                link_is_dir: false,
                link_is_exe: false,
                is_parent: true,
                dir_size: None,
                position: None,
            }));
        }
        result.extend(visible);
        self.entries = result;
        // Позначки — за іменами: інакше після сортування чи фільтра вони
        // лягли б на інші файли, і F8 видалив би не ті.
        self.remark(&marked);

        if let Some(key) = selected_key
            && let Some(i) = self.entries.iter().position(|e| entry_key(e) == key)
        {
            self.cursor = i;
        }
        // Запис під курсором міг зникнути (Alt-., фільтр): курсор не за
        // кінцем списку (`panel.c:4664`).
        self.fit();
    }

    /// Ctl-u MC у звичайній гілці (`panelswap`, `layout.c:1266–1279`):
    /// списки міняються вмістом — каталогом, записами, позначками, курсором
    /// і верхом, `lwd` і панелізацією. Сортування, формат, фільтр,
    /// `show_hidden` і історія каталогів лишаються на своєму боці, тож вміст
    /// пересортовується за правилами нового боку: курсор і позначки — за
    /// ключем запису.
    pub fn swap_content(a: &mut FileList, b: &mut FileList) {
        std::mem::swap(&mut a.cwd, &mut b.cwd);
        std::mem::swap(&mut a.content_shift, &mut b.content_shift);
        std::mem::swap(&mut a.all, &mut b.all);
        std::mem::swap(&mut a.entries, &mut b.entries);
        std::mem::swap(&mut a.cursor, &mut b.cursor);
        std::mem::swap(&mut a.top, &mut b.top);
        std::mem::swap(&mut a.marked, &mut b.marked);
        std::mem::swap(&mut a.last_error, &mut b.last_error);
        std::mem::swap(&mut a.lwd, &mut b.lwd);
        std::mem::swap(&mut a.last_failure, &mut b.last_failure);
        std::mem::swap(&mut a.notice, &mut b.notice);
        std::mem::swap(&mut a.free_space, &mut b.free_space);
        std::mem::swap(&mut a.panelized, &mut b.panelized);
        std::mem::swap(&mut a.panelize_saved, &mut b.panelize_saved);
        std::mem::swap(&mut a.parent_meta, &mut b.parent_meta);
        a.resort();
        b.resort();
    }

    pub fn select_by_name(&mut self, name: &OsString) {
        if let Some(i) = self.entries.iter().position(|e| &e.name == name) {
            self.cursor = i;
        }
    }

    /// `move_down` / `move_up` MC (`panel.c:2101`): курсор на рядок. Зі
    /// `scroll_pages` вікно, коли курсор виходить за край, зсувається на пів
    /// сторінки; зі `scroll_center` — на рядок, щойно курсор минув середину
    /// колонки (`panel_current_at_half`). `items` — скільки записів уміщує
    /// панель, `lines` — рядків у колонці.
    pub fn step(&mut self, down: bool, items: usize, lines: usize, scroll: Scroll) {
        if self.entries.is_empty() {
            return;
        }
        let items = items.max(1);
        let lines = lines.max(1) as isize;
        let len = self.entries.len();
        let at_half = |cursor: usize, top: usize| {
            let (cursor, mut top) = (cursor as isize, top as isize);
            if items as isize > lines {
                top += lines * ((cursor - top) / lines);
            }
            cursor - top - lines / 2
        };
        if down {
            if self.cursor + 1 >= len {
                return;
            }
            self.cursor += 1;
            if scroll.pages && self.cursor - self.top.min(self.cursor) == items {
                self.top = (self.top + items / 2).min(len.saturating_sub(items));
            } else if scroll.center && at_half(self.cursor, self.top) > 0 {
                self.top = (self.top + 1).min(len.saturating_sub(items));
            }
        } else {
            if self.cursor == 0 {
                return;
            }
            self.cursor -= 1;
            if scroll.pages && self.cursor < self.top {
                self.top = self.top.saturating_sub(items / 2);
            } else if scroll.center && at_half(self.cursor, self.top) < 0 {
                self.top = self.top.saturating_sub(1);
            }
        }
        self.adjust_top(items);
    }

    /// `next_page` / `prev_page` (`panel.c:2242`, `:2319`): курсор і вікно
    /// разом на сторінку.
    pub fn page(&mut self, down: bool, items: usize) {
        if self.entries.is_empty() {
            return;
        }
        let items = items.max(1) as isize;
        let len = self.entries.len() as isize;
        let (mut top, mut cursor) = (self.top as isize, self.cursor as isize);
        if down {
            if cursor == len - 1 {
                return;
            }
            let mut step = items;
            if top > len - 2 * items {
                step = len - items - top;
            }
            if top + step < 0 {
                step = -top;
            }
            if step == 0 {
                cursor = len - 1;
            } else {
                cursor += step;
            }
            top += step;
        } else {
            if cursor == 0 && top == 0 {
                return;
            }
            let step = items.min(top);
            if step == 0 {
                cursor = 0;
            } else {
                cursor -= step;
            }
            top -= step;
        }
        self.cursor = cursor.clamp(0, len - 1) as usize;
        self.top = top.max(0) as usize;
        self.adjust_top(items as usize);
    }

    /// `panel_move_current` (`panel.c:2170`): курсор на `lines`; якщо він
    /// вийшов за видиме, вікно зсувається на стільки ж. Так ходять `Left` і
    /// `Right` у багатоколонковому форматі.
    pub fn move_lines(&mut self, lines: isize, items: usize) {
        if self.entries.is_empty() {
            return;
        }
        let len = self.entries.len() as isize;
        let cursor = (self.cursor as isize + lines).clamp(0, len - 1);
        let mut top = self.top as isize;
        if cursor - top >= items as isize || cursor - top < 0 {
            top = (top + lines).min(cursor).max(0);
        }
        self.cursor = cursor as usize;
        self.top = top as usize;
        self.adjust_top(items);
    }

    /// `adjust_top_file` (`panel.c:1313`): вікно зсувається якнайменше, щоб
    /// курсор був видний і внизу не лишалося порожнього місця.
    pub fn adjust_top(&mut self, items: usize) {
        self.rows = items.max(1);
        self.fit();
    }

    /// Курсор — на наявному записі, вікно — так, щоб курсор було видно й
    /// унизу не лишалося порожнього місця. Єдине місце, що їх обрізає.
    fn fit(&mut self) {
        let len = self.entries.len();
        self.cursor = self.cursor.min(len.saturating_sub(1));
        let items = self.rows.max(1);
        if len <= items {
            self.top = 0;
            return;
        }
        if self.cursor + 1 > items {
            self.top = self.top.max(self.cursor + 1 - items);
        }
        self.top = self.top.min(len - items).min(self.cursor);
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.entries.is_empty() {
            return;
        }
        let last = self.entries.len() - 1;
        let next = self.cursor as isize + delta;
        self.cursor = next.clamp(0, last as isize) as usize;
    }

    pub fn move_to(&mut self, index: usize) {
        self.cursor = index.min(self.entries.len().saturating_sub(1));
    }

    /// Позначення (I-11.4): позначає і зсуває курсор вниз.
    /// `do_file_mark` для запису під курсором: `..` не позначається.
    /// Курсор не рухається — це справа викликача (`do_mark_file`).
    /// Позначити (`true`) чи зняти позначку з запису під курсором; `..` не
    /// позначається.
    pub fn set_mark(&mut self, mark: bool) {
        if self.selected().is_none_or(|e| e.is_parent) {
            return;
        }
        if mark {
            self.marked.insert(self.cursor);
        } else {
            self.marked.remove(&self.cursor);
        }
    }

    pub fn toggle_mark(&mut self) {
        let Some(entry) = self.selected() else { return };
        if entry.is_parent {
            return;
        }
        if !self.marked.insert(self.cursor) {
            self.marked.remove(&self.cursor);
        }
    }

    pub fn is_marked(&self, index: usize) -> bool {
        self.marked.contains(&index)
    }

    /// Байтів і файлів у позначених (F-1.13). Каталог додає розмір лише
    /// тоді, коли його пораховано (`dir_size_computed` у `do_file_mark`).
    /// Записи з позицією одного файла (`grep -n`) — один файл, як джерела
    /// операції (I-9.5, R-73).
    pub fn marked_totals(&self) -> (u64, usize) {
        let mut seen = std::collections::HashSet::new();
        let (mut bytes, mut files) = (0, 0);
        for entry in self.marked.iter().filter_map(|i| self.entries.get(*i)) {
            if entry.position.is_some() && !seen.insert(entry.path()) {
                continue;
            }
            bytes += if entry.is_dir() { entry.dir_size.unwrap_or(0) } else { entry.size };
            files += 1;
        }
        (bytes, files)
    }

    /// Позначити або зняти позначення за маскою (F-2.7,
    /// `panel_select_unselect_files`).
    pub fn mark_by_mask(&mut self, mask: &Mask, mark: bool) -> usize {
        let mut count = 0;
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.is_parent || (mask.flags.files_only && entry.is_dir()) {
                continue;
            }
            if !mask.matches(&entry.display_name()) {
                continue;
            }
            if mark {
                self.marked.insert(index);
            } else {
                self.marked.remove(&index);
            }
            count += 1;
        }
        count
    }

    /// `compare_dir` (`cmd.c`): позначає файли, яких нема в `other` або які
    /// відрізняються (F-3.26). Каталоги не позначаються; старіша копія —
    /// теж (крім `SizeOnly`).
    /// Записи списку — для порівняння каталогів у фоні.
    pub fn entries_snapshot(&self) -> Vec<Arc<FileEntry>> {
        self.entries.clone()
    }

    /// Позначити саме ці імена (результат порівняння каталогів).
    pub fn mark_names(&mut self, names: &HashSet<OsString>) {
        self.marked = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.is_parent && names.contains(&e.name))
            .map(|(i, _)| i)
            .collect();
    }

    /// Інверсія позначення (F-2.8).
    /// `panel_select_invert_files`: з `reverse_files_only` каталоги не
    /// чіпаються — їхнє позначення лишається як було.
    pub fn invert_marks(&mut self, files_only: bool) {
        let marked = std::mem::take(&mut self.marked);
        self.marked = (0..self.entries.len())
            .filter(|&i| !self.entries[i].is_parent)
            .filter(|&i| {
                if files_only && self.entries[i].is_dir() {
                    marked.contains(&i)
                } else {
                    !marked.contains(&i)
                }
            })
            .collect();
    }

    /// Наступний збіг швидкого пошуку від позиції `from` (F-2.5).
    /// Пошук іде вниз із загортанням.
    /// `do_search` (`panel.c:2715`): шаблон із `*` у кінці як shell-маска на
    /// все ім'я; `,|\{}[]` екрануються, тож працюють лише `*` і `?`.
    pub fn find_next(&self, pattern: &str, from: usize, case_sensitive: bool) -> Option<usize> {
        if pattern.is_empty() || self.entries.is_empty() {
            return None;
        }
        let mut escaped = String::new();
        for c in format!("{pattern}*").chars() {
            if ",|\\{}[]".contains(c) {
                escaped.push('\\');
            }
            escaped.push(c);
        }
        let flags = MaskFlags {
            files_only: false,
            case_sensitive,
            shell_patterns: true,
        };
        let mask = Mask::new(&escaped, flags).ok()?;
        let len = self.entries.len();
        (0..len)
            .map(|offset| (from + offset) % len)
            .find(|index| mask.matches(&self.entries[*index].display_name()))
    }

    /// Розмір каталогу під курсором або всіх позначених (F-2.17).
    /// Рахує викликач у фоні; тут лише запис результату.
    /// Розмір каталогу `path`, порахований у фоні. За шляхом, а не номером
    /// рядка: поки рахувалось, список міг перейти в інший каталог чи
    /// пересортуватись. Запис міняється й у повному списку — інакше
    /// пересортування його б загубило.
    pub fn set_dir_size(&mut self, path: &VfsPath, size: u64) {
        let Some(index) = self.entries.iter().position(|e| e.path() == *path) else {
            return;
        };
        let mut entry = (*self.entries[index]).clone();
        entry.dir_size = Some(size);
        let entry = Arc::new(entry);
        if let Some(slot) = self.all.iter_mut().find(|e| e.path() == *path) {
            *slot = entry.clone();
        }
        self.entries[index] = entry;
        // Сортування за розміром бачить нову суму (`panel_re_sort`,
        // `cmd.c:1259`).
        if self.sort.field == SortField::Size {
            self.resort();
        }
    }

    /// Позиція в історії каталогів.
    pub fn history_position(&self) -> usize {
        self.history_pos
    }

    pub fn history(&self) -> &[VfsPath] {
        &self.history
    }

    /// Історія з валізи (P-10.2): позиція — на останньому записі.
    pub fn set_history(&mut self, history: Vec<VfsPath>) {
        self.history_pos = history.len().saturating_sub(1);
        self.history = history;
    }

    pub fn set_format(&mut self, format: ListFormat) {
        self.format = format;
    }

    pub fn set_filter(&mut self, filter: Option<Mask>) {
        self.filter = filter;
        self.resort();
    }

    /// Ctl-F3…F6 (`panel_set_sort_type_by_id`, `panel.c:3287`): те саме
    /// поле перемикає напрям, нове — бере напрям, що був (R-64). Скидання
    /// напряму — лише клік по заголовку (`set_sort_field`).
    pub fn set_sort_field_key(&mut self, field: SortField) {
        if self.sort.field == field {
            self.sort.reverse = !self.sort.reverse;
        } else {
            self.sort.field = field;
        }
        self.resort();
    }

    pub fn set_sort_field(&mut self, field: SortField) {
        // Повторний вибір того самого поля перемикає напрям, як у MC.
        if self.sort.field == field {
            self.sort.reverse = !self.sort.reverse;
        } else {
            self.sort.field = field;
            self.sort.reverse = false;
        }
        self.resort();
    }

    pub fn set_show_backup(&mut self, show: bool) {
        if self.show_backup != show {
            self.show_backup = show;
            self.resort();
        }
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.resort();
    }
}

/// Порівняння записів — функції `sort_*` з `dir.c`: спершу група
/// (`MY_ISDIR`: каталоги, потім виконувані з `exec_first`, потім решта;
/// з `mix_all_files` груп нема), далі поле, а за рівності — імена.
/// Реверс діє всередині групи, а файли з крапкою завжди перед іншими.
fn compare(a: &Arc<FileEntry>, b: &Arc<FileEntry>, sort: &SortSpec) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let group = |e: &FileEntry| {
        if e.sorts_as_dir() {
            2
        } else if sort.exec_first && e.is_executable() {
            1
        } else {
            0
        }
    };
    if sort.dirs_first {
        let (ga, gb) = (group(a), group(b));
        if ga != gb {
            return gb.cmp(&ga);
        }
    }
    let rev = |o: Ordering| if sort.reverse { o.reverse() } else { o };
    // `compare_by_names` → `key_collate`.
    let by_names = || {
        let (da, db) = (a.name.as_encoded_bytes().starts_with(b"."), b.name.as_encoded_bytes().starts_with(b"."));
        match (da, db) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => rev(if sort.case_sensitive {
                a.name.cmp(&b.name)
            } else {
                a.sort_key.cmp(&b.sort_key).then_with(|| a.name.cmp(&b.name))
            }),
        }
    };
    let field = match sort.field {
        SortField::Unsorted => return Ordering::Equal,
        SortField::Name => return by_names(),
        // `sort_inode` без імен.
        SortField::Inode => return rev(a.inode.cmp(&b.inode)),
        SortField::Version => filevercmp(&a.name.to_string_lossy(), &b.name.to_string_lossy()),
        // Ключ розширення — з урахуванням `case_sensitive`, як `str_create_key
        // (extension, case_sensitive)` MC (`dir.c:382`, R-151).
        SortField::Extension if sort.case_sensitive => {
            let ext = |e: &FileEntry| e.name.to_string_lossy().rsplit_once('.').map(|(_, ext)| ext.to_string()).unwrap_or_default();
            ext(a).cmp(&ext(b))
        }
        SortField::Extension => a.extension_key.cmp(&b.extension_key),
        // Порахований розмір каталогу — його розмір (`st_size` у
        // `single_dirsize_cmd`, `cmd.c:1243`, R-32).
        SortField::Size => a.dir_size.unwrap_or(a.size).cmp(&b.dir_size.unwrap_or(b.size)),
        SortField::MTime => a.mtime.cmp(&b.mtime),
        SortField::ATime => a.atime.cmp(&b.atime),
        SortField::CTime => a.ctime.cmp(&b.ctime),
    };
    match field {
        Ordering::Equal => by_names(),
        other => rev(other),
    }
}

/// `filevercmp` (gnulib): порівняння імен із номерами версій — цифри як
/// числа, суфікси на кшталт `.tar.gz` відкидаються, `~` менше за будь-що.
pub fn filevercmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if a == b {
        return Ordering::Equal;
    }
    // Особливі імена: порожнє, `.`, `..`, приховані.
    let special = |s: &str| match s {
        "" => 0,
        "." => 1,
        ".." => 2,
        _ => 3,
    };
    match special(a).cmp(&special(b)) {
        Ordering::Equal if special(a) < 3 => return Ordering::Equal,
        Ordering::Equal => {}
        other => return other,
    }
    let (ha, hb) = (a.starts_with('.'), b.starts_with('.'));
    if ha != hb {
        return if ha { Ordering::Less } else { Ordering::Greater };
    }
    let (a_body, b_body) = (a.strip_prefix('.').unwrap_or(a), b.strip_prefix('.').unwrap_or(b));
    let (pa, pb) = (file_prefix_len(a_body), file_prefix_len(b_body));
    let result = verrevcmp(&a_body.as_bytes()[..pa], &b_body.as_bytes()[..pb]);
    if result != Ordering::Equal || (pa == a_body.len() && pb == b_body.len()) {
        if result == Ordering::Equal {
            return a.cmp(b);
        }
        return result;
    }
    let result = verrevcmp(a_body.as_bytes(), b_body.as_bytes());
    if result == Ordering::Equal { a.cmp(b) } else { result }
}

/// Довжина імені без суфікса `(\.[A-Za-z~][A-Za-z0-9~]*)*$`.
fn file_prefix_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut prefix = bytes.len();
    let mut i = 0;
    let mut read_alpha = false;
    while i < bytes.len() {
        let c = bytes[i];
        if read_alpha {
            read_alpha = false;
            if !(c.is_ascii_alphabetic() || c == b'~') {
                prefix = bytes.len();
            }
        } else if c == b'.' {
            read_alpha = true;
            if prefix == bytes.len() {
                prefix = i;
            }
        } else if !(c.is_ascii_alphanumeric() || c == b'~') {
            prefix = bytes.len();
        }
        i += 1;
    }
    if read_alpha { bytes.len() } else { prefix }
}

/// `order` з gnulib: `~` < кінець < букви < решта.
fn ver_order(c: Option<u8>) -> i32 {
    match c {
        None => 0,
        Some(c) if c.is_ascii_digit() => 0,
        Some(c) if c.is_ascii_alphabetic() => c as i32,
        Some(b'~') => -1,
        Some(c) => c as i32 + 256,
    }
}

/// `verrevcmp` з gnulib.
fn verrevcmp(s1: &[u8], s2: &[u8]) -> std::cmp::Ordering {
    let (mut i, mut j) = (0, 0);
    while i < s1.len() || j < s2.len() {
        let mut first_diff = 0;
        while (i < s1.len() && !s1[i].is_ascii_digit()) || (j < s2.len() && !s2[j].is_ascii_digit()) {
            let c1 = ver_order(s1.get(i).copied().filter(|c| !c.is_ascii_digit()));
            let c2 = ver_order(s2.get(j).copied().filter(|c| !c.is_ascii_digit()));
            if c1 != c2 {
                return c1.cmp(&c2);
            }
            i += 1;
            j += 1;
        }
        while s1.get(i) == Some(&b'0') {
            i += 1;
        }
        while s2.get(j) == Some(&b'0') {
            j += 1;
        }
        while i < s1.len() && s1[i].is_ascii_digit() && j < s2.len() && s2[j].is_ascii_digit() {
            if first_diff == 0 {
                first_diff = s1[i] as i32 - s2[j] as i32;
            }
            i += 1;
            j += 1;
        }
        if i < s1.len() && s1[i].is_ascii_digit() {
            return std::cmp::Ordering::Greater;
        }
        if j < s2.len() && s2[j].is_ascii_digit() {
            return std::cmp::Ordering::Less;
        }
        if first_diff != 0 {
            return first_diff.cmp(&0);
        }
    }
    std::cmp::Ordering::Equal
}

/// Розмір для колонки панелі (`string_file_size`). Каталог показує свій
/// `st_size`, як усі: `SUB-DIR` — це інше поле, воно живе в mini-status.
pub fn size_column(entry: &FileEntry, width: usize) -> String {
    if entry.is_parent {
        return "UP--DIR".to_string();
    }
    if matches!(entry.kind, EntryKind::BlockDev | EntryKind::CharDev) {
        // Для пристроїв MC показує пару major,minor з `st_rdev` замість
        // розміру (`panel.c:407`); кодування — як `major()`/`minor()` glibc
        // (codeReview261006 #38).
        let rdev = entry.rdev;
        let major = ((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff);
        let minor = (rdev & 0xff) | ((rdev >> 12) & !0xff);
        return format!("{major},{minor}");
    }
    size_trunc(entry.dir_size.unwrap_or(entry.size), width)
}

/// Короткий розмір для mini-status (`string_file_size_brief`): каталог —
/// `SUB-DIR`, симлінк не на каталог — `SYMLINK`.
pub fn size_brief_column(entry: &FileEntry, width: usize) -> String {
    if matches!(entry.kind, EntryKind::Symlink) && !entry.link_is_dir {
        return "SYMLINK".to_string();
    }
    if (entry.is_dir() || entry.link_is_dir) && entry.dir_size.is_none() && !entry.is_parent {
        return "SUB-DIR".to_string();
    }
    size_column(entry, width)
}


/// Розмір у стиснутому вигляді (`148G`, `4096`), не ширший за `width`.
/// Байти на вході — `size_trunc_len (…, units = 0)`.
pub fn size_trunc(bytes: u64, width: usize) -> String {
    size_trunc_len(bytes, width, 0)
}

/// Дослівний `size_trunc_len` (`lib/util.c:401`): `size` уже в одиницях
/// `units` (0 — байти, 1 — кілобайти); поки число не влазить у `len`
/// знакомісць (з суфіксом — у `len - 1` цифр), ділиться на 1024 з
/// округленням до найближчого.
pub fn size_trunc_len(size: u64, len: usize, units: usize) -> String {
    const SUFFIX: [&str; 11] = ["", "K", "M", "G", "T", "P", "E", "Z", "Y", "R", "Q"];
    const SUFFIX_SI: [&str; 11] = ["", "k", "m", "g", "t", "p", "e", "z", "y", "r", "q"];
    let si = kilobyte_si();
    let suffixes = if si { &SUFFIX_SI } else { &SUFFIX };
    let len = match len {
        0 => 9,
        n => n.min(19),
    };
    let units = units.min(SUFFIX.len() - 1);
    let mut size = size;
    // Одиниці, уже поділені на 1024, перераховуються на 1000.
    if si {
        for _ in 0..units {
            let remain = ((size % 125) * 1024) / 1000;
            size = size / 125 * 128 + remain;
        }
    }
    for (j, suffix) in suffixes.iter().enumerate().skip(units) {
        if size == 0 {
            if j == units {
                return "0".into();
            }
            let unit = if j > 1 { suffixes[j - 1] } else { "B" };
            return if len > 1 {
                format!("~{unit}")
            } else {
                unit.into()
            };
        }
        let digits = len - usize::from(j > 0);
        if (size as u128) < 10u128.pow(digits as u32) {
            return format!("{size}{suffix}");
        }
        size = if si { (size + 500) / 1000 } else { (size + 512) >> 10 };
    }
    format!("{size}{}", suffixes[10])
}

static KILOBYTE_SI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `cd_symlinks` («Cd follows links», типово так): шлях панелі логічний, як у
/// shell, — симлінки не розкриваються, `..` веде туди, звідки прийшли.
static CD_FOLLOWS_LINKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_cd_follows_links(follow: bool) {
    CD_FOLLOWS_LINKS.store(follow, std::sync::atomic::Ordering::Relaxed);
}

/// «Cd follows links»: Opsbox читає каталог логічним шляхом, а не справжнім.
pub fn cd_follows_links() -> bool {
    CD_FOLLOWS_LINKS.load(std::sync::atomic::Ordering::Relaxed)
}

/// `.` і `..` без звернення до ФС (`vfs_path_tokens`, `cd_symlinks`).
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

/// Поточний каталог процесу, як його бачить shell: `$PWD`, якщо він вказує
/// туди ж, що й `getcwd` (той розкриває симлінки).
pub fn logical_cwd() -> PathBuf {
    let real = std::env::current_dir().unwrap_or_else(|_| "/".into());
    match std::env::var_os("PWD").map(PathBuf::from) {
        Some(pwd)
            if pwd.is_absolute()
                && pwd.canonicalize().ok().as_deref() == real.canonicalize().ok().as_deref() =>
        {
            normalize(&pwd)
        }
        _ => real,
    }
}

/// `panels_options.kilobyte_si`: розміри в одиницях SI. Прапорець
/// глобальний, як і в MC — його читають усі, хто форматує розміри.
pub fn set_kilobyte_si(si: bool) {
    KILOBYTE_SI.store(si, std::sync::atomic::Ordering::Relaxed);
}

pub fn kilobyte_si() -> bool {
    KILOBYTE_SI.load(std::sync::atomic::Ordering::Relaxed)
}

/// Розмір із роздільниками тисяч і одиницею: `97,166 B`, `28,705,248 KiB`.
/// Відповідник `size_trunc_sep` (`mc/lib/util.c`).
pub fn size_sep(bytes: u64) -> String {
    // Одиниці SI з `kilobyte_si`, частка — округлена (`%.0f` у `size_trunc`),
    // а не відкинута (codeReview261006 WGF #99).
    const BINARY: [(u64, &str); 4] = [(1, "B"), (1024, "KiB"), (1024 * 1024, "MiB"), (1024 * 1024 * 1024, "GiB")];
    const SI: [(u64, &str); 4] = [(1, "B"), (1000, "kB"), (1000 * 1000, "MB"), (1000 * 1000 * 1000, "GB")];
    let steps = if kilobyte_si() { SI } else { BINARY };
    let (divisor, unit) = steps
        .iter()
        .find(|(divisor, _)| bytes / divisor <= 999_999_999)
        .copied()
        .unwrap_or(steps[3]);

    let digits = format!("{:.0}", bytes as f64 / divisor as f64);
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 5);
    for (index, ch) in digits.chars().enumerate() {
        if index != 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.push(' ');
    out.push_str(unit);
    out
}

/// Права у вигляді `-rw-r--r--` із типом файлу попереду (`string_perm` MC,
/// `lib/util.c:522`).
pub fn mode_string(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o040000 => 'd',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o120000 => 'l',
        0o140000 => 's',
        _ => '-',
    };
    perm_string(kind, mode)
}

/// Тип і дев'ять знаків прав; setuid і setgid — `s`/`S` на місці `x`
/// власника й групи, sticky — `t`/`T` на місці `x` інших (`lib/util.c:559`,
/// codeReview261006 #37).
fn perm_string(kind: char, mode: u32) -> String {
    let bit = |mask: u32, ch: char| if mode & mask != 0 { ch } else { '-' };
    let special = |x: char, flag: u32, on: char| match (mode & flag != 0, x) {
        (true, 'x') => on,
        (true, _) => on.to_ascii_uppercase(),
        (false, x) => x,
    };
    [
        kind,
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        special(bit(0o100, 'x'), 0o4000, 's'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        special(bit(0o010, 'x'), 0o2000, 's'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        special(bit(0o001, 'x'), 0o1000, 't'),
    ]
    .iter()
    .collect()
}

/// Права у вигляді `drwxr-xr-x` для формату Long (F-1.6).
pub fn mode_column(entry: &FileEntry) -> String {
    let kind = match entry.kind {
        EntryKind::Dir => 'd',
        EntryKind::Symlink => 'l',
        EntryKind::Fifo => 'p',
        EntryKind::Socket => 's',
        EntryKind::BlockDev => 'b',
        EntryKind::CharDev => 'c',
        EntryKind::File => '-',
    };
    perm_string(kind, entry.mode)
}


/// Як прочитаний каталог стає каталогом панелі (B-124).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Applied {
    /// Перехід: пишеться в історію.
    Visit,
    /// Крок по історії: історія не дописується.
    Replay,
    /// Перечитування того самого каталогу.
    Refresh,
}

/// Що панелі треба знати про хост, на якому лежать файли: підписи, домівка,
/// таблиці власників, права людини. Хост — машина Opsbox, не Pult: факти
/// приходять у рукостисканні (doc/SPEC-zmc.md §30 P-6.1), і панель
/// своєї машини для цього не читає.
#[derive(Clone, Debug, Default)]
pub struct HostFacts {
    pub user: String,
    pub hostname: String,
    /// Домівка як є і, якщо вона за симлінком, справжній шлях.
    pub homes: Vec<PathBuf>,
    pub euid: u32,
    /// Групи людини разом з effective gid.
    pub groups: Vec<u32>,
    pub users: Vec<(u32, String)>,
    pub group_names: Vec<(u32, String)>,
    /// Середовище хоста для `$ЗМІННИХ`: з рукостискання — Opsbox, далі —
    /// змінні Parent shell (SPEC §43.4).
    pub env: Vec<(String, String)>,
}

/// Факти хоста табору з таблицями імен — один примірник на вікно, без
/// глобального стану процесу: вікно може змінити табір (SPEC §36.5). Порожній — до рукостискання: імена — номерами, домівки нема.
#[derive(Debug, Default)]
pub struct Host {
    /// Факти прийшли з рукостискання; порожній `Host` — ще ні.
    known: bool,
    facts: HostFacts,
    user_by_id: std::collections::HashMap<u32, String>,
    group_by_id: std::collections::HashMap<u32, String>,
}

impl Host {
    /// Факти хоста з рукостискання.
    pub fn new(facts: HostFacts) -> Self {
        Host {
            known: true,
            user_by_id: facts.users.iter().cloned().collect(),
            group_by_id: facts.group_names.iter().cloned().collect(),
            facts,
        }
    }

    /// Домівка хоста.
    pub fn home(&self) -> Option<PathBuf> {
        self.facts.homes.first().cloned()
    }

    /// Змінна оточення хоста.
    pub fn env(&self, name: &str) -> Option<String> {
        self.facts.env.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
    }

    /// Імена користувачів хоста для діалогу chown (F-3.23).
    pub fn users(&self) -> Vec<(u32, String)> {
        self.facts.users.clone()
    }

    pub fn groups(&self) -> Vec<(u32, String)> {
        self.facts.group_names.clone()
    }

    /// Ім'я машини табору (заголовок вікна, SPEC pult-opsbox P-13.1).
    pub fn name(&self) -> Option<String> {
        Some(self.facts.hostname.clone()).filter(|name| !name.is_empty())
    }

    /// `користувач@вузол` хоста (`title_path_prepare`, `layout.c`).
    pub fn login_at_host(&self) -> String {
        if self.facts.user.is_empty() {
            self.facts.hostname.clone()
        } else {
            format!("{}@{}", self.facts.user, self.facts.hostname)
        }
    }

    /// Форма з тильдою (SPEC path-forms PF-2.3): домашній каталог хоста — `~`,
    /// як показує шлях MC. Домівка — як є і, якщо вона за симлінком, справжня:
    /// шлях панелі канонізований, а `$HOME` — ні.
    pub fn tilde(&self, path: &VfsPath) -> mc_vfs::Tilde {
        mc_vfs::Tilde::collapse(path, &self.facts.homes)
    }

    /// Обернене до [`Host::tilde`]: `None` — домівки хоста ще не знаємо.
    pub fn untilde(&self, tilde: &mc_vfs::Tilde) -> Option<VfsPath> {
        tilde.expand(self.home().as_deref())
    }

    /// Чия тріада прав стосується людини (`get_user_permissions`,
    /// `utilunix.c:1257`): 0 — власник (або root), 1 — група, 2 — решта.
    /// До рукостискання — решта.
    pub fn permission_class(&self, uid: u32, gid: u32) -> usize {
        if !self.known {
            return 2;
        }
        if uid == self.facts.euid || self.facts.euid == 0 {
            0
        } else if self.facts.groups.contains(&gid) {
            1
        } else {
            2
        }
    }

    /// Ім'я власника за uid; якщо запису нема — сам номер (`get_owner` MC).
    pub fn user_name(&self, uid: u32) -> String {
        self.user_by_id.get(&uid).cloned().unwrap_or_else(|| uid.to_string())
    }

    /// Назва групи за gid; якщо запису нема — сам номер (`get_group` MC).
    pub fn group_name(&self, gid: u32) -> String {
        self.group_by_id.get(&gid).cloned().unwrap_or_else(|| gid.to_string())
    }
}

/// Спосіб порівняння каталогів (`enum CompareMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareMode {
    Quick,
    SizeOnly,
    Thorough,
}

/// Підсумок `compare_dir` у обидва боки за розміром і часом: імена, що
/// позначаються в `a` (`left`) і в `b` (`right`). У режимі Thorough пари
/// однакового розміру вирішує вміст — його порівнює Opsbox
/// (`mc_fileops::compare`, OP-8.1), а не панель: `contents` — що порівняти,
/// `settle` — позначки з відповіддю.
#[derive(Debug, Default)]
pub struct Comparison {
    pub left: HashSet<OsString>,
    pub right: HashSet<OsString>,
    contents: Vec<Unsure>,
}

/// Пара однакового розміру, чию долю вирішує вміст: котрий бік позначити,
/// якщо він різний (новіший чи того самого часу, `cmd.c:259`).
#[derive(Debug)]
struct Unsure {
    name: OsString,
    size: u64,
    left: bool,
    right: bool,
}

impl Comparison {
    /// Пари, чий вміст треба порівняти: ім'я і спільний розмір; кожна — раз
    /// на обидва боки.
    pub fn contents(&self) -> Vec<(OsString, u64)> {
        self.contents.iter().map(|unsure| (unsure.name.clone(), unsure.size)).collect()
    }

    /// Позначки з відповіддю про вміст: `differ` — імена пар, чий вміст різний.
    pub fn settle(mut self, differ: &HashSet<OsString>) -> (HashSet<OsString>, HashSet<OsString>) {
        for unsure in self.contents.into_iter().filter(|unsure| differ.contains(&unsure.name)) {
            if unsure.left {
                self.left.insert(unsure.name.clone());
            }
            if unsure.right {
                self.right.insert(unsure.name);
            }
        }
        (self.left, self.right)
    }
}

/// `compare_dir` у обидва боки (`cmd.c:211`) за розміром і часом. Сусід
/// шукається за іменем через таблицю, а не перебором (100 тисяч на 100
/// тисяч — десять мільярдів порівнянь). Без стану панелей і без читання
/// файлів.
pub fn compare_dirs(a: &[Arc<FileEntry>], b: &[Arc<FileEntry>], mode: CompareMode) -> Comparison {
    // Бік `source` проти `other`: позначені й ті, що вирішує вміст.
    let side = |source: &[Arc<FileEntry>], other: &[Arc<FileEntry>]| {
        let by_name: std::collections::HashMap<&OsString, &FileEntry> =
            other.iter().map(|e| (&e.name, &**e)).collect();
        let (mut marked, mut unsure) = (HashSet::new(), HashSet::new());
        for source in source {
            if source.is_parent || source.is_dir() {
                continue;
            }
            let Some(target) = by_name.get(&source.name) else {
                marked.insert(source.name.clone());
                continue;
            };
            if mode != CompareMode::SizeOnly && source.mtime < target.mtime {
                continue;
            }
            if source.size != target.size {
                marked.insert(source.name.clone());
                continue;
            }
            match mode {
                CompareMode::SizeOnly => {}
                CompareMode::Quick => {
                    if source.mtime > target.mtime {
                        marked.insert(source.name.clone());
                    }
                }
                // Порожні файли однакові без читання (`compare_files`, `cmd.c:175`).
                CompareMode::Thorough if source.size == 0 => {}
                CompareMode::Thorough => {
                    unsure.insert(source.name.clone());
                }
            }
        }
        (marked, unsure)
    };
    let (left, left_unsure) = side(a, b);
    let (right, right_unsure) = side(b, a);
    // Розмір пари спільний — береться з `a`.
    let contents = a
        .iter()
        .filter(|e| left_unsure.contains(&e.name) || right_unsure.contains(&e.name))
        .map(|e| Unsure {
            name: e.name.clone(),
            size: e.size,
            left: left_unsure.contains(&e.name),
            right: right_unsure.contains(&e.name),
        })
        .collect();
    Comparison { left, right, contents }
}

/// Як прокручується панель за курсором (`panels_options`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scroll {
    /// `scroll_pages`: на пів сторінки, коли курсор виходить за край.
    pub pages: bool,
    /// `scroll_center`: курсор тримається посередині.
    pub center: bool,
}

/// Прапорці маски виділення і фільтра (`select_flags_t`, `dir.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskFlags {
    /// `SELECT_FILES_ONLY`: каталоги маска не чіпає.
    pub files_only: bool,
    /// `SELECT_MATCH_CASE`.
    pub case_sensitive: bool,
    /// `SELECT_SHELL_PATTERNS`: shell-патерн, інакше регулярний вираз.
    pub shell_patterns: bool,
}

impl MaskFlags {
    /// `panels_options.select_flags` за замовчуванням (`setup.c:145`).
    pub const SELECT: Self = Self {
        files_only: false,
        case_sensitive: true,
        shell_patterns: true,
    };
    /// `FILE_FILTER_DEFAULT_FLAGS` (`dir.h:35`).
    pub const FILTER: Self = Self {
        files_only: true,
        case_sensitive: true,
        shell_patterns: true,
    };
}

/// Маска виділення чи фільтра (`panel_select_unselect_files_dialog`):
/// shell-патерн перекладається в регулярку і прив'язується до всього імені,
/// регулярка шукається будь-де в імені — як `mc_search` з `is_entire_line`.
#[derive(Debug, Clone)]
pub struct Mask {
    pub text: String,
    pub flags: MaskFlags,
    regex: regex::Regex,
}

impl Mask {
    pub fn new(text: &str, flags: MaskFlags) -> Result<Self, regex::Error> {
        let pattern = if flags.shell_patterns {
            format!("^{}$", glob_to_regex(text))
        } else {
            text.to_string()
        };
        let regex = regex::RegexBuilder::new(&pattern)
            .case_insensitive(!flags.case_sensitive)
            // `G_REGEX_DOTALL`.
            .dot_matches_new_line(true)
            .build()?;
        Ok(Self {
            text: text.to_string(),
            flags,
            regex,
        })
    }

    pub fn matches(&self, name: &str) -> bool {
        self.regex.is_match(name)
    }
}

/// `mc_search__glob_translate_to_regex` (`lib/search/glob.c`): `*` і `?`
/// поза дужками, `{a,b}` — альтернатива, службові знаки регулярки
/// екрануються, решта (включно з `[...]` і `\`) іде як є.
pub fn glob_to_regex(glob: &str) -> String {
    let mut out = String::with_capacity(glob.len() * 2);
    let mut inside_group = false;
    // Знак екранований, якщо перед ним непарна кількість `\`.
    let mut backslashes = 0usize;
    for ch in glob.chars() {
        let not_escaped = backslashes.is_multiple_of(2);
        match ch {
            '*' if not_escaped => out.push_str(if inside_group { ".*" } else { "(.*)" }),
            '?' if not_escaped => out.push_str(if inside_group { "." } else { "(.)" }),
            ',' if not_escaped => out.push(if inside_group { '|' } else { ',' }),
            '{' if not_escaped => {
                out.push('(');
                inside_group = true;
            }
            '}' if not_escaped => {
                out.push(')');
                inside_group = false;
            }
            '+' | '.' | '$' | '(' | ')' | '^' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
        backslashes = if ch == '\\' { backslashes + 1 } else { 0 };
    }
    out
}

pub use mc_vfs::glob_match;

/// Дата у форматі MC: `Sep 19 12:34` для свіжих, `Sep 19  2024` для старих
/// (`file_date`, `lib/timefmt.c`).
pub fn file_date(mtime: i64) -> String {
    file_date_at(mtime, chrono::Local::now().timestamp())
}

/// Час події для рядка стану: сьогодні — `18:40`, інакше `2026-11-17 18:40`
/// (стан індексу lscode, LC-4.3).
pub fn clock_or_date(when: i64) -> String {
    use chrono::{Local, TimeZone};
    let (Some(at), Some(now)) = (Local.timestamp_opt(when, 0).single(), Local.timestamp_opt(Local::now().timestamp(), 0).single()) else {
        return String::new();
    };
    if at.date_naive() == now.date_naive() { at.format("%H:%M").to_string() } else { at.format("%Y-%m-%d %H:%M").to_string() }
}

/// Старший за шість місяців (6 × 30 діб) чи понад годину в майбутньому —
/// з роком, інакше з часом (`lib/timefmt.c:137`, codeReview261006 #36).
fn file_date_at(when: i64, now: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(dt) = Local.timestamp_opt(when, 0).single() else {
        return String::new();
    };
    let old = now > when.saturating_add(6 * 30 * 24 * 60 * 60);
    let future = now < when.saturating_sub(60 * 60);
    if old || future {
        dt.format("%b %e  %Y").to_string()
    } else {
        dt.format("%b %e %H:%M").to_string()
    }
}

/// Колонка дати в списку. У `..` дати немає: MC її не читає.
pub fn mtime_column(entry: &FileEntry) -> String {
    // `..` в архіві й на сервері stat не має — там колонка порожня. У
    // панелізованому списку нульовий stat — це 1970 рік, як у MC.
    if entry.is_parent && entry.mtime == 0 && !entry.parent.is_local() {
        return String::new();
    }
    file_date(entry.mtime)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    /// codeReview261027 R-10: симлінк виконуваний, лише коли виконувана ціль
    /// (`if_link_is_exe`); права самого симлінка `0777` нічого не кажуть.
    #[test]
    fn симлінк_виконуваний_за_ціллю() {
        let mut link = FileEntry::for_test("bashrc", EntryKind::Symlink);
        link.mode = 0o120777;
        assert!(!link.is_executable(), "симлінк на текстовий файл");
        assert_eq!(link.type_char(), '@');
        link.link_is_exe = true;
        assert!(link.is_executable());
        link.link_is_dir = true;
        assert!(!link.is_executable(), "симлінк на каталог — вхід, а не запуск");
    }

    /// 261006 #36, #37, #38: дата за правилом шести місяців, біти s/t,
    /// major,minor з `rdev`.
    #[test]
    fn рядки_mc() {
        let now = 1_760_000_000;
        let day = 24 * 60 * 60;
        assert!(file_date_at(now - 170 * day, now).contains(':'));
        assert!(!file_date_at(now - 190 * day, now).contains(':'));
        assert!(!file_date_at(now + 2 * 60 * 60, now).contains(':'));
        assert_eq!(mode_string(0o104755), "-rwsr-xr-x");
        assert_eq!(mode_string(0o041777), "drwxrwxrwt");
        assert_eq!(mode_string(0o102644), "-rw-r-Sr--");
        let mut dev = FileEntry::for_test("sda", EntryKind::BlockDev);
        dev.rdev = (8 << 8) | 1;
        assert_eq!(size_column(&dev, 7), "8,1");
    }

    #[test]
    fn позиція_з_виводу_grep_і_компілятора() {
        let exists = |name: &str| ["src/a.rs", "b:12"].contains(&name);
        let (name, pos) = split_position("src/a.rs:12:5: error: oops", exists);
        assert_eq!(name, "src/a.rs");
        let pos = pos.unwrap();
        assert_eq!((pos.line, pos.column, pos.text.as_str()), (12, Some(5), " error: oops"));
        let (_, pos) = split_position("src/a.rs:7:let x = 1;", exists);
        let pos = pos.unwrap();
        assert_eq!((pos.line, pos.column, pos.text.as_str()), (7, None, "let x = 1;"));
        // Рядок, що цілком є файлом, — файл (CI-5.3).
        assert_eq!(split_position("b:12", exists), ("b:12".to_string(), None));
        // Не файл перед числом — ім'я як є.
        assert_eq!(split_position("nope:3:x", exists), ("nope:3:x".to_string(), None));
    }

    /// `..` у корені `ops://хост/` і `sftp://` — є, у корені диска — нема
    /// (OP-7.3).
    #[test]
    fn вихід_із_кореня_хоста() {
        let mut list = FileList::new("/");
        let parent_first = |list: &FileList| list.entries().first().is_some_and(|e| e.is_parent);
        assert!(!parent_first(&list));
        for root in ["ops://h/", "sftp://u@h:2222/"] {
            list.cwd = VfsPath::parse(root).unwrap();
            list.resort();
            assert!(parent_first(&list), "{root}");
        }
    }

    fn names_marked(list: &FileList) -> Vec<String> {
        let mut names: Vec<String> = list
            .marked
            .iter()
            .map(|&i| list.entries()[i].display_name())
            .collect();
        names.sort();
        names
    }

    /// Порівняння каталогів: відсутнє в сусіда й інше за вмістом —
    /// позначається; сусід — за іменем, пара для вмісту називається раз.
    #[test]
    fn порівняння_каталогів() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(a.path().join("same"), b"xy").unwrap();
        std::fs::write(b.path().join("same"), b"xy").unwrap();
        std::fs::write(a.path().join("diff"), b"xy").unwrap();
        std::fs::write(b.path().join("diff"), b"xz").unwrap();
        std::fs::write(a.path().join("only"), b"1").unwrap();
        let (la, lb) = (crate::testing::opened(a.path()), crate::testing::opened(b.path()));
        // Однаковий час зміни не гарантований — порівнюємо вміст.
        let compared = compare_dirs(&la.entries_snapshot(), &lb.entries_snapshot(), CompareMode::Thorough);
        // Вміст вирішує Opsbox: панель лише називає пари однакового розміру.
        let mut contents: Vec<_> = compared.contents().into_iter().map(|(name, _)| name).collect();
        contents.sort();
        assert_eq!(contents, [OsString::from("diff"), OsString::from("same")]);
        let (left, right) = compared.settle(&HashSet::from([OsString::from("diff")]));
        assert!(left.contains(&OsString::from("only")));
        assert!(!left.contains(&OsString::from("same")));
        assert!(!right.contains(&OsString::from("same")));
        // Різна пара позначається на новішому боці, того самого часу — на обох.
        assert!(left.contains(&OsString::from("diff")) || right.contains(&OsString::from("diff")));
    }

    /// Ctl-u: вміст іде на інший бік, сортування, фільтр і історія
    /// лишаються; курсор і позначки — на тих самих файлах.
    #[test]
    fn обмін_вмістом_лишає_правила_боку() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for name in ["x1", "y2", ".h"] {
            std::fs::write(a.path().join(name), name).unwrap();
        }
        std::fs::write(b.path().join("only_b"), b"1").unwrap();
        let (mut left, mut right) = (crate::testing::opened(a.path()), crate::testing::opened(b.path()));
        left.set_sort_field(SortField::Name);
        left.toggle_hidden();
        let y2 = left.entries().iter().position(|e| e.name == "y2").unwrap();
        left.cursor = y2;
        left.toggle_mark();
        let (left_history, right_history) = (left.history().to_vec(), right.history().to_vec());
        FileList::swap_content(&mut left, &mut right);
        assert_eq!(left.cwd, VfsPath::Local(b.path().canonicalize().unwrap()));
        assert_eq!(right.cwd, VfsPath::Local(a.path().canonicalize().unwrap()));
        // Схований `.h` на правому боці не видно: `show_hidden` лишився ліворуч.
        assert!(left.show_hidden && !right.show_hidden);
        assert!(!right.entries().iter().any(|e| e.name == ".h"));
        assert_eq!(right.selected().map(|e| e.name.clone()), Some(OsString::from("y2")));
        assert!(right.is_marked(right.cursor));
        assert_eq!((left.history(), right.history()), (&left_history[..], &right_history[..]));
    }

    /// Позначки — за іменами: сортування, фільтр і перечитування не
    /// переносять їх на інші файли (інакше F8 видалив би не ті).
    #[test]
    fn позначки_переживають_сортування_і_перечитування() {
        let dir = tempfile::tempdir().unwrap();
        for (name, size) in [("a", 30), ("b", 10), ("c", 20)] {
            std::fs::write(dir.path().join(name), vec![0u8; size]).unwrap();
        }
        let mut list = crate::testing::opened(dir.path());
        let index = |list: &FileList, name: &str| list.entries().iter().position(|e| e.display_name() == name).unwrap();
        list.move_to(index(&list, "a"));
        list.toggle_mark();
        list.move_to(index(&list, "c"));
        list.toggle_mark();
        list.set_sort_field(SortField::Size);
        assert_eq!(names_marked(&list), ["a", "c"]);
        list.move_to(index(&list, "b"));
        std::fs::write(dir.path().join("d"), b"x").unwrap();
        crate::testing::reread(&mut list);
        assert_eq!(names_marked(&list), ["a", "c"]);
        assert_eq!(list.selected().unwrap().display_name(), "b");
        // Зниклий файл: курсор лишається на тому самому місці списку.
        let at = list.cursor;
        std::fs::remove_file(dir.path().join("b")).unwrap();
        crate::testing::reread(&mut list);
        assert_eq!(list.cursor, at);
    }

    #[test]
    fn символ_типу_за_записом() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("каталог")).unwrap();
        std::fs::write(dir.path().join("файл"), b"x").unwrap();
        std::os::unix::fs::symlink("каталог", dir.path().join("на-каталог")).unwrap();
        std::os::unix::fs::symlink("файл", dir.path().join("на-файл")).unwrap();
        std::os::unix::fs::symlink("нема", dir.path().join("битий")).unwrap();

        let list = crate::testing::opened(dir.path());
        let types: std::collections::HashMap<String, char> = list
            .entries()
            .iter()
            .map(|e| (e.display_name(), e.type_char()))
            .collect();
        assert_eq!(types["каталог"], '/');
        assert_eq!(types["файл"], ' ');
        assert_eq!(types["на-каталог"], '~');
        assert_eq!(types["на-файл"], '@');
        assert_eq!(types["битий"], '!');
    }

    #[test]
    fn симлінк_на_каталог_сортується_серед_каталогів() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("zzz")).unwrap();
        std::fs::write(dir.path().join("aaa"), b"x").unwrap();
        std::os::unix::fs::symlink("zzz", dir.path().join("mmm")).unwrap();

        let list = crate::testing::opened(dir.path());
        let order: Vec<String> = list.entries().iter().map(|e| e.display_name()).collect();
        assert_eq!(order, vec!["..", "mmm", "zzz", "aaa"]);
    }

    #[test]
    fn сортування_враховує_регістр_як_у_mc() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["Cargo.lock", "CLAUDE.md", "dr.md"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let list = crate::testing::opened(dir.path());
        let order: Vec<String> = list.entries().iter().map(|e| e.display_name()).collect();
        assert_eq!(order, vec!["..", "CLAUDE.md", "Cargo.lock", "dr.md"]);
    }

    #[test]
    fn розмір_каталогу_у_списку_не_sub_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("к")).unwrap();
        let list = crate::testing::opened(dir.path());
        let entry = list
            .entries()
            .iter()
            .find(|e| e.display_name() == "к")
            .unwrap();
        // У колонці списку — звичайний розмір, як у `string_file_size`.
        assert_ne!(size_column(entry, 7), "SUB-DIR");
        // У mini-status — `SUB-DIR`, як у `string_file_size_brief`.
        assert_eq!(size_brief_column(entry, 7), "SUB-DIR");
    }

    #[test]
    fn стиснутий_розмір_влазить_у_ширину() {
        assert_eq!(size_trunc(4096, 5), "4096");
        assert_eq!(size_trunc(158_913_789_952, 5), "148G");
        assert_eq!(size_trunc(281_320_357_888, 5), "262G");
        // 513 байтів — це 1K, а не 0K.
        assert_eq!(size_trunc(513, 2), "1K");
    }

    #[test]
    fn розмір_з_роздільниками_тисяч() {
        assert_eq!(size_sep(0), "0 B");
        assert_eq!(size_sep(97_166), "97,166 B");
        assert_eq!(size_sep(999_999_999), "999,999,999 B");
        // Далі MC переходить на KiB.
        assert_eq!(size_sep(29_394_173_952), "28,705,248 KiB");
    }

    fn tmp_with(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for n in names {
            std::fs::write(dir.path().join(n), b"x").unwrap();
        }
        dir
    }

    #[test]
    fn приховані_повертаються_після_повторного_перемикання() {
        let dir = tmp_with(&[".hidden", "visible"]);
        let mut list = crate::testing::opened(dir.path());
        let names = |l: &FileList| {
            l.entries()
                .iter()
                .map(|e| e.display_name())
                .collect::<Vec<_>>()
        };
        assert!(!names(&list).contains(&".hidden".to_string()));
        list.toggle_hidden();
        assert!(names(&list).contains(&".hidden".to_string()));
        list.toggle_hidden();
        assert!(!names(&list).contains(&".hidden".to_string()));
        list.toggle_hidden();
        assert!(names(&list).contains(&".hidden".to_string()), "друге вмикання має знову показати приховані");
    }

    #[test]
    fn каталоги_першими_і_крапка_крапка_зверху() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("zzz_dir")).unwrap();
        std::fs::write(dir.path().join("aaa_file"), b"x").unwrap();
        let list = crate::testing::opened(dir.path());
        let names: Vec<_> = list.entries().iter().map(|e| e.display_name()).collect();
        assert_eq!(names, vec!["..", "zzz_dir", "aaa_file"]);
    }
}

#[cfg(test)]
mod pattern_tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    #[test]
    fn маска_збігається_як_у_shell() {
        assert!(glob_match("*.txt", "нотатки.txt"));
        use std::cmp::Ordering::*;
        assert_eq!(filevercmp("a2", "a10"), Less);
        assert_eq!(filevercmp("a-1.2.tar.gz", "a-1.10.tar.gz"), Less);
        assert_eq!(filevercmp("a~", "a"), Less);
        let mask = Mask::new("*.{rs,md}", MaskFlags::SELECT).unwrap();
        assert!(mask.matches("main.rs") && mask.matches("README.md"));
        assert!(!mask.matches("main.rsx"), "shell-патерн — на все ім'я");
        let mask = Mask::new("*.TXT", MaskFlags { case_sensitive: false, ..MaskFlags::SELECT }).unwrap();
        assert!(mask.matches("a.txt"));
        // Регулярка шукається будь-де в імені, як у MC.
        let regex = MaskFlags { shell_patterns: false, ..MaskFlags::SELECT };
        assert!(Mask::new("ph", regex).unwrap().matches("alpha.txt"));
        assert!(Mask::new("(", regex).is_err());
        assert_eq!(glob_to_regex("a.b*"), "a\\.b(.*)");
        assert!(!glob_match("*.txt", "нотатки.md"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "ac"));
        assert!(glob_match("*", "будь-що"));
        assert!(glob_match("*a*b*", "xxaxxbxx"));
    }

    #[test]
    fn швидкий_пошук_іде_вниз_із_загортанням() {
        let dir = tempfile::tempdir().unwrap();
        for n in ["alpha", "beta", "gamma"] {
            std::fs::write(dir.path().join(n), b"x").unwrap();
        }
        let list = crate::testing::opened(dir.path());
        // 0 = "..", далі alpha, beta, gamma
        assert_eq!(list.find_next("beta", 0, false), Some(2));
        assert_eq!(list.find_next("alpha", 3, false), Some(1), "пошук має загортатись");
        assert_eq!(list.find_next("BETA", 0, true), None, "з регістром — не знайдено");
        assert_eq!(list.find_next("b?ta", 0, false), Some(2), "? — будь-який знак");
    }
}

#[cfg(test)]
mod history_tests {

    #[test]
    fn історія_рухається_назад_і_вперед() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("під");
        std::fs::create_dir(&sub).unwrap();

        let mut list = crate::testing::opened(dir.path());
        let start = list.cwd.clone();
        crate::testing::go(&mut list, &sub);
        assert_eq!(list.cwd, mc_vfs::VfsPath::Local(sub.canonicalize().unwrap()));

        crate::testing::back(&mut list);
        assert_eq!(list.cwd, start);
        crate::testing::forward(&mut list);
        assert_eq!(list.cwd, mc_vfs::VfsPath::Local(sub.canonicalize().unwrap()));
    }
}

#[cfg(test)]
mod came_from_tests {

    /// 261009 #21: будь-який перехід у батька — курсор на каталог, з якого
    /// вийшли, а не лише `..`.
    #[test]
    fn у_батька_курсор_на_старий_каталог() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let mut list = crate::testing::opened(dir.path().join("c"));
        crate::testing::go(&mut list, dir.path());
        assert_eq!(list.selected().map(|e| e.name.clone()), Some("c".into()));
        // Крок історії назад у батька — те саме.
        crate::testing::go(&mut list, &dir.path().join("b"));
        crate::testing::back(&mut list);
        assert_eq!(list.selected().map(|e| e.name.clone()), Some("b".into()));
    }

    /// 261009 #22: позиція переходить на каталог, якого нема.
    #[test]
    fn пропуск_кроку_історії() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        let mut list = crate::testing::opened(dir.path());
        crate::testing::go(&mut list, &dir.path().join("a"));
        list.skip_history(0);
        assert_eq!(list.history_position(), 0);
        assert_eq!(list.cwd, mc_vfs::VfsPath::Local(dir.path().join("a").canonicalize().unwrap()));
    }
}

#[cfg(test)]
mod history_dup_tests {

    #[test]
    fn рух_історією_не_плодить_записів() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("під");
        std::fs::create_dir(&sub).unwrap();
        let mut list = crate::testing::opened(dir.path());
        crate::testing::go(&mut list, &sub);
        let before = list.history().len();
        crate::testing::back(&mut list);
        crate::testing::forward(&mut list);
        assert_eq!(list.history().len(), before, "історія не має рости від навігації нею");
    }
}

#[cfg(test)]
mod path_tests {
    #![allow(clippy::disallowed_methods)]


    #[test]
    fn шлях_збирається_з_батька_і_імені() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("файл"), b"x").unwrap();
        let list = crate::testing::opened(dir.path());
        let entry = list
            .entries()
            .iter()
            .find(|e| e.display_name() == "файл")
            .unwrap();
        assert_eq!(entry.path(), mc_vfs::VfsPath::Local(dir.path().canonicalize().unwrap().join("файл")));
    }

    #[test]
    fn крапка_крапка_веде_в_батьківський_каталог() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("під");
        std::fs::create_dir(&sub).unwrap();
        let list = crate::testing::opened(&sub);
        let parent = list.entries()[0].local_path().unwrap();
        assert!(parent.ends_with(".."), "запис `..` вказує на батьківський");
        assert_eq!(
            parent.canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
    }
}

/// Читання каталогу для тестів — так само, як його читає Opsbox, але в тому
/// самому процесі.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    pub fn read(path: &Path) -> Listing {
        let path = path.canonicalize().unwrap();
        let entries = mc_vfs::block_on(mc_vfs::read_dir(&VfsPath::Local(path.clone()))).unwrap();
        let parent = std::fs::metadata(path.join("..")).ok().map(|m| mc_vfs::local_meta(&m));
        Listing::new(VfsPath::Local(path), entries, parent, None, None)
    }

    pub fn opened(path: impl AsRef<Path>) -> FileList {
        let mut list = FileList::new(path.as_ref());
        go(&mut list, path.as_ref());
        list
    }

    pub fn go(list: &mut FileList, path: &Path) {
        list.open(read(path));
    }

    pub fn reread(list: &mut FileList) {
        let dir = list.cwd.as_local().unwrap().to_path_buf();
        list.refresh(read(&dir));
    }

    pub fn back(list: &mut FileList) {
        let to = list.history_position() - 1;
        let target = list.history_target(to).unwrap();
        list.open_history(to, read(target.as_local().unwrap()));
    }

    pub fn forward(list: &mut FileList) {
        let to = list.history_position() + 1;
        let target = list.history_target(to).unwrap();
        list.open_history(to, read(target.as_local().unwrap()));
    }
}

#[cfg(test)]
mod host_tests {
    use super::*;

    #[test]
    fn empty_host_falls_back() {
        let host = Host::default();
        assert_eq!(host.user_name(1000), "1000");
        assert_eq!(host.permission_class(0, 0), 2);
        let x = VfsPath::Local(PathBuf::from("/home/u/x"));
        assert_eq!(host.tilde(&x).display(), "/home/u/x");
        assert!(host.home().is_none());
        assert_eq!(host.untilde(&mc_vfs::Tilde::Home("x".into())), None);
    }

    #[test]
    fn facts_are_used() {
        let host = Host::new(HostFacts {
            user: "u".into(),
            hostname: "box".into(),
            homes: vec!["/home/u".into()],
            euid: 1000,
            groups: vec![100],
            users: vec![(1000, "u".into())],
            group_names: vec![(100, "users".into())],
            env: vec![("X".into(), "1".into())],
        });
        let x = VfsPath::Local(PathBuf::from("/home/u/x"));
        assert_eq!(host.tilde(&x).display(), "~/x");
        assert_eq!(host.untilde(&host.tilde(&x)), Some(x));
        assert_eq!(host.user_name(1000), "u");
        assert_eq!(host.group_name(100), "users");
        assert_eq!(host.permission_class(1000, 5), 0);
        assert_eq!(host.permission_class(7, 100), 1);
        assert_eq!(host.login_at_host(), "u@box");
        assert_eq!(host.env("X").as_deref(), Some("1"));
    }
}

#[cfg(test)]
mod window_tests {
    #![allow(clippy::disallowed_methods)]

    /// codeReview261006 #14: запис під курсором зник (Alt-.) — курсор на
    /// останньому записі, а не за кінцем.
    #[test]
    fn курсор_не_за_кінцем_після_приховання() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"x").unwrap();
        std::fs::write(dir.path().join(".z"), b"x").unwrap();
        let mut list = crate::testing::opened(dir.path());
        list.show_hidden = true;
        list.resort();
        list.adjust_top(20);
        list.move_to(list.entries().len() - 1);
        list.show_hidden = false;
        list.resort();
        assert!(list.cursor < list.entries().len(), "курсор за кінцем: {} з {}", list.cursor, list.entries().len());
        assert!(list.selected().is_some());
    }

    /// R-19: панелізований список показує все знайдене — ні прихованих, ні
    /// резервних, ні маски фільтра, як `handle_path` у MC.
    #[test]
    fn панелізований_список_без_фільтрів() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", ".z", "b~"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let mut list = crate::testing::opened(dir.path());
        list.show_hidden = false;
        list.show_backup = false;
        list.resort();
        let names = |list: &crate::FileList| list.entries().iter().filter(|e| !e.is_parent).count();
        assert_eq!(names(&list), 1);
        list.panelized = true;
        list.resort();
        assert_eq!(names(&list), 3);
    }

    /// R-73: записи з позицією одного файла — у підсумку позначених один
    /// файл і один його розмір.
    #[test]
    fn підсумок_позначених_за_файлами() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"12345").unwrap();
        std::fs::write(dir.path().join("b"), b"123").unwrap();
        let mut list = crate::testing::opened(dir.path());
        let at = |line| Some(mc_textfile::position::Position { line, column: None, text: String::new() });
        let entries: Vec<_> = [("a", at(1)), ("a", at(7)), ("b", at(2))]
            .into_iter()
            .map(|(name, position)| {
                let mut entry = (*list.entries().iter().find(|e| e.name == name).unwrap().clone()).clone();
                entry.position = position;
                std::sync::Arc::new(entry)
            })
            .collect();
        list.panelized = true;
        list.set_panelized_entries(entries);
        list.invert_marks(true);
        assert_eq!(list.marked_totals(), (8, 2));
    }

    /// 261006 #41: `lwd` — каталог, з якого панель перейшла; перечитування
    /// його не міняє.
    #[test]
    fn попередній_каталог() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("під");
        std::fs::create_dir(&sub).unwrap();
        let mut list = crate::testing::opened(dir.path());
        let start = list.cwd.clone();
        crate::testing::go(&mut list, &sub);
        assert_eq!(list.lwd.as_ref(), Some(&start));
        crate::testing::reread(&mut list);
        assert_eq!(list.lwd.as_ref(), Some(&start));
    }

    /// #34, #35: перечитування не скидає прокрутки й не пише історії.
    #[test]
    fn перечитування_тримає_вікно_й_історію() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..100 {
            std::fs::write(dir.path().join(format!("f{i:03}")), b"x").unwrap();
        }
        let sub = dir.path().join("під");
        std::fs::create_dir(&sub).unwrap();
        let mut list = crate::testing::opened(&sub);
        crate::testing::go(&mut list, dir.path());
        crate::testing::back(&mut list);
        crate::testing::forward(&mut list);
        let (history, position) = (list.history().to_vec(), list.history_position());
        list.adjust_top(10);
        list.move_to(50);
        list.adjust_top(10);
        let (cursor, top) = (list.cursor, list.top);
        crate::testing::reread(&mut list);
        assert_eq!((list.cursor, list.top), (cursor, top));
        assert_eq!(list.history(), &history[..]);
        assert_eq!(list.history_position(), position);
    }
}
