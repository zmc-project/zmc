//! Сесії на диску (bigjob screen-cache EK-5): сесія переживає перезапуск
//! Opsbox і вимкнення системи без процесів, але з відкритими файлами,
//! незбереженим і точкою повернення. Каталог сесії —
//! `$XDG_STATE_HOME/zmc/sessions/<номер>/`: `session.conf` і `point.conf`
//! пише потік сесії, `files.conf` — потік документів. Усі записи й видалення
//! йдуть однією чергою з чернетками (`docs::draft_io`), по порядку.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use mc_valise::Ini;

const SESSION: &str = "session.conf";
const POINT: &str = "point.conf";
const FILES: &str = "files.conf";
/// Останній номер Run сесії (R-91).
const RUNS: &str = "runs.conf";

/// Каталог сесій.
fn base() -> PathBuf {
    crate::paths::state_dir().join("sessions")
}

fn dir(id: u64) -> PathBuf {
    base().join(id.to_string())
}

/// Сесія очима диска (EK-5.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionFile {
    /// UUID валізи; порожньо — сесія без валізи.
    pub valise: String,
    pub name: String,
    pub machine: String,
    pub window: u64,
    /// Коли сесія лишилась без вікна (секунди Unix); 0 — вікно є.
    pub abandoned: i64,
    /// Накопичений простій, секунди (EK-5.8).
    pub idle: u64,
}

impl SessionFile {
    fn render(&self) -> String {
        let mut ini = Ini::default();
        ini.set(Ini::FILE, "valise", self.valise.as_str());
        ini.set(Ini::FILE, "name", self.name.as_str());
        ini.set(Ini::FILE, "machine", self.machine.as_str());
        ini.set(Ini::FILE, "window", self.window.to_string());
        ini.set(Ini::FILE, "abandoned", if self.abandoned == 0 { String::new() } else { self.abandoned.to_string() });
        ini.set(Ini::FILE, "idle", self.idle.to_string());
        ini.render()
    }

    fn parse(text: &str) -> Self {
        let ini = Ini::parse(text);
        let get = |key: &str| ini.get(Ini::FILE, key).unwrap_or_default().trim().to_string();
        SessionFile {
            valise: get("valise"),
            name: get("name"),
            machine: get("machine"),
            window: get("window").parse().unwrap_or(0),
            abandoned: get("abandoned").parse().unwrap_or(0),
            idle: get("idle").parse().unwrap_or(0),
        }
    }
}

/// Пункт списку сесії на диску: показ, номер буфера (якщо був) і місце.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryFile {
    pub number: u64,
    pub how: mc_proto::opsbox_capnp::EntryHow,
    pub doc: Option<uuid::Uuid>,
    /// Місце текстом VFS; порожньо — документ без імені.
    pub place: mc_vfs::Stored,
}

/// Список сесії на диску.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesFile {
    pub next: u64,
    pub entries: Vec<EntryFile>,
}

fn how_name(how: mc_proto::opsbox_capnp::EntryHow) -> &'static str {
    use mc_proto::opsbox_capnp::EntryHow;
    match how {
        EntryHow::Edit => "edit",
        EntryHow::View => "view",
        EntryHow::Raw => "raw",
    }
}

fn how_of(name: &str) -> Option<mc_proto::opsbox_capnp::EntryHow> {
    use mc_proto::opsbox_capnp::EntryHow;
    match name {
        "edit" => Some(EntryHow::Edit),
        "view" => Some(EntryHow::View),
        "raw" => Some(EntryHow::Raw),
        _ => None,
    }
}

impl FilesFile {
    pub fn render(&self) -> String {
        let mut ini = Ini::default();
        ini.set(Ini::FILE, "next", self.next.to_string());
        for entry in &self.entries {
            let doc = entry.doc.map(|id| id.to_string()).unwrap_or_default();
            ini.set(Ini::FILE, &entry.number.to_string(), format!("{}:{doc}:{}", how_name(entry.how), entry.place.as_str()));
        }
        ini.render()
    }

    fn parse(text: &str) -> Self {
        let ini = Ini::parse(text);
        let mut files = FilesFile::default();
        for (key, value) in ini.section(Ini::FILE) {
            if key == "next" {
                files.next = value.trim().parse().unwrap_or(0);
                continue;
            }
            let Ok(number) = key.parse::<u64>() else { continue };
            // Місце — останнім: у ньому буває `:`.
            let mut parts = value.splitn(3, ':');
            let (Some(how), Some(doc), Some(place)) = (parts.next().and_then(how_of), parts.next(), parts.next()) else { continue };
            files.entries.push(EntryFile { number, how, doc: uuid::Uuid::parse_str(doc).ok(), place: mc_vfs::Stored::read(place) });
        }
        files.entries.sort_by_key(|entry| entry.number);
        files.next = files.next.max(files.entries.last().map_or(0, |entry| entry.number));
        files
    }
}

