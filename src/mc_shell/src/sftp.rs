//! SFTP link (F-11.4, `sftplink_cmd`): «SFTP to machine» і `cd sftp://…`
//! відкривають сервер у панелі через провайдер sftp (`mc_vfs::sftp`).
//! Чого `ssh` не вирішить сам (незнайомий ключ машини, пароль), він питає
//! діалогами. `..` з кореня сервера — туди, звідки прийшли. З'єднання
//! закриваються на виході.

use std::path::PathBuf;

use mc_vfs::VfsPath;

use super::*;

/// `sftp://…` чи `ops://…`: панель підключається до машини (питання про
/// ключ і пароль — людині).
pub(crate) fn remote_link(text: &str) -> bool {
    let text = text.trim().trim_start_matches('/');
    text.starts_with(mc_vfs::sftp::PREFIX) || text.starts_with(mc_vfs::OPS_PREFIX)
}

/// Історія поля «SFTP to machine» (I-15.8c).
const SFTP_HISTORY: &str = ":sftplink_cmd: SFTP to machine ";

/// Рядок «SFTP to machine» для історії поля: пароль із
/// `користувач:пароль@машина` вирізано (I-21.15a — пароль живе лише до кінця
/// підключення), решта — як набрано, з префіксом `sftp://` чи `ops://`, якщо
/// він був. Рядок, який не розбирається як адреса, в історію не йде: пароль у
/// ньому не відрізнити.
pub(crate) fn history_without_password(text: &str) -> Option<String> {
    let (prefix, path, password) = parse_link(text)?;
    if password.is_none() {
        return Some(text.trim().to_string());
    }
    let shown = path.display();
    let rest = shown.strip_prefix(mc_vfs::sftp::PREFIX).or_else(|| shown.strip_prefix(mc_vfs::OPS_PREFIX)).unwrap_or(&shown);
    Some(format!("{prefix}{rest}"))
}

