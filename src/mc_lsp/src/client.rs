//! Клієнт lscode (SPEC lscode розділ 2): процес — через міст `zmc-ssh-mux`,
//! `initialize` з можливостями ZMC і станом індексу з відповіді (поле
//! `lscode`, контракт §4), хід індексації — подіями у канал вікна.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use gpui::AsyncApp;
use lsp::{LanguageServer, LanguageServerBinary, LanguageServerId, LanguageServerName};
use parking_lot::Mutex;

/// Скільки чекати відповіді lscode на звичайний запит.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Скільки чекати `initialize`.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);

/// Що lscode повідомив вікну (LC-4.2).
#[derive(Debug)]
pub enum Event {
    /// Індексація почалась (`begin`).
    Begin,
    /// Фаза індексації (`report`).
    Report(Option<String>),
    /// Індексація скінчилась (`end`); `Some` — помилка з текстом.
    End(Option<String>),
    /// Рядок журналу (`window/logMessage`).
    Log(String),
}

/// Стан індексу з відповіді на `initialize` (контракт §4, LC-4.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexState {
    /// `index: ready`.
    pub ready: bool,
    /// `updatedAt` як є (ISO 8601).
    pub updated_at: Option<String>,
    /// Помилка останньої індексації.
    pub error: Option<String>,
}

impl IndexState {
    /// Поле `lscode` відповіді на `initialize`; нема — індексу нема.
    pub fn from_reply(reply: &serde_json::Value) -> Self {
        let Some(state) = reply.get("lscode") else {
            return Self::default();
        };
        let text = |key: &str| state.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
        Self { ready: state.get("index").and_then(|v| v.as_str()) == Some("ready"), updated_at: text("updatedAt"), error: text("error") }
    }
}

/// Де запускати lscode.
#[derive(Clone, Debug)]
pub enum Place {
    /// Локальний табір: `zmc-ssh-mux run -- …`.
    Local,
    /// Віддалений табір: `zmc-ssh-mux exec <машина> <команда>`.
    Remote { machine: String },
}

/// Запущений lscode.
pub struct Client {
    pub server: Arc<LanguageServer>,
    /// Останні рядки stderr — для повідомлення про падіння.
    pub stderr: Arc<Mutex<Option<String>>>,
    pub root: PathBuf,
    _subscriptions: Vec<lsp::Subscription>,
}

/// Як запустити lscode: міст і його аргументи (L-2.1). Рядок запуску
/// виконує `sh -c` і там, і там: login shell людини на віддаленому хості
/// може бути не POSIX. Локально міст (`run`) ставить `PR_SET_PDEATHSIG` і
/// робить `exec` у `sh`, а той — у lscode. `wrap` — команда на хості табору
/// так, як її виконує `attach`.
pub fn binary(mux: &Path, place: &Place, wrap: &dyn Fn(&str) -> String, line: &str) -> LanguageServerBinary {
    match place {
        Place::Local => LanguageServerBinary {
            path: mux.to_path_buf(),
            arguments: vec!["run".into(), "--".into(), "sh".into(), "-c".into(), line.into()],
            env: None,
        },
        Place::Remote { machine } => {
            let line = wrap(&format!("sh -c {}", crate::launch::quote(line)));
            LanguageServerBinary { path: mux.to_path_buf(), arguments: vec!["exec".into(), machine.into(), line.into()], env: None }
        }
    }
}

/// Можливості клієнта ZMC (LC-2.4): лише те, що вікно обслуговує.
fn capabilities() -> lsp::ClientCapabilities {
    use lsp::*;
    ClientCapabilities {
        general: Some(GeneralClientCapabilities { position_encodings: Some(vec![PositionEncodingKind::UTF8]), ..Default::default() }),
        workspace: Some(WorkspaceClientCapabilities { symbol: Some(WorkspaceSymbolClientCapabilities::default()), ..Default::default() }),
        text_document: Some(TextDocumentClientCapabilities {
            definition: Some(GotoCapability { link_support: Some(true), ..Default::default() }),
            references: Some(DynamicRegistrationClientCapabilities::default()),
            implementation: Some(GotoCapability { link_support: Some(true), ..Default::default() }),
            hover: Some(HoverClientCapabilities {
                content_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
                ..Default::default()
            }),
            completion: Some(CompletionClientCapabilities {
                completion_item: Some(CompletionItemCapability { snippet_support: Some(false), ..Default::default() }),
                ..Default::default()
            }),
            ..Default::default()
        }),
        window: Some(WindowClientCapabilities { work_done_progress: Some(true), ..Default::default() }),
        ..Default::default()
    }
}

/// `initialize` з сирою відповіддю: поле `lscode` з типу `InitializeResult`
/// крейта `lsp` загубилося б.
enum Initialize {}

impl lsp::request::Request for Initialize {
    type Params = lsp::InitializeParams;
    type Result = serde_json::Value;
    const METHOD: &'static str = "initialize";
}

