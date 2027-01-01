//! Валіза на диску (doc/SPEC-zmc.md §30 розділ 10): каталог валіз,
//! назви, `valise.conf`, поінтери, список валіз цієї машини з валізою за
//! замовчуванням, точка повернення й історії. Формати — conf MC:
//! секції `[Назва]`, рядки `ключ=значення`.

use std::io;
use std::path::{Path, PathBuf};

/// Файли валізи (P-10.2).
pub mod agents;
pub mod store;

pub mod files {
    pub const VALISE_CONF: &str = "valise.conf";
    pub const HISTORY: &str = "history";
    pub const BASH_HISTORY: &str = "bash_history";
    pub const SHELLRC: &str = "shellrc";
    pub const HOTLIST: &str = "hotlist";
    pub const MENU: &str = "menu";
    /// Де зупинився (doc/SPEC-zmc.md §30.17 розділ 3).
    pub const LEFTOFF: &str = "leftoff.conf";
    /// Колишня назва `leftoff.conf`: читається, коли нового ще нема (VL-3.2).
    pub const OLD_LEFTOFF: &str = "return.conf";
}

/// `$XDG_DATA_HOME/zmc`, типово `~/.local/share/zmc`.
fn data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share")
}

/// `$XDG_STATE_HOME/zmc`, типово `~/.local/state/zmc`.
fn state_dir() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", ".local/state")
}

fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var).filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("zmc"),
        None => {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join(fallback).join("zmc")
        }
    }
}

/// Каталог валіз (P-10.1).
pub fn valises_dir() -> mc_paths::PultPath {
    mc_paths::PultPath::new(data_dir().join("valises"))
}

/// Той самий каталог на іншій машині — для команд shell там.
pub const REMOTE_VALISES_DIR: &str = "${XDG_DATA_HOME:-$HOME/.local/share}/zmc/valises";

/// Назва валізи (P-10.1): не порожня, без `/`, `:`, `>` і NUL, не `.`/`..` і
/// не з крапки на початку. `>` — щоб розібрати `ptr->host:valise`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', ':', '>', '\0'])
}

/// Новий ідентифікатор валізи — UUID від ядра.
pub fn new_id() -> io::Result<String> {
    let text = std::fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    Ok(text.trim().to_string())
}

/// Чи рядок схожий на ідентифікатор валізи: лише знаки UUID.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Запис файла цілком: тимчасовий поруч, потім `rename` (P-12.2).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    mc_paths::atomic::write_atomic(path, bytes)
}

/// Файл conf MC: секції з парами в порядку файла. Пари до першої секції —
/// ключі самого файла, секція [`Ini::FILE`]: пишуться першими, без заголовка.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ini {
    sections: Vec<(String, Vec<(String, String)>)>,
}

impl Ini {
    /// Ключі файла — ті, що стоять до першої секції.
    pub const FILE: &str = "";

    pub fn parse(text: &str) -> Self {
        let mut ini = Ini::default();
        let mut current: Option<usize> = None;
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(name) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                // Назва — як є всередині дужок: історія поля `:select_cmd: Select `
                // з пробілом у кінці інакше губилась би (R-149).
                current = Some(ini.section_index(name));
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let at = *current.get_or_insert_with(|| ini.section_index(Self::FILE));
            ini.sections[at].1.push((key.trim().to_string(), value.to_string()));
        }
        ini
    }

    fn section_index(&mut self, name: &str) -> usize {
        match self.sections.iter().position(|(n, _)| n == name) {
            Some(at) => at,
            None => {
                self.sections.push((name.to_string(), Vec::new()));
                self.sections.len() - 1
            }
        }
    }

    pub fn section_names(&self) -> impl Iterator<Item = &str> {
        self.sections.iter().map(|(name, _)| name.as_str())
    }

    pub fn section(&self, name: &str) -> &[(String, String)] {
        self.sections.iter().find(|(n, _)| n == name).map(|(_, pairs)| pairs.as_slice()).unwrap_or(&[])
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.section(section).iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn set(&mut self, section: &str, key: &str, value: impl Into<String>) {
        let at = self.section_index(section);
        let value = value.into();
        let pairs = &mut self.sections[at].1;
        match pairs.iter_mut().find(|(k, _)| k == key) {
            Some(pair) => pair.1 = value,
            None => pairs.push((key.to_string(), value)),
        }
    }

    pub fn set_section(&mut self, section: &str, pairs: Vec<(String, String)>) {
        let at = self.section_index(section);
        self.sections[at].1 = pairs;
    }

    pub fn remove_section(&mut self, section: &str) {
        self.sections.retain(|(n, _)| n != section);
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        let file = self.sections.iter().filter(|(name, _)| name == Self::FILE);
        let named = self.sections.iter().filter(|(name, _)| name != Self::FILE);
        for (index, (name, pairs)) in file.chain(named).enumerate() {
            if index > 0 {
                out.push('\n');
            }
            if name != Self::FILE {
                out.push_str(&format!("[{name}]\n"));
            }
            for (key, value) in pairs {
                out.push_str(&format!("{key}={value}\n"));
            }
        }
        out
    }
}

