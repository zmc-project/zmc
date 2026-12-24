//! Capability `Operations` сесії (SPEC §38 SC-9.1): довгі файлові операції, пошук
//! файлів (P-6.5) і порівняння вмісту каталогів (OP-8.1).

use mc_proto::convert;
use mc_proto::opsbox_capnp::operations;

use crate::server::OperationsImpl;

impl operations::Server for OperationsImpl {
    async fn copy(
        self: capnp::capability::Rc<Self>,
        params: operations::CopyParams,
        mut results: operations::CopyResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let job = crate::ops::copy_job(params)?;
        let label = convert::text(params.get_label()?)?;
        let (operation, id) = self.session.start_operation(convert::read_key(params.get_key()), job, label, params.get_background(), self.connection, params.get_sink()?);
        results.get().set_operation(operation);
        results.get().set_id(id);
        Ok(())
    }

    async fn delete(
        self: capnp::capability::Rc<Self>,
        params: operations::DeleteParams,
        mut results: operations::DeleteResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let targets = params.get_targets()?.iter().map(convert::read_path).collect::<capnp::Result<Vec<_>>>()?;
        let label = convert::text(params.get_label()?)?;
        let (operation, id) = self.session.start_operation(convert::read_key(params.get_key()), crate::ops::Job::Delete { targets, trash: params.get_trash() }, label, params.get_background(), self.connection, params.get_sink()?);
        results.get().set_operation(operation);
        results.get().set_id(id);
        Ok(())
    }

    async fn find(
        self: capnp::capability::Rc<Self>,
        params: operations::FindParams,
        mut results: operations::FindResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let query = mc_proto::find::read_query(params.get_query()?)?;
        results.get().set_operation(crate::ops::find(query, params.get_sink()?));
        Ok(())
    }

    async fn compare(
        self: capnp::capability::Rc<Self>,
        params: operations::CompareParams,
        mut results: operations::CompareResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let left = convert::read_path(params.get_left()?)?;
        let right = convert::read_path(params.get_right()?)?;
        let items = mc_proto::fileops::read_compare_items(params.get_items()?)?;
        results.get().set_operation(crate::ops::compare(left, right, items, params.get_sink()?));
        Ok(())
    }

    async fn attach(
        self: capnp::capability::Rc<Self>,
        params: operations::AttachParams,
        mut results: operations::AttachResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let id = params.get_id();
        let running = self.session.operations.borrow().iter().find(|op| op.id == id).cloned();
        // Знаходження (PT-2.30): невідомий номер — об'єкт-відмова.
        let Some(running) = running else {
            let err = mc_vfs::VfsError::NotFound;
            convert::write_error(results.get().init_result().init_err(), &err);
            results.get().set_operation(crate::objects::refused(err));
            return Ok(());
        };
        results.get().set_operation(running.attach(self.connection, params.get_sink()?));
        results.get().init_result().init_ok();
        Ok(())
    }
}
