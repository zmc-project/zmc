//! Запуски на хості Opsbox (P-8.3) очима Pult.

use crate::asked::Ask as _;
use crate::Deliver as _;
use std::future::Future;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use futures::channel::mpsc;
use mc_proto::convert;
use mc_proto::opsbox_capnp::{filter, filter_end, filter_sink};
use mc_vfs::VfsResult;

use crate::host::{Found, Launch, Viewer};

use crate::rpc;

/// Подія команди фільтрованого перегляду.
#[derive(Clone, Debug)]
pub enum FilterEvent {
    /// Файл виводу виріс до стількох байтів.
    Grew(u64),
    /// Команда скінчилась: stderr і причина кінця (PT-6.10).
    Finished { stderr: String, end: FilterEnd },
}

/// Чому скінчилась команда фільтрованого перегляду (PT-6.10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterEnd {
    /// Вийшла сама, з кодом.
    Exited(i32),
    /// Її вбив сигнал (номер).
    Signalled(i32),
    /// Вивід не записався: текст помилки; вивід неповний.
    OutputFailed(String),
}

/// Команда фільтрованого перегляду в Opsbox — об'єкт `Filter` (bigjob
/// opsbox-protocol PT-2.10, PT-6.25, R-136): вивід — відкритий файл
/// переглядача (`output`), зупинка — `forget`. Кидок capability команди не
/// зупиняє (PT-2.33).
#[derive(Clone)]
pub struct Filter {
    pub(crate) client: filter::Client,
}

impl Filter {
    /// Вивід як файл переглядача, що росте на місці (PT-6.25): файл —
    /// одразу, конвеєром; відповідь — розмір і перша сторінка. Команди вже
    /// нема — `NotFound`.
    pub fn output(&self) -> Found<crate::ViewFile, crate::Probe> {
        crate::viewfile::output(&self.client)
    }

    /// Команда зупиняється, файл виводу й копії — геть. Результат — черзі
    /// звільнень (PT-5.1): помилку транспорту вона відрізняє.
    pub fn forget(&self) -> impl Future<Output = capnp::Result<()>> + 'static + use<> {
        let sent = self.client.forget_request().ask();
        async move { sent.await.map(drop) }
    }
}

/// Запущена команда фільтрованого перегляду: дзеркало, файл виводу з
/// першою сторінкою (`Filter.output` конвеєром, PT-6.25) і канал подій.
pub struct Filtered {
    pub mirror: FilterMirror,
    pub output: crate::ViewFile,
    pub probe: crate::Probe,
    pub events: mpsc::UnboundedReceiver<FilterEvent>,
}

/// Дзеркало команди фільтрованого перегляду (bigjob entities EN-5): номер
/// у сесії, об'єкт `Filter` і канал подій, що переживає з'єднання — на
/// поверненні сесія підключає команду в той самий канал і бере її новий
/// об'єкт. `Drop` лише від'єднує; зупиняє команду явний `forget` (закрито
/// переглядач).
#[derive(Clone)]
pub struct FilterMirror(std::rc::Rc<FilterInner>);

pub(crate) struct FilterInner {
    id: u64,
    events: mpsc::UnboundedSender<FilterEvent>,
    forgotten: std::cell::Cell<bool>,
    session: crate::Session,
    /// Об'єкт команди і спроба з'єднання сесії, якою він прийшов (PT-5.13):
    /// поки вона поточна, дії йдуть на нього.
    filter: std::cell::RefCell<(Filter, u64)>,
}

impl FilterMirror {
    pub(crate) fn new(id: u64, filter: Filter, link: u64, events: mpsc::UnboundedSender<FilterEvent>, session: crate::Session) -> Self {
        Self(std::rc::Rc::new(FilterInner { id, events, forgotten: std::cell::Cell::new(false), session, filter: std::cell::RefCell::new((filter, link)) }))
    }

    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// Об'єкт команди для дії зараз (PT-5.13): свій, поки з'єднання, з якого
    /// він прийшов, поточне, інакше — знайдений за номером конвеєром
    /// (`Viewer.getFilter`).
    pub(crate) fn object(&self) -> Filter {
        let (filter, link) = self.0.filter.borrow().clone();
        self.0.session.filter_object(self.0.id, &filter, link)
    }

    /// Вивід команди — файл переглядача (PT-6.24): після переприв'язки чи
    /// на `Changed` переглядач знаходить вивід наново саме цим.
    pub fn output(&self) -> Found<crate::ViewFile, crate::Probe> {
        self.object().output()
    }

    /// Переглядач закрито: команда зупиняється, файл виводу й копії — геть;
    /// без з'єднання — у черзі сесії.
    pub fn forget(&self) {
        if !self.0.forgotten.replace(true) {
            let (filter, link) = self.0.filter.borrow().clone();
            self.0.session.forget_filter(self.0.id, filter, link);
        }
    }

    pub(crate) fn mark_forgotten(&self) {
        self.0.forgotten.set(true);
    }

    pub(crate) fn downgrade(&self) -> std::rc::Weak<FilterInner> {
        std::rc::Rc::downgrade(&self.0)
    }

    pub(crate) fn upgrade(weak: &std::rc::Weak<FilterInner>) -> Option<Self> {
        weak.upgrade().filter(|inner| !inner.forgotten.get()).map(Self)
    }