/// `valise.conf` (P-10.2): ідентифікатор і default camp; порожній default
/// camp — машина, де валіза лежить.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValiseConf {
    pub id: String,
    pub camp: String,
}

impl ValiseConf {
    const SECTION: &str = "Valise";

    pub fn new(camp: &str) -> io::Result<Self> {
        Ok(ValiseConf { id: new_id()?, camp: camp.to_string() })
    }

    pub fn parse(text: &str) -> Option<Self> {
        let ini = Ini::parse(text);
        let id = ini.get(Self::SECTION, "id")?.trim().to_string();
        valid_id(&id).then(|| ValiseConf {
            id,
            camp: ini.get(Self::SECTION, "camp").unwrap_or_default().trim().to_string(),
        })
    }

    pub fn render(&self) -> String {
        let mut ini = Ini::default();
        ini.set(Self::SECTION, "id", self.id.as_str());
        ini.set(Self::SECTION, "camp", self.camp.as_str());
        ini.render()
    }
}

/// Де лежить валіза, названа в каталозі валіз (P-10.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// Каталог валізи на цій машині.
    Local(PathBuf),
    /// Поінтер `machine:name` на валізу іншої машини.
    Remote { machine: String, name: String },
}

/// Ціль поінтера `host:валіза`: двокрапка до першого `/` означає хост.
pub fn remote_target(target: &str) -> Option<(String, String)> {
    let head = target.split('/').next().unwrap_or_default();
    let (machine, name) = target.split_once(':')?;
    (machine.len() < head.len() && !machine.is_empty() && valid_name(name)).then(|| (machine.to_string(), name.to_string()))
}

/// Валіза за назвою в каталозі валіз `dir`: каталог — валіза, симлінк
/// `host:валіза` — поінтер; будь-що інше валізою не є. Помилка — текст для
/// людини.
pub fn locate_in(dir: &Path, name: &str) -> Result<Place, String> {
    if !valid_name(name) {
        return Err(format!("Bad valise name \"{name}\""));
    }
    let path = dir.join(name);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| format!("There is no valise \"{name}\""))?;
    if meta.is_dir() {
        return Ok(Place::Local(path));
    }
    let target = meta
        .file_type()
        .is_symlink()
        .then(|| std::fs::read_link(&path).ok())
        .flatten()
        .map(|target| target.to_string_lossy().into_owned());
    match target.as_deref().and_then(remote_target) {
        Some((machine, name)) => Ok(Place::Remote { machine, name }),
        None => Err(format!("\"{name}\" is not a valise")),
    }
}

/// Валіза за назвою в каталозі валіз цієї машини.
pub fn locate(name: &str) -> Result<Place, String> {
    locate_in(valises_dir().fs_path(), name)
}

/// Нова валіза в каталозі `dir`: `valise.conf` з новим ідентифікатором і
/// default camp, далі — початкові файли `seed`.
pub fn create_in(dir: &Path, name: &str, camp: &str, seed: &[(&str, Vec<u8>)]) -> io::Result<PathBuf> {
    if !valid_name(name) {
        return Err(io::Error::other(format!("Bad valise name \"{name}\"")));
    }
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    std::fs::create_dir(&path)?;
    mc_paths::atomic::write_atomic(&path.join(files::VALISE_CONF), ValiseConf::new(camp)?.render().as_bytes())?;
    for (file, bytes) in seed {
        mc_paths::atomic::write_atomic(&path.join(file), bytes)?;
    }
    Ok(path)
}

/// Поінтер `ptr` на `machine:name` у каталозі `dir`.
pub fn create_pointer_in(dir: &Path, ptr: &str, machine: &str, name: &str) -> io::Result<()> {
    if !valid_name(ptr) || !valid_name(name) || machine.is_empty() || machine.contains('/') {
        return Err(io::Error::other(format!("Bad valise pointer \"{ptr}->{machine}:{name}\"")));
    }
    std::fs::create_dir_all(dir)?;
    std::os::unix::fs::symlink(format!("{machine}:{name}"), dir.join(ptr))
}

/// Що створити з назви в піддіалозі New діалогу валіз (P-13.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewValise {
    /// `valise` чи `host:valise` — валіза тут, default camp `camp`.
    Local { name: String, camp: String },
    /// `ptr->host:valise` — поінтер на валізу машини `machine`.
    Pointer { ptr: String, machine: String, name: String },
}

