//! Командний інтерфейс (`doc/SPEC-zmc-cmd.md` §3): сокет
//! сесії — в Opsbox, бо скрипти працюють на його хості (bigjob pult-opsbox
//! P-6.7); виклик приходить сюди приймачем команд і виконується тим самим
//! шляхом, що з клавіші; відповідь іде назад, коли команда скінчилась.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use futures::StreamExt as _;
use futures::channel::oneshot;
use mc_cmd::protocol::{Request, Status};
use mc_cmd::registry::Spec;

use super::*;

/// Відповідь на виклик.
pub(crate) struct Reply {
    status: Status,
    message: String,
    items: Vec<String>,
    /// `Get … local`: місця, які копіює Opsbox (SPEC §48 TS-3.3).
    local: Vec<mc_vfs::VfsPath>,
}

impl Reply {
    pub(crate) fn ok(items: Vec<String>) -> Self {
        Self {
            status: Status::Ok,
            message: String::new(),
            items,
            local: Vec::new(),
        }
    }

    /// `Get … local`: місця для копій — Opsbox копіює їх сам і відповідає
    /// шляхами копій.
    pub(crate) fn local(places: Vec<mc_vfs::VfsPath>) -> Self {
        Self { local: places, ..Self::ok(Vec::new()) }
    }

    pub(crate) fn fail(status: Status, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            items: Vec::new(),
            local: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn status(&self) -> Status {
        self.status
    }

    #[cfg(test)]
    pub(crate) fn message(&self) -> &str {
        &self.message
    }
}

/// Перехід, що його перебив інший перехід тієї самої панелі (PT-7.8).
pub(crate) const PANEL_WENT_ELSEWHERE: &str = "cancelled: the panel went elsewhere";

pub(crate) type ReplySender = oneshot::Sender<Reply>;

/// Відпущена частина без кінця: її робота пропала разом із сесією вікна.
const COMMAND_DROPPED: &str = "the command was dropped";

/// Відповідь `zmc-cmd` команді, чий кінець складається з кількох частин
/// (CI-2.7): обробник дії, переходи панелей і перечитування, які він почав,
/// і «вікно звільнилось». Кожна частина тримає свою ручку (`part`) і кінчає її
/// сама — `done` чи `fail` з текстом, показаним людині; відповідь іде, коли
/// відпущено останню: 0, або статус 1 з першою невдачею. Ручка, відпущена
/// без кінця, — невдача «the command was dropped».
pub(crate) struct CommandReply(Option<Rc<CommandShared>>);

struct CommandShared {
    reply: RefCell<Option<ReplySender>>,
    failure: RefCell<Option<String>>,
}

impl Drop for CommandShared {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(match self.failure.take() {
                None => Reply::ok(Vec::new()),
                Some(text) => Reply::fail(Status::Failed, text),
            });
        }
    }
}

impl CommandReply {
    pub(crate) fn new(reply: ReplySender) -> Self {
        Self(Some(Rc::new(CommandShared { reply: RefCell::new(Some(reply)), failure: RefCell::new(None) })))
    }

    /// Ще одна частина тієї самої відповіді.
    pub(crate) fn part(&self) -> Self {
        Self(self.0.clone())
    }

    /// Частина скінчилась успішно.
    pub(crate) fn done(mut self) {
        self.0.take();
    }

    /// Частина не вдалась: перша невдача — текст відповіді.
    pub(crate) fn fail(mut self, text: impl Into<String>) {
        if let Some(shared) = self.0.take() {
            shared.failure.borrow_mut().get_or_insert_with(|| text.into());
        }
    }
}

impl Drop for CommandReply {
    fn drop(&mut self) {
        if let Some(shared) = self.0.take() {
            shared.failure.borrow_mut().get_or_insert_with(|| COMMAND_DROPPED.to_string());
        }
    }
}

/// Відповідь на питання про непорожній каталог — задачі видалення.
#[derive(Clone, Debug)]
pub(crate) struct RecursiveReply(pub(crate) Rc<RefCell<Option<oneshot::Sender<mc_fileops::Recursive>>>>);

impl RecursiveReply {
    pub(crate) fn send(&self, answer: mc_fileops::Recursive) {
        if let Some(sender) = self.0.borrow_mut().take() {
            let _ = sender.send(answer);
        }
    }
}

