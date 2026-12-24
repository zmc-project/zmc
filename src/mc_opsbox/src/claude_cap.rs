//! Capability `Claude` сесії (SPEC §38 SC-9.1): Claude Code на хості (SPEC §31);
//! chat — об'єкт `Chat` (PT-6.28).

use std::path::PathBuf;

use mc_proto::convert;
use mc_proto::opsbox_capnp::{chat, claude, claude_chat};

use crate::server::ClaudeImpl;
use crate::vfs_calls::{blocking, os_path, put, put_data};

/// Chat, знайдений `Claude.chats` (PT-6.28): каталог його транскриптів і
/// сесія — транскрипт уже знайдено, сервер не шукає його вдруге.
struct ChatImpl {
    config: PathBuf,
    folder: PathBuf,
    session: String,
}

#[derive(Clone)]
struct ChatPlace {
    config: PathBuf,
    folder: PathBuf,
    session: String,
}

impl ChatImpl {
    /// Те, що потрібно дії в пулі потоків.
    fn place(&self) -> ChatPlace {
        ChatPlace { config: self.config.clone(), folder: self.folder.clone(), session: self.session.clone() }
    }
}

impl ChatPlace {
    /// Відкритий chat не чіпається: перевірка — частина дії, у мить дії.
    fn closed(&self) -> Result<(), mc_vfs::VfsError> {
        if mc_agent::claude::is_live(&self.config, &self.session) {
            return Err(mc_vfs::VfsError::Live("the chat is open in Claude Code".into()));
        }
        Ok(())
    }
}

impl chat::Server for ChatImpl {
    async fn strip(self: capnp::capability::Rc<Self>, params: chat::StripParams, mut results: chat::StripResults) -> Result<(), capnp::Error> {
        let dry_run = params.get()?.get_dry_run();
        let this = self.place();
        let stripped = blocking(move || {
            this.closed()?;
            mc_agent::claude::strip_in(&this.config, &this.folder, &this.session, dry_run).map_err(|err| match err.kind() {
                // Chat відкрили між пробним проходом і записом — та сама
                // відмова, що й перевірка перед дією (R-110).
                std::io::ErrorKind::ResourceBusy => mc_vfs::VfsError::Live(err.to_string()),
                _ => mc_vfs::VfsError::from(err),
            })
        })
        .await;
        put(results.get().init_result(), stripped, |mut out, (removed, before, after)| {
            out.set_removed(removed as u32);
            out.set_before(before);
            out.set_after(after);
        });
        Ok(())
    }

    async fn delete(self: capnp::capability::Rc<Self>, _: chat::DeleteParams, mut results: chat::DeleteResults) -> Result<(), capnp::Error> {
        let this = self.place();
        let deleted = blocking(move || {
            this.closed()?;
            mc_agent::claude::delete_in(&this.config, &this.folder, &this.session).map_err(mc_vfs::VfsError::from)
        })
        .await;
        put(results.get().init_result(), deleted, |_, _| {});
        Ok(())
    }
}

/// Chats Claude Code — у список схеми, кожен зі своїм об'єктом `Chat`.
fn write_chats(mut list: capnp::struct_list::Builder<'_, claude_chat::Owned>, chats: &[mc_agent::claude::Chat], config: &std::path::Path, folder: &std::path::Path) {
    for (i, chat) in chats.iter().enumerate() {
        let mut out = list.reborrow().get(i as u32);
        out.set_session(chat.session.as_str());
        out.set_title(chat.title.as_str());
        out.set_updated(chat.updated);
        out.set_chat(capnp_rpc::new_client(ChatImpl { config: config.to_path_buf(), folder: folder.to_path_buf(), session: chat.session.clone() }));
    }
}

/// Оточення Claude Code — те, у якому стартує `claude` chat screen: chat —
/// звичайний Run, а Run бере оточення Parent shell (`~/.bashrc`, shellrc
/// валізи), а не процесу Opsbox (CS-4.4). Parent не відповів — оточення
/// Opsbox: нічого кращого нема.
impl ClaudeImpl {
    fn parent(&self) -> Option<std::rc::Rc<crate::parent::Parent>> {
        self.session.runner().ok().map(|runner| runner.parent().clone())
    }

    /// Каталог конфігу Claude Code: `CLAUDE_CONFIG_DIR` Parent shell, інакше
    /// як у `mc_agent::claude::config_dir`.
    async fn config(&self) -> PathBuf {
        use std::os::unix::ffi::OsStringExt as _;
        if let Some(parent) = self.parent()
            && let Some(dir) = parent.variable("CLAUDE_CONFIG_DIR").await.filter(|dir| !dir.is_empty())
        {
            return PathBuf::from(std::ffi::OsString::from_vec(dir));
        }
        mc_agent::claude::config_dir()
    }