impl NewValise {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let bad = || format!("Bad valise name \"{text}\"");
        if let Some((ptr, target)) = text.split_once("->") {
            let (ptr, target) = (ptr.trim(), target.trim());
            let (machine, name) = target.split_once(':').ok_or_else(bad)?;
            let (machine, name) = (machine.trim(), name.trim());
            if !valid_name(ptr) || !valid_name(name) || machine.is_empty() || machine.contains('/') {
                return Err(bad());
            }
            return Ok(NewValise::Pointer { ptr: ptr.into(), machine: machine.into(), name: name.into() });
        }
        // Назва — за останньою двокрапкою: у назві її не буває (P-10.1), а
        // адреса табору буває з портом чи IPv6 (PF-6.2, R-107).
        let (camp, name) = match text.rsplit_once(':') {
            Some((camp, name)) => (camp.trim(), name.trim()),
            None => ("", text),
        };
        if !valid_name(name) || camp.contains('/') {
            return Err(bad());
        }
        Ok(NewValise::Local { name: name.into(), camp: camp.into() })
    }

    /// Назва запису в каталозі валіз.
    pub fn entry(&self) -> &str {
        match self {
            NewValise::Local { name, .. } => name,
            NewValise::Pointer { ptr, .. } => ptr,
        }
    }
}

/// Запис каталогу валіз.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// Ціль симлінка, якщо запис — симлінк.
    pub pointer: Option<String>,
}

/// Файли запису `entry` каталогу `dir` на цій машині: сама валіза, а для
/// поінтера — кеш його оригіналу. `None` — ціль поінтера не розбирається.
fn store_of(dir: &Path, entry: &Entry) -> Option<store::Store> {
    match entry.pointer.as_deref() {
        Some(target) => remote_target(target).map(|(machine, name)| store::Store::cache(&machine, &name)),
        None => Some(store::Store::local(dir.join(&entry.name))),
    }
}

/// Конфіг валізи запису `entry` каталогу `dir`; нечитаний чи поінтер, якого
/// ще не відкривали, — `None` (OP-8.2: валізи на диску читає лише
/// `mc_valise`; ідентифікатор і default camp поінтера — в кеші, R-239).
pub fn read_conf(dir: &Path, entry: &Entry) -> Option<ValiseConf> {
    let bytes = store_of(dir, entry)?.read(files::VALISE_CONF).ok().flatten()?;
    ValiseConf::parse(&String::from_utf8_lossy(&bytes))
}

/// Проєкти валізи запису `entry` каталогу `dir` (A-7.2) — лише з диска цієї
/// машини, без мережі; `None` — поінтера ще не відкривали, і що в ньому,
/// невідомо.
pub fn read_projects(dir: &Path, entry: &Entry) -> Option<Vec<agents::Project>> {
    let store = store_of(dir, entry).filter(|store| store.dir().is_dir())?;
    let bytes = store.read(agents::PROJECTS).ok().flatten().unwrap_or_default();
    Some(agents::parse_projects(&String::from_utf8_lossy(&bytes)))
}

/// Перейменувати валізу чи поінтер `old` каталогу `dir` на `new`: назва
/// мусить бути правильною й вільною. Помилка — текст для людини.
pub fn rename(dir: &Path, old: &str, new: &str) -> Result<(), String> {
    if !valid_name(new) {
        return Err(format!("Bad valise name \"{new}\""));
    }
    if std::fs::symlink_metadata(dir.join(new)).is_ok() {
        return Err(format!("Valise \"{new}\" already exists"));
    }
    std::fs::rename(dir.join(old), dir.join(new)).map_err(|err| format!("Cannot rename valise {old}\n{err}"))
}

/// Видалити валізу `name` каталогу `dir`: поінтер — лише симлінк, як `rm`;
/// валіза — каталог цілком.
pub fn remove(dir: &Path, name: &str) -> Result<(), String> {
    let path = dir.join(name);
    let removed = match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::remove_file(&path),
        Ok(_) => std::fs::remove_dir_all(&path),
        Err(err) => Err(err),
    };
    removed.map_err(|err| format!("Cannot remove valise {name}\n{err}"))
}

/// Валізи й поінтери каталогу `dir`, за назвою.
pub fn list_in(dir: &Path) -> Vec<Entry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut list: Vec<Entry> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            if !valid_name(&name) {
                return None;
            }
            let kind = entry.file_type().ok()?;
            if kind.is_dir() {
                return Some(Entry { name, pointer: None });
            }
            kind.is_symlink().then(|| {
                let target = std::fs::read_link(entry.path()).map(|t| t.to_string_lossy().into_owned()).unwrap_or_default();
                Entry { name, pointer: Some(target) }
            })
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

/// Список валіз цієї машини (P-10.6): коли кожну відкривали звідси, чи
/// поінтер мертвий і яка валіза за замовчуванням.
/// `$XDG_STATE_HOME/zmc/valise-list.conf`: `[Default]` і `[valise:НАЗВА]`
/// на валізу — двокрапки в назві не буває, тож секції не сплутати.
#[derive(Clone, Debug, Default)]
pub struct ValiseList {
    ini: Ini,
    /// Файл є, але не прочитався: запис поверх нього стер би список
    /// (archReview261124 Н6).
    unreadable: Option<String>,
}

impl ValiseList {
    pub fn path() -> PathBuf {
        state_dir().join("valise-list.conf")
    }

