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
    ) -> (impl std::future::Future<Output = Result<Vec<u8>, String>> + 'static + use<>, futures::channel::mpsc::UnboundedReceiver<Event>) {
        let (events, received) = futures::channel::mpsc::unbounded();
        let mut request = self.client.unpack_request();
        request.get().set_valise(valise);
        request.get().set_bash_history(bash_history);
        request.get().set_shellrc(shellrc.unwrap_or_default());
        request.get().set_has_shellrc(shellrc.is_some());
        request.get().set_name(name);
        request.get().set_listener(capnp_rpc::new_client(Listener(events)));
        let (pipeline, promise) = request.ask_with();
        *self.unpacked.borrow_mut() = Some(pipeline.get_unpacked());
        let reply = promise;
        let merged = async move {
            let reply = reply.await.map_err(|err| crate::rpc_error(err).to_string())?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |history| Ok(history.to_vec())).map_err(|err| err.to_string())
        };
        (merged, received)
    }

    /// Робоча копія історії bash розпакованої валізи в таборі (VL-5.3);
    /// `None` — її там нема чи валізу на цьому з'єднанні не розпаковано.
    pub fn pack_bash_history(&self) -> impl std::future::Future<Output = mc_vfs::VfsResult<Option<Vec<u8>>>> + 'static + use<> {
        let reply = self.unpacked.borrow().as_ref().map(|unpacked| unpacked.pack_bash_history_request().ask());
        async move {
            let Some(reply) = reply else { return Ok(None) };
            let reply = reply.await.map_err(crate::rpc_error)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |packed| packed.get_present().then(|| packed.get_content().map(<[u8]>::to_vec)).transpose())
        }
    }

    /// Файл валізи змінено в цій сесії — решті сесій валізи в таборі (P-11.1);
    /// валізу не розпаковано — нікому.
    pub fn changed(&self, file: &str, content: &[u8]) -> impl std::future::Future<Output = ()> + 'static + use<> {
        let sent = self.unpacked.borrow().as_ref().map(|unpacked| {
            let mut request = unpacked.changed_request();
            request.get().set_file(file);
            request.get().set_content(content);
            crate::host::fire("valiseChanged", request.ask())
        });
        async move {
            if let Some(sent) = sent {
                sent.await;
            }
        }
    }
}

/// Ідентифікатори валіз, розпакованих у локальному таборі (позначка ● у
/// діалозі валіз, P-13.2); локального Opsbox нема — жодної.
pub async fn local_unpacked() -> Vec<String> {
    crate::ask_local(async |camp| camp.unpacked().await).await.unwrap_or_default()
}
