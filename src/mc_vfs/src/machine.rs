//! Машина місця (bigjob entities EN-7): той самий файл і «каталог у самого
//! себе» визначаються за машиною й шляхом на ній, а не за простором шляху —
//! `sftp://h/a` і `ops://h/a` той самий файл.
//!
//! Ключ машини — `/etc/machine-id`: свій для диска цього процесу, з
//! рукостискання для хоста `ops://`, тим самим exec, що `stat`, для сервера
//! SFTP. Запасний ключ — адреса без користувача (`sftp://alice@h` і
//! `ops://h` — та сама машина). Клоновані образи з однаковим
//! `machine-id` дають хибний збіг — хибну відмову «та сама машина», без
//! втрати даних.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::{Server, VfsPath};

/// Машина: ключ `machine-id`, якщо його знаємо, і адреса — запасний ключ.
/// Дві машини ті самі, коли обидві мають ключ і ключі рівні, а інакше — за
/// адресою (порт 22 — типовий).
#[derive(Clone, Debug)]
pub struct Machine {
    id: Option<String>,
    host: String,
    port: u16,
}

impl PartialEq for Machine {
    fn eq(&self, other: &Self) -> bool {
        match (&self.id, &other.id) {
            (Some(a), Some(b)) => a == b,
            _ => self.host == other.host && self.port == other.port,
        }
    }
}

impl Machine {
    /// Чи має машина ключ (`machine-id`). Без ключа шляхи двох просторів
    /// однієї адреси не порівнюються: SFTP у chroot без exec дає шляхи в
    /// термінах chroot (EN-7.4, R-130).
    pub fn keyed(&self) -> bool {
        self.id.is_some()
    }

    fn new(id: Option<String>, host: &str, port: Option<u16>) -> Self {
        let id = id.map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
        Self { id, host: host.to_string(), port: port.unwrap_or(22) }
    }
}

/// `/etc/machine-id` цієї машини; нема — `None`.
pub fn local_machine_id() -> Option<String> {
    static ID: OnceLock<Option<String>> = OnceLock::new();
    ID.get_or_init(|| std::fs::read_to_string("/etc/machine-id").ok().map(|id| id.trim().to_string()).filter(|id| !id.is_empty())).clone()
}

fn local() -> Machine {
    Machine::new(local_machine_id(), "localhost", None)
}

/// Ключі машин серверів і хостів: беруться раз на з'єднання.
fn known() -> &'static Mutex<HashMap<(bool, Server), Machine>> {
    static KNOWN: OnceLock<Mutex<HashMap<(bool, Server), Machine>>> = OnceLock::new();
    KNOWN.get_or_init(Default::default)
}

/// Машина, на якій лежить місце; ключ сервера чи хоста береться раз і
/// пам'ятається для `known_machine`.
pub async fn machine(path: &VfsPath) -> Machine {
    match path {
        VfsPath::Local(_) => local(),
        VfsPath::Archive { file, .. } | VfsPath::Markdown { file, .. } => Box::pin(machine(file)).await,
        VfsPath::Sftp { server, .. } | VfsPath::Ops { server, .. } => {
            let ops = matches!(path, VfsPath::Ops { .. });
            if let Some(machine) = known().lock().ok().and_then(|known| known.get(&(ops, server.clone())).cloned()) {
                return machine;
            }
            let id = if ops {
                match crate::ops::backend() {
                    Ok(backend) => backend.machine_id(server).await.ok().flatten(),
                    Err(_) => None,
                }
            } else if crate::sftp::can_exec(server).await {
                match crate::sftp::exec(server, "cat /etc/machine-id").await {
                    Ok((0, out, _)) => Some(String::from_utf8_lossy(&out).into_owned()),
                    _ => None,
                }
            } else {
                None
            };
            let found = Machine::new(id, &server.host, server.port);
            if let Ok(mut known) = known().lock() {
                known.insert((ops, server.clone()), found.clone());
            }
            found
        }
    }
}

/// Машина без мережі: ключ, узятий раніше `machine`, чи запасний (`inside`
/// синхронний — рушій бере ключі на початку операції).
pub fn known_machine(path: &VfsPath) -> Machine {
    match path {
        VfsPath::Local(_) => local(),
        VfsPath::Archive { file, .. } | VfsPath::Markdown { file, .. } => known_machine(file),
        VfsPath::Sftp { server, .. } | VfsPath::Ops { server, .. } => {
            let ops = matches!(path, VfsPath::Ops { .. });
            known().lock().ok().and_then(|known| known.get(&(ops, server.clone())).cloned()).unwrap_or_else(|| Machine::new(None, &server.host, server.port))
        }
    }
}

/// Чи можна порівнювати шляхи двох місць на тій самій машині `m1` == `m2`:
/// обидві з ключем — так, інакше лише в тому самому просторі (EN-7.4, R-130).
pub fn comparable(m1: &Machine, m2: &Machine, a: &VfsPath, b: &VfsPath) -> bool {
    (m1.keyed() && m2.keyed()) || a.space() == b.space()
}

/// Шлях на машині: з шляху варіанта, а не з `display()`. Місце всередині
/// архіву чи документа шляху на машині не має.
pub fn path_on_machine(path: &VfsPath) -> Option<PathBuf> {
    match path {
        VfsPath::Local(local) => Some(local.clone()),
        VfsPath::Sftp { path, .. } | VfsPath::Ops { path, .. } => Some(PathBuf::from(path)),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => None,
    }
}

/// `inner` усередині каталогу `outer` чи він сам: та сама машина й шлях з
/// тим самим початком (EN-7.3). Місця в архівах і документах — за простором,
/// як і раніше.
pub fn inside(inner: &VfsPath, outer: &VfsPath) -> bool {
    match (path_on_machine(inner), path_on_machine(outer)) {
        (Some(a), Some(b)) => {
            let (m1, m2) = (known_machine(inner), known_machine(outer));
            m1 == m2 && comparable(&m1, &m2, inner, outer) && Path::new(&a).starts_with(&b)
        }
        _ => inner.space() == outer.space() && inner.starts_with(outer),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(text: &str) -> Server {
        Server::parse(text).unwrap()
    }

    /// EN-7.1: запасний ключ — адреса без користувача; порт 22 — типовий.
    #[test]
    fn сервер_і_хост_та_сама_машина_за_адресою() {
        let a = VfsPath::Sftp { server: server("alice@h"), path: "/a".into() };
        let b = VfsPath::Ops { server: server("h:22"), path: "/a/sub".into() };
        assert_eq!(known_machine(&a), known_machine(&b));
        assert!(!inside(&b, &a), "без ключа машини шляхи різних просторів не порівнюються (EN-7.4)");
        assert!(inside(&VfsPath::Sftp { server: server("alice@h"), path: "/a/sub".into() }, &a));
        let other = VfsPath::Ops { server: server("h2"), path: "/a/sub".into() };
        assert!(!inside(&other, &a));
        assert!(!inside(&VfsPath::Sftp { server: server("h"), path: "/ab".into() }, &a), "межа — компонент шляху");
    }
}