    pub fn load() -> Self {
        match std::fs::read_to_string(Self::path()) {
            Ok(text) => ValiseList { ini: Ini::parse(&text), unreadable: None },
            Err(err) if err.kind() == io::ErrorKind::NotFound => ValiseList::default(),
            Err(err) => ValiseList { ini: Ini::default(), unreadable: Some(err.to_string()) },
        }
    }

    pub fn save(&self) -> io::Result<()> {
        if let Some(err) = &self.unreadable {
            return Err(io::Error::other(format!("{} could not be read ({err}), not overwritten", Self::path().display())));
        }
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_atomic(&path, self.ini.render().as_bytes())
    }

    fn section(name: &str) -> String {
        format!("valise:{name}")
    }

    /// Валізу щойно відкрито: час — зараз, позначка мертвого — геть.
    pub fn opened(&mut self, name: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let section = Self::section(name);
        self.ini.set(&section, "opened", now.to_string());
        self.ini.set(&section, "dead", "0");
    }

    /// Поінтер не вдалося відкрити.
    pub fn mark_dead(&mut self, name: &str) {
        self.ini.set(&Self::section(name), "dead", "1");
    }

    pub fn is_dead(&self, name: &str) -> bool {
        self.ini.get(&Self::section(name), "dead") == Some("1")
    }

    pub fn last_opened(&self, name: &str) -> u64 {
        self.ini.get(&Self::section(name), "opened").and_then(|v| v.parse().ok()).unwrap_or(0)
    }

    /// Назви за останнім відкриттям, новіші першими; ніколи не відкриті — за
    /// назвою в кінці.
    pub fn order(&self, names: &mut [String]) {
        names.sort_by(|a, b| self.last_opened(b).cmp(&self.last_opened(a)).then_with(|| a.cmp(b)));
    }

    /// Валіза за замовчуванням (P-10.6).
    pub fn default_valise(&self) -> Option<&str> {
        self.ini.get("Default", "valise").filter(|name| !name.is_empty())
    }

    pub fn set_default(&mut self, name: Option<&str>) {
        self.ini.set("Default", "valise", name.unwrap_or_default());
    }

    /// Валізу перейменовано: її рядки — під новою назвою.
    pub fn rename(&mut self, old: &str, new: &str) {
        let pairs = self.ini.section(&Self::section(old)).to_vec();
        self.ini.remove_section(&Self::section(old));
        self.ini.set_section(&Self::section(new), pairs);
        if self.default_valise() == Some(old) {
            self.set_default(Some(new));
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.ini.remove_section(&Self::section(name));
        if self.default_valise() == Some(name) {
            self.set_default(None);
        }
    }
}

/// Панель у точці повернення (P-10.3). Значення — текстом: що вони
/// означають, знає інтерфейс.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelPoint {
    /// Каталог — оборотна форма шляху VFS (SPEC path-forms PF-1.2): форма
    /// для показу сюди не лізе.
    pub dir: mc_paths::stored::Stored,
    pub mode: String,
    pub format: String,
    pub sort: String,
    pub reverse: bool,
    /// Прапорці сортування, як у панельній секції MC (`case_sensitive`,
    /// `exec_first`); `None` — у файлі не сказано, типове знає інтерфейс.
    pub case_sensitive: Option<bool>,
    pub exec_first: Option<bool>,
    /// Ім'я під курсором.
    pub current: String,
}

/// Точка повернення — `leftoff.conf` (P-10.3, doc/SPEC-zmc.md §30.17 розділ 3):
/// плоский файл ключів, без секцій (bigjob screen-cache EK-6.1). Відкритих
/// файлів leftoff не тримає ні в якому вигляді: вони — у списку сесії.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReturnPoint {
    /// Поточний проєкт вікна (doc/SPEC-zmc.md PJ-1.6); порожньо — поточного
    /// нема.
    pub project: String,
    pub right_active: bool,
    pub panels: [PanelPoint; 2],
    /// Де людина була — лише в точці повернення сесії (EK-6.2): `panels`,
    /// `file:<пункт списку>`, `run:<номер Run>`, `log`; порожньо — не сказано.
    pub screen: String,
}

impl ReturnPoint {
    const SIDES: [&str; 2] = ["left", "right"];
    /// Секція, у якій лежали ключі панелей до EK-6.1: старий файл теж
    /// читається.
    const OLD_PANELS: &str = "Panels";

