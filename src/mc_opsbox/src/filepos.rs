//! Позиції у файлах (P-7.2, PRD §6.5): SQLite `$XDG_STATE_HOME/zmc/filepos.db`
//! на хості Opsbox через `sqlez`. Кожен файл — один рядок, запис оновлює лише
//! його, тож сесії різних валіз не затирають позиції одне одного. Ключ —
//! шлях VFS (`key`). Читає й пише позиції пункт списку сесії (`Entry`,
//! PT-5.11). Старий `~/.config/zmc/filepos` не переноситься (P-1.3).

use std::sync::{Mutex, OnceLock};

use sqlez::connection::Connection;

/// `filepos_max_saved_entries` MC.
const MAX_ENTRIES: i64 = 1024;
/// `MAX_SAVED_BOOKMARKS`.
const MAX_BOOKMARKS: usize = 50;

use mc_textfile::FilePos;

/// Ключ файла в історії й позиціях (B-123): локальний — шлях, решта —
/// адреса (`sftp://…`), як її бачить людина. Складає його Opsbox з місця
/// пункту (PT-5.11).
/// Форма — оборотна (`VfsPath::stored`): два імена не в UTF-8 не ділять
/// запису (stored-path SP-1.2, R-214).
pub fn key(path: &mc_vfs::VfsPath) -> String {
    path.stored().into_string()
}

fn db() -> Option<&'static Mutex<Connection>> {
    static DB: OnceLock<Option<Mutex<Connection>>> = OnceLock::new();
    DB.get_or_init(|| {
        let dir = crate::paths::state_dir();
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join("filepos.db");
        let connection = Connection::open_file(&path.to_string_lossy());
        connection
            .exec(
                "CREATE TABLE IF NOT EXISTS filepos (
                    path TEXT PRIMARY KEY NOT NULL,
                    line INTEGER NOT NULL,
                    col INTEGER NOT NULL,
                    offset INTEGER NOT NULL,
                    bookmarks TEXT NOT NULL,
                    updated INTEGER NOT NULL
                ) STRICT",
            )
            .ok()?()
            .ok()?;
        Some(Mutex::new(connection))
    })
    .as_ref()
}

fn write(connection: &Connection, path: &str, pos: &FilePos, updated: i64) -> anyhow::Result<()> {
    let bookmarks: Vec<String> = pos.bookmarks.iter().take(MAX_BOOKMARKS).map(u32::to_string).collect();
    connection.exec_bound::<(&str, i64, i64, i64, String, i64)>(
        "INSERT INTO filepos (path, line, col, offset, bookmarks, updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (path) DO UPDATE SET line = ?2, col = ?3, offset = ?4, bookmarks = ?5, updated = ?6",
    )?((path, pos.line, pos.column, pos.offset as i64, bookmarks.join(";"), updated))
}

/// `load_file_position`: запису нема — позиція на початку; бази нема —
/// помилка (SC-8.2).
pub fn load(path: &str) -> anyhow::Result<FilePos> {
    let db = db().ok_or_else(|| anyhow::anyhow!("filepos database"))?;
    let connection = db.lock().map_err(|_| anyhow::anyhow!("filepos lock"))?;
    let row = connection
        .select_row_bound::<&str, (i64, i64, i64, String)>("SELECT line, col, offset, bookmarks FROM filepos WHERE path = ?")
        .and_then(|mut select| select(path))?;
    Ok(match row {
        Some((line, column, offset, bookmarks)) => FilePos {
            line,
            column,
            offset: offset.max(0) as u64,
            bookmarks: bookmarks.split(';').filter_map(|b| b.parse().ok()).collect(),
        },
        None => FilePos::default(),
    })
}

/// `save_file_position`: запис свіжий; позиція «на початку» без закладок
/// запис прибирає; усього — не більше `MAX_ENTRIES`. «На початку» — і
/// зміщенням: вигляд вікна посеред першого рядка пише рядок 1 і зміщення
/// вглиб, і такий запис лишається (screen-state SS-1.2, R-09).
pub fn save(path: &str, pos: &FilePos) -> anyhow::Result<()> {
    let db = db().ok_or_else(|| anyhow::anyhow!("filepos database"))?;
    let connection = db.lock().map_err(|_| anyhow::anyhow!("filepos database"))?;
    if pos.line == 1 && pos.column == 0 && pos.offset == 0 && pos.bookmarks.is_empty() {
        return connection.exec_bound::<&str>("DELETE FROM filepos WHERE path = ?")?(path);
    }
    let updated = connection
        .select_row::<i64>("SELECT COALESCE(MAX(updated), 0) FROM filepos")
        .and_then(|mut select| select())?
        .unwrap_or(0)
        + 1;
    write(&connection, path, pos, updated)?;
    connection.exec_bound::<i64>(
        "DELETE FROM filepos WHERE path NOT IN (SELECT path FROM filepos ORDER BY updated DESC LIMIT ?)",
    )?(MAX_ENTRIES)
}

/// Записи історії файлів — геть разом із позицією (B-015).
pub fn forget(paths: &[String]) -> anyhow::Result<()> {
    let Some(db) = db() else {
        return Ok(());
    };
    let connection = db.lock().map_err(|_| anyhow::anyhow!("filepos lock"))?;
    for path in paths {
        connection.exec_bound::<&str>("DELETE FROM filepos WHERE path = ?")?(path.as_str())?;
    }
    Ok(())
}

/// `file_history_list_read`: файли від старих до свіжих.
pub fn history() -> anyhow::Result<Vec<String>> {
    let db = db().ok_or_else(|| anyhow::anyhow!("filepos database"))?;
    let connection = db.lock().map_err(|_| anyhow::anyhow!("filepos lock"))?;
    connection.select::<String>("SELECT path FROM filepos ORDER BY updated").and_then(|mut select| select())
}
