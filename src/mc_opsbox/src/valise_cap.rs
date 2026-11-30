//! Capability `Valise` сесії (SPEC §38 SC-9.1): валіза в таборі (P-10.4, P-11.1);
//! розпакована валіза — об'єкт `Unpacked` (PT-5.15).

use mc_proto::convert;
use mc_proto::opsbox_capnp::{unpacked, valise};

use crate::hub::hub;
use crate::server::ValiseImpl;
use crate::vfs_calls::{put, put_data};

/// Валіза, розпакована в сесії (PT-5.15): її UUID і робочі копії в таборі.
struct UnpackedImpl {
    session: u64,
    valise: String,
    files: crate::valise::Files,
}

impl valise::Server for ValiseImpl {
    async fn unpack(
        self: capnp::capability::Rc<Self>,
        params: valise::UnpackParams,
        mut results: valise::UnpackResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let valise = convert::text(params.get_valise()?)?;
        let (history, shellrc) = (params.get_bash_history()?.to_vec(), params.get_shellrc()?.to_vec());
        let has_shellrc = params.get_has_shellrc();
        let listener = params.get_listener()?;
        // Робоча копія історії — злиттям з тим, що вже є в таборі
        // (doc/SPEC-zmc.md §30.17 V-5.2): рядки сесій, що скінчились без Pult,
        // не губляться, а відповідь несе їх у валізу.
        // Parent будує знімок із `shellrc` та історії: перезапуск — лише коли
        // розпакування їх змінило, а не на кожне повторне підключення (WGF #46).
        // Файли валізи — у пулі потоків: потік сесії диска не читає
        // (codeReview261008 WGF #59).
        let unpack_valise = valise.clone();
        let (unpacked, changed) = smol::unblock(move || {
            let valise = unpack_valise;
            let mut changed = false;
            let unpacked = hub().valise_files(&valise, || crate::valise::Files::new(&valise)).and_then(|files| {
                let before = (std::fs::read(&files.histfile).ok(), std::fs::read(&files.shellrc).ok());
                let merged = crate::valise::unpack_history(&files, &history)?;
                if has_shellrc {
                    mc_paths::atomic::write_atomic(&files.shellrc, &shellrc)?;
                } else if let Err(err) = std::fs::remove_file(&files.shellrc)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(err);
                }
                changed = before != (std::fs::read(&files.histfile).ok(), std::fs::read(&files.shellrc).ok());
                Ok((files, merged))
            });
            (unpacked, changed)
        })
        .await;
        let files = match unpacked {
            Ok((files, merged)) => {
                put_data(results.get().init_result(), Ok(merged));
                files
            }
            Err(err) => {
                // Знаходження, що не вдалося (PT-2.30): об'єкт-відмова.
                let err = mc_vfs::VfsError::from(err);
                convert::write_error(results.get().init_result().init_err(), &err);
                results.get().set_unpacked(crate::objects::refused(err));
                return Ok(());
            }
        };
        if changed && let Some(runner) = self.session.runner.borrow().as_ref() {
            runner.restart_parent();
        }
        self.session.set_name(convert::text(params.get_name()?)?);
        self.session.set_valise(valise.clone());
        self.session.tick();
        self.session.outbox.set_listener(listener);
        results.get().set_unpacked(capnp_rpc::new_client(UnpackedImpl { session: self.session.id, valise, files }));
        Ok(())
    }
}

impl unpacked::Server for UnpackedImpl {
    async fn changed(
        self: capnp::capability::Rc<Self>,
        params: unpacked::ChangedParams,
        _: unpacked::ChangedResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (file, content) = (convert::text(params.get_file()?)?, params.get_content()?);
        hub().valise_changed(self.session, &self.valise, &file, content);
        Ok(())
    }

    /// Робоча копія історії саме цієї валізи (PT-5.15).
    async fn pack_bash_history(
        self: capnp::capability::Rc<Self>,
        _: unpacked::PackBashHistoryParams,
        mut results: unpacked::PackBashHistoryResults,
    ) -> Result<(), capnp::Error> {
        let histfile = self.files.histfile.clone();
        // Робочої копії нема — нема чого зливати; інша помилка — помилка.
        let packed = smol::unblock(move || match std::fs::read(&histfile) {
            Ok(content) => Ok(Some(content)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(mc_vfs::VfsError::from(err)),
        })
        .await;
        put(results.get().init_result(), packed, |mut out, content| {
            if let Some(content) = content {
                out.set_content(&content);
                out.set_present(true);
            }
        });
        Ok(())
    }
}