/// Запуск і `initialize` (LC-2.3, LC-2.4); події — у `events`.
pub async fn start(
    id: usize,
    binary: LanguageServerBinary,
    root: &Path,
    local_root: bool,
    events: futures::channel::mpsc::UnboundedSender<Event>,
    cx: &mut AsyncApp,
) -> Result<(Client, IndexState)> {
    let stderr = Arc::new(Mutex::new(Some(String::new())));
    // Віддалено кореня на цій машині нема: процес мосту — у `/`, а `cd` у
    // корінь робить команда на хості.
    let working = if local_root { root.to_path_buf() } else { PathBuf::from("/") };
    let server = LanguageServer::new(stderr.clone(), LanguageServerId(id), LanguageServerName("lscode".into()), binary, &working, None, None, cx)?;
    let mut subscriptions = Vec::new();
    subscriptions.push(server.on_request::<lsp::request::WorkDoneProgressCreate, _, _>(|_, _| async { Ok(()) }));
    let sender = events.clone();
    subscriptions.push(server.on_notification::<lsp::notification::Progress, _>(move |params, _| {
        let lsp::ProgressParamsValue::WorkDone(progress) = params.value else {
            return;
        };
        let event = match progress {
            lsp::WorkDoneProgress::Begin(_) => Event::Begin,
            lsp::WorkDoneProgress::Report(report) => Event::Report(report.message),
            lsp::WorkDoneProgress::End(end) => Event::End(end.message.filter(|m| !m.is_empty())),
        };
        let _ = sender.unbounded_send(event);
    }));
    let sender = events;
    subscriptions.push(server.on_notification::<lsp::notification::LogMessage, _>(move |params, _| {
        let _ = sender.unbounded_send(Event::Log(params.message));
    }));
    let params = lsp::InitializeParams {
        process_id: Some(std::process::id()),
        capabilities: capabilities(),
        client_info: Some(lsp::ClientInfo { name: "ZMC".into(), version: Some(env!("CARGO_PKG_VERSION").into()) }),
        ..Default::default()
    };
    let reply = server.request::<Initialize>(params, INITIALIZE_TIMEOUT).await.into_response();
    // Не піднявся — причина зазвичай у stderr.
    let reply = reply.map_err(|err| {
        let tail = stderr.lock().clone().unwrap_or_default();
        let tail: Vec<&str> = tail.lines().collect();
        let tail = tail[tail.len().saturating_sub(5)..].join("\n");
        if tail.is_empty() { err.context("initialize") } else { anyhow::anyhow!("{tail}") }
    })?;
    server.notify::<lsp::notification::Initialized>(lsp::InitializedParams {})?;
    let state = IndexState::from_reply(&reply);
    Ok((Client { server: Arc::new(server), stderr, root: root.to_path_buf(), _subscriptions: subscriptions }, state))
}

impl Client {
    /// Звичайна зупинка (LC-2.2): `shutdown` і `exit`.
    pub async fn stop(&self) {
        if let Some(shutdown) = self.server.shutdown() {
            let _ = shutdown.await;
        }
    }

    /// stderr обрізається до хвоста: інакше він ріс би весь час роботи.
    pub fn trim_stderr(&self) {
        const KEEP: usize = 16 * 1024;
        if let Some(text) = self.stderr.lock().as_mut()
            && text.len() > 2 * KEEP
        {
            let cut = text.ceil_char_boundary(text.len() - KEEP);
            text.drain(..cut);
        }
    }

    /// Чи живий процес (міст): падіння видно за процесом, а не за каналом
    /// подій — той живе, поки є хоч одне посилання на клієнта.
    pub fn alive(&self) -> bool {
        let Some(pid) = self.server.process_id() else {
            return true;
        };
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => !matches!(stat.rsplit_once(") ").and_then(|(_, rest)| rest.chars().next()), Some('Z' | 'X')),
            Err(_) => false,
        }
    }

    /// Останні рядки stderr — для повідомлення людині.
    pub fn stderr_tail(&self, lines: usize) -> String {
        let text = self.stderr.lock().clone().unwrap_or_default();
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn стан_індексу_з_відповіді_initialize() {
        let none = serde_json::json!({ "capabilities": {}, "lscode": { "index": "none", "updatedAt": null, "error": null } });
        assert_eq!(IndexState::from_reply(&none), IndexState::default());
        let ready = serde_json::json!({ "lscode": { "index": "ready", "updatedAt": "2026-11-18T10:40:12+02:00", "error": "boom" } });
        assert_eq!(
            IndexState::from_reply(&ready),
            IndexState { ready: true, updated_at: Some("2026-11-18T10:40:12+02:00".into()), error: Some("boom".into()) }
        );
        assert_eq!(IndexState::from_reply(&serde_json::json!({ "capabilities": {} })), IndexState::default());
    }
}