    /// `claude` так, як його знайде команда chat: `PATH`, аліаси й функції
    /// Parent shell. `None` — нема.
    async fn find_claude(&self) -> Option<PathBuf> {
        if let Some(parent) = self.parent()
            && let Some(found) = parent.resolve(&["claude".to_string()]).await.into_iter().find(|found| found.name == "claude")
        {
            return match found.kind.as_str() {
                "none" => None,
                // Аліас чи функція без файла в `PATH` — теж запуститься.
                _ if found.path.is_empty() => Some(PathBuf::from("claude")),
                _ => Some(PathBuf::from(found.path)),
            };
        }
        blocking(|| Ok::<_, mc_vfs::VfsError>(mc_agent::claude::available())).await.ok().flatten()
    }
}

impl claude::Server for ClaudeImpl {
    async fn login(
        self: capnp::capability::Rc<Self>,
        params: claude::LoginParams,
        mut results: claude::LoginResults,
    ) -> Result<(), capnp::Error> {
        let credentials = params.get()?.get_credentials()?.to_vec();
        let config = self.config().await;
        let placed = blocking(move || mc_agent::claude::place_credentials(&config, &credentials).map_err(mc_vfs::VfsError::from)).await;
        put(results.get().init_result(), placed, |_, _| {});
        Ok(())
    }

    async fn available(
        self: capnp::capability::Rc<Self>,
        _: claude::AvailableParams,
        mut results: claude::AvailableResults,
    ) -> Result<(), capnp::Error> {
        // Не знайдено — порожній шлях, а не помилка.
        let found = self.find_claude().await;
        put_data(results.get().init_result(), Ok(found.map(|p| p.into_os_string().into_encoded_bytes()).unwrap_or_default()));
        Ok(())
    }

    async fn live(
        self: capnp::capability::Rc<Self>,
        _: claude::LiveParams,
        mut results: claude::LiveResults,
    ) -> Result<(), capnp::Error> {
        // Реєстру нема — живих сесій нема.
        let config = self.config().await;
        let live = blocking(move || Ok::<_, mc_vfs::VfsError>(mc_agent::claude::live(&config))).await;
        put(results.get().init_result(), live, |out, live| {
            let mut list = out.init_live(live.len() as u32);
            for (i, session) in live.iter().enumerate() {
                let mut out = list.reborrow().get(i as u32);
                out.set_session(&session.session);
                out.set_cwd(session.cwd.as_os_str().as_encoded_bytes());
                out.set_pid(session.pid);
            }
        });
        Ok(())
    }

    async fn search(
        self: capnp::capability::Rc<Self>,
        params: claude::SearchParams,
        mut results: claude::SearchResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let dir = os_path(params.get_dir()?);
        let text = convert::text(params.get_text()?)?;
        let config = self.config().await;
        let sessions = blocking(move || Ok::<_, mc_vfs::VfsError>(mc_agent::claude::search(&config, &dir, &text))).await;
        crate::vfs_calls::put(results.get().init_result(), sessions, |found, sessions| {
            let mut out = found.init_sessions(sessions.len() as u32);
            for (index, session) in sessions.iter().enumerate() {
                out.set(index as u32, session);
            }
        });
        Ok(())
    }

    async fn move_(
        self: capnp::capability::Rc<Self>,
        params: claude::MoveParams,
        mut results: claude::MoveResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (from, to) = (os_path(params.get_from()?), os_path(params.get_to()?));
        let config = self.config().await;
        let moved = blocking(move || mc_agent::claude::move_chats(&config, &from, &to).map_err(mc_vfs::VfsError::from)).await;
        let mut out = results.get().init_result();
        match moved {
            Ok(text) => out.set_ok(text.as_str())?,
            Err(err) => convert::write_error(out.init_err(), &err),
        }
        Ok(())
    }

    async fn under(self: capnp::capability::Rc<Self>, params: claude::UnderParams, mut results: claude::UnderResults) -> Result<(), capnp::Error> {
        let dir = os_path(params.get()?.get_dir()?);
        let config = self.config().await;
        let count = blocking(move || Ok::<_, mc_vfs::VfsError>((mc_agent::claude::count_under(&config, &dir) as u32, mc_agent::claude::has_memory(&config, &dir)))).await;
        crate::vfs_calls::put(results.get().init_result(), count, |mut out, (count, memory)| {
            out.set_count(count);
            out.set_memory(memory);
        });
        Ok(())
    }

    async fn chats(
        self: capnp::capability::Rc<Self>,
        params: claude::ChatsParams,
        mut results: claude::ChatsResults,
    ) -> Result<(), capnp::Error> {
        let dir = os_path(params.get()?.get_dir()?);
        let config = self.config().await;
        let found = blocking(move || {
            let folder = mc_agent::claude::folder(&config, &dir);
            let chats = mc_agent::claude::chats(&config, &dir);
            Ok::<_, mc_vfs::VfsError>((chats, config, folder))
        })
        .await;
        crate::vfs_calls::put(results.get().init_result(), found, |out, (chats, config, folder)| write_chats(out.init_chats(chats.len() as u32), &chats, &config, &folder));
        Ok(())
    }
}
