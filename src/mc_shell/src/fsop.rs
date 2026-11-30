//! Файлова команда з інтерфейсу (bigjob state-owners §5): що їй потрібно від
//! джерела й цілі, звідки вона почалась і один кінець для всіх команд.

use super::*;
use crate::targets::Target;

/// Команди, які Pult перевіряє сам, бо вони йдуть повз рушій операцій.
/// Copy, Paste, Move і Delete: Markdown перевіряє рушій гачками
/// `prepare_target` і `prepare_move` (TR-4.3, MD-6.3, MD-6.4); архів лише
/// для читання — Pult (F-11.2), до діалогу.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FsCommand {
    /// Copy з буфера в панель (Paste), Move, Delete: джерело чи ціль — не
    /// архів.
    Write,
    /// Shift+F6: перейменування; розділ документа — ні (MD-5.2).
    MoveSingle,
    MkDir,
    /// Link, Symlink, Relative symlink: з документа посилання не
    /// починаються (MD-5.2).
    Link,
    EditSymlink,
    /// Chmod, Chown, Advanced chown.
    Attrs,
}

/// Що потрібно від місця.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Need {
    write: bool,
    not_markdown: bool,
    /// Лише машина табору: сервер чи архів — ні.
    local: bool,
}

const NONE: Need = Need { write: false, not_markdown: false, local: false };
const WRITE: Need = Need { write: true, not_markdown: false, local: false };
const WRITE_NOT_MD: Need = Need { write: true, not_markdown: true, local: false };
const NOT_MD: Need = Need { write: false, not_markdown: true, local: false };
const LOCAL: Need = Need { write: false, not_markdown: false, local: true };

/// Таблиця дозволів (SO-5.2): що потрібно від джерела й від цілі.
fn needs(command: FsCommand) -> (Need, Need) {
    match command {
        FsCommand::Write => (WRITE, NONE),
        FsCommand::MoveSingle => (WRITE_NOT_MD, NONE),
        FsCommand::MkDir => (NONE, WRITE_NOT_MD),
        FsCommand::Link => (NOT_MD, WRITE_NOT_MD),
        FsCommand::EditSymlink => (LOCAL, NONE),
        FsCommand::Attrs => (WRITE_NOT_MD, NONE),
    }
}

/// Відмова місця `path` за потребою `need`: текст для людини.
fn refusal(need: Need, path: &mc_vfs::VfsPath) -> Option<String> {
    let markdown = matches!(path, mc_vfs::VfsPath::Markdown { .. });
    if need.not_markdown && markdown {
        return Some("Not supported in a Markdown document".into());
    }
    if need.write && !mc_vfs::caps(path).write {
        return Some("Archive is read-only".into());
    }
    if need.local && !matches!(path, mc_vfs::VfsPath::Local(_)) {
        return Some(match path {
            mc_vfs::VfsPath::Archive { .. } => "Archive is read-only".into(),
            other => format!("Not supported on\n{}", other.display()),
        });
    }
    None
}

/// Звідки команда почалась (SO-5.4): каталог панелі для підпису й позначки,
/// які вона знімає, — до будь-якого `await`.
pub(crate) struct Origin {
    pub(crate) dir: mc_vfs::VfsPath,
    pub(crate) marks: Option<Target>,
}

/// Команда атрибутів, що йде (Chmod, Chown, Advanced chown, SO-5.6): панель,
/// з якої почали, «Ignore all» і що вийшло — для одного кінця (`fs_finish`).
pub(crate) struct FsOperation {
    source: Target,
    ignore_all: bool,
    errors: usize,
    aborted: bool,
}

impl McShell {
    /// Чи можна почати `command` з активної панелі в ціль `target` (каталог,
    /// куди вона пише; `None` — сама панель). Ні — людині пояснено.
    pub(crate) fn fs_allowed(&mut self, command: FsCommand, target: Option<&mc_vfs::VfsPath>, cx: &mut Context<Self>) -> bool {
        let (source, into) = needs(command);
        let cwd = self.list(self.active).cwd.clone();
        let refused = refusal(source, &cwd).or_else(|| refusal(into, target.unwrap_or(&cwd)));
        let Some(text) = refused else { return true };
        self.modals.error(text);
        cx.notify();
        false
    }