/// Сесія, прочитана на старті Opsbox (EK-5.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub id: u64,
    pub session: SessionFile,
    pub point: Vec<u8>,
    pub files: FilesFile,
}

/// Записати файл сесії атомарно; каталоги — приватні.
fn write(dir: &Path, name: &str, bytes: &[u8]) {
    let parent = dir.parent().map_or(Ok(()), mc_paths::ensure_private_dir);
    let result = parent.and_then(|()| mc_paths::ensure_private_dir(dir)).and_then(|()| mc_paths::atomic::write_private(&dir.join(name), bytes));
    if let Err(err) = result {
        log::warn!("session {}: {err}", dir.display());
    }
}

/// Сесія й точка повернення — на диск, у черзі (EK-5.3).
pub fn write_session(id: u64, session: SessionFile, point: Vec<u8>) {
    crate::docs::draft_job(move || {
        let dir = dir(id);
        write(&dir, SESSION, session.render().as_bytes());
        write(&dir, POINT, &point);
    });
}

/// Список сесії — на диск, у черзі; лише сесії, що пишуться (є
/// `session.conf`): службові сесії `ops://` на диск не йдуть (EK-5.1).
pub fn write_files(id: u64, files: FilesFile) {
    crate::docs::draft_job(move || {
        let dir = dir(id);
        if dir.join(SESSION).exists() {
            write(&dir, FILES, files.render().as_bytes());
        }
    });
}

/// Останній номер Run сесії — на диск, у черзі; лише сесії, що пишуться.
/// Runner сесії, піднятої з диска, продовжує з нього: записи Runs, що
/// лишились у вікні після перезапуску Opsbox (EK-5.7), не стикаються з
/// новими Run'ами за номером (R-91).
pub fn write_runs(id: u64, last: u64) {
    crate::docs::draft_job(move || {
        let dir = dir(id);
        if dir.join(SESSION).exists() {
            write(&dir, RUNS, last.to_string().as_bytes());
        }
    });
}

/// Останній номер Run сесії з диска; нема — 0.
pub fn read_runs(id: u64) -> u64 {
    std::fs::read_to_string(dir(id).join(RUNS)).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0)
}

/// Сесію закрито: каталог — геть, останнім завданням сесії в черзі (EK-5.3).
pub fn remove(id: u64) {
    crate::docs::draft_job(move || {
        let dir = dir(id);
        if let Err(err) = std::fs::remove_dir_all(&dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("session {}: {err}", dir.display());
        }
    });
}

/// Сесії на диску (EK-5.4): пошкоджена — пропускається із записом у журнал.
pub fn load_all() -> Vec<Saved> {
    load_from(&base())
}

fn load_from(base: &Path) -> Vec<Saved> {
    let Ok(entries) = std::fs::read_dir(base) else { return Vec::new() };
    let mut saved = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().and_then(|name| name.parse::<u64>().ok()) else { continue };
        let dir = entry.path();
        let Ok(text) = std::fs::read_to_string(dir.join(SESSION)) else {
            log::warn!("session {}: no {SESSION}, skipped", dir.display());
            continue;
        };
        let files = std::fs::read_to_string(dir.join(FILES)).map(|text| FilesFile::parse(&text)).unwrap_or_default();
        let point = std::fs::read(dir.join(POINT)).unwrap_or_default();
        saved.push(Saved { id, session: SessionFile::parse(&text), point, files });
    }
    saved.sort_by_key(|saved| saved.id);
    saved
}

/// Чернетки без пункту (EK-5.5): старі чернетки до списків сесій чи
/// пошкоджений `files.conf`. Такі збираються в незайняту сесію своєї валізи
/// — одна сесія на ключ каталогу чернеток, — і вона пишеться на диск одразу.
/// `next_id` дає номери нових сесій. Машина — цей хост: сесія без машини
/// вважалася б службовою.
pub fn adopt_orphan_drafts(saved: &mut Vec<Saved>, mut next_id: impl FnMut() -> u64, machine: &str) {
    adopt_orphans_in(&crate::paths::state_dir().join("drafts"), &base(), saved, &mut next_id, machine);
}

