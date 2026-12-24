//! Capability `Panel` сесії (SPEC §38 SC-9.1): відкриття каталогу панелі (`Dir`,
//! PT-6.19), панелізація (P-6.1).

use mc_proto::convert;
use mc_proto::opsbox_capnp::panel;

use crate::server::{PanelImpl, path_arg, write_listing};
use crate::vfs_calls::{blocking, os_path, put};

impl panel::Server for PanelImpl {
    async fn open(
        self: capnp::capability::Rc<Self>,
        params: panel::OpenParams,
        mut results: panel::OpenResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let path = convert::read_path(params.get_path()?)?;
        let opened = crate::dir::open(&self.0, path, params.get_follow_links()).await;
        let mut out = results.get();
        match opened {
            Ok((dir, listing)) => {
                out.set_dir(dir);
                write_listing(out.init_result().init_ok(), &listing);
            }
            // Каталог не відкрився — об'єкт-відмова з тією самою помилкою
            // (PT-2.30): `watch` на ньому мовчить, `hide` — `noDir`.
            Err(err) => {
                out.set_dir(crate::objects::refused(err.clone()));
                convert::write_error(out.init_result().init_err(), &err);
            }
        }
        Ok(())
    }

    async fn entry(
        self: capnp::capability::Rc<Self>,
        params: panel::EntryParams,
        mut results: panel::EntryResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (name, path) = (os_path(params.get_name()?).into_os_string(), path_arg!(params, get_path));
        let entry = blocking(move || mc_vfs::block_on(mc_vfs::entry(name, &path))).await;
        put(results.get().init_result(), entry, |out, entry| convert::write_entry(out, &entry));
        Ok(())
    }

    async fn panelize(
        self: capnp::capability::Rc<Self>,
        params: panel::PanelizeParams,
        mut results: panel::PanelizeResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let root = path_arg!(params, get_root);
        let names = params.get_names()?.iter().map(|n| Ok(os_path(n?).into_os_string())).collect::<capnp::Result<Vec<_>>>()?;
        let panelized = smol::unblock(move || crate::panelize::panelize(&root, names)).await;
        put(results.get().init_result(), panelized, |mut out, (root, items)| {
            convert::write_path(out.reborrow().init_root(), &root);
            write_items(out.init_items(items.len() as u32), &items);
        });
        Ok(())
    }

    async fn restat(
        self: capnp::capability::Rc<Self>,
        params: panel::RestatParams,
        mut results: panel::RestatResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let root = path_arg!(params, get_root);
        let names = params
            .get_names()?
            .iter()
            .map(|n| {
                Ok((
                    os_path(n.get_name()?).into_os_string(),
                    n.get_has_position().then(|| convert::read_position(n.get_position()?)).transpose()?,
                ))
            })
            .collect::<capnp::Result<Vec<_>>>()?;
        let items = smol::unblock(move || crate::panelize::restat(&root, names)).await;
        put(results.get().init_result(), items, |out, items| write_items(out.init_items(items.len() as u32), &items));
        Ok(())
    }
}

fn write_items(mut list: capnp::struct_list::Builder<'_, mc_proto::opsbox_capnp::panel_item::Owned>, items: &[crate::panelize::Item]) {
    for (i, item) in items.iter().enumerate() {
        convert::write_panel_item(list.reborrow().get(i as u32), &item.entry, item.position.as_ref());
    }
}
