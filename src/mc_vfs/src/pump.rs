//! Насос (bigjob entities EN-2.4): один цикл «прочитати шматок → записати →
//! хід → керування» між будь-яким джерелом і будь-якою ціллю, з кроками й
//! станом цілі у звіті передачі. Окремий швидкий шлях лишається лише для
//! «локальне в локальне» (клон, розріджена копія, резерв місця —
//! `TargetFile::copy_from`).

use std::sync::Arc;

use crate::{Source, Step, Target, TempCopy, TempDir, Transfer, TransferError, TransferOptions, VfsPath, VfsResult, WriteMode};

/// Вміст `source` — у `target` під передачею `transfer`. Ціль уже відкрита
/// (`Target::open` дав зсув), джерело — з цього зсуву; ціль відкриває
/// перший шматок. Повертає хід файла.
pub async fn pump(mut source: Source, mut target: Target, transfer: &Transfer) -> Result<u64, TransferError> {
    let report = target.report().clone();
    if source.sparse() {
        target.make_holes();
    }
    target.set_sync(transfer.sync);
    loop {
        report.step(Step::ReadSource);
        let chunk = match source.next(crate::source::CHUNK).await {
            Ok(chunk) => chunk,
            Err(err) => {
                target.abort().await;
                return Err(report.error(err));
            }
        };
        if chunk.is_empty() {
            break;
        }
        if let Err(err) = target.write(&chunk).await {
            // Запис зупинився: справжня причина — у звіті цілі (хост).
            let cause = target.abort().await.unwrap_or(err);
            return Err(report.error(cause));
        }
        (transfer.progress)(target.done());
        if let Err(err) = transfer.control.check().await {
            target.abort().await;
            return Err(report.error(err));
        }
    }
    let done = target.done();
    target.finish().await.map_err(|err| report.error(err))?;
    Ok(done)
}

/// Вміст файла `source` — у `target` способом `how` (VO-2.5). Порядок
/// (EN-2.3): право писати (певна відмова — до всього, ціль не чіпано) →
/// ціль (зсув, відмова) → джерело з її зсуву → перший шматок → перший запис
/// відкриває ціль → закриття → атрибути `opts.attributes` (PT-6.18). Право
/// писати перевіряється тут лише для локальної цілі (`writable_destination`,
/// `copy.c:1408`): хост `ops://` перевіряє його сам у записі (PT-6.16), а
/// SFTP певної відмови не знає. Звіт веде маршрут сам (SPEC §41.1): крок,
/// чи ціль відкрито; помилка несе його в мить збою.
pub async fn copy_file(source: &VfsPath, target: &VfsPath, how: WriteMode, opts: TransferOptions, transfer: &Transfer) -> Result<u64, TransferError> {
    let report = transfer.report.clone();
    report.step(Step::CreateTarget);
    if let VfsPath::Local(to) = target
        && crate::local::writable(to) == crate::Writable::No
    {
        return Err(report.error(crate::VfsError::PermissionDenied));
    }
    if let (VfsPath::Local(from), VfsPath::Local(to)) = (source, target) {
        let done = crate::local::transfer(from, to, how, opts, transfer)?;
        crate::target::after_close(target, opts.attributes).await;
        return Ok(done);
    }
    let out = Target::open(target, how, opts, report.clone()).await.map_err(|err| report.error(err))?;
    report.step(Step::OpenSource);
    let input = Source::open(source, crate::Access::Stream { from: out.offset() }, transfer).await.map_err(|err| report.error(err))?;
    pump(input, out, transfer).await
}

/// Локальна копія файла для зовнішньої програми (I-21.16): локальний — він
/// сам; з архіву, сервера, хоста чи розділу документа — копія в каталозі
/// 0700 під своїм іменем у панелі.
pub async fn local_copy(path: &VfsPath) -> VfsResult<TempCopy> {
    local_copy_in(path, &Transfer::quiet()).await
}

