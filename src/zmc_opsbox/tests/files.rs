//! Файл чи каталог на хості — `Node` (bigjob opsbox-protocol PT-6.13–PT-6.17,
//! PT-10.5, R-132) на справжньому Opsbox: `Files` лише знаходить і створює,
//! дії над знайденим — методи вузла, конвеєром.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

mod common;

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use mc_session::{CampLink, Found, Host, Take};
use mc_vfs::{AttributeStep, Attributes, ModeMasks, Times, VfsError, VfsPath, WriteMode};

struct Opsbox {
    id: String,
}

/// Opsbox прогону гаситься, каталоги — геть (як у `pickup.rs`).
impl Drop for Opsbox {
    fn drop(&mut self) {
        let run = self.run_dir();
        let marker = format!("ZMC_TMPDIR={}", run.display());
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let environ = std::fs::read(entry.path().join("environ")).unwrap_or_default();
            let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            let ours = environ.split(|b| *b == 0).any(|var| var == marker.as_bytes());
            let serve = cmdline.split(|b| *b == 0).any(|arg| arg == b"serve");
            if ours && serve {
                let _ = std::process::Command::new("kill").arg(entry.file_name()).status();
            }
        }
        let _ = std::fs::remove_dir_all(&run);
        let _ = std::fs::remove_dir_all(self.state_dir());
        let _ = std::fs::remove_dir_all(self.dir());
    }
}

impl Opsbox {
    fn new() -> Self {
        let id = format!("files-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        Self { id }
    }

    fn run_dir(&self) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("zmc-run-{}", self.id))
    }

    fn state_dir(&self) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("zmc-state-{}", self.id))
    }

    /// Файли тесту.
    fn dir(&self) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("zmc-{}", self.id))
    }

    /// З'єднання і рукостискання.
    async fn connect(&self, ex: &smol::LocalExecutor<'_>) -> (CampLink, common::Wire) {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"));
        command.arg("ensure");
        command
            .env("ZMC_TMPDIR", self.run_dir())
            .env("XDG_STATE_HOME", self.state_dir());
        let mut child = common::enter(&mut command, None);
        let (connection, driver) = child.connection();
        ex.spawn(driver).detach();
        (CampLink::hello_as(connection, "laptop", mc_proto::BUILD).await.unwrap(), child)
    }
}

async fn host(camp: &CampLink) -> Host {
    camp.take(Take::New, 1).await.unwrap().host
}

/// Під root права не діють: сценарії з відмовою тоді не перевірити.
fn root() -> bool {
    std::fs::metadata("/proc/self").is_ok_and(|meta| meta.uid() == 0)
}

fn local(path: &std::path::Path) -> VfsPath {
    VfsPath::Local(path.to_path_buf())
}

/// Прогін тесту: Opsbox, сесія і каталог файлів.
fn run(test: impl AsyncFnOnce(Host, std::path::PathBuf)) {
    let opsbox = Opsbox::new();
    let dir = opsbox.dir();
    std::fs::create_dir_all(&dir).unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect(&ex).await;
        test(host(&camp).await, dir).await;
    }));
}

/// `createDir` і конвеєром `write(name)` на його вузлі, без очікування між
/// ними, — файл записано; `createDir` там, де лежить файл, — відмова і в
/// `createDir`, і з тим самим видом у записі.
#[test]
fn каталог_і_запис_у_нього_конвеєром() {
    run(async |host, dir| {
        let made = host.files().create_dir(&local(&dir.join("a/b")), true);
        let Found { object: writer, reply } = made.object.write("f".as_ref(), WriteMode::Replace, false, false, None);
        let (created, streamed) = futures::join!(made.reply, writer.send_all(b"block".to_vec(), reply));
        assert!(created.unwrap().is_dir());
        assert_eq!(streamed, Ok(()));
        assert_eq!(std::fs::read(dir.join("a/b/f")).unwrap(), b"block");
        // Наявний каталог: `AlreadyExists`, як у MC, але вузол — його.
        let made = host.files().create_dir(&local(&dir.join("a/b")), true);
        let Found { object: writer, reply } = made.object.write("g".as_ref(), WriteMode::Replace, false, false, None);
        let (created, streamed) = futures::join!(made.reply, writer.send_all(b"g".to_vec(), reply));
        assert_eq!(created.err(), Some(VfsError::AlreadyExists));
        assert_eq!(streamed, Ok(()));
        assert_eq!(std::fs::read(dir.join("a/b/g")).unwrap(), b"g");
        // На місці каталогу — файл.
        std::fs::write(dir.join("file"), b"x").unwrap();
        let made = host.files().create_dir(&local(&dir.join("file/sub")), true);
        let Found { object: writer, reply } = made.object.write("f".as_ref(), WriteMode::Replace, false, false, None);
        let (created, streamed) = futures::join!(made.reply, writer.send_all(b"x".to_vec(), reply));
        let refused = created.expect_err("відмова createDir");
        assert_eq!(streamed.err(), Some(refused), "той самий вид у записі");
    });
}