fn adopt_orphans_in(drafts: &Path, base: &Path, saved: &mut Vec<Saved>, next_id: &mut dyn FnMut() -> u64, machine: &str) {
    let known: HashSet<uuid::Uuid> = saved.iter().flat_map(|saved| saved.files.entries.iter().filter_map(|entry| entry.doc)).collect();
    let mut orphans: BTreeMap<String, Vec<uuid::Uuid>> = BTreeMap::new();
    for valise in std::fs::read_dir(drafts).into_iter().flatten().flatten() {
        let key = valise.file_name().to_string_lossy().into_owned();
        for draft in std::fs::read_dir(valise.path()).into_iter().flatten().flatten() {
            let path = draft.path();
            if path.extension().is_none_or(|ext| ext != crate::journal::DRAFT_EXT) {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()).and_then(|stem| uuid::Uuid::parse_str(stem).ok()) else { continue };
            if !known.contains(&id) {
                orphans.entry(key.clone()).or_default().push(id);
            }
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    for (key, mut docs) in orphans {
        docs.sort();
        let id = next_id();
        let files = FilesFile {
            next: docs.len() as u64,
            // Місце знає чернетка: пункт стане в її буфер на старті.
            entries: docs.into_iter().enumerate().map(|(index, doc)| EntryFile { number: index as u64 + 1, how: mc_proto::opsbox_capnp::EntryHow::Edit, doc: Some(doc), place: mc_vfs::Stored::default() }).collect(),
        };
        let session = SessionFile { valise: if key == "none" { String::new() } else { key }, machine: machine.to_string(), abandoned: now, ..Default::default() };
        let dir = base.join(id.to_string());
        write(&dir, SESSION, session.render().as_bytes());
        write(&dir, FILES, files.render().as_bytes());
        log::info!("session {id}: drafts without a session gathered");
        saved.push(Saved { id, session, point: Vec::new(), files });
    }
}

/// Номер найбільшої прочитаної сесії.
pub fn max_id(saved: &[Saved]) -> u64 {
    saved.iter().map(|saved| saved.id).max().unwrap_or(0)
}

/// Списки прочитаних сесій — потоку документів.
pub fn lists(saved: &[Saved]) -> HashMap<u64, FilesFile> {
    saved.iter().map(|saved| (saved.id, saved.files.clone())).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("persist-{name}-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn файли_сесії_пишуться_й_читаються() {
        let session = SessionFile { valise: "v".into(), name: "test".into(), machine: "deb".into(), window: 7, abandoned: 100, idle: 42 };
        assert_eq!(SessionFile::parse(&session.render()), session);
        let doc = uuid::Uuid::new_v4();
        let files = FilesFile {
            next: 5,
            entries: vec![
                EntryFile { number: 2, how: mc_proto::opsbox_capnp::EntryHow::Edit, doc: Some(doc), place: mc_vfs::Stored::read("sftp://h/a:b") },
                EntryFile { number: 5, how: mc_proto::opsbox_capnp::EntryHow::Raw, doc: None, place: mc_vfs::Stored::read("/tmp/x") },
            ],
        };
        assert_eq!(FilesFile::parse(&files.render()), files);
        // Номер наступного пункту не менший за найбільший записаний.
        assert_eq!(FilesFile::parse("3=view::/a\n").next, 3);
    }

    #[test]
    fn сесії_з_диска_і_чернетки_без_пункту() {
        let base = temp("base");
        let drafts = temp("drafts");
        let known = uuid::Uuid::new_v4();
        let orphan = uuid::Uuid::new_v4();
        let dir = base.join("12");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SESSION), SessionFile { machine: "deb".into(), ..Default::default() }.render()).unwrap();
        std::fs::write(dir.join(FILES), FilesFile { next: 1, entries: vec![EntryFile { number: 1, how: mc_proto::opsbox_capnp::EntryHow::Edit, doc: Some(known), place: mc_vfs::Stored::read("/a") }] }.render()).unwrap();
        // Каталог без session.conf — пошкоджений, пропускається.
        std::fs::create_dir_all(base.join("13")).unwrap();
        std::fs::create_dir_all(drafts.join("valise-a")).unwrap();
        std::fs::write(drafts.join("valise-a").join(format!("{known}.draft")), b"x").unwrap();
        std::fs::write(drafts.join("valise-a").join(format!("{orphan}.draft")), b"x").unwrap();
        let mut saved = load_from(&base);
        assert_eq!(saved.iter().map(|saved| saved.id).collect::<Vec<_>>(), vec![12]);
        let mut next = 100;
        adopt_orphans_in(&drafts, &base, &mut saved, &mut || {
            next += 1;
            next
        }, "deb");
        assert_eq!(saved.len(), 2);
        let gathered = &saved[1];
        assert_eq!(gathered.id, 101);
        assert_eq!(gathered.session.valise, "valise-a");
        assert_eq!(gathered.files.entries.iter().map(|entry| entry.doc).collect::<Vec<_>>(), vec![Some(orphan)]);
        // Зібрана сесія вже на диску.
        assert_eq!(load_from(&base).len(), 2);
        assert_eq!(max_id(&saved), 101);
        std::fs::remove_dir_all(&base).ok();
        std::fs::remove_dir_all(&drafts).ok();
    }
}