/// Відповідь діалогу `Input` клієнту: введений рядок; скасування — сендер
/// просто зникає разом із діалогом.
#[derive(Clone, Debug)]
pub(crate) struct InputReply<T = String>(pub(crate) Rc<RefCell<Option<oneshot::Sender<T>>>>);

impl<T> InputReply<T> {
    pub(crate) fn new(sender: oneshot::Sender<T>) -> Self {
        Self(Rc::new(RefCell::new(Some(sender))))
    }

    pub(crate) fn send(&self, value: T) {
        if let Some(sender) = self.0.borrow_mut().take() {
            let _ = sender.send(value);
        }
    }
}

/// Дія за іменем команди — таблиця бінарника (`action_for`).
pub type CommandResolver = fn(&str) -> Option<Box<dyn gpui::Action>>;

/// Команда екрана для протоколу (CX-2.1, B-106): контекст keymap, ім'я
/// команди в ньому й клавіша, як у меню, — для самоопису. Перелік рахує
/// `keyplace::screen_commands` з поточного keymap (SPEC key-place KP-2.4).
#[derive(Clone, Debug)]
pub struct ScreenCommand {
    pub context: &'static str,
    pub name: String,
    pub key: Option<String>,
}

impl ScreenCommand {
    /// Ім'я в протоколі: контекст і команда через дефіс (`editor-Goto`), бо
    /// ті самі імена є й у панелей (`Search`, `Copy`). Модуль Python зве її
    /// `editor_Goto`.
    fn wire_name(&self) -> String {
        format!("{}-{}", self.context, self.name)
    }

    /// Шар екрана, на якому команда діє.
    pub(crate) fn layer(&self) -> crate::input::InputLayer {
        match self.context {
            "editor" => crate::input::InputLayer::Editor,
            "viewer" => crate::input::InputLayer::Viewer,
            _ => crate::input::InputLayer::DiffViewer,
        }
    }

    fn screen_title(&self) -> &'static str {
        match self.context {
            "editor" => "Editor",
            "viewer" => "Viewer",
            _ => "Diff viewer",
        }
    }

    pub(crate) fn screen_name(&self) -> &'static str {
        match self.context {
            "editor" => "editor",
            "viewer" => "viewer",
            _ => "diff viewer",
        }
    }
}

impl McShell {
    /// Попередження для людини (keymap користувача тощо).
    pub fn warn(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice(text, cx);
    }

    /// Дії за іменами команд дає бінарник (`action_for`).
    pub fn set_command_resolver(&mut self, resolver: CommandResolver) {
        self.command_resolver = Some(resolver);
    }

    /// Команди сесії приймає Pult: сокет (`<pid Opsbox>-<сесія>.sock`,
    /// CI-3.1, CI-3.2) слухає Opsbox і пересилає виклики сюди.
    pub fn start_command_server(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // Виклик, що чекає кінця файлової операції, відповідає, коли її
        // вже нема (CI-2.7).
        cx.observe_self(|this, _| this.release_op_waiters()).detach();
        self.register_command_sink(cx);
    }