/// `symlink` і конвеєром `rename` — посилання на місці; `rename` на вузлі,
/// чий файл між знаходженням і викликом підмінено `mv`, — `Changed`, і
/// підмінений файл не чіпано.
#[test]
fn посилання_й_перейменування_конвеєром() {
    run(async |host, dir| {
        let made = host.files().symlink(std::path::Path::new("target"), &local(&dir.join(".tmp")));
        let renamed = made.object.rename(&local(&dir.join("link")));
        let (created, moved) = futures::join!(made.reply, renamed.reply);
        assert!(created.unwrap().is_symlink());
        assert!(moved.unwrap().is_symlink());
        assert_eq!(std::fs::read_link(dir.join("link")).unwrap(), std::path::Path::new("target"));
        assert!(!dir.join(".tmp").exists());
        std::fs::write(dir.join("a"), b"a").unwrap();
        std::fs::write(dir.join("other"), b"other").unwrap();
        let found = host.files().node(&local(&dir.join("a")), false);
        found.reply.await.unwrap();
        std::fs::rename(dir.join("other"), dir.join("a")).unwrap();
        let moved = found.object.rename(&local(&dir.join("b"))).reply.await;
        assert!(matches!(moved, Err(VfsError::Changed(_))), "{moved:?}");
        assert_eq!(std::fs::read(dir.join("a")).unwrap(), b"other");
        assert!(!dir.join("b").exists());
    });
}

/// PT-2.34, PT-10.6: тотожність вузла — після `mv` іншого файла на його
/// місце `Changed`; після дописування на місці — ні.
#[test]
fn тотожність_вузла() {
    run(async |host, dir| {
        std::fs::write(dir.join("f"), b"1").unwrap();
        let found = host.files().node(&local(&dir.join("f")), true);
        found.reply.await.unwrap();
        use std::io::Write as _;
        std::fs::OpenOptions::new().append(true).open(dir.join("f")).unwrap().write_all(b"2").unwrap();
        assert_eq!(found.object.metadata().await.unwrap().size, 2, "файл, що росте, — той самий");
        std::fs::write(dir.join("g"), b"g").unwrap();
        std::fs::rename(dir.join("g"), dir.join("f")).unwrap();
        assert!(matches!(found.object.metadata().await, Err(VfsError::Changed(_))));
        assert!(matches!(found.object.read_all().await, Err(VfsError::Changed(_))));
    });
}

/// PT-12.19: `rewrite` з `unchanged` після дописування іншим процесом —
/// `Changed`, і файл не переписано; після свого `rewrite` наступний проходить.
#[test]
fn rewrite_з_unchanged() {
    run(async |host, dir| {
        let path = dir.join("f");
        std::fs::write(&path, b"old").unwrap();
        let node = host.files().node(&local(&path), true);
        node.reply.await.unwrap();
        let rewrite = |content: &[u8]| {
            let Found { object, reply } = node.object.rewrite(WriteMode::Replace, false, false, true);
            object.send_all(content.to_vec(), reply)
        };
        assert_eq!(rewrite(b"one").await, Ok(()));
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        assert_eq!(rewrite(b"two").await, Ok(()), "свій запис оновив відбиток");
        // Інший процес дописав на місці: той самий inode, але вміст інший.
        std::thread::sleep(std::time::Duration::from_millis(20));
        use std::io::Write as _;
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"+").unwrap();
        assert!(matches!(rewrite(b"three").await, Err(VfsError::Changed(_))));
        assert_eq!(std::fs::read(&path).unwrap(), b"two+");
    });
}