    pub fn parse(text: &str) -> Self {
        let ini = Ini::parse(text);
        let get = |key: &str| ini.get(Ini::FILE, key).or_else(|| ini.get(Self::OLD_PANELS, key)).unwrap_or_default().to_string();
        let flag = |key: &str| match get(key).as_str() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        };
        let panel = |side: &str| PanelPoint {
            dir: mc_paths::stored::Stored::read(get(&format!("{side}_dir"))),
            mode: get(&format!("{side}_mode")),
            format: get(&format!("{side}_format")),
            sort: get(&format!("{side}_sort")),
            reverse: get(&format!("{side}_reverse")) == "1",
            case_sensitive: flag(&format!("{side}_case_sensitive")),
            exec_first: flag(&format!("{side}_exec_first")),
            current: get(&format!("{side}_current")),
        };
        ReturnPoint {
            project: get("project").trim().to_string(),
            right_active: get("active") == "right",
            panels: [panel(Self::SIDES[0]), panel(Self::SIDES[1])],
            screen: get("screen"),
        }
    }

    /// Текст `leftoff.conf`: без рядка `screen=`.
    pub fn render(&self) -> String {
        self.render_ini(false)
    }

    /// Текст точки повернення сесії: з рядком `screen=` (EK-6.2).
    pub fn render_session(&self) -> String {
        self.render_ini(true)
    }

    fn render_ini(&self, screen: bool) -> String {
        let mut ini = Ini::default();
        if !self.project.is_empty() {
            ini.set(Ini::FILE, "project", self.project.as_str());
        }
        ini.set(Ini::FILE, "active", if self.right_active { "right" } else { "left" });
        for (side, panel) in Self::SIDES.iter().zip(&self.panels) {
            ini.set(Ini::FILE, &format!("{side}_dir"), panel.dir.as_str());
            ini.set(Ini::FILE, &format!("{side}_mode"), panel.mode.as_str());
            ini.set(Ini::FILE, &format!("{side}_format"), panel.format.as_str());
            ini.set(Ini::FILE, &format!("{side}_sort"), panel.sort.as_str());
            ini.set(Ini::FILE, &format!("{side}_reverse"), if panel.reverse { "1" } else { "0" });
            for (key, flag) in [("case_sensitive", panel.case_sensitive), ("exec_first", panel.exec_first)] {
                if let Some(flag) = flag {
                    ini.set(Ini::FILE, &format!("{side}_{key}"), if flag { "1" } else { "0" });
                }
            }
            ini.set(Ini::FILE, &format!("{side}_current"), panel.current.as_str());
        }
        if screen && !self.screen.is_empty() {
            ini.set(Ini::FILE, "screen", self.screen.as_str());
        }
        ini.render()
    }
}

/// Файл `history` валізи (P-10.2): секція на поле, рядки `N=значення`,
/// як `history` MC.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    ini: Ini,
}

impl History {
    /// Історії каталогів панелей — назви секцій MC (`panel.c:4524`). Закриті:
    /// каталог пишеться лише [`History::push_dir`] оборотною формою (PF-1.2).
    const DIRS: [&str; 2] = ["Dir Hist left", "Dir Hist right"];
    /// Хости Move camp (P-13.5).
    pub const MOVE_CAMP: &str = "Move camp";
    /// Скільки записів тримає поле (`num_history_items_recorded` MC).
    pub const LIMIT: usize = 60;

    pub fn parse(text: &str) -> Self {
        History { ini: Ini::parse(text) }
    }

    pub fn get(&self, field: &str) -> Vec<String> {
        self.ini.section(field).iter().map(|(_, value)| value.clone()).collect()
    }

    /// Поле цілком, обрізане до останніх `LIMIT` записів.
    pub fn set(&mut self, field: &str, values: &[String]) {
        let start = values.len().saturating_sub(Self::LIMIT);
        let pairs = values[start..].iter().enumerate().map(|(index, value)| (index.to_string(), value.clone())).collect();
        self.ini.set_section(field, pairs);
    }

    /// Новий запис поля: останнім, давніший такий самий зникає
    /// (`list_append_unique`).
    pub fn push(&mut self, field: &str, value: &str) {
        let mut values = self.get(field);
        values.retain(|v| v != value);
        values.push(value.to_string());
        self.set(field, &values);
    }

    /// Історія каталогів панелі `side` (0 — ліва, 1 — права).
    pub fn dirs(&self, side: usize) -> Vec<mc_paths::stored::Stored> {
        Self::DIRS.get(side).map(|field| self.get(field).into_iter().map(mc_paths::stored::Stored::read).collect()).unwrap_or_default()
    }

    /// Новий каталог в історії панелі `side`, як [`History::push`].
    pub fn push_dir(&mut self, side: usize, dir: &mc_paths::stored::Stored) {
        if let Some(field) = Self::DIRS.get(side) {
            self.push(field, dir.as_str());
        }
    }

    pub fn render(&self) -> String {
        self.ini.render()
    }
}

#[cfg(test)]
mod tests {
    // Тести готують файли валізи самі.
    #![allow(clippy::disallowed_methods)]
    use super::*;

