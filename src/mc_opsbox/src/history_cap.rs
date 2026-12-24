//! Capability `History` сесії (SPEC §38 SC-9.1): історія файлів (P-7.2).
//! Позиції у файлах — справа пункту списку (`Entry`, PT-5.11).
//! Історія ходить тією самою чергою з диском, що й позиції (`docs::draft_io`):
//! «забути» не обганяє запису позиції, що йшов раніше (call-order CO-3.5, R-311).

use mc_proto::opsbox_capnp::history;

use crate::server::HistoryImpl;
use crate::vfs_calls::{put, put_void};

impl history::Server for HistoryImpl {
    async fn files(
        self: capnp::capability::Rc<Self>,
        _: history::FilesParams,
        mut results: history::FilesResults,
    ) -> Result<(), capnp::Error> {
        let paths = crate::docs::draft_io(crate::filepos::history).await.map_err(|err| mc_vfs::VfsError::Io(err.to_string()));
        put(results.get().init_result(), paths, |out, paths| {
            let mut list = out.init_paths(paths.len() as u32);
            for (index, path) in paths.iter().enumerate() {
                list.set(index as u32, path.as_bytes());
            }
        });
        Ok(())
    }

    async fn forget(
        self: capnp::capability::Rc<Self>,
        params: history::ForgetParams,
        mut results: history::ForgetResults,
    ) -> Result<(), capnp::Error> {
        let paths: Vec<String> = params.get()?.get_paths()?.iter().filter_map(|p| p.ok().map(|p| String::from_utf8_lossy(p).into_owned())).collect();
        let forgotten = crate::docs::draft_io(move || crate::filepos::forget(&paths)).await.map_err(|err| mc_vfs::VfsError::Io(err.to_string()));
        put_void(results.get().init_result(), forgotten);
        Ok(())
    }
}
