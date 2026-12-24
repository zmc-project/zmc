//! Метадані запису — повний набір полів I-9.2, однаковий для всіх
//! провайдерів.

use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileType {
    Dir,
    File,
    Symlink,
    Fifo,
    Socket,
    BlockDev,
    CharDev,
}

/// `stat` чи `lstat` запису.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub file_type: FileType,
    pub size: u64,
    /// Повний `st_mode`: тип і права.
    pub mode: u32,
    pub nlink: u64,
    pub uid: u32,
    pub gid: u32,
    /// Імена власника й групи, якщо їх дав сервер (SFTP): локальні таблиці
    /// для чужих uid брешуть.
    pub user: Option<String>,
    pub group: Option<String>,
    pub mtime: i64,
    pub atime: i64,
    pub ctime: i64,
    pub inode: u64,
    /// Пристрій (`st_dev`): разом з `inode` — тотожність файла (SPEC
    /// §39, VO-2.2); 0 — провайдер не знає.
    pub dev: u64,
    /// Номер спецфайла (`st_rdev`) для `mknod`.
    pub rdev: u64,
    /// Наносекунди часів доступу й зміни.
    pub atime_nsec: u32,
    pub mtime_nsec: u32,
}

/// Відбиток версії файла (SPEC transitions TS-7.1): розмір і час зміни з
/// наносекундами, де провайдер їх дає. SFTP наносекунд не дає — там відбиток
/// посекундний, і це межа протоколу.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub mtime: i64,
    pub nsec: u32,
}

impl Stamp {
    /// Квиток, що не збігається з жодним місцем (SPEC section-write SW-1.4):
    /// записаний розділ уже не під своїм іменем, і наступний запис за ним
    /// відмовить.
    pub const GONE: Stamp = Stamp { size: u64::MAX, mtime: i64::MIN, nsec: u32::MAX };

    pub fn of(meta: &Meta) -> Self {
        Self { size: meta.size, mtime: meta.mtime, nsec: meta.mtime_nsec }
    }

    /// Відбиток локального файла за шляхом; `None` — файла нема.
    pub fn of_file(path: &std::path::Path) -> Option<Self> {
        std::fs::metadata(path).ok().map(|meta| Self::of(&crate::local::meta_of(&meta)))
    }
}

impl Meta {
    pub fn is_dir(&self) -> bool {
        self.file_type == FileType::Dir
    }

    pub fn is_symlink(&self) -> bool {
        self.file_type == FileType::Symlink
    }

    /// Тип за бітами `st_mode` (`S_IFMT`).
    pub fn type_of_mode(mode: u32) -> FileType {
        match mode & 0o170000 {
            0o040000 => FileType::Dir,
            0o120000 => FileType::Symlink,
            0o010000 => FileType::Fifo,
            0o140000 => FileType::Socket,
            0o060000 => FileType::BlockDev,
            0o020000 => FileType::CharDev,
            _ => FileType::File,
        }
    }
}

/// Чи ім'я запису каталогу, що прийшло з іншої машини, можна приєднати до
/// шляху цілі: порожнє, `.`, `..`, з `/` чи нульовим байтом вивело б запис
/// за межі цілі копіювання (I-21.3, N-5.4; CVE-2019-6111 у `scp`).
pub fn is_safe_name(name: &std::ffi::OsStr) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let bytes = name.as_bytes();
    !bytes.is_empty() && bytes != b"." && bytes != b".." && !bytes.contains(&b'/') && !bytes.contains(&0)
}

/// Запис каталогу: `lstat` і, для симлінка, що з ціллю.
#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: OsString,
    pub meta: Meta,
    pub link_target: Option<PathBuf>,
    /// Симлінк на каталог (`link_isdir`).
    pub link_is_dir: bool,
    /// Симлінк, ціль якого не читається.
    pub stale_link: bool,
    /// Симлінк на виконуваний (`if_link_is_exe`, `dir.c:693`): біт виконання
    /// цілі; ціль не читається — так, як у MC.
    pub link_is_exe: bool,
}