/// SPEC section-write SW-1.4 (R-24): копія розділу Markdown пише назад
/// `rewrite` вузла; записане, що розпалось на два розділи, дає вузлу
/// зіпсований квиток, і наступний запис відмовляє — і з `unchanged`, і за
/// шляхом («Overwrite it? Yes»), — а не пише весь текст у першу частину.
#[test]
fn розділ_після_розпаду_не_переписується() {
    run(async |host, dir| {
        let path = dir.join("doc.md");
        std::fs::write(&path, "# A\nперший\n# B\nдругий\n").unwrap();
        let root = VfsPath::Markdown { file: Box::new(local(&path)), inner: String::new() };
        host.panel().read_dir(&root, true).await.unwrap();
        let section = root.join("01 A.md");
        let node = host.files().node(&section, true);
        node.reply.await.unwrap();
        let rewrite = |content: &str, unchanged: bool| {
            let Found { object, reply } = node.object.rewrite(WriteMode::Replace, false, false, unchanged);
            object.send_all(content.as_bytes().to_vec(), reply)
        };
        assert_eq!(rewrite("# A\nперший\n# Next\nще\n", true).await, Ok(()));
        let split = "# A\nперший\n# Next\nще\n# B\nдругий\n";
        assert_eq!(std::fs::read_to_string(&path).unwrap(), split);
        let refused = rewrite("# A\nперший\n# Next\nще і ще\n", true).await;
        assert!(matches!(&refused, Err(VfsError::Io(text)) if text.contains("no longer where it was")), "{refused:?}");
        assert!(rewrite("# A\nперший\n# Next\nще і ще\n", false).await.is_err());
        let Found { object, reply } = host.files().write(&section, WriteMode::Replace, true, false, None);
        assert!(object.send_all("# A\nчуже\n".as_bytes().to_vec(), reply).await.is_err(), "за шляхом без квитка — ні");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), split, "документ не змінено");
    });
}

/// PT-6.15: `setAttributes` з масками дає права, як `chmod.c`; чужий
/// власник без прав root — збій кроку `owner` у переліку, а права й час
/// поставлено.
#[test]
fn атрибути_одним_викликом() {
    run(async |host, dir| {
        let path = dir.join("f");
        std::fs::write(&path, b"x").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        // `+x` для всіх, `-w` для власника: (старі & and) | or.
        let masks = Attributes { mode: Some(ModeMasks { and: !0o200, or: 0o111 }), ..Attributes::default() };
        let (meta, failures) = host.files().set_attributes(&local(&path), &masks).await.unwrap();
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(meta.mode & 0o7777, 0o551);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777, 0o551);
        if root() {
            return;
        }
        let times = Times { atime: 1_000_000_000, atime_nsec: 0, mtime: 1_100_000_000, mtime_nsec: 3 };
        let attributes = Attributes { uid: Some(0), gid: None, mode: Some(ModeMasks::exact(0o600)), times: Some(times) };
        let node = host.files().node(&local(&path), true);
        let (meta, failures) = node.object.set_attributes(&attributes).await.unwrap();
        assert_eq!(failures.iter().map(|f| f.step).collect::<Vec<_>>(), vec![AttributeStep::Owner]);
        // chown не від root — EPERM, текстом MC, а не «Permission denied» (R-231).
        assert_eq!(failures[0].error, VfsError::Io("Operation not permitted (1)".into()));
        assert_eq!(meta.mode & 0o7777, 0o600);
        let on_disk = std::fs::metadata(&path).unwrap();
        assert_eq!((on_disk.mtime(), on_disk.mtime_nsec()), (1_100_000_000, 3));
    });
}

/// PT-6.16: атрибути в кінці запису — права й час поставлено, збоїв нема;
/// певна відмова права писати — `touched` = false, ціль не створено.
#[test]
fn запис_з_атрибутами_в_кінці() {
    run(async |host, dir| {
        let path = dir.join("f");
        let writer = host.files().open_writer(&local(&path), WriteMode::Replace, false, false, None).await.unwrap();
        writer.write(b"data").await.unwrap();
        let times = Times { atime: 1_000_000_000, atime_nsec: 0, mtime: 1_200_000_000, mtime_nsec: 9 };
        let written = writer.finish(&Attributes { mode: Some(ModeMasks::exact(0o604)), times: Some(times), ..Attributes::default() }).await.unwrap();
        assert_eq!((written.touched, written.error, written.attributes), (true, None, Vec::new()));
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o604);
        assert_eq!((meta.mtime(), meta.mtime_nsec()), (1_200_000_000, 9));
        if root() {
            return;
        }
        let closed = dir.join("closed");
        std::fs::create_dir(&closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Без шматків — звіт кінця «ціль не відкривалась» з причиною.
        let Found { object: writer, reply } = host.files().write(&local(&closed.join("f")), WriteMode::Replace, false, false, None);
        let written = writer.finish(&Attributes::default()).await.unwrap();
        assert_eq!(reply.await, Err(VfsError::PermissionDenied));
        assert_eq!((written.touched, written.error), (false, Some(VfsError::PermissionDenied)));
        // Шматок конвеєром: причина — у відповіді запису, ціль не зачеплено.
        let Found { object: writer, reply } = host.files().write(&local(&closed.join("f")), WriteMode::Replace, false, false, None);
        assert_eq!(writer.send_all(b"x".to_vec(), reply).await, Err(VfsError::PermissionDenied));
        assert!(!closed.join("f").exists());
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
}