/// Будь-який рядок для історії поля без паролів адрес у ньому
/// (`VPF_STRIP_PASSWORD` MC, `lib/vfs/path.c:582`; I-21.15a): у кожній адресі
/// `sftp://` чи `ops://` з `користувач:пароль@` пароль вирізано, решта — як
/// набрано. Історія полів їде у валізі між машинами (R-168), тож чистка — на
/// вході в історію, для всіх полів, а не в кожному полі окремо.
pub(crate) fn strip_passwords(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = [mc_vfs::sftp::PREFIX, mc_vfs::OPS_PREFIX].iter().filter_map(|prefix| rest.find(prefix).map(|at| (at, prefix.len()))).min() {
        let (start, len) = at;
        let (before, from) = rest.split_at(start + len);
        out.push_str(before);
        // Частина адреси до шляху: `користувач:пароль@машина:порт`.
        let authority_len = from.find(['/', ' ', '\t', '\n']).unwrap_or(from.len());
        let (authority, tail) = from.split_at(authority_len);
        match authority.rfind('@').map(|at| authority.split_at(at)) {
            Some((user_info, host)) if user_info.contains(':') => {
                out.push_str(user_info.split(':').next().unwrap_or_default());
                out.push_str(host);
            }
            _ => out.push_str(authority),
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Рядок «SFTP to machine» чи `cd sftp://…`: префікс, як його набрано
/// (`sftp://`, `ops://` чи порожній), шлях і пароль — розбором VFS
/// (`VfsPath::parse_with_password`), тож і архів в архіві на сервері
/// (I-21.2). Без префікса — машина SFTP: поле просить ім'я машини.
fn parse_link(text: &str) -> Option<(&'static str, VfsPath, Option<String>)> {
    let rest = text.trim().trim_start_matches('/');
    let prefix = [mc_vfs::OPS_PREFIX, mc_vfs::sftp::PREFIX].into_iter().find(|prefix| rest.starts_with(prefix)).unwrap_or("");
    let (path, password) = if prefix.is_empty() {
        VfsPath::parse_with_password(&format!("{}{rest}", mc_vfs::sftp::PREFIX))?
    } else {
        VfsPath::parse_with_password(rest)?
    };
    Some((prefix, path, password))
}

/// Що зробити, коли машина підключилась після питання людині.
pub(crate) enum Connected {
    /// Панель — у шлях (перехід, SFTP link), курсор — на ім'я, якщо
    /// його просили: ім'я належить цьому запитові й зникає разом із ним
    /// (Esc на паролі, No на ключ, збій — DC-1.8, AO-1.3).
    Enter(Option<std::ffi::OsString>),
    /// Панелізувати наново ці імена від шляху (PT-6.9).
    Panelize(Vec<std::ffi::OsString>),
    /// Перечитати панелізований список панелі (PT-6.9).
    Restat,
}

impl McShell {
    /// Left / Right → «SFTP link...» (`sftplink_cmd`, `nice_cd`).
    pub(crate) fn connect_sftp(&mut self, action: &ConnectSftp, _w: &mut Window, cx: &mut Context<Self>) {
        let side = action.side.unwrap_or(self.active);
        self.modals.show(crate::input_dialog::InputDialog::new("SFTP to machine", "Enter machine name (F1 for details):".into(), self.history_input(self.sftp_last.clone(), 40, SFTP_HISTORY).history_as(history_without_password), move |this, value, _, cx| {
            if !value.trim().is_empty() { this.sftp_cd(side, &value, None, cx); }
        }).boxed());
        cx.notify();
    }

    /// Відповідь на «SFTP to machine» чи `cd sftp://…`; `select` — ім'я для
    /// курсора, що їде з підключенням до переходу (AO-1.3).
    pub(crate) fn sftp_cd(&mut self, side: Side, text: &str, select: Option<std::ffi::OsString>, cx: &mut Context<Self>) {
        // `ops://` — хост з Opsbox (SPEC pult-opsbox розділ 14): рядок той
        // самий, що в SFTP, пароль у ньому — так само лише для підключення.
        let Some((prefix, path, password)) = parse_link(text) else {
            self.sftp_error(format!("Cannot change directory to\n{text}"), cx);
            return;
        };
        if prefix == mc_vfs::OPS_PREFIX {
            self.sftp_open(side, path, password, Connected::Enter(select), cx);
            return;
        }
        // Пароль живе лише до кінця підключення (I-21.15a): у полі наступного
        // разу — розібраний шлях без нього.
        self.sftp_last = path.display().trim_start_matches(mc_vfs::sftp::PREFIX).to_string();
        self.sftp_open(side, path, password, Connected::Enter(select), cx);
    }

    /// Підключається до сервера шляху `path`; підключено — `then`.
    fn sftp_open(&mut self, side: Side, path: VfsPath, password: Option<String>, then: Connected, cx: &mut Context<Self>) {
        let Some(server) = path.server() else {
            return;
        };
        // Підключається Opsbox: SFTP-панель — частина роботи з файлами на
        // хості (P-8.4); питання про ключ і пароль — тут, людині.
        let (server, ops) = (server.clone(), matches!(path, VfsPath::Ops { .. }));
        // Поки `ssh` підключається, він може питати, тож вікно чекає саме на
        // нього: заглушка тримає клавіші, а Esc кидає підключення (O-1.4).
        // Адресат — панель без нового переходу: перечитування того самого
        // каталогу підключення не відкидає (AO-1.2, R-33).
        let panel = self.nav_target(side);
        let call = crate::call::Call::action().wait_saying(format!("Connecting to {}", server.label()));
        let questions = self.ssh_questions_with(password.map(|password| (server.clone(), password)), cx);
        self.call_result(panel.clone(), call, move |host| async move { host.vfs().connect(&server, ops, questions).await }, move |this, result, cx| {
            let Some(side) = this.target_side(&panel) else {
                return;
            };
            match result.passed_on() {
                Ok(()) => match then {
                    Connected::Enter(select) => this.sftp_entered(side, path, select, cx),
                    Connected::Panelize(names) => this.panelize_in_background(side, path, names, cx),
                    Connected::Restat => this.reload_panel(side, cx),
                },
                // Людина відмовилась відповідати `ssh`. Переходу не буде —
                // ім'я для курсора йде геть разом із `then` (R-262, AO-1.3).
                Err(mc_vfs::VfsError::Cancelled) => {}
                Err(err) => this.cannot_connect(&path, &err, cx),
            }
        }, cx);
    }

    /// Підключено: панель на сервер; звідки прийшли — туди поверне `..` з
    /// кореня.
    fn sftp_entered(&mut self, side: Side, path: VfsPath, select: Option<std::ffi::OsString>, cx: &mut Context<Self>) {
        self.remember_sftp_return(side, &path);
        self.load_and_select(side, path, select, cx);
    }

    /// Панель `side` іде на сервер `path` не з сервера: її каталог — те, куди
    /// поверне `..` з кореня сервера (`sftp_leave`).
    pub(crate) fn remember_sftp_return(&mut self, side: Side, path: &VfsPath) {
        if let Some(server) = path.server()
            && self.list(side).cwd.server().is_none()
        {
            let from = self.list(side).cwd.clone();
            self.session.sftp_return.insert(server.clone(), from);
        }
    }

    /// Панель не прочитала сервер `path`, бо не підключилась: `ssh` потрібна
    /// людина — підключення з діалогами, а після нього `then`; решта —
    /// повідомлення.
    pub(crate) fn sftp_connect_failed(&mut self, side: Side, path: VfsPath, err: mc_vfs::VfsError, then: Connected, cx: &mut Context<Self>) {
        match err {
            mc_vfs::VfsError::ConnectAsks => self.sftp_open(side, path, None, then, cx),
            err => self.cannot_connect(&path, &err, cx),
        }
    }

    fn cannot_connect(&mut self, path: &VfsPath, err: &mc_vfs::VfsError, cx: &mut Context<Self>) {
        if let Some(server) = path.server() {
            self.sftp_error(format!("Cannot connect to {}\n{err}", server.label()), cx);
        }
    }

    fn sftp_error(&mut self, body: String, cx: &mut Context<Self>) {
        self.modals.error(body);
        cx.notify();
    }

    /// `..` з кореня сервера чи іншого хоста: каталог, з якого підключались
    /// (нема — домашній). Коли — вирішує та сама ознака, що й рядок `..`
    /// панелі (`leaves_root`, OP-7.3).
    pub(crate) fn sftp_leave(&self, from: &VfsPath) -> Option<VfsPath> {
        if from.parent().is_some() || !from.leaves_root() {
            return None;
        }
        let (VfsPath::Sftp { server, .. } | VfsPath::Ops { server, .. }) = from else {
            return None;
        };
        Some(self.session.sftp_return.get(server).cloned().unwrap_or_else(|| {
            VfsPath::Local(self.host_facts().home().unwrap_or_else(|| "/".into()))
        }))
    }

    /// Каталог панелі на диску — для Runs і зовнішніх програм (MC: subshell
    /// лишається в останньому локальному каталозі). Архів — каталог,
    /// де він лежить; сервер — каталог, з якого до нього підключились.
    pub(crate) fn local_dir(&self, side: Side) -> PathBuf {
        // Локальний каталог шляху: сам каталог чи той, де лежить архів.
        fn on_disk(path: &VfsPath) -> Option<PathBuf> {
            match (path, path.outermost()) {
                (VfsPath::Local(dir), _) => Some(dir.clone()),
                (_, VfsPath::Local(file)) => file.parent().map(PathBuf::from),
                _ => None,
            }
        }
        let cwd = &self.list(side).cwd;
        on_disk(cwd)
            .or_else(|| match cwd.outermost() {
                VfsPath::Sftp { server, .. } | VfsPath::Ops { server, .. } => self.session.sftp_return.get(server).and_then(on_disk),
                _ => None,
            })
            .unwrap_or_else(|| self.host_facts().home().unwrap_or_else(|| "/".into()))
    }

    /// Вихід: копії для програм машини Pult (P-8.2, EN-4.4) — геть явно,
    /// крім лишених людині: `cx.quit()` не гарантує `Drop` полів вікна.
    /// Копія, змінена після останнього запису на місце, лишається людині без
    /// спроби запису: вихід, що записує, уже записав її (`quit_finish`), а
    /// вихід без зв'язку й на кінці сесії робочого столу записати її не може
    /// (EK-4.6, EK-4.7, R-188). З'єднання SFTP і копії на хості прибирає
    /// Opsbox.
    pub(crate) fn sftp_disconnect_all(&mut self) {
        for desktop in &self.desktop_copies {
            desktop.keep_if_changed();
        }
        self.desktop_copies.clear();
        mc_vfs::clean_temp_root();
    }
}

#[cfg(test)]
mod tests {
    use super::{history_without_password, parse_link, strip_passwords};

    /// R-168: пароль адреси не йде в історію жодного поля.
    #[test]
    fn пароль_адреси_в_історію_не_йде() {
        assert_eq!(strip_passwords("sftp://me:secret@host/dir"), "sftp://me@host/dir");
        assert_eq!(strip_passwords("cd ops://u:p@h:22/x and sftp://a@b/c"), "cd ops://u@h:22/x and sftp://a@b/c");
        assert_eq!(strip_passwords("/local/path:with@chars"), "/local/path:with@chars");
        assert_eq!(strip_passwords("sftp://host"), "sftp://host");
    }

    #[test]
    fn history_drops_password() {
        assert_eq!(history_without_password("u:p@h").as_deref(), Some("u@h/"));
        assert_eq!(history_without_password("sftp://u:secret@h:2222/srv").as_deref(), Some("sftp://u@h:2222/srv"));
        assert_eq!(history_without_password("ops://u:secret@h/x").as_deref(), Some("ops://u@h/x"));
        assert_eq!(history_without_password(" u@h ").as_deref(), Some("u@h"));
        assert_eq!(history_without_password("h").as_deref(), Some("h"));
        for text in ["u:p@h", "sftp://u:secret@h:2222/srv", "ops://u:secret@h/x"] {
            let kept = history_without_password(text).unwrap();
            assert!(!kept.contains("secret") && !kept.contains(":p@"), "{kept}");
        }
        assert_eq!(history_without_password("u:secret@h/d/a.tar/utar://x").as_deref(), Some("u@h/d/a.tar/utar://x"));
    }

    /// Архів в архіві на сервері (I-21.2): `utar://` — не каталог на
    /// сервері, пароль — лише із зовнішньої частини.
    #[test]
    fn archive_inside_archive_on_server() {
        let text = "sftp://h/d/a.tar/utar://x/b.tgz/utar://y";
        let (prefix, path, password) = parse_link(text).unwrap();
        assert_eq!((prefix, password), ("sftp://", None));
        assert_eq!(path, mc_vfs::VfsPath::parse(text).unwrap());
        assert_eq!(path.display(), text);
        let (_, path, password) = parse_link("sftp://u:secret@h/d/a.tar/utar://x").unwrap();
        assert_eq!(password.as_deref(), Some("secret"));
        assert_eq!(path.display(), "sftp://u@h/d/a.tar/utar://x");
        assert_eq!(path.server().map(|server| server.host.as_str()), Some("h"));
        let (_, path, _) = parse_link("ops://h/n.md/md://01 A").unwrap();
        assert_eq!(path.display(), "ops://h/n.md/md://01 A");
        assert!(matches!(path.outermost(), mc_vfs::VfsPath::Ops { .. }));
        let (_, path, _) = parse_link("h/srv").unwrap();
        assert_eq!(path.display(), "sftp://h/srv");
    }
}
