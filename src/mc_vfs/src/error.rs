//! Помилки VFS — типізований перелік, не рядок (I-21.8): діалог помилки
//! вирішує за типом; `Ignore all` діє на всі помилки операції, як MC
//! (SPEC §26.1 «Файлові операції: відхилення від §12», R-165).

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsError {
    NotFound,
    PermissionDenied,
    NotADirectory,
    AlreadyExists,
    CrossDevice,
    /// Провайдер цього не вміє (`Caps`).
    Unsupported,
    /// Операцію скасовано (I-21.7).
    Cancelled,
    /// Підключитися не вдалось; текст — слова `ssh`, ZMC їх не розбирає.
    Connect(String),
    /// Підключенню потрібна людина (`ssh` питав пароль чи довіру до ключа
    /// машини), а питати було нікого: Pult підключається сам, з діалогами.
    ConnectAsks,
    /// Помилка протоколу віддаленої ФС.
    Protocol(String),
    Io(String),
    /// З'єднання з хостом скінчилось (SPEC transitions TS-9.4): один вид
    /// для обриву зв'язку з Opsbox — і вікна, і табору з хостом `ops://`.
    Lost(String),
    /// Службовий процес сесії (Parent shell, Runner) не стартував; текст —
    /// причина для людини (bigjob opsbox-protocol PT-4.1, PT-4.5).
    NotStarted(String),
    /// Шлях об'єкта називає вже іншу сутність (bigjob opsbox-protocol
    /// PT-2.34): дію не зроблено; текст — що саме.
    Changed(String),
    /// Файл більший за межу, яку дав клієнт (PT-2.36, PT-5.9): його розмір у
    /// байтах.
    TooLarge(u64),
    /// Chat відкритий у Claude Code (PT-6.28); текст — для людини.
    Live(String),
}

pub type VfsResult<T> = Result<T, VfsError>;

impl fmt::Display for VfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Тексти — як `unix_error_string` MC для тих самих errno.
        match self {
            VfsError::NotFound => write!(f, "No such file or directory (2)"),
            VfsError::PermissionDenied => write!(f, "Permission denied (13)"),
            VfsError::NotADirectory => write!(f, "Not a directory (20)"),
            VfsError::AlreadyExists => write!(f, "File exists (17)"),
            VfsError::CrossDevice => write!(f, "Invalid cross-device link (18)"),
            VfsError::Unsupported => write!(f, "Operation not supported (95)"),
            VfsError::Cancelled => write!(f, "Operation cancelled"),
            VfsError::ConnectAsks => write!(f, "cannot log in without asking; open the host in a panel to log in"),
            VfsError::TooLarge(size) => write!(f, "File is too large ({size} bytes)"),
            VfsError::Connect(message) | VfsError::Protocol(message) | VfsError::Io(message) | VfsError::Lost(message) | VfsError::NotStarted(message) | VfsError::Changed(message) | VfsError::Live(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for VfsError {}

impl From<std::io::Error> for VfsError {
    fn from(err: std::io::Error) -> Self {
        use std::io::ErrorKind as K;
        // EPERM std теж зводить до `PermissionDenied`, а MC пише «Operation not
        // permitted (1)»: вид — лише для EACCES, решта — текстом errno (R-231).
        if err.raw_os_error() == Some(libc::EPERM) {
            return VfsError::Io(unix_error_string(&err));
        }
        match err.kind() {
            K::NotFound => VfsError::NotFound,
            K::PermissionDenied => VfsError::PermissionDenied,
            K::NotADirectory => VfsError::NotADirectory,
            K::AlreadyExists => VfsError::AlreadyExists,
            K::CrossesDevices => VfsError::CrossDevice,
            K::Unsupported => VfsError::Unsupported,
            _ => VfsError::Io(unix_error_string(&err)),
        }
    }
}

/// `unix_error_string` (`lib/util.c:686`): «`strerror` (`errno`)», як
/// показує MC; помилка без коду ОС — просто її текст (VO-2.7).
pub fn unix_error_string(err: &std::io::Error) -> String {
    match err.raw_os_error() {
        Some(code) => {
            // `Display` дає `<strerror> (os error N)`: відрізаємо свій хвіст.
            let text = err.to_string();
            let text = text.strip_suffix(&format!(" (os error {code})")).unwrap_or(&text).to_string();
            format!("{text} ({code})")
        }
        None => err.to_string(),
    }
}

/// Крок передачі файла, на якому сталася помилка (`copy_file_file`,
/// `file.c`): від нього залежить підпис питання й чий шлях у ньому.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    OpenSource,
    CreateTarget,
    ReadSource,
    WriteTarget,
}

impl Step {
    pub fn format(self) -> &'static str {
        match self {
            Step::OpenSource => "Cannot open source file",
            Step::CreateTarget => "Cannot create target file",
            Step::ReadSource => "Cannot read source file",
            Step::WriteTarget => "Cannot write target file",
        }
    }

    /// Помилка на боці джерела: у питанні — його шлях.
    pub fn on_source(self) -> bool {
        matches!(self, Step::OpenSource | Step::ReadSource)
    }
}