    /// Нове з'єднання (спроба `attempt`): команда — за номером у той самий
    /// канал, і її об'єкт цього з'єднання стає об'єктом дзеркала одразу,
    /// конвеєром; знімок (розмір, кінець) Opsbox шле першим.
    pub(crate) fn attach(&self, attempt: u64) -> futures::future::LocalBoxFuture<'static, ()> {
        let Found { object, reply } = self.0.session.link_host().viewer().attach_filter(self.0.id, self.0.events.clone());
        *self.0.filter.borrow_mut() = (object, attempt);
        Box::pin(async move {
            if let Err(err) = reply.await {
                log::warn!("filtered view: {err}");
            }
        })
    }
}

impl Launch {
    /// Тип файла для правил `mc.ext.ini`.
    pub fn describe_file(&self, path: &Path) -> impl Future<Output = VfsResult<String>> + 'static + use<> {
        let mut request = self.client.describe_file_request();
        request.get().set_path(path.as_os_str().as_bytes());
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), convert::text)
        }
    }

    /// Програма з аргументами в каталозі `cwd`: код виходу (`None` — убита
    /// сигналом) і stderr.
    pub fn run(
        &self,
        program: &Path,
        args: &[String],
        env: &[(String, String)],
        cwd: &Path,
    ) -> impl Future<Output = VfsResult<(Option<i32>, Vec<u8>)>> + 'static + use<> {
        let mut request = self.client.run_request();
        {
            let mut params = request.get();
            params.set_program(program.as_os_str().as_bytes());
            let mut list = params.reborrow().init_args(args.len() as u32);
            for (index, arg) in args.iter().enumerate() {
                list.set(index as u32, arg.as_bytes());
            }
            let mut list = params.reborrow().init_env(env.len() as u32);
            for (index, (name, value)) in env.iter().enumerate() {
                let mut var = list.reborrow().get(index as u32);
                var.set_name(name.as_str());
                var.set_value(value.as_str());
            }
            params.set_cwd(cwd.as_os_str().as_bytes());
        }
        async move {
            let reply = request.long().await.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |captured| {
                Ok((captured.get_has_code().then(|| captured.get_code()), captured.get_stderr()?.to_vec()))
            })
        }
    }

}

impl Viewer {
    /// Команда фільтрованого перегляду (PT-6.25): об'єкт `Filter` — одразу,
    /// конвеєром; відповідь — її номер у сесії. Події — у `events`; копії
    /// вікна `copies` переходять до команди. Не запустилась — кожен метод
    /// об'єкта відповідає тією самою помилкою (PT-2.30).
    pub fn run_filtered(&self, command: &str, cwd: &Path, copies: &[mc_proto::opsbox_capnp::copy::Client], events: mpsc::UnboundedSender<FilterEvent>) -> Found<Filter, u64> {
        let mut request = self.client.run_filtered_request();
        request.get().set_command(command);
        request.get().set_cwd(cwd.as_os_str().as_bytes());
        request.get().set_sink(capnp_rpc::new_client(Sink(events)));
        {
            let mut list = request.get().init_copies(copies.len() as u32);
            for (index, copy) in copies.iter().enumerate() {
                list.set(index as u32, copy.client.hook.add_ref());
            }
        }
        let (pipeline, promise) = request.ask_with();
        let object = Filter { client: pipeline.get_filter() };
        Found {
            object,
            reply: Box::pin(async move {
                let reply = promise.await.map_err(rpc)?;
                crate::host::take(reply.get().and_then(|r| r.get_result()), |started| Ok(started.get_id()))
            }),
        }
    }

    /// Команда `id` — новому приймачеві в канал `events` (після обриву):
    /// знаходження, об'єкт — одразу.
    pub fn attach_filter(&self, id: u64, events: mpsc::UnboundedSender<FilterEvent>) -> Found<Filter> {
        let mut request = self.client.attach_filter_request();
        request.get().set_id(id);
        request.get().set_sink(capnp_rpc::new_client(Sink(events)));
        let (pipeline, promise) = request.ask_with();
        let object = Filter { client: pipeline.get_filter() };
        Found {
            object,
            reply: Box::pin(async move {
                let reply = promise.await.map_err(rpc)?;
                crate::host::take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
            }),
        }
    }

    /// Команда `id` за номером — конвеєром, без очікування (PT-5.13): для
    /// черги звільнень після переприв'язки. Невідомий номер — об'єкт-відмова,
    /// `forget` на якому нічого не робить.
    pub fn get_filter(&self, id: u64) -> Filter {
        let mut request = self.client.get_filter_request();
        request.get().set_id(id);
        Filter { client: request.pipe().get_filter() }
    }
}

struct Sink(mpsc::UnboundedSender<FilterEvent>);

impl filter_sink::Server for Sink {
    async fn grew(self: capnp::capability::Rc<Self>, params: filter_sink::GrewParams, _: filter_sink::GrewResults) -> Result<(), capnp::Error> {
        self.0.deliver(FilterEvent::Grew(params.get()?.get_size()));
        Ok(())
    }

    async fn finished(
        self: capnp::capability::Rc<Self>,
        params: filter_sink::FinishedParams,
        _: filter_sink::FinishedResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let end = match params.get_end()?.which()? {
            filter_end::Exited(code) => FilterEnd::Exited(code),
            filter_end::Signalled(signal) => FilterEnd::Signalled(signal),
            filter_end::OutputFailed(text) => FilterEnd::OutputFailed(convert::text(text?)?),
        };
        self.0.deliver(FilterEvent::Finished { stderr: convert::text(params.get_stderr()?)?, end });
        Ok(())
    }
}