    /// A-7.2: проєкти валізи — з її каталогу; без `projects.conf` їх нема, а
    /// поінтер, якого не відкривали, каже «невідомо», а не «нема».
    #[test]
    fn projects_of_entries() {
        let dir = tempfile::tempdir().unwrap();
        let entry = |name: &str, pointer: Option<&str>| Entry { name: name.into(), pointer: pointer.map(Into::into) };
        std::fs::create_dir(dir.path().join("work")).unwrap();
        assert_eq!(read_projects(dir.path(), &entry("work", None)).map(|projects| projects.len()), Some(0));
        std::fs::write(dir.path().join("work").join(agents::PROJECTS), "one; /srv/one; \ntwo; ; \n").unwrap();
        let names: Vec<String> = read_projects(dir.path(), &entry("work", None)).unwrap().into_iter().map(|project| project.name).collect();
        assert_eq!(names, ["one", "two"]);
        assert!(read_projects(dir.path(), &entry("away", Some("no-such-host-b229:valise"))).is_none());
    }

    /// OP-8.2: перейменування в зайняту назву — відмова; видалення поінтера
    /// лишає валізу, на яку він вів.
    #[test]
    fn перейменування_й_видалення_валіз() {
        let dir = tempfile::tempdir().unwrap();
        create_in(dir.path(), "a", "", &[]).unwrap();
        create_in(dir.path(), "b", "", &[]).unwrap();
        std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("ptr")).unwrap();
        assert!(rename(dir.path(), "a", "b").unwrap_err().contains("already exists"));
        assert!(rename(dir.path(), "a", "bad/name").is_err());
        rename(dir.path(), "b", "c").unwrap();
        remove(dir.path(), "ptr").unwrap();
        assert!(dir.path().join("a").is_dir(), "поінтер — лише симлінк");
        remove(dir.path(), "c").unwrap();
        assert!(!dir.path().join("c").exists());
        let entry = list_in(dir.path()).into_iter().find(|entry| entry.name == "a").unwrap();
        assert!(read_conf(dir.path(), &entry).is_some());
    }

    #[test]
    fn назви() {
        assert!(valid_name("myproject"));
        assert!(valid_name("my valise"));
        for bad in ["", ".", "..", ".hidden", "a/b", "host:x", "a>b", "a\0b"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn ціль_поінтера() {
        assert_eq!(remote_target("workpc:myproject"), Some(("workpc".into(), "myproject".into())));
        assert_eq!(remote_target("user@host:x"), Some(("user@host".into(), "x".into())));
        assert_eq!(remote_target("../dir:x/y"), None);
        assert_eq!(remote_target("myproject"), None);
    }

    #[test]
    fn valise_conf() {
        let conf = ValiseConf { id: "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".into(), camp: "stand".into() };
        assert_eq!(ValiseConf::parse(&conf.render()), Some(conf));
        assert_eq!(ValiseConf::parse("[Valise]\nid=../x\n"), None);
    }

    #[test]
    fn поінтери() {
        let dir = tempfile::tempdir().unwrap();
        let valises = dir.path();
        create_in(valises, "real", "", &[]).unwrap();
        std::os::unix::fs::symlink("real", valises.join("link")).unwrap();
        create_pointer_in(valises, "far", "pc", "work").unwrap();
        assert_eq!(locate_in(valises, "real"), Ok(Place::Local(valises.join("real"))));
        assert!(locate_in(valises, "link").is_err());
        assert_eq!(locate_in(valises, "far"), Ok(Place::Remote { machine: "pc".into(), name: "work".into() }));
        assert!(locate_in(valises, "none").is_err());
        let names: Vec<String> = list_in(valises).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["far", "link", "real"]);
    }

    #[test]
    fn рядок_filter_new() {
        assert_eq!(NewValise::parse("work"), Ok(NewValise::Local { name: "work".into(), camp: String::new() }));
        assert_eq!(NewValise::parse("stend:testing"), Ok(NewValise::Local { name: "testing".into(), camp: "stend".into() }));
        // R-107: адреса табору з портом і IPv6.
        assert_eq!(NewValise::parse("stend:2222:testing"), Ok(NewValise::Local { name: "testing".into(), camp: "stend:2222".into() }));
        assert_eq!(NewValise::parse("[::1]:22:t"), Ok(NewValise::Local { name: "t".into(), camp: "[::1]:22".into() }));
        assert_eq!(
            NewValise::parse("testing->homepc:testing"),
            Ok(NewValise::Pointer { ptr: "testing".into(), machine: "homepc".into(), name: "testing".into() })
        );
        assert!(NewValise::parse("a->b").is_err());
        assert!(NewValise::parse("").is_err());
    }

    #[test]
    fn список_і_валіза_за_замовчуванням() {
        let mut list = ValiseList::default();
        list.opened("a");
        list.set_default(Some("a"));
        list.rename("a", "b");
        assert_eq!(list.default_valise(), Some("b"));
        assert!(list.last_opened("b") > 0);
        list.remove("b");
        assert_eq!(list.default_valise(), None);
    }

    #[test]
    fn точка_повернення() {
        let mut point = ReturnPoint { right_active: true, ..Default::default() };
        point.panels[0] = PanelPoint {
            dir: mc_paths::stored::Stored::read("/home/x"),
            mode: "listing".into(),
            format: "full".into(),
            sort: "name".into(),
            reverse: true,
            case_sensitive: Some(false),
            exec_first: Some(true),
            current: "a=b.txt".into(),
        };
        assert_eq!(ReturnPoint::parse(&point.render()), point);
        // Плоский файл, проєкт — першим (PJ-1.6, EK-6.1).
        point.project = "zmc".into();
        let text = point.render();
        assert!(text.starts_with("project=zmc\nactive=right\nleft_dir=/home/x\n"), "{text}");
        assert!(!text.contains('['), "секцій нема: {text}");
        assert_eq!(ReturnPoint::parse(&text), point);
        // Записаний раніше, без рядка, — поточного нема.
        assert_eq!(ReturnPoint::parse("active=right\n").project, "");
        // Де людина була — лише в точці сесії (EK-6.2).
        point.screen = "file:3".into();
        assert!(!point.render().contains("screen="));
        assert_eq!(ReturnPoint::parse(&point.render_session()), point);
    }

    /// Старий `leftoff.conf` із секціями читається: панелі — з `[Panels]`,
    /// `[Screens]` пропускається (EK-6.1).
    #[test]
    fn стара_точка_повернення() {
        let old = "project=zmc\n\n[Panels]\nactive=right\nleft_dir=/a\nleft_reverse=1\n\n[Screens]\n0=edit:/etc/hosts\n";
        let point = ReturnPoint::parse(old);
        assert_eq!(point.project, "zmc");
        assert!(point.right_active);
        assert_eq!(point.panels[0].dir.as_str(), "/a");
        assert!(point.panels[0].reverse);
        assert_eq!(point.screen, "");
        assert!(!point.render().contains("hosts"));
    }

    /// Ключі до першої секції — ключі файла: читаються й пишуться першими,
    /// секції після них не змінюються.
    #[test]
    fn ключі_файла() {
        let ini = Ini::parse("a=1\n# x\nb=2\n[S]\nc=3\n");
        assert_eq!(ini.get(Ini::FILE, "b"), Some("2"));
        assert_eq!(ini.get("S", "c"), Some("3"));
        assert_eq!(ini.render(), "a=1\nb=2\n\n[S]\nc=3\n");
        let mut ini = Ini::default();
        ini.set("S", "c", "3");
        ini.set(Ini::FILE, "a", "1");
        assert_eq!(ini.render(), "a=1\n\n[S]\nc=3\n");
    }

    #[test]
    fn історія() {
        let mut history = History::default();
        history.set(History::DIRS[0], &["/a".into(), "/b".into()]);
        history.push_dir(0, &mc_paths::stored::Stored::read("/a"));
        let text = history.render();
        assert_eq!(text, "[Dir Hist left]\n0=/b\n1=/a\n");
        assert_eq!(History::parse(&text).dirs(0), [mc_paths::stored::Stored::read("/b"), mc_paths::stored::Stored::read("/a")]);
        let many: Vec<String> = (0..100).map(|i| i.to_string()).collect();
        history.set("x", &many);
        assert_eq!(history.get("x").len(), History::LIMIT);
    }
}