/// Що з ціллю після збою запису (SPEC §45.2). Рішення, що з нею робити,
/// не тут: недописану ціль видаляє лише людина своєю відповіддю.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    /// Запис не почався: ціль не відкривалась на запис, нова не створена.
    Untouched,
    /// Ціль відкрито на запис, і запис обірвався: вона недописана.
    Incomplete,
}

/// Помилка передачі вмісту файла (VO-2.5): крок, на якому вона сталася,
/// і стан цілі.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferError {
    pub step: Step,
    pub error: VfsError,
    pub target: TargetState,
    /// Append відкрив ціль: її розмір і тотожність до дописування — з того
    /// самого дескриптора, у який дописано (`undo_append`).
    pub appended: Option<Anchor>,
}

/// Ціль дописування до запису (codeReview261027 R-01): розмір і тотожність
/// (пристрій, inode), зняті `fstat` з відкритого дескриптора. Відкат Append
/// обрізає лише той самий об'єкт, а не те, що зараз має це ім'я. `id` —
/// `None`, де тотожності нема (SFTP v3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    pub size: u64,
    pub id: Option<(u64, u64)>,
}

impl TransferError {
    /// Ціль недописана.
    pub fn incomplete(&self) -> bool {
        self.target == TargetState::Incomplete
    }
}

impl From<VfsError> for std::io::Error {
    fn from(err: VfsError) -> Self {
        use std::io::ErrorKind as K;
        let kind = match &err {
            VfsError::NotFound => K::NotFound,
            VfsError::PermissionDenied => K::PermissionDenied,
            VfsError::NotADirectory => K::NotADirectory,
            VfsError::AlreadyExists => K::AlreadyExists,
            VfsError::CrossDevice => K::CrossesDevices,
            VfsError::Unsupported => K::Unsupported,
            VfsError::Cancelled => K::Interrupted,
            _ => K::Other,
        };
        std::io::Error::new(kind, err)
    }
}

/// Звіт запису файла на хості (`ByteSink.end`, `abort`; FL-2.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// Ціль відкрито на запис: збій лишив її недописаною.
    pub touched: bool,
    pub written: u64,
    /// Append відкрив ціль: що в ній було до запису (`Anchor`).
    pub appended: Option<Anchor>,
    /// `None` — записано.
    pub error: Option<VfsError>,
    /// Атрибути, що не стали після закриття (`ByteSink.end`, PT-6.16);
    /// порожньо — усі задані стали.
    pub attributes: Vec<crate::AttributeFailure>,
}

/// «Нема — це значення» (archReview261124 Н6): `NotFound` — `None`, решта
/// збоїв лишається помилкою, яку викликач мусить показати, а не звести до
/// «нема». Дія з іменем, яку видно в рев'ю, замість `.ok()` чи `is_ok_and`.
pub trait Found<T> {
    fn found(self) -> Result<Option<T>, VfsError>;
}

impl<T> Found<T> for Result<T, VfsError> {
    fn found(self) -> Result<Option<T>, VfsError> {
        match self {
            Ok(value) => Ok(Some(value)),
            Err(VfsError::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