/// Що провайдер уміє (I-21.5): діалоги вимикають решту заздалегідь.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Писати можна.
    pub write: bool,
    /// Шлях — справжній локальний: зовнішня програма й subshell можуть у
    /// нього зайти без копії; стабільні симлінки.
    pub local: bool,
    /// `dev` та `inode` справжні: за ними впізнається той самий файл і
    /// жорсткий лінк (VO-2.3).
    pub inodes: bool,
    /// Провайдер уміє створити спецфайл (`mknod`).
    pub special: bool,
    /// uid і gid цього шляху — ті самі, що в цієї машини: власника можна
    /// переносити (SPEC §41.3).
    pub same_ids: bool,
    /// Перейменування замінює наявну ціль, як `rename(2)`; SFTP `rename` —
    /// ні, ціль треба спершу прибрати (archReview261124 Н3).
    pub rename_replaces: bool,
}

/// Часи файла для `set_times`: секунди й наносекунди.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Times {
    pub atime: i64,
    pub atime_nsec: u32,
    pub mtime: i64,
    pub mtime_nsec: u32,
}

impl Times {
    /// Часи доступу й зміни з метаданих.
    pub fn of(meta: &Meta) -> Self {
        Self { atime: meta.atime, atime_nsec: meta.atime_nsec, mtime: meta.mtime, mtime_nsec: meta.mtime_nsec }
    }

    /// Лише секунди.
    pub fn secs(atime: i64, mtime: i64) -> Self {
        Self { atime, mtime, ..Self::default() }
    }
}

/// Атрибути, які ставлять одним викликом (bigjob opsbox-protocol PT-6.15):
/// власник, права, часи — у порядку I-12.23. `None` — не міняти.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attributes {
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    /// Права парою масок: нові — `(старі & and) | or`, як
    /// `mc/src/filemanager/chmod.c:437-438`; точні права — `and` 0.
    pub mode: Option<ModeMasks>,
    pub times: Option<Times>,
}

/// Пара масок прав (`Attributes::mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeMasks {
    pub and: u32,
    pub or: u32,
}

impl ModeMasks {
    /// Точні права `mode` (лише біти `07777`).
    pub fn exact(mode: u32) -> Self {
        Self { and: 0, or: mode & 0o7777 }
    }

    /// Нові права з поточних `old`.
    pub fn apply(&self, old: u32) -> u32 {
        ((old & self.and) | self.or) & 0o7777
    }
}

impl Attributes {
    /// Нічого не задано.
    pub fn is_empty(&self) -> bool {
        self.uid.is_none() && self.gid.is_none() && self.mode.is_none() && self.times.is_none()
    }

    /// Лише часи.
    pub fn times(times: Times) -> Self {
        Self { times: Some(times), ..Self::default() }
    }

    /// Задано власника чи групу.
    pub fn has_owner(&self) -> bool {
        self.uid.is_some() || self.gid.is_some()
    }
}

/// Крок `set_attributes` (PT-6.15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributeStep {
    Owner,
    Mode,
    Times,
}

/// Крок, що не вдався: інші кроки однаково пробувались (VO-5.8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributeFailure {
    pub step: AttributeStep,
    pub error: crate::VfsError,
}

#[cfg(test)]
mod tests {
    use super::is_safe_name;
    use std::ffi::OsStr;

    #[test]
    fn недопустимі_імена_з_іншої_машини() {
        for bad in ["", ".", "..", "../../.bashrc", "/home/u/.ssh/authorized_keys", "a/b", "a\0b"] {
            assert!(!is_safe_name(OsStr::new(bad)), "{bad:?}");
        }
        for good in ["a", ".bashrc", "...", "a..b", "ім'я"] {
            assert!(is_safe_name(OsStr::new(good)), "{good:?}");
        }
    }
}