    /// Приймач команд — у сесію Opsbox (і знову після повторного
    /// підключення, P-5.8).
    pub(crate) fn register_command_sink(&mut self, cx: &mut Context<Self>) {
        let (Some(host), Some(handle)) = (self.quiet(), self.window_handle) else {
            return;
        };
        let (socket, mut calls) = host.command_calls();
        cx.spawn(async move |this, cx| {
            if let Err(err) = socket.await {
                this.update(cx, |this, cx| this.notice(format!("command socket: {err}"), cx)).ok();
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Some(call) = calls.next().await {
                let (reply, answer) = oneshot::channel::<Reply>();
                let request = Request { command: call.command, args: call.args, data: call.data };
                let back = call.reply;
                let alive = cx.update_window(handle, |_, window, cx| {
                    this.update(cx, |this, cx| this.external_call(request, reply, window, cx))
                });
                if !matches!(alive, Ok(Ok(()))) {
                    break;
                }
                // Відповідь — коли команда скінчилась; не тримаючи наступних.
                cx.spawn(async move |_| {
                    let reply = answer.await.unwrap_or_else(|_| Reply::fail(Status::Failed, COMMAND_DROPPED));
                    back.send(mc_session::commands::CallReply { status: reply.status as u8, message: reply.message, items: reply.items, local: reply.local });
                })
                .detach();
            }
        })
        .detach();
    }

    /// Частина «вікно звільнилось» (AO-3.1) — лише для дій без власного
    /// кінця: відкриття файла, виклик Opsbox із заглушкою, перехід панелі,
    /// що ще йде (PT-7.7). Операція, задача з файлами, Copy і Move з
    /// аргументами кінчають свої частини самі, тож їхні вікна й питання тут
    /// не рахуються (AO-3.5, R-182, R-384).
    fn release_op_waiters(&mut self) {
        let busy = self.waiting() || self.modals.top_is::<crate::messages::WaitDialog>();
        if !busy {
            // Частина «вікно звільнилось» скінчилась; невдачу, якщо була,
            // назвали частини самої дії (CI-2.7).
            for waiter in self.session.op_waiters.drain(..) {
                waiter.done();
            }
        }
    }

    /// `f` — дія команди протоколу: переходи й перечитування, які вона почне,
    /// беруть частини `reply` (`command_part`). Після дії частина виклику
    /// вертається — їй ще чекати, доки вікно звільниться.
    fn with_command_reply<R>(&mut self, reply: CommandReply, f: impl FnOnce(&mut Self) -> R) -> (R, CommandReply) {
        let outer = self.command_reply.replace(reply);
        let result = f(self);
        let reply = std::mem::replace(&mut self.command_reply, outer).expect("відповідь команди лежить, поки йде її дія");
        (result, reply)
    }

    /// Частина відповіді команди протоколу, чия дія саме йде: перехід чи
    /// перечитування, почате нею, кінчає її своїм результатом (CI-2.7). Поза
    /// дією протоколу (клавіша, продовження) — нічого.
    pub(crate) fn command_part(&self) -> Option<CommandReply> {
        self.command_reply.as_ref().map(CommandReply::part)
    }

    /// Продовження дії виклику, що йде після відповіді Opsbox (`call_result`):
    /// частина `part`, взята в самій дії, знову стоїть відповіддю, і те, що
    /// продовження почне, бере частини від неї (R-141). `f` каже, чим
    /// продовження скінчилось: `Err` — текст відмови (дію не почато), і
    /// частина кінчається ним, а не успіхом (AO-3.3).
    pub(crate) fn within_command(&mut self, part: Option<CommandReply>, f: impl FnOnce(&mut Self) -> Result<(), String>) {
        match part {
            Some(part) => match self.with_command_reply(part, f) {
                (Ok(()), part) => part.done(),
                (Err(text), part) => part.fail(text),
            },
            None => {
                let _ = f(self);
            }
        }
    }

    /// Текст повідомлення, показаного людині зверху: причина для `zmc-cmd`,
    /// чия дія не вдалась (PT-7.7).
    pub(crate) fn shown_message(&self) -> Option<String> {
        self.modals.top_as::<crate::messages::MessageDialog>().map(|message| message.body.clone())
    }

    /// Реєстр: вбудовані команди й користувацькі (`args:list?`, CI-6.4).
    fn registry(&mut self, cx: &mut Context<Self>) -> (Vec<Spec>, Vec<mc_cmd::usercmd::UserCommand>) {
        let user = self.user_commands(cx);
        let mut specs = mc_cmd::registry::builtin();
        // Клавіша — з робочого keymap, як у меню над панелями з Prompt
        // (I-6.7a, SPEC key-place KP-2.3), а не вписана в опис.
        for spec in &mut specs {
            if let Some(key) = crate::keyplace::section_key("prompt", &spec.name) {
                spec.description = format!("{} ({key})", spec.description);
            }
        }
        for command in crate::keyplace::screen_commands() {
            let key = command.key.as_ref().map(|key| format!(" ({key})")).unwrap_or_default();
            specs.push(Spec {
                name: command.wire_name(),
                args: Vec::new(),
                output: mc_cmd::registry::Output::None,
                description: format!("{}: {}{key}", command.screen_title(), command.name),
                bare: true,
            });
        }
        for command in &user {
            specs.push(Spec {
                name: command.name.clone(),
                args: vec![mc_cmd::registry::Arg {
                    name: "args".into(),
                    ty: mc_cmd::registry::ArgType::List,
                    optional: true,
                }],
                output: mc_cmd::registry::Output::None,
                description: command.description.clone(),
                bare: true,
            });
        }
        (specs, user)
    }

    /// Виклик через протокол: перевірка, «зайнято», виконання.
    fn external_call(&mut self, request: Request, reply: ReplySender, window: &mut Window, cx: &mut Context<Self>) {
        let (specs, user) = self.registry(cx);
        let Some(spec) = specs.iter().find(|s| s.name == request.command) else {
            let _ = reply.send(Reply::fail(
                Status::BadRequest,
                format!("unknown command {}", request.command),
            ));
            return;
        };
        if let Err(message) = spec.check(&request.args, request.data.is_some()) {
            let _ = reply.send(Reply::fail(Status::BadRequest, message));
            return;
        }
        let name = spec.name.as_str();
        crate::moves::command("zmc-cmd", name);
        // Поки відкритий діалог, виклик не проходить; читання — завжди (CI-2.6).
        let busy = self.input_layer().blocked();
        if busy && !matches!(name, "Get" | "CommandList") {
            let _ = reply.send(Reply::fail(Status::Busy, "busy: a dialog is open"));
            return;
        }
        if let Some(command) = user.iter().find(|c| c.name == name) {
            let done = self.run_user_command(command, &request.args, window, cx);
            cx.spawn(async move |_, _| {
                let _ = reply.send(match done.await {
                    Ok(Ok(())) => Reply::ok(Vec::new()),
                    Ok(Err(message)) => Reply::fail(Status::Failed, message),
                    Err(_) => Reply::fail(Status::Failed, "cancelled"),
                });
            })
            .detach();
            return;
        }
        // Команда екрана — над активним екраном свого типу (CX-2.1).
        if let Some(command) = crate::keyplace::screen_commands().into_iter().find(|c| c.wire_name() == name) {
            if self.input_layer().screen() != Some(command.layer()) {
                let _ = reply.send(Reply::fail(Status::Failed, format!("{name}: no active {}", command.screen_name())));
                return;
            }
            match crate::keyplace::action(command.context, &command.name) {
                // Відповідь — після дії, коли вікно вільне, як у команди панелі
                // (CI-2.7, R-139): `dispatch_action` лише відкладає дію, тож
                // чекач стає в чергу наступним відкладеним кроком — уже після
                // неї; невдача — з показаним текстом.
                Some(action) => {
                    // Перший етап F4 розбирає команду, як клавішу, і забрану
                    // відповідають одразу, як на клавішу (FS-3.3, AO-3.6, R-81).
                    if self.dispatch_screen_action(action, window, cx) {
                        let _ = reply.send(Reply::ok(Vec::new()));
                        return;
                    }
                    let reply = CommandReply::new(reply);
                    cx.defer_in(window, move |this, _, cx| {
                        this.session.op_waiters.push(reply);
                        cx.notify();
                    });
                }
                None => {
                    let _ = reply.send(Reply::fail(Status::Failed, format!("{name} is not available")));
                }
            }
            return;
        }
        match name {
            // Індексація lscode (SPEC lscode LC-4.1): перший аргумент —
            // назва проєкту, якщо такий є, решта — змінені файли.
            "Reindex" => {
                let mut args = request.args.clone();
                let named = args.first().filter(|first| self.projects.iter().any(|p| p.name == **first)).cloned();
                let root = match named {
                    Some(name) => {
                        args.remove(0);
                        self.project_camp_dir(&name)
                    }
                    None => self.lscode_root(),
                };
                match root {
                    Ok(root) => {
                        let files = (!args.is_empty()).then(|| args.iter().map(std::path::PathBuf::from).collect());
                        self.lscode_reindex(root, files, window, cx);
                        let _ = reply.send(Reply::ok(Vec::new()));
                    }
                    Err(text) => {
                        let _ = reply.send(Reply::fail(Status::Failed, text));
                    }
                }
            }
            "CommandList" => {
                let _ = reply.send(Reply::ok(specs.iter().map(Spec::describe).collect()));
            }
            "Get" => self.external_get(&request.args, reply, cx),
            // Відповідь — коли Opsbox прочитав каталог і панель уже в ньому.
            // Перехід — той самий, що з клавіші (CI-1.2): прихований `cd`
            // Shell, задача вмісту, набір наперед, питання сервера.
            "Cd" => {
                // Той самий розбір збереженого шляху, що View і Edit: адреса
                // сервера (`Get dir` іншої панелі) — місце, а не локальний
                // каталог з іменем `sftp:` (codeReview261011 R-05, друге
                // коло).
                let Some(dir) = mc_vfs::VfsPath::parse(&request.args[0]) else {
                    let _ = reply.send(Reply::fail(Status::Failed, format!("{}: cannot parse the address", request.args[0])));
                    return;
                };
                let side = self.active;
                // На сервер — як `sftp_cd` з клавіші: `..` з його кореня
                // поверне туди, звідки прийшли.
                self.remember_sftp_return(side, &dir);
                let failure = format!("Cannot change directory to\n{}", dir.display());
                self.navigate_replying(side, crate::panelload::Nav::Cd(dir, failure), Some(CommandReply::new(reply)), cx);
                cx.notify();
            }
            // Чи є файл — питання до Opsbox: шлях — на його хості (P-6.7).
            "View" | "Edit" if !request.args.is_empty() => {
                let text = request.args[0].clone();
                // Спершу розбір: адреса сервера (`zmc-cmd Get file` на панелі
                // сервера дає саме її) — і для View, і для Edit, а адреса, що
                // не розбирається, — відмова, а не локальний файл з іменем
                // `sftp:` (O-4.3, codeReview261009 #20).
                let Some(probe) = mc_vfs::VfsPath::parse(&text) else {
                    let _ = reply.send(Reply::fail(Status::Failed, format!("{text}: cannot parse the address")));
                    return;
                };
                // Сесії нема — так і відповісти (SO-1.4), а не «no such file»:
                // перевірки існування не було.
                let Some(host) = self.quiet() else {
                    let _ = reply.send(Reply::fail(Status::Failed, self.link.absent_text()));
                    return;
                };
                let meta = host.files().metadata(&probe, true);
                let edit = name == "Edit";
                cx.spawn_in(window, async move |this, cx| {
                    let exists = meta.await.is_ok();
                    // Відповідь — коли екран став (0) чи показано помилку (1 з
                    // її текстом), а не коли відкриття почалось (PT-7.7).
                    let (open_reply, shown) = crate::open::OpenReply::new();
                    let refused = this.update_in(cx, |this, window, cx| {
                        if edit {
                            // Один розбір `файл:рядок:колонка` — той самий, що й
                            // для виводу grep (B-126). Файла цілком нема — ім'я
                            // до першого `:число` (наявність частин хост тут не
                            // питаємо).
                            let (name, position) = mc_textfile::position::split_position(&text, |name| if name == text { exists } else { !exists });
                            // Шлях `zmc-cmd` — на машині табору чи адреса (B-123).
                            let Some(file) = mc_vfs::VfsPath::parse(&name) else {
                                return Some(Reply::fail(Status::Failed, format!("{name}: cannot parse the address")));
                            };
                            this.edit_at(&file, position.as_ref(), open_reply, window, cx);
                        } else if exists {
                            this.open_file(crate::open::OpenRequest::view(probe).reply(open_reply), window, cx);
                        } else {
                            return Some(Reply::fail(Status::Failed, format!("{text}: no such file")));
                        }
                        None
                    });
                    let answer = match refused {
                        Err(_) => Reply::fail(Status::Failed, "window closed"),
                        Ok(Some(refused)) => refused,
                        Ok(None) => match shown.await {
                            Ok(()) => Reply::ok(Vec::new()),
                            // Відкриття не вдалось: причина — те, що показано
                            // людині.
                            Err(_) => this
                                .update(cx, |this, _| this.shown_message())
                                .ok()
                                .flatten()
                                .map_or_else(|| Reply::fail(Status::Failed, "the file was not opened"), |body| Reply::fail(Status::Failed, body)),
                        },
                    };
                    let _ = reply.send(answer);
                })
                .detach();
            }
            "Input" => {
                let (sender, answer) = oneshot::channel();
                self.modals.show(crate::input_dialog::InputDialog::new("Input", request.args[0].clone(), Input::new(request.args.get(1).cloned().unwrap_or_default(), 50), {
                    let reply = InputReply(Rc::new(RefCell::new(Some(sender))));
                    move |_, value, _, _| {
                        reply.send(value);
                    }
                }).boxed());
                cx.notify();
                cx.spawn(async move |_, _| {
                    let _ = reply.send(match answer.await {
                        Ok(value) => Reply::ok(vec![value]),
                        Err(_) => Reply::fail(Status::Failed, "cancelled"),
                    });
                })
                .detach();
            }
            // Відповідь — коли список ліг на панель (PT-7.7).
            // Шляхи — на машині табору, як `Cd` і `View` (R-140): абсолютні
            // — від кореня табору, хоч би панель стояла на сервері чи в архіві;
            // адреси місць панелізований список з одним коренем не зведе —
            // відмова з причиною, а не мовчазне відкидання.
            "Panelize" => {
                if let Some(address) = request.args.iter().find(|path| mc_cmd::is_address(path)) {
                    let _ = reply.send(Reply::fail(Status::Failed, format!("Panelize: {address}: give paths on the camp host, not addresses")));
                    return;
                }
                let root = match request.args.iter().all(|path| path.starts_with('/')) && !request.args.is_empty() {
                    true => mc_vfs::VfsPath::Local("/".into()),
                    false => self.list(self.active).cwd.clone(),
                };
                self.panelize_replying(self.active, root, request.args.into_iter().map(std::ffi::OsString::from).collect(), Some(reply), cx);
            }
            // Без аргументів — те саме, що клавіша (CM-1.4); лише для команд, що
            // мають форму клавіші: `Panelize` з порожнім списком — порожня
            // панель, а не минулий список, як у клавіші.
            _ if request.args.is_empty() && request.data.is_none() && spec.bare => {
                match self.command_resolver.and_then(|resolve| resolve(name)) {
                    Some(action) => {
                        // Обробник вікна — напряму, а не шляхом клавіші: та
                        // віддала б дію діалогу чи екрану на виду, а команда
                        // файлового менеджера — над панеллю (CI-2.5). Переходи
                        // й перечитування, які він почне, беруть собі частини
                        // відповіді й кінчають їх своїм результатом (CI-2.7).
                        let (handled, reply) = self.with_command_reply(CommandReply::new(reply), |this| this.invoke_shell_action(&*action, window, cx));
                        if !handled {
                            reply.fail(format!("{name} is not available"));
                            return;
                        }
                        // Решта — коли вікно вільне: операція дійшла до кінця,
                        // файл відкрито (PT-7.7). Діалог, який дія відкрила,
                        // відповіді не тримає (CI-2.3).
                        self.session.op_waiters.push(reply);
                        cx.notify();
                    }
                    None => {
                        let _ = reply.send(Reply::fail(Status::Failed, format!("{name} is not available")));
                    }
                }
            }
            // Порожнє ім'я каталогу — помилка виклику (статус 2), а не 0 без
            // каталогу: діалог порожнє ім'я мовчки відкидає (TI-2.5, R-290).
            "MakeDir" if request.args.first().is_none_or(|name| name.trim().is_empty()) => {
                let _ = reply.send(Reply::fail(Status::BadRequest, "MakeDir: the directory name is empty".to_string()));
            }
            _ => {
                // Дія з аргументами — так само, як без них (AO-3.2): те, що
                // вона почне й що має свій кінець (операція Copy і Move після
                // перевірки цілі, задача F7), бере частину відповіді й кінчає
                // її сама (EN-10.6); частина самого виклику кінчається, щойно
                // дія відпрацювала.
                let (outcome, reply) = self.with_command_reply(CommandReply::new(reply), |this| this.external_with_args(name, &request.args, request.data, window, cx));
                match outcome {
                    Ok(()) => reply.done(),
                    Err(message) => reply.fail(message),
                }
                cx.notify();
            }
        }
    }

    /// Діалог команди відкрито клавішним шляхом — поле заповнюється
    /// аргументом і діалог підтверджується: діалог вводу пропущено,
    /// підтвердження лишаються (CM-1.5). Повідомлення про помилку — у
    /// відповідь, а не на екран.
    fn submit_dialog(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        if self.input_layer().top() != crate::input::InputLayer::Modal {
            return Err("nothing to do".into());
        }
        // Замість діалогу — повідомлення (архів лише для читання, нема
        // позначених): команда не виконалась, і клієнт має це знати. Клієнт
        // тут діє за людину над верхньою модалкою, яку щойно відкрила його ж
        // команда, тож знімає її як людина.
        if let Some(message) = self.modals.top_as::<crate::messages::MessageDialog>() {
            let body = message.body.clone();
            if let Some(ticket) = self.modals.top_ticket() {
                self.dismiss(ticket, cx);
            }
            return Err(body);
        }
        if let Some(input) = self.modals.top_ticket().and_then(|ticket| self.dialog_field(ticket)) {
            input.set_value(value);
        }
        self.dialog_action(&DialogOk, window, cx);
        if let Some(message) = self.modals.top_as::<crate::messages::MessageDialog>() {
            let body = message.body.clone();
            if let Some(ticket) = self.modals.top_ticket() {
                self.dismiss(ticket, cx);
            }
            return Err(body);
        }
        Ok(())
    }

    /// Команди з аргументами (CI-2.8). Дія, що має свій кінець, бере частину
    /// відповіді сама (`command_part`).
    fn external_with_args(
        &mut self,
        name: &str,
        args: &[String],
        data: Option<Vec<u8>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match name {
            "ViewData" => {
                // Дані — уже в пам'яті: переглядач тримає їх цілком.
                let data = data.unwrap_or_default();
                let mut viewer = mc_viewer::Viewer::new(std::path::PathBuf::new(), data.len() as u64, data, true);
                viewer.command = Some("<data>".into());
                self.open_file(crate::open::OpenRequest::new(mc_vfs::DocPlace::Unnamed, crate::open::Open::Output(Box::new(viewer), None)), window, cx);
            }
            "Select" | "Unselect" => {
                let kind = if name == "Select" {
                    crate::navigation::MaskKind::Select
                } else {
                    crate::navigation::MaskKind::Unselect
                };
                // Маска скрипта — завжди shell-патерн із типовими прапорцями,
                // і маску діалогу людини вона не переписує (codeReview260927
                // WGF #78).
                let Ok(mask) = mc_panel::Mask::new(&args[0], mc_panel::MaskFlags::SELECT) else {
                    return Err("malformed mask".into());
                };
                let side = self.active;
                self.list_mut(side).mark_by_mask(&mask, kind == crate::navigation::MaskKind::Select);
                cx.notify();
            }
            "Copy" | "Move" => {
                let mode = if name == "Copy" {
                    mc_fileops::Mode::Copy
                } else {
                    mc_fileops::Mode::Move
                };
                self.open_copy_dialog(mode, cx);
                if self.input_layer().top() != crate::input::InputLayer::Modal {
                    return Err("nothing is selected".into());
                }
                self.submit_dialog(&args[0], window, cx)?;
            }
            "MakeDir" => {
                self.make_dir(&MakeDir, window, cx);
                self.submit_dialog(&args[0], window, cx)?;
            }
            _ => return Err(format!("{name} takes no arguments")),
        }
        Ok(())
    }

    /// `Edit файл[:рядок[:колонка]]`: редактор на позиції; без позиції — як
    /// F4, з позиції з `filepos`.
    fn edit_at(&mut self, path: &mc_vfs::VfsPath, position: Option<&mc_textfile::position::Position>, reply: crate::open::OpenReply, window: &mut Window, cx: &mut Context<Self>) {
        let request = crate::open::OpenRequest::edit(path.clone()).reply(reply);
        let request = match position {
            Some(position) => request.at(crate::open::At::Caret(position.place())),
            None => request,
        };
        self.open_file(request, window, cx);
    }

    /// `Get ключ [local]` (CI-4.1, CI-4.3).
    fn external_get(&mut self, args: &[String], reply: ReplySender, cx: &mut Context<Self>) {
        let key = args[0].as_str();
        let local = match args.get(1).map(String::as_str) {
            None => false,
            Some("local") => true,
            Some(mode) => {
                let _ = reply.send(Reply::fail(Status::BadRequest, format!("unknown mode {mode}")));
                return;
            }
        };
        let text = |path: &PathBuf| path.to_string_lossy().into_owned();
        let (side, key) = match key.strip_prefix("other-") {
            Some(rest) => (self.active.other(), rest),
            None => (self.active, key),
        };
        let values: Result<Vec<String>, String> = match key {
            "file" | "dir" | "tagged" | "selected" => {
                let (file, dir, tagged) = self.panel_paths(side);
                let paths: Vec<PathBuf> = match key {
                    "file" => file.into_iter().collect(),
                    "dir" => vec![dir],
                    "tagged" => tagged,
                    _ if tagged.is_empty() => file.into_iter().collect(),
                    _ => tagged,
                };
                // Копії — для будь-якої нелокальної панелі: архів, сервер,
                // `ops://`, розділ Markdown (CI-4.3, codeReview261011 R-06).
                // Копіює Opsbox і віддає Run, що кличе (TS-3.3); вікно лише
                // називає місця.
                if local && !self.list(side).cwd.is_local() {
                    let (file, dir, tagged) = self.panel_places(side);
                    let places: Vec<mc_vfs::VfsPath> = match key {
                        "file" => file.into_iter().collect(),
                        "dir" => vec![dir],
                        "tagged" => tagged,
                        _ if tagged.is_empty() => file.into_iter().collect(),
                        _ => tagged,
                    };
                    let _ = reply.send(Reply::local(places));
                    return;
                }
                Ok(paths.iter().map(text).collect())
            }
            "edit-file" | "edit-line" | "edit-col" | "edit-selection" if side == self.active => {
                match (self.active_editor(), self.file().map(|f| std::path::PathBuf::from(f.path().display()))) {
                    (Some(editor), Some(path)) => {
                        // Без виділення — нуль елементів: контекст є, але
                        // порожній (CI-4.2, R-143).
                        let block = if key == "edit-selection" { editor.block_text(cx) } else { None };
                        // Рядок і колонка — місцем у файлі, а не в буфері вікна
                        // першого етапу (FS-1.4, R-137); колонка — у знаках, як її
                        // приймає `Edit файл:рядок:колонка`.
                        let place = self.caret_place(self.active_screen(), mc_textfile::place::ColumnUnit::Char, cx);
                        match (key, place) {
                            ("edit-file", _) => Ok(vec![text(&path)]),
                            ("edit-selection", _) => Ok(block.into_iter().collect()),
                            (_, Some(crate::open::Placed::At(place))) => Ok(vec![match (key, place.column) {
                                ("edit-line", _) => place.line_number().to_string(),
                                (_, mc_textfile::place::FileColumn::Char(column)) => (column + 1).to_string(),
                                _ => String::new(),
                            }]),
                            // Номер, що не прийшов, питає цей запит (FQ-4.2).
                            _ => {
                                self.window_base(self.active_screen(), cx);
                                Err("line number is not known yet".into())
                            }
                        }
                    }
                    _ => Err("no editor is active".into()),
                }
            }
            "screen" if side == self.active => Ok(vec![
                match self.screen() {
                    _ if self.session.shell.input_terminal().is_some() => "terminal",
                    Screen::Panels => "filemanager",
                    Screen::Diff(_) => "diff",
                    Screen::File(file) if file.mode() == crate::views::FileMode::Edit => "editor",
                    Screen::File(_) => "viewer",
                }
                .to_string(),
            ]),
            _ => {
                let _ = reply.send(Reply::fail(Status::BadRequest, format!("unknown key {}", args[0])));
                return;
            }
        };
        let _ = reply.send(match values {
            Ok(items) => Reply::ok(items),
            Err(message) => Reply::fail(Status::Failed, message),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(receiver: oneshot::Receiver<Reply>) -> Option<(Status, String)> {
        let mut receiver = receiver;
        receiver.try_recv().ok().flatten().map(|reply| (reply.status, reply.message))
    }

    /// Дія без продовжень (курсор, Swap): відповідь — щойно частина виклику
    /// скінчилась.
    #[test]
    fn команда_без_продовжень_відповідає_0() {
        let (sender, receiver) = oneshot::channel();
        CommandReply::new(sender).done();
        assert_eq!(answer(receiver), Some((Status::Ok, String::new())));
    }

    /// `CdParent` з каталогу, що не прочитався (R-24): перехід кінчає свою
    /// частину текстом показаної помилки, і відповідь чекає й частину «вікно
    /// звільнилось».
    #[test]
    fn невдача_переходу_дає_статус_1_з_її_текстом() {
        let (sender, receiver) = oneshot::channel();
        let call = CommandReply::new(sender);
        let nav = call.part();
        nav.fail("Cannot read directory contents\nPermission denied");
        assert!(answer_pending(&call));
        call.done();
        assert_eq!(answer(receiver), Some((Status::Failed, "Cannot read directory contents\nPermission denied".into())));
    }

    /// `Reread` — дві панелі: перша невдача — текст відповіді, успіх другої
    /// його не знімає.
    #[test]
    fn перша_невдача_перемагає() {
        let (sender, receiver) = oneshot::channel();
        let call = CommandReply::new(sender);
        let (left, right) = (call.part(), call.part());
        call.done();
        left.fail("first");
        right.done();
        assert_eq!(answer(receiver), Some((Status::Failed, "first".into())));
    }

    /// Частина, відпущена без кінця (сесію вікна скинуто), — не успіх.
    #[test]
    fn кинута_частина_не_успіх() {
        let (sender, receiver) = oneshot::channel();
        drop(CommandReply::new(sender));
        assert_eq!(answer(receiver), Some((Status::Failed, COMMAND_DROPPED.into())));
    }

    fn answer_pending(call: &CommandReply) -> bool {
        call.0.as_ref().is_some_and(|shared| shared.reply.borrow().is_some())
    }
}