    /// Звідки почалась операція над `targets`. `single` — команда лише над
    /// записом під курсором (Shift+F5, Shift+F6): позначок вона не чіпає,
    /// навіть коли запис серед позначених (`file.c:3655`, `!force_single`).
    pub(crate) fn fs_origin(&self, targets: &[crate::operations::Target], single: bool) -> Origin {
        Origin { dir: self.list(self.active).cwd.clone(), marks: self.marks_target(targets).filter(|_| !single) }
    }

    /// Початок команди атрибутів: «Ignore all» — заново.
    pub(crate) fn attrs_begin(&mut self) {
        let source = self.content_dir_target(self.active);
        self.session.attrs = Some(FsOperation { source, ignore_all: false, errors: 0, aborted: false });
    }

    /// «Ignore all» уже відповіли: до кінця команди помилки — без питань.
    pub(crate) fn attrs_ignore_all(&self) -> bool {
        self.session.attrs.as_ref().is_some_and(|op| op.ignore_all)
    }

    pub(crate) fn attrs_set_ignore_all(&mut self) {
        if let Some(op) = self.session.attrs.as_mut() {
            op.ignore_all = true;
        }
    }

    /// Файл не вдався (пропущено чи повідомлено).
    pub(crate) fn attrs_error(&mut self) {
        if let Some(op) = self.session.attrs.as_mut() {
            op.errors += 1;
        }
    }

    /// Abort, Cancel чи Esc на заглушці: решту не оброблено.
    pub(crate) fn attrs_abort(&mut self) {
        if let Some(op) = self.session.attrs.as_mut() {
            op.aborted = true;
        }
    }

    /// Кінець команди атрибутів — тим самим правилом, що Copy, Move, Delete
    /// (B-141).
    pub(crate) fn file_attrs_finish(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.session.attrs.take() else {
            self.refresh_both(cx);
            return;
        };
        self.fs_finish(Some(&op.source), op.errors, op.aborted, cx);
    }

    /// Один кінець файлової команди (SO-5.3): позначки знімаються лише з
    /// панелі-джерела, лише поки вона в тому самому каталозі, лише без Abort і
    /// помилок — після них позначене лишається для повтору (MC знімає лише
    /// оброблені, `file.c:3654`); перечитуються обидві панелі; чекачі
    /// `zmc-cmd` відпускаються.
    pub(crate) fn fs_finish(&mut self, marks: Option<&Target>, errors: usize, aborted: bool, cx: &mut Context<Self>) {
        if let Some(side) = marks.and_then(|marks| self.target_side(marks))
            && !aborted
            && errors == 0
        {
            self.list_mut(side).marked.clear();
        }
        self.refresh_both(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn markdown() -> mc_vfs::VfsPath {
        mc_vfs::VfsPath::Markdown { file: Box::new(mc_vfs::VfsPath::Local("/t/doc.md".into())), inner: String::new() }
    }

    fn archive() -> mc_vfs::VfsPath {
        mc_vfs::VfsPath::Archive { file: Box::new(mc_vfs::VfsPath::Local("/t/a.tar".into())), inner: "x".into() }
    }

    /// SO-5.7: таблиця дозволів.
    #[test]
    fn таблиця_дозволів() {
        let local = mc_vfs::VfsPath::Local("/t".into());
        let (source, target) = needs(FsCommand::Link);
        assert_eq!(refusal(target, &archive()).as_deref(), Some("Archive is read-only"), "Link в архів відмовляє");
        assert!(refusal(source, &markdown()).is_some(), "Link з документа Markdown відмовляє");
        assert!(refusal(source, &local).is_none());
        let (_, target) = needs(FsCommand::MkDir);
        assert!(refusal(target, &markdown()).is_some(), "MkDir з абсолютним шляхом у Markdown відмовляє");
        let (source, target) = needs(FsCommand::Write);
        assert!(refusal(source, &markdown()).is_none() && refusal(target, &markdown()).is_none(), "F6 з документа Markdown — рушію");
        assert!(refusal(source, &archive()).is_some());
        let (source, _) = needs(FsCommand::MoveSingle);
        assert!(refusal(source, &markdown()).is_some(), "Shift+F6 у документі — ні");
        let (source, _) = needs(FsCommand::EditSymlink);
        assert!(refusal(source, &archive()).is_some());
        assert!(refusal(source, &local).is_none());
    }
}
