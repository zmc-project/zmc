//! Capability `Files` сесії (SPEC §38 SC-9.1): файлова система хоста, фасад `mc_vfs`
//! (P-5.3). Лише знаходить і створює (bigjob opsbox-protocol PT-6.13): дії
//! над знайденим — методи `Node` (`node.rs`).

use mc_proto::convert;
use mc_proto::opsbox_capnp::files;
use mc_vfs::{VfsError, VfsPath, VfsResult};

use crate::node::{NodeImpl, write_found, write_new, write_params, write_started};
use crate::server::{FilesImpl, path_arg};
use crate::vfs_calls::{blocking, os_path, path_bytes, put};

/// Створити `path` дією `make` у пулі потоків і знайти створене (`follow` —
/// вузол того, куди веде симлінк).
async fn created(files: &FilesImpl, path: VfsPath, follow: bool, make: impl FnOnce(&VfsPath) -> VfsResult<()> + Send + 'static) -> crate::node::Found {
    let target = path.clone();
    blocking(move || make(&target)).await?;
    NodeImpl::found(&files.0, path, follow).await
}

impl files::Server for FilesImpl {
    async fn node(self: capnp::capability::Rc<Self>, params: files::NodeParams, mut results: files::NodeResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (path, follow) = (path_arg!(params, get_path), params.get_follow());
        let found = NodeImpl::found(&self.0, path, follow).await;
        write_found!(results, found);
        Ok(())
    }

    async fn create_dir(self: capnp::capability::Rc<Self>, params: files::CreateDirParams, mut results: files::CreateDirResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (path, all) = (path_arg!(params, get_path), params.get_all());
        let found = created(&self, path.clone(), true, move |path| match all {
            true => mc_vfs::block_on(mc_vfs::create_dir_all(path)),
            false => mc_vfs::block_on(mc_vfs::create_dir(path)),
        })
        .await;
        // Наявний каталог — `alreadyExists`, як у MC (`cmd.c:776`), але вузол
        // — його: запис конвеєром у нього йде (Save block, PT-6.17).
        if found.as_ref().err() == Some(&VfsError::AlreadyExists)
            && let Ok((node, meta)) = NodeImpl::find(&self.0, path, true).await
            && meta.is_dir()
        {
            let mut out = results.get();
            out.set_node(crate::node::client(node));
            convert::write_error(out.init_result().init_err(), &VfsError::AlreadyExists);
            return Ok(());
        }
        write_found!(results, found);
        Ok(())
    }

    async fn symlink(self: capnp::capability::Rc<Self>, params: files::SymlinkParams, mut results: files::SymlinkResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (target, link) = (os_path(params.get_target()?), path_arg!(params, get_link));
        let found = created(&self, link, false, move |link| mc_vfs::block_on(mc_vfs::symlink(&target, link))).await;
        write_found!(results, found);
        Ok(())
    }

    async fn hard_link(self: capnp::capability::Rc<Self>, params: files::HardLinkParams, mut results: files::HardLinkResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (from, to) = (path_arg!(params, get_from), path_arg!(params, get_to));
        let found = created(&self, to, false, move |to| mc_vfs::block_on(mc_vfs::hard_link(&from, to))).await;
        write_found!(results, found);
        Ok(())
    }

    async fn mknod(self: capnp::capability::Rc<Self>, params: files::MknodParams, mut results: files::MknodResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (path, mode, rdev) = (path_arg!(params, get_path), params.get_mode(), params.get_rdev());
        let found = created(&self, path, false, move |path| mc_vfs::block_on(mc_vfs::mknod(path, mode, rdev))).await;
        write_found!(results, found);
        Ok(())
    }

    async fn write(self: capnp::capability::Rc<Self>, params: files::WriteParams, mut results: files::WriteResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let path = path_arg!(params, get_path);
        let (how, sync, sparse, create_mode) = write_params!(params);
        let started = write_new(&self.0, path, how, sync, sparse, create_mode).await;
        write_started!(results, started);
        Ok(())
    }

    async fn temp_file(
        self: capnp::capability::Rc<Self>,
        params: files::TempFileParams,
        mut results: files::TempFileResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (name, data) = (os_path(params.get_name()?).into_os_string(), params.get_data()?.to_vec());
        let executable = params.get_executable();
        let copy = blocking(move || {
            let copy = mc_vfs::TempCopy::file(&name, &data)?;
            if executable {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(copy.path(), std::fs::Permissions::from_mode(0o700))?;
            }
            Ok(copy)
        })
        .await;
        let added = copy.map(|copy| self.session.copies.add_window(crate::copies::OwnedCopy::new(copy, None, crate::copies::Policy::Never)));
        results.get().set_copy(copy_object(&self, &added));
        put(results.get().init_result(), added, write_copy);
        Ok(())
    }

    async fn local_copy(
        self: capnp::capability::Rc<Self>,
        params: files::LocalCopyParams,
        mut results: files::LocalCopyResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let path = path_arg!(params, get_path);
        let policy = match params.get_policy()? {
            mc_proto::opsbox_capnp::CopyPolicy::Never => crate::copies::Policy::Never,
            mc_proto::opsbox_capnp::CopyPolicy::AtEnd => crate::copies::Policy::AtEnd,
        };
        // Копія — насосом у свій каталог, а не шлях у кеші членів архіву, який
        // витіснили б під працюючою програмою (EN-4.1).
        let place = path.clone();
        // Відбиток оригіналу — до копіювання: змінений відтоді оригінал
        // повернення не переписує (EN-4.1).
        let copy = blocking(move || {
            let origin = (policy == crate::copies::Policy::AtEnd && !matches!(path, mc_vfs::VfsPath::Local(_))).then(|| mc_vfs::block_on(mc_vfs::metadata(&path, true)).ok().map(|meta| mc_vfs::Stamp::of(&meta))).flatten();
            mc_vfs::block_on(mc_vfs::local_copy(&path)).map(|copy| (copy, origin))
        })
        .await;
        let added = copy.map(|(copy, origin)| self.session.copies.add_window(crate::copies::OwnedCopy::new(copy, Some(place), policy).with_origin(origin)));
        results.get().set_copy(copy_object(&self, &added));
        put(results.get().init_result(), added, write_copy);
        Ok(())
    }

    async fn get_copy(self: capnp::capability::Rc<Self>, params: files::GetCopyParams, mut results: files::GetCopyResults) -> Result<(), capnp::Error> {
        let id = params.get()?.get_id();
        results.get().set_copy(self.session.copies.get(id));
        Ok(())
    }
}

/// Об'єкт нової копії вікна; не створено — об'єкт-відмова (PT-2.30).
fn copy_object(files: &FilesImpl, added: &VfsResult<(u64, std::path::PathBuf, bool)>) -> mc_proto::opsbox_capnp::copy::Client {
    match added {
        Ok((id, ..)) => files.session.copies.object(*id),
        Err(err) => crate::objects::refused(err.clone()),
    }
}

fn write_copy(mut out: mc_proto::opsbox_capnp::temp_copy_info::Builder, (id, path, temporary): (u64, std::path::PathBuf, bool)) {
    out.set_id(id);
    out.set_path(&path_bytes(&path));
    out.set_temporary(temporary);
}