/// `local_copy` під передачею (`transfer`): хід, Abort, Skip і Suspend діють і
/// тут (archReview261011 §9.5). Кинуте завантаження не лишає копії.
pub(crate) async fn local_copy_in(path: &VfsPath, transfer: &Transfer) -> VfsResult<TempCopy> {
    if let VfsPath::Local(local) = path {
        return Ok(TempCopy::local(local.clone()));
    }
    let dir = TempDir::new()?;
    let name = path.file_name().unwrap_or_else(|| "file".into());
    let local = dir.path().join(name);
    // Свій звіт: копія — не ціль операції.
    let own = Transfer { report: Arc::default(), ..transfer.clone() };
    copy_file(path, &VfsPath::Local(local.clone()), WriteMode::Replace, TransferOptions::default(), &own).await.map_err(|err| err.error)?;
    Ok(TempCopy::in_dir(dir, local))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    fn tar(dir: &std::path::Path, files: &[(&str, &[u8])]) -> std::path::PathBuf {
        let source = dir.join("s");
        std::fs::create_dir_all(&source).unwrap();
        for (name, data) in files {
            std::fs::write(source.join(name), data).unwrap();
        }
        let tar = dir.join("a.tar");
        let mut command = std::process::Command::new("tar");
        command.arg("-cf").arg(&tar).arg("-C").arg(&source);
        for (name, _) in files {
            command.arg(name);
        }
        assert!(command.status().unwrap().success());
        tar
    }

    /// archReview261011 §9.5: член архіву, який розпаковують для програми, —
    /// під передачею: Abort обриває розпакування й не лишає копії.
    #[test]
    fn розпакування_члена_під_передачею() {
        let dir = tempfile::tempdir().unwrap();
        let big = vec![7u8; 4 << 20];
        let member = VfsPath::Archive { file: Box::new(VfsPath::Local(tar(dir.path(), &[("big", &big)]))), inner: "big".into() };
        let control = crate::Control::new();
        control.cancel();
        let transfer = Transfer::new(Arc::new(|_| {}), control);
        let result = crate::block_on(local_copy_in(&member, &transfer));
        assert_eq!(result.err(), Some(crate::VfsError::Cancelled), "Abort діє і на розпакуванні");
        let copy = crate::block_on(local_copy_in(&member, &Transfer::quiet())).unwrap();
        assert_eq!(std::fs::metadata(copy.path()).unwrap().len(), 4 << 20);
    }

    /// codeReview261011 R-08: F5 «архів → диск» читає член потоком; архів
    /// лишається «у роботі» весь час передачі, а не лише поки його беруть.
    #[test]
    fn архів_у_роботі_весь_час_передачі() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let big = vec![7u8; 4 << 20];
        let file = VfsPath::Local(tar(dir.path(), &[("big", &big)]));
        let member = VfsPath::Archive { file: Box::new(file.clone()), inner: "big".into() };
        let (calls, unheld) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let progress: crate::Progress = {
            let (calls, unheld, file) = (calls.clone(), unheld.clone(), file.clone());
            Arc::new(move |_| {
                calls.fetch_add(1, Ordering::Relaxed);
                // Free VFSs now посеред передачі: реєстр відпускає, а читач
                // дочитує свою версію.
                crate::free_archives();
                if !crate::cached_archives().iter().any(|key| matches!(key, VfsPath::Archive { file: f, .. } if **f == file)) {
                    unheld.store(true, Ordering::Relaxed);
                }
            })
        };
        let out = dir.path().join("out");
        let transfer = Transfer::new(progress, crate::Control::new());
        crate::block_on(copy_file(&member, &VfsPath::Local(out.clone()), WriteMode::Replace, TransferOptions::default(), &transfer)).unwrap();
        assert!(calls.load(Ordering::Relaxed) > 0, "хід є");
        assert!(!unheld.load(Ordering::Relaxed), "архів живий весь час передачі");
        assert_eq!(std::fs::read(&out).unwrap(), big);
    }

    /// EN-1.6, codeReview261009 #5: член — остання версія після `tar -r`,
    /// ім'я не в UTF-8 — байтами, жорстке посилання — його ціль; потоком і з
    /// копії однаково.
    #[test]
    fn член_архіву_остання_версія_й_посилання() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("s");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("f"), "v1").unwrap();
        let odd = std::ffi::OsStr::from_bytes(&[0xC0, 0xC1]);
        std::fs::write(src.join(odd), "cp1251").unwrap();
        std::fs::write(src.join("a"), "вміст").unwrap();
        std::fs::hard_link(src.join("a"), src.join("b")).unwrap();
        let archive = dir.path().join("x.tar");
        let tar = |flag: &str, names: &[&std::ffi::OsStr]| {
            let mut command = std::process::Command::new("tar");
            command.arg(flag).arg(&archive).arg("-C").arg(&src);
            command.args(names);
            assert!(command.status().unwrap().success());
        };
        tar("-cf", &[std::ffi::OsStr::new("f"), odd, std::ffi::OsStr::new("a"), std::ffi::OsStr::new("b")]);
        std::fs::write(src.join("f"), "v2").unwrap();
        tar("-rf", &[std::ffi::OsStr::new("f")]);
        let file = Box::new(VfsPath::Local(archive));
        let odd_name = crate::tar::entry_name(&[0xC0, 0xC1]);
        for (inner, want) in [("f", "v2"), (odd_name.as_str(), "cp1251"), ("b", "вміст")] {
            let member = VfsPath::Archive { file: file.clone(), inner: inner.into() };
            let out = dir.path().join("out");
            crate::block_on(copy_file(&member, &VfsPath::Local(out.clone()), WriteMode::Replace, TransferOptions::default(), &Transfer::quiet())).unwrap();
            assert_eq!(std::fs::read_to_string(&out).unwrap(), want, "потоком: {inner}");
            assert_eq!(crate::block_on(crate::read_all(&member)).unwrap(), want.as_bytes(), "з копії: {inner}");
        }
    }

    /// PT-10.6: атрибути після закриття в порядку власник, права, час —
    /// `chown` знімає setuid, тож біт лишається, лише коли права стали після
    /// власника; певна відмова права писати — до відкриття цілі.
    #[test]
    fn атрибути_після_закриття_і_відмова_до_відкриття() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("s");
        std::fs::write(&source, "вміст").unwrap();
        let target = dir.path().join("t");
        // SAFETY: `geteuid` і `getegid` нічого не змінюють.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let attributes = crate::Attributes {
            uid: Some(uid),
            gid: Some(gid),
            mode: Some(crate::ModeMasks::exact(0o4750)),
            times: Some(crate::Times { atime: 1_000_000_000, atime_nsec: 5, mtime: 1_200_000_000, mtime_nsec: 7 }),
        };
        let opts = TransferOptions { attributes, ..TransferOptions::default() };
        crate::block_on(copy_file(&VfsPath::Local(source.clone()), &VfsPath::Local(target.clone()), WriteMode::Replace, opts, &Transfer::quiet())).unwrap();
        let meta = std::fs::metadata(&target).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o4750, "права — після власника");
        assert_eq!((meta.mtime(), meta.mtime_nsec()), (1_200_000_000, 7), "час — останнім");
        if uid == 0 {
            return;
        }
        let closed = dir.path().join("closed");
        std::fs::create_dir(&closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o555)).unwrap();
        let err = crate::block_on(copy_file(&VfsPath::Local(source), &VfsPath::Local(closed.join("t")), WriteMode::Replace, opts, &Transfer::quiet())).unwrap_err();
        assert_eq!((err.error, err.target, err.step), (crate::VfsError::PermissionDenied, crate::TargetState::Untouched, Step::CreateTarget));
        assert!(!closed.join("t").exists());
    }

    /// VO-2.6: джерело не читається — ціль не зачеплено.
    #[test]
    fn джерело_не_читається_ціль_ціла() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t");
        std::fs::write(&target, "старе").unwrap();
        let member = VfsPath::Archive { file: Box::new(VfsPath::Local(tar(dir.path(), &[("x", b"x")]))), inner: "нема".into() };
        let err = crate::block_on(copy_file(&member, &VfsPath::Local(target.clone()), WriteMode::Replace, TransferOptions::default(), &Transfer::quiet())).unwrap_err();
        assert_eq!(err.target, crate::TargetState::Untouched);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "старе");
    }
}
