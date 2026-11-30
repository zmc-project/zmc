//! Кінець сесії робочого столу (bigjob screen-cache EK-4.7): вимкнення
//! системи чи вихід із робочого столу — не вихід із ZMC. Робочий стіл
//! закриває вікно так само, як хрестик, і Pult тоді нічого не питає й нічого
//! не закриває: сесія лишається в таборі незайнятою, як після падіння Pult.
//! Про кінець каже монітор стану сесії порталу XDG; `SIGTERM` і `SIGHUP`
//! Pult і так завершують одразу, без питань.

use futures::StreamExt as _;
use gpui::Context;

use crate::McShell;

impl McShell {
    /// Стежити за станом сесії робочого столу. Порталу нема (немає D-Bus
    /// сесії, портал не вміє монітор) — стеження нема.
    pub fn watch_desktop(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            use ashpd::desktop::inhibit::{InhibitProxy, SessionState};
            let Ok(proxy) = InhibitProxy::new().await else { return };
            let Ok(mut states) = proxy.receive_state_changed().await else { return };
            let Ok(monitor) = proxy.create_monitor(None, Default::default()).await else { return };
            while let Some(state) = states.next().await {
                let ending = !matches!(state.session_state(), SessionState::Running);
                if this.update(cx, |this, _| this.desktop_ending = ending).is_err() {
                    break;
                }
                // Порталу треба відповісти за секунду: інакше вихід чекає.
                if matches!(state.session_state(), SessionState::QueryEnd) {
                    let _ = proxy.query_end_response(&monitor).await;
                }
            }
        })
        .detach();
    }
}
