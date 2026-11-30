//! Capability `Documents` сесії (SPEC §38 SC-9.1): список відкритих файлів
//! сесії й документи редактора (P-6.3, bigjob screen-cache EK-2.1). Усе
//! живе в потоці документів; тут — транзит. Пункт списку — об'єкт `Entry`
//! потоку документів (PT-5.8): потік сесії віддає Pult ту саму capability,
//! дописавши лише ключ чернеток сесії (PT-5.13).

use mc_proto::opsbox_capnp::documents;

use crate::server::DocumentsImpl;

impl documents::Server for DocumentsImpl {
    async fn add(self: capnp::capability::Rc<Self>, params: documents::AddParams, mut results: documents::AddResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let mut request = self.session.docs.add_request();
        request.get().set_place(params.get_place()?)?;
        request.get().set_how(params.get_how()?);
        request.get().set_drafts(self.session.drafts_key().as_str());
        let reply = request.send().promise.await?;
        let reply = reply.get()?;
        let mut out = results.get();
        out.set_entry(reply.get_entry()?);
        out.set_number(reply.get_number());
        out.set_existed(reply.get_existed());
        Ok(())
    }

    async fn attach(
        self: capnp::capability::Rc<Self>,
        params: documents::AttachParams,
        mut results: documents::AttachResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let mut request = self.session.docs.attach_request();
        request.get().set_number(params.get_number());
        request.get().set_version(params.get_version()?)?;
        request.get().set_listener(params.get_listener()?);
        request.get().set_drafts(self.session.drafts_key().as_str());
        let reply = request.send().promise.await?;
        let reply = reply.get()?;
        let mut out = results.get();
        out.set_entry(reply.get_entry()?);
        out.set_result(reply.get_result()?)?;
        Ok(())
    }

    async fn entry(self: capnp::capability::Rc<Self>, params: documents::EntryParams, mut results: documents::EntryResults) -> Result<(), capnp::Error> {
        let mut request = self.session.docs.entry_request();
        request.get().set_number(params.get()?.get_number());
        request.get().set_drafts(self.session.drafts_key().as_str());
        let reply = request.send().promise.await?;
        results.get().set_entry(reply.get()?.get_entry()?);
        Ok(())
    }

    async fn list(self: capnp::capability::Rc<Self>, _: documents::ListParams, mut results: documents::ListResults) -> Result<(), capnp::Error> {
        let reply = self.session.docs.list_request().send().promise.await?;
        results.get().set_entries(reply.get()?.get_entries()?)?;
        Ok(())
    }

    async fn closing(self: capnp::capability::Rc<Self>, _: documents::ClosingParams, mut results: documents::ClosingResults) -> Result<(), capnp::Error> {
        let reply = self.session.docs.closing_request().send().promise.await?;
        results.get().set_entries(reply.get()?.get_entries()?)?;
        Ok(())
    }
}
