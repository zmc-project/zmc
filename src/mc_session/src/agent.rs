//! Claude Code на хості табору очима Pult (doc/SPEC-zmc.md §31):
//! проєкти й chats Claude Code, логін, перенос chats за проєктом, живі
//! сесії. Сам агент — `claude` на Run screen.

use crate::asked::Ask as _;
use std::future::Future;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use mc_vfs::VfsResult;

use mc_proto::opsbox_capnp::claude;

use crate::rpc;

/// Claude Code на хості (SC-9.1).
#[derive(Clone)]
pub struct Claude {
    pub(crate) client: claude::Client,
}

/// Chat термінального Claude Code на хості (DR-129); `chat` — його об'єкт
/// для дій (PT-6.28).
#[derive(Clone, Debug)]
pub struct ClaudeChat {
    pub session: String,
    pub title: String,
    pub updated: u64,
    pub chat: Chat,
}

/// Chat Claude Code на хості, знайдений `Claude::chats` (PT-6.28): дії над
/// ним — на ньому; відкритий у Claude Code — відмова `Live` у мить дії.
/// Об'єкт з'єднання: після переприв'язки діалог читає список наново.
#[derive(Clone)]
pub struct Chat {
    client: mc_proto::opsbox_capnp::chat::Client,
}

impl std::fmt::Debug for Chat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Chat")
    }
}

impl Chat {
    /// Старі знімки з транскрипту (CS-5.7): скільки прибрано, розмір до й
    /// після; `dry_run` — лише порахувати.
    pub fn strip(&self, dry_run: bool) -> impl Future<Output = VfsResult<(u32, u64, u64)>> + 'static + use<> {
        let mut request = self.client.strip_request();
        request.get().set_dry_run(dry_run);
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |out| Ok((out.get_removed(), out.get_before(), out.get_after())))
        }
    }

    /// Прибрати chat з Claude Code на хості (CS-5.6).
    pub fn delete(&self) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        let request = self.client.delete_request();
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
        }
    }
}

fn read_chats(list: capnp::struct_list::Reader<'_, mc_proto::opsbox_capnp::claude_chat::Owned>) -> capnp::Result<Vec<ClaudeChat>> {
    list.iter()
        .map(|chat| {
            Ok(ClaudeChat {
                session: mc_proto::convert::text(chat.get_session()?)?,
                title: mc_proto::convert::text(chat.get_title()?)?,
                updated: chat.get_updated(),
                chat: Chat { client: chat.get_chat()? },
            })
        })
        .collect()
}

fn os_path(bytes: &[u8]) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
}

impl Claude {
    pub fn chats(&self, dir: &Path) -> impl Future<Output = VfsResult<Vec<ClaudeChat>>> + 'static + use<> {
        let mut request = self.client.chats_request();
        request.get().set_dir(dir.as_os_str().as_bytes());
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |chats| read_chats(chats.get_chats()?))
        }
    }

    /// Chats директорії `from` — до `to` (CS-7.1): вивід `claude-move`, рядок
    /// на chat.
    pub fn move_chats(&self, from: &Path, to: &Path) -> impl Future<Output = VfsResult<String>> + 'static + use<> {
        let mut request = self.client.move_request();
        request.get().set_from(from.as_os_str().as_bytes());
        request.get().set_to(to.as_os_str().as_bytes());
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), mc_proto::convert::text)
        }
    }

    /// Сесії chats каталогу `dir`, у назві чи транскрипті яких є `text` (CS-5.5).
    pub fn search(&self, dir: &Path, text: &str) -> impl Future<Output = VfsResult<Vec<String>>> + 'static + use<> {
        let mut request = self.client.search_request();
        request.get().set_dir(dir.as_os_str().as_bytes());
        request.get().set_text(text);
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |found| {
                found.get_sessions()?.iter().map(|s| mc_proto::convert::text(s?)).collect()
            })
        }
    }
}

/// Жива сесія Claude Code на хості (CS-3.2).
#[derive(Clone, Debug)]
pub struct ClaudeLive {
    pub session: String,
    pub cwd: std::path::PathBuf,
    pub pid: u32,
}

impl Claude {
    /// Логін Claude Code з цієї машини — на хост табору (A-6.2, CS-4.5).
    pub fn login(&self, credentials: &[u8]) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        let mut request = self.client.login_request();
        request.get().set_credentials(credentials);
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
        }
    }

    /// Де `claude` на хості (CS-4.4); `None` — нема.
    pub fn available(&self) -> impl Future<Output = VfsResult<Option<std::path::PathBuf>>> + 'static + use<> {
        let request = self.client.available_request();
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |path| Ok((!path.is_empty()).then(|| os_path(path))))
        }
    }

    /// Живі сесії Claude Code на хості (CS-8.1).
    pub fn live(&self) -> impl Future<Output = VfsResult<Vec<ClaudeLive>>> + 'static + use<> {
        let request = self.client.live_request();
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |list| {
                list.get_live()?
                    .iter()
                    .map(|item| Ok(ClaudeLive { session: mc_proto::convert::text(item.get_session()?)?, cwd: os_path(item.get_cwd()?), pid: item.get_pid() }))
                    .collect()
            })
        }
    }
}
