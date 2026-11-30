//! Capability `Vfs` сесії (SPEC §38 SC-9.1): сервери й архіви хоста (P-8.4, B-045).

use mc_proto::convert;
use mc_proto::opsbox_capnp::vfs;
use mc_vfs::VfsPath;

use crate::server::VfsImpl;
use crate::vfs_calls::{blocking, put_void};

impl vfs::Server for VfsImpl {
    async fn connect(
        self: capnp::capability::Rc<Self>,
        params: vfs::ConnectParams,
        mut results: vfs::ConnectResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let server = convert::read_server(params.get_server()?)?;
        let password = params.get_has_password().then(|| convert::text(params.get_password()?)).transpose()?;
        let trust = params.get_trust();
        let ops = params.get_ops();
        let connected = blocking(move || {
            let connected = if ops {
                mc_vfs::block_on(mc_vfs::ops::connect(&server, password, trust))
            } else {
                mc_vfs::block_on(mc_vfs::sftp::connect(&server, password, trust))
            };
            connected.map_err(mc_vfs::VfsError::Connect)
        })
        .await;
        put_void(results.get().init_result(), connected);
        Ok(())
    }

    async fn active(
        self: capnp::capability::Rc<Self>,
        _: vfs::ActiveParams,
        mut results: vfs::ActiveResults,
    ) -> Result<(), capnp::Error> {
        // Архіви й документи Markdown — коренями (I-21.11a, MD-10.1).
        let mut paths: Vec<String> = mc_vfs::cached_archives().iter().map(VfsPath::display).collect();
        paths.extend(
            mc_vfs::sftp::connected_servers()
                .into_iter()
                .map(|server| VfsPath::Sftp { server, path: "/".into() }.display()),
        );
        // З'єднання з хостами `ops://` (TS-9.1).
        paths.extend(crate::ops_client::backend().connected_servers().into_iter().map(|server| VfsPath::Ops { server, path: "/".into() }.display()));
        let mut list = results.get().init_paths(paths.len() as u32);
        for (index, path) in paths.iter().enumerate() {
            list.set(index as u32, path.as_bytes());
        }
        Ok(())
    }

    async fn free(
        self: capnp::capability::Rc<Self>,
        _: vfs::FreeParams,
        _: vfs::FreeResults,
    ) -> Result<(), capnp::Error> {
        // Звільняється те, чого не тримає жоден живий об'єкт будь-якої сесії
        // табору (PT-6.22): каталог панелі, вузол, файл переглядача, пункт
        // списку з місцем (`mc_vfs::hold`).
        mc_vfs::free_archives();
        mc_vfs::sftp::disconnect_unheld();
        // Пул `ops://`: утримане й зайняте з'єднання (операція на хості,
        // стеження панелі) не обривається (TS-9.1).
        crate::ops_client::backend().disconnect_unheld();
        Ok(())
    }
}