/// Злиття двох історій bash (doc/SPEC-zmc.md §30.17 V-5.1): записи `first`,
/// далі записи `second`; з однакових команд лишається остання. Запис — рядок
/// часу `#<секунди>` (`HISTTIMEFORMAT`) і всі рядки до наступного такого:
/// команда з переносом у лапках чи here-doc — один запис (codeReview261006
/// WGF #91), коли мітка — перед кожним записом. Без міток запис — рядок.
pub fn merge_history(first: &[u8], second: &[u8]) -> Vec<u8> {
    let is_stamp = |line: &str| line.strip_prefix('#').is_some_and(|stamp| !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_digit()));
    let mut entries: Vec<(Option<String>, String)> = Vec::new();
    let flush = |entries: &mut Vec<(Option<String>, String)>, pending: Option<(String, Vec<&str>)>| {
        if let Some((stamp, mut body)) = pending {
            while body.last().is_some_and(|line| line.is_empty()) {
                body.pop();
            }
            if body.is_empty() {
                return;
            }
            // Робоча копія табору — валізна з мітками, а bash без
            // `HISTTIMEFORMAT` дописав нові команди без них: вони прилипають
            // до останнього запису з міткою. Запис з тією самою міткою вже
            // є, і його рядки — початок цього: хвіст — окремі записи без
            // мітки (VL-5.1, R-21). Багаторядкова команда (here-doc) з
            // міткою лишається одним записом.
            let known = entries.iter().filter(|(known, _)| known.as_deref() == Some(stamp.as_str())).map(|(_, command)| command.lines().count()).find(|&count| {
                count < body.len() && entries.iter().any(|(known, command)| known.as_deref() == Some(stamp.as_str()) && command.lines().eq(body[..count].iter().copied()))
            });
            match known {
                Some(count) => {
                    entries.push((Some(stamp), body[..count].join("\n")));
                    entries.extend(body[count..].iter().filter(|line| !line.is_empty()).map(|line| (None, line.to_string())));
                }
                None => entries.push((Some(stamp), body.join("\n"))),
            }
        }
    };
    // Байти не в UTF-8 (команда з ім'ям у CP1251) — без втрат: злиття йде
    // текстом, де такий байт — знак приватної області, а запис — тими самими
    // байтами (stored-path SP-3.1, R-19).
    for text in [first, second] {
        let text = lossless(text);
        // Файл, що починається з мітки, писав bash із `HISTTIMEFORMAT`: мітка
        // є перед кожним записом. Змішаний файл (мітки ввімкнули посеред
        // історії) — рядок на запис, мітка — до наступного рядка.
        if !text.lines().find(|line| !line.is_empty()).is_some_and(is_stamp) {
            let mut stamp = None;
            for line in text.lines() {
                if is_stamp(line) {
                    stamp = Some(line.to_string());
                } else if !line.is_empty() {
                    entries.push((stamp.take(), line.to_string()));
                }
            }
            continue;
        }
        let mut pending: Option<(String, Vec<&str>)> = None;
        for line in text.lines() {
            if is_stamp(line) {
                flush(&mut entries, pending.take());
                pending = Some((line.to_string(), Vec::new()));
            } else if let Some((_, body)) = pending.as_mut() {
                body.push(line);
            }
        }
        flush(&mut entries, pending);
    }
    let mut seen = std::collections::HashSet::new();
    let mut kept: Vec<&(Option<String>, String)> = entries.iter().rev().filter(|(_, command)| seen.insert(command.as_str())).collect();
    kept.reverse();
    let mut out = String::new();
    for (stamp, command) in kept {
        if let Some(stamp) = stamp {
            out.push_str(stamp);
            out.push('\n');
        }
        out.push_str(command);
        out.push('\n');
    }
    bytes_of(&out)
}

