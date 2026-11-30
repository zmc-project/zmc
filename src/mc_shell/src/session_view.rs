//! Стан вікна за тривалістю життя (SPEC one-path OP-6.1–6.3): кожна
//! група — свій об'єкт зі своїм скиданням, а не поля, які чотири функції
//! скидають кожна по-своєму.

use super::*;

/// Сесія (OP-6.1): живе, поки живе сесія Opsbox. Скидається, коли сесію
/// закрито чи відібрано (`reset_session_state`, `relocate`), а не на новому
/// з'єднанні: повернення у свою сесію після обриву (P-5.8) лишає Runs,
/// документи й операції живими.
#[derive(Default)]
pub(crate) struct SessionView {
    /// Shell layer: Runs, Main log, показаний екран, питання на місці
    /// Prompt, показ команди в strip (SPEC §40.4, shell-layer-strip ST-3.2).
    pub(crate) shell: crate::shelllayer::ShellLayer,
    /// Run screen, на якому людина була в підхопленій сесії (EK-5.6):
    /// показується, щойно Run прийде подією підхоплення.
    pub(crate) return_run: Option<u64>,
    /// Блоки редактора команд меню, чиї Runs скінчились (SPEC transitions
    /// TS-11): кожен чекає повернення в свій редактор.
    pub(crate) ready_blocks: Vec<crate::usermenu::PendingBlock>,
    /// Частини відповідей протоколу «вікно звільнилось»: старт операції з
    /// діалогу чи F7, відкриття файла (EN-10.6). Чекачі операції — у ній
    /// самій; переходи панелі тримають свої частини.
    pub(crate) op_waiters: Vec<crate::cmd_server::CommandReply>,
    /// Чекачі `zmc-cmd Copy` і `Move`, чия операція ще не стартувала (ціль
    /// вирішує Opsbox): операція, що стартує, забирає їх собі й відповідає
    /// своїм кінцем (PT-7.6); не стартувала — статус 1.
    pub(crate) op_claim: Vec<futures::channel::oneshot::Sender<crate::cmd_server::Reply>>,
    /// Задачі з файлами, що саме йдуть (`run_fs_task`: F7, Link, Chmod…):
    /// `zmc-cmd` відповідає після.
    pub(crate) pending_fs: usize,
    /// Команда атрибутів, що йде (SO-5.6).
    pub(crate) attrs: Option<crate::fsop::FsOperation>,
    /// Сторінки й кроки простого переглядача (P-6.2).
    pub(crate) viewer_link: crate::viewerlink::ViewerLink,
    /// Сервер → каталог, з якого до нього підключились (`..` з кореня).
    pub(crate) sftp_return: std::collections::HashMap<mc_vfs::Server, mc_vfs::VfsPath>,
    /// Рядки швидкого перегляду й файл, розмір, час зміни, розмір панелі,
    /// для яких їх прочитано.
    pub(crate) quick_view_cache: std::cell::RefCell<Option<(QuickViewKey, crate::navigation::QuickView)>>,
    /// Файл, чий початок для швидкого перегляду зараз читається у фоні.
    pub(crate) quick_view_loading: std::cell::RefCell<Option<QuickViewKey>>,
    /// Дані режиму Info (F-1.18) і запис, для якого їх прочитано: шлях, час
    /// зміни й час зміни inode. `None` у даних — Opsbox їх не дав (VFS).
    pub(crate) info_cache: std::cell::RefCell<Option<(InfoKey, Option<mc_session::PathInfo>)>>,
    /// Запис, чиї дані Info зараз читаються у фоні.
    pub(crate) info_loading: std::cell::RefCell<Option<InfoKey>>,
    /// Останній повний вміст Info з розміром, для якого складено: поки
    /// дані нового запису читаються, панель тримає його (O-1.4).
    pub(crate) info_shown: std::cell::RefCell<Option<(usize, usize, Vec<String>)>>,
    /// Останній показаний chat кожного проєкту (CS-11.2): Run.
    pub(crate) last_chat: std::collections::HashMap<String, u64>,
    /// Цикли повернення копій для програм робочого столу (Open with):
    /// кожен живе, поки жива сесія (OP-5.5, EN-4.4).
    pub(crate) copy_loops: Vec<gpui::Task<()>>,
    /// Операції вікна (EN-10.1): на екрані й фонові; вікно операції на
    /// екрані — діалог стека модалок (TS-14).
    pub(crate) ops: Vec<crate::operations::Operation>,
}

impl SessionView {
    /// Нова сесія — нічого зі старої. Повертає квитки модалок сесії (питання
    /// операцій): відповідати на них уже нікуди (SC-1.2), і закриває їх
    /// той, хто тримає стек модалок, — `*self = Default` сам модалок не
    /// закриває.
    pub(crate) fn reset(&mut self) -> Vec<crate::modals::Ticket> {
        let tickets: Vec<crate::modals::Ticket> = self.ops.iter_mut().flat_map(|op| op.take_shown()).collect();
        // Розмір екрана Shell і Run — вікна, а не сесії: нова сесія стартує
        // свої термінали з ним, і до вікна теж (`plan_window`).
        let sizes = (self.shell.shells.size, self.shell.runs.size);
        *self = Self::default();
        (self.shell.shells.size, self.shell.runs.size) = sizes;
        tickets
    }
}

/// Запис, для якого прочитано дані Info: шлях, `mtime`, `ctime`.
pub(crate) type InfoKey = (String, i64, i64);
