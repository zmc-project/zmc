//! Виклики валізи в таборі (P-11.1): розпакування, історія bash, зміна файла,
//! розпаковані валізи локального табору.

use crate::asked::Ask as _;
use crate::Deliver as _;

/// Подія валізи для Pult (P-11.1).
pub enum Event {
    /// Інша сесія змінила файл валізи.
    Changed { file: String, content: Vec<u8> },
}

struct Listener(futures::channel::mpsc::UnboundedSender<Event>);

impl mc_proto::opsbox_capnp::valise_listener::Server for Listener {
    async fn changed(
        self: capnp::capability::Rc<Self>,
        params: mc_proto::opsbox_capnp::valise_listener::ChangedParams,
        _: mc_proto::opsbox_capnp::valise_listener::ChangedResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let file = mc_proto::convert::text(params.get_file()?)?;
        self.0.deliver(Event::Changed { file, content: params.get_content()?.to_vec() });
        Ok(())
    }
}

/// Валіза в таборі (SC-9.1). Тримає розпаковану валізу поточного
/// з'єднання (`Unpacked`, PT-5.15): її дії — на ній, без UUID.
#[derive(Clone)]
pub struct Valise {
    pub(crate) client: mc_proto::opsbox_capnp::valise::Client,
    pub(crate) unpacked: std::rc::Rc<std::cell::RefCell<Option<mc_proto::opsbox_capnp::unpacked::Client>>>,
}

impl Valise {
    pub(crate) fn new(client: mc_proto::opsbox_capnp::valise::Client) -> Self {
        Self { client, unpacked: Default::default() }
    }

    /// Розпакування валізи `valise` (UUID) у сесії (P-10.4): уміст для
    /// робочих копій і приймач подій. Розпакована валіза — одразу, конвеєром
    /// (PT-5.15): наступні `changed` і `pack_bash_history` ідуть на неї.
    /// Повернене майбутнє — відповідь Opsbox (після неї можна відкривати
    /// shells): робоча копія історії bash після злиття (doc/SPEC-zmc.md
    /// §30.17 V-5.2).
    pub fn unpack(
        &self,
        valise: &str,
        bash_history: &[u8],
        shellrc: Option<&[u8]>,
        name: &str,
    ) -> (crate::Reply<Result<Vec<u8>, String>>, futures::channel::mpsc::UnboundedReceiver<Event>) {
        let (events, received) = futures::channel::mpsc::unbounded();
        let mut request = self.client.unpack_request();
        request.get().set_valise(valise);
        request.get().set_bash_history(bash_history);
        request.get().set_shellrc(shellrc.unwrap_or_default());
        request.get().set_has_shellrc(shellrc.is_some());
        request.get().set_name(name);
        request.get().set_listener(capnp_rpc::new_client(Listener(events)));
        let (pipeline, merged) = request.ask_with(|reply| {
            let reply = reply.map_err(|err| crate::call_error(err).to_string())?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |history| Ok(history.to_vec())).map_err(|err| err.to_string())
        });
        *self.unpacked.borrow_mut() = Some(pipeline.get_unpacked());
        (merged, received)
    }

    /// Робоча копія історії bash розпакованої валізи в таборі (VL-5.3);
    /// `None` — її там нема чи валізу на цьому з'єднанні не розпаковано.
    pub fn pack_bash_history(&self) -> crate::Reply<mc_vfs::VfsResult<Option<Vec<u8>>>> {
        let Some(unpacked) = self.unpacked.borrow().clone() else {
            return crate::Reply::ready(Ok(None));
        };
        unpacked.pack_bash_history_request().ask(|reply| {
            let reply = reply.map_err(crate::call_error)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |packed| packed.get_present().then(|| packed.get_content().map(<[u8]>::to_vec)).transpose())
        })
    }

    /// Файл валізи змінено в цій сесії — решті сесій валізи в таборі (P-11.1);
    /// валізу не розпаковано — нікому.
    pub fn changed(&self, file: &str, content: &[u8]) -> crate::Reply<()> {
        let Some(unpacked) = self.unpacked.borrow().clone() else {
            return crate::Reply::ready(());
        };
        let mut request = unpacked.changed_request();
        request.get().set_file(file);
        request.get().set_content(content);
        request.ask(crate::host::fire("valiseChanged"))
    }
}

/// Ідентифікатори валіз, розпакованих у локальному таборі (P-13.2: таку
/// не видалити й не перейменувати); локального Opsbox нема — жодної. Це підказка,
/// а не відповідь людині (R-219): збій теж дає жодної, з записом у журнал.
pub async fn local_unpacked() -> Vec<String> {
    match crate::ask_local(async |camp| camp.unpacked().await).await {
        Ok(unpacked) => unpacked.unwrap_or_default(),
        Err(err) => {
            log::warn!("розпаковані валізи локального табору: {err}");
            Vec::new()
        }
    }
}
