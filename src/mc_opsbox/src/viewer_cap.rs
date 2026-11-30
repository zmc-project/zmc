//! Capability `Viewer` сесії (SPEC §38 SC-9.1): переглядач — знаходження файла
//! (`ViewFile`, `view.rs`) і команди Filtered view (`Filter`, `filter.rs`;
//! P-6.2).

use mc_proto::convert;
use mc_proto::opsbox_capnp::viewer;

use crate::server::{ViewerImpl, path_arg};
use crate::vfs_calls::{os_path, put};

impl viewer::Server for ViewerImpl {
    /// Знайти файл для перегляду (PT-6.23): відкритий файл — поза `Result`,
    /// не відкрився — об'єкт-відмова з тією самою помилкою (PT-2.30).
    async fn open(
        self: capnp::capability::Rc<Self>,
        params: viewer::OpenParams,
        mut results: viewer::OpenResults,
    ) -> Result<(), capnp::Error> {
        let path = path_arg!(params.get()?, get_path);
        let opened = crate::view::open(path).await;
        let mut out = results.get();
        match opened {
            Ok((file, probe)) => {
                out.set_file(capnp_rpc::new_client_from_rc(file));
                crate::view::write_probe(out.init_result().init_ok(), &probe);
            }
            Err(err) => {
                out.set_file(crate::objects::refused(err.clone()));
                mc_proto::convert::write_error(out.init_result().init_err(), &err);
            }
        }
        Ok(())
    }

    /// Команда фільтрованого перегляду (PT-6.25): об'єкт `Filter` поза
    /// `Result`, не запустилась — об'єкт-відмова; у відповіді лише номер.
    async fn run_filtered(
        self: capnp::capability::Rc<Self>,
        params: viewer::RunFilteredParams,
        mut results: viewer::RunFilteredResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let command = convert::text(params.get_command()?)?;
        let cwd = os_path(params.get_cwd()?);
        let copies: Vec<mc_proto::opsbox_capnp::copy::Client> = params.get_copies()?.iter().collect::<Result<_, _>>()?;
        let sink = params.get_sink()?;
        let started = self.session.start_filter(&command, &cwd, self.connection, sink, &copies).await;
        let mut out = results.get();
        match &started {
            Ok(core) => out.set_filter(crate::filter::object(&self.session, core.id)),
            Err(err) => out.set_filter(crate::objects::refused(err.clone())),
        }
        put(out.init_result(), started, |mut out, core| out.set_id(core.id));
        Ok(())
    }

    /// Команда `id` — новому приймачеві (після обриву): знаходження з
    /// об'єктом поза `Result`.
    async fn attach_filter(
        self: capnp::capability::Rc<Self>,
        params: viewer::AttachFilterParams,
        mut results: viewer::AttachFilterResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let found = self.session.filters.find(params.get_id()).ok_or(mc_vfs::VfsError::NotFound);
        let mut out = results.get();
        match &found {
            Ok(core) => {
                core.attach(self.connection, params.get_sink()?);
                out.set_filter(crate::filter::object(&self.session, core.id));
            }
            Err(err) => out.set_filter(crate::objects::refused(err.clone())),
        }
        put(out.init_result(), found, |_, _| {});
        Ok(())
    }

    /// Команда за номером для черги звільнень (PT-5.13, PT-12.24): невідома
    /// — об'єкт-відмова, `forget` на якому нічого не робить.
    async fn get_filter(
        self: capnp::capability::Rc<Self>,
        params: viewer::GetFilterParams,
        mut results: viewer::GetFilterResults,
    ) -> Result<(), capnp::Error> {
        let id = params.get()?.get_id();
        results.get().set_filter(match self.session.filters.find(id) {
            Some(_) => crate::filter::object(&self.session, id),
            None => crate::objects::refused(mc_vfs::VfsError::NotFound),
        });
        Ok(())
    }
}