/// Перший знак приватної області для байта не в UTF-8 (та сама схема, що
/// `mc_vfs::name`).
const RAW_BYTE: u32 = 0xF700;

/// Байти — текстом без втрат: байт не в UTF-8 — знак `RAW_BYTE` + байт.
fn lossless(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        out.extend(chunk.invalid().iter().map(|byte| char::from_u32(RAW_BYTE + u32::from(*byte)).unwrap_or('?')));
    }
    out
}

/// Обернене до `lossless`.
fn bytes_of(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        match u32::from(ch).checked_sub(RAW_BYTE).filter(|byte| *byte <= 0xFF) {
            Some(byte) => out.push(byte as u8),
            None => out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

#[cfg(test)]
mod ini_tests {
    use super::*;

    #[test]
    fn злиття_історії_береже_байти_не_в_utf8() {
        let first = b"cd /mnt/\xcf\xf0\xe8\n".to_vec();
        let second = b"ls\n".to_vec();
        assert_eq!(merge_history(&first, &second), b"cd /mnt/\xcf\xf0\xe8\nls\n".to_vec());
    }

    /// R-149: назва секції з пробілом у кінці лишається тією самою.
    #[test]
    fn назва_секції_з_пробілом() {
        let ini = Ini::parse("[:select_cmd: Select ]\n0=*.rs\n");
        assert_eq!(ini.sections[0].0, ":select_cmd: Select ");
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    /// R-21: копія табору з валізної історії з мітками, у яку bash без
    /// `HISTTIMEFORMAT` дописав команди без міток, — злиття не склеює їх з
    /// останнім записом і не росте копіями від циклу до циклу.
    #[test]
    fn хвіст_без_міток_окремими_записами() {
        let valise = b"#100\na\n#200\nb\n";
        let camp = b"#100\na\n#200\nb\nn1\nn2\n";
        let merged = merge_history(valise, camp);
        assert_eq!(String::from_utf8_lossy(&merged), "#100\na\n#200\nb\nn1\nn2\n");
        let again = merge_history(&merged, b"#100\na\n#200\nb\nn1\nn2\nn3\n");
        assert_eq!(String::from_utf8_lossy(&again), "#100\na\n#200\nb\nn1\nn2\nn3\n");
    }

    #[test]
    fn злиття_історій() {
        let valise = b"ls\nmake\n#100\ngit status\n";
        let camp = b"make\n#200\ngit status\ncargo build\n";
        let merged = String::from_utf8(merge_history(valise, camp)).unwrap();
        assert_eq!(merged, "ls\nmake\n#200\ngit status\ncargo build\n");
        assert_eq!(merge_history(b"a\n", b""), b"a\n");
        assert_eq!(merge_history(b"", b""), b"");
        // Багаторядковий запис — цілий; однакові продовження не зливаються.
        let a = b"#1\ncat <<EOF\nx\nEOF\n#2\nls\n";
        let b = b"#3\nfor i in 1; do\n  echo $i\ndone\n";
        let merged = String::from_utf8(merge_history(a, b)).unwrap();
        assert_eq!(merged, "#1\ncat <<EOF\nx\nEOF\n#2\nls\n#3\nfor i in 1; do\n  echo $i\ndone\n");
    }
}
