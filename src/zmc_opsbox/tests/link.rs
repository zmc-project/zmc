//! Весь шлях з'єднання: справжній `zmc-opsbox attach` піднімає `serve`,
//! рукостискання, сесія, закриття — і Opsbox без сесій завершується.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

mod common;

use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Корінь сокетів тесту (`ZMC_TMPDIR`).
fn runtime_dir(root: &Path) -> PathBuf {
    root.join("run")
}

/// `TMPDIR` Opsbox тесту: видно, чи він складає щось у тимчасові файли.
fn spool_dir(root: &Path) -> PathBuf {
    root.join("tmp")
}

/// Усі файли під `dir` (рекурсивно).
fn files_under(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// `zmc-opsbox attach` прогону в `root`.
fn attach(root: &Path) -> std::process::Child {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zmc-opsbox"));
    let spool = spool_dir(root);
    std::fs::create_dir_all(&spool).unwrap();
    command.env("TMPDIR", &spool);
    // Живий сервер SFTP (`ZMC_TEST_SFTP`): ключі й known_hosts — з
    // окремої домівки, не з домівки людини.
    if let Ok(home) = std::env::var("ZMC_TEST_HOME") {
        command.env("HOME", home);
    }
    command
        .arg("attach")
        // Свій Opsbox, не той, що в людини (один на обліковий запис), і
        // чернетки — у тимчасовий каталог, не в справжній стан.
        .env("ZMC_TMPDIR", runtime_dir(root))
        .env("XDG_STATE_HOME", root.join("state"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

/// Друге вікно того самого Opsbox: свій `attach`, своя сесія (bigjob
/// screen-cache: буфер спільний для сесій, пункт — у кожної свій).
async fn second_window(root: &Path, executor: &smol::LocalExecutor<'_>) -> (mc_session::CampLink, mc_session::Host, u64, std::process::Child) {
    let mut child = attach(root);
    let stdin = smol::Unblock::new(child.stdin.take().unwrap());
    let stdout = smol::Unblock::new(child.stdout.take().unwrap());
    let (connection, driver) = mc_session::connect_stream(stdout, stdin);
    executor.spawn(driver).detach();
    let camp = mc_session::CampLink::hello(connection, "").await.unwrap();
    let taken = camp.take(mc_session::Take::New, 2, Rc::new(mc_session::NoAsker)).await.unwrap();
    (camp, taken.host, taken.id, child)
}

fn run_session(root: &Path) -> (String, u64) {
    let spool = spool_dir(root);
    let camp_tmp = runtime_dir(root);
    let child = attach(root);
    let executor = smol::LocalExecutor::new();
    smol::block_on(executor.run(async {
        let mut child = child;
        let stdin = smol::Unblock::new(child.stdin.take().unwrap());
        let stdout = smol::Unblock::new(child.stdout.take().unwrap());
        let (connection, driver) = mc_session::connect_stream(stdout, stdin);
        executor.spawn(driver).detach();
        let camp = mc_session::CampLink::hello(connection, "").await.unwrap();
        let host_user = camp.info().user.clone();
        let taken = camp.take(mc_session::Take::New, 1, Rc::new(mc_session::NoAsker)).await.unwrap();
        let id = taken.id;
        let host = taken.host;
        let listing = host.panel().read_dir(&mc_vfs::VfsPath::Local(env!("CARGO_MANIFEST_DIR").into()), true).await.unwrap();
        let names: Vec<String> = listing.entries.iter().map(|e| e.name.to_string_lossy().into_owned()).collect();
        assert!(names.contains(&"Cargo.toml".to_string()), "{names:?}");
        // Помилка хоста доходить видом, а не текстом (SC-8.1).
        let missing = host.files().metadata(&mc_vfs::VfsPath::Local("/nonexistent-zmc".into()), false).await.err().unwrap();
        assert!(matches!(missing, mc_vfs::VfsError::NotFound), "{missing:?}");
        // Прості виклики через `Host`.
        let dir = std::env::temp_dir().join(format!("zmc-host-test-{}", std::process::id()));
        let dir_v = mc_vfs::VfsPath::Local(dir.clone());
        host.files().create_dir(&dir_v, false).reply.await.unwrap();
        let file = dir_v.join("a.txt");
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        host.files().write_all(&file, &data).await.unwrap();
        assert_eq!(host.files().read_all(&file).await.unwrap(), data, "потік цілого файла");
        assert_eq!(host.files().metadata(&file, false).await.unwrap().size, data.len() as u64);
        assert_eq!(host.files().read_range(&file, 10, 5).await.unwrap(), data[10..15].to_vec());
        // Тип файла для правил `Type=` у `mc.ext.ini` (codeReview261018 R-07).
        let script = dir.join("s.sh");
        std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        let kind = host.launch().describe_file(&script).await.unwrap();
        assert!(kind.contains("script"), "{kind:?}");
        std::fs::remove_file(&script).unwrap();
        // Читання місця (OP-2.1): FIFO не дає потоку без кінця ні цілим
        // файлом, ні сторінкою, ні в переглядачі.
        let fifo = dir.join("fifo");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let fifo = mc_vfs::VfsPath::Local(fifo);
        assert_eq!(host.files().read_all(&fifo).await.err(), Some(mc_vfs::VfsError::Unsupported));
        assert_eq!(host.files().read_range(&fifo, 0, 10).await.err(), Some(mc_vfs::VfsError::Unsupported));
        assert_eq!(host.viewer().open(&fifo).reply.await.err(), Some(mc_vfs::VfsError::Unsupported));
        host.files().remove(&fifo).await.unwrap();
        // Запис потоком (P-8.2): той самий файл, новий уміст.
        let streamed: Vec<u8> = (0..150_000u32).map(|i| (i % 7) as u8).collect();
        host.files().write_stream(&file, streamed.clone()).await.unwrap();
        assert_eq!(host.files().read_all(&file).await.unwrap(), streamed, "запис потоком");
        write_place(&host, &dir_v, &spool).await;
        // Переглядач: початок файла, рядки й пошук рахує Opsbox.
        let text = dir_v.join("t.txt");
        let lines: String = (1..=100_000).map(|i| format!("рядок {i}\n")).collect();
        host.files().write_all(&text, lines.as_bytes()).await.unwrap();
        let mc_session::Found { object: view, reply } = host.viewer().open(&text);
        let probe = reply.await.unwrap();
        assert_eq!(probe.size, lines.len() as u64);
        assert_eq!(probe.head.len() as u64, mc_viewer::PAGE);
        let offset = view.line_offset(50_000).await.unwrap();
        assert_eq!(&lines.as_bytes()[offset as usize..offset as usize + 17], "рядок 50000\n".as_bytes());
        assert_eq!(view.line_of(offset).await.unwrap(), 49_999);
        let options = mc_textfile::search::SearchOptions::default();
        let found = view.search("рядок 99999", &options, 0, probe.size, "").await.unwrap().unwrap();
        assert_eq!(view.line_of(found.start).await.unwrap(), 99_998);
        assert_eq!(view.read(offset, 17).await.unwrap(), "рядок 50000\n".as_bytes());
        drop(view);
        assert!(matches!(host.viewer().open(&dir_v).reply.await, Err(mc_vfs::VfsError::Unsupported)), "каталог — не звичайний файл");
        host.files().remove(&text).await.unwrap();
        let moved = dir_v.join("b.txt");
        host.files().rename(&file, &moved).await.unwrap();
        assert!(matches!(host.files().metadata(&file, false).await, Err(mc_vfs::VfsError::NotFound)));
        host.files().remove(&moved).await.unwrap();
        // Позиції у файлах — у базі Opsbox (P-7.2), пише й читає їх пункт
        // списку (PT-5.11).
        let key = dir.join("pos.txt");
        let pos = mc_textfile::FilePos { line: 7, column: 3, offset: 120, bookmarks: vec![2, 5] };
        let vfs_key = mc_vfs::VfsPath::Local(key.clone());
        let added = host.documents().add(&vfs_key.clone().into(), mc_session::document::EntryHow::Edit);
        added.reply.await.unwrap();
        added.object.close(false, Some(&pos)).await.unwrap();
        let added = host.documents().add(&vfs_key.clone().into(), mc_session::document::EntryHow::Edit);
        let (opened, ..) = added.object.open("", 0).await.unwrap();
        assert_eq!(opened.pos, Some(pos));
        added.object.close(false, None).await.unwrap();
        assert_eq!(host.history().files().await.unwrap().last().map(String::as_str), Some(key.to_string_lossy().as_ref()));
        let (camp2, host2, _, child2) = second_window(root, &executor).await;
        documents(&host, &host2, &dir_v).await;
        document_place(&host, &host2, &dir_v).await;
        host2.close().await.unwrap();
        drop((camp2, host2, child2));
        runs(&host, &dir).await;
        compare_place(&host, &dir).await;
        if let Ok(target) = std::env::var("ZMC_TEST_SFTP") {
            sftp_document(&host, &target).await;
            sftp_compare(&host, &target).await;
        }
        if let Ok(target) = std::env::var("ZMC_TEST_OPS") {
            ops_write_place(&host, &target).await;
            ops_compare(&host, &target).await;
            ops_entities(&host, &target, &camp_tmp).await;
            same_machine(&host, &target).await;
        }
        host.files().remove(&dir_v).await.unwrap();
        assert!(!dir.exists());
        host.close().await.unwrap();
        drop(camp);
        (host_user, id)
    }))
}

#[test]
fn attach_піднімає_opsbox_і_той_завершується_без_сесій() {
    let root = common::Scratch::new("link");
    let (user, session) = run_session(root.path());
    assert!(!user.is_empty());
    // Номер сесії не повторюється між запусками Opsbox (codeReview261008 WGF #54).
    assert!(session > 0);
    // Остання сесія закрита, з'єднань нема — Opsbox виходить і прибирає сокет.
    let socket = root.path().join("state/zmc/opsbox.sock");
    let start = std::time::Instant::now();
    while socket.exists() && start.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!socket.exists(), "opsbox не завершився");
}

/// Запис файла на хості (`Files.write`, bigjob place-io OP-1.5–1.8): ціль
/// пишеться потоком без копії в `/tmp` хоста, Resume — від довжини цілі,
/// право — до передачі, звіт каже, чи ціль відкривалась.
async fn write_place(host: &mc_session::Host, dir: &mc_vfs::VfsPath, spool: &std::path::Path) {
    use mc_vfs::{VfsError, VfsPath, WriteMode};
    let VfsPath::Local(local) = dir.join("w.bin") else { unreachable!() };
    let path = VfsPath::Local(local.clone());
    // Resume: хост називає довжину цілі, решта дописується.
    std::fs::write(&local, b"0123").unwrap();
    let writer = host.files().open_writer(&path, WriteMode::Resume, false, false, None).await.unwrap();
    assert_eq!(writer.offset(), 4);
    writer.write(b"456").await.unwrap();
    writer.write(b"789").await.unwrap();
    let written = writer.finish(&Default::default()).await.unwrap();
    assert_eq!((written.touched, written.written, written.error), (true, 6, None));
    assert_eq!(std::fs::read(&local).unwrap(), b"0123456789");
    // Розріджене джерело (DR-204): нулі потоку — дірками в цілі.
    let writer = host.files().open_writer(&path, WriteMode::Replace, false, true, None).await.unwrap();
    writer.write(b"x").await.unwrap();
    let zeros = vec![0u8; 1 << 20];
    for _ in 0..8 {
        writer.write(&zeros).await.unwrap();
    }
    writer.write(b"y").await.unwrap();
    assert_eq!(writer.finish(&Default::default()).await.unwrap().error, None);
    let meta = std::fs::metadata(&local).unwrap();
    assert_eq!(meta.len(), (8 << 20) + 2);
    assert!(std::os::unix::fs::MetadataExt::blocks(&meta) * 512 < 1 << 20, "ціль розріджена");
    let back = std::fs::read(&local).unwrap();
    assert_eq!((back[0], back[back.len() - 1]), (b'x', b'y'));
    assert!(back[1..back.len() - 1].iter().all(|byte| *byte == 0));
    // Посеред потоку ціль уже пишеться, а в тимчасовому каталозі хоста
    // нічого нема; кинутий потік — ціль відкрита, недописана.
    let writer = host.files().open_writer(&path, WriteMode::Replace, false, false, None).await.unwrap();
    assert_eq!(writer.offset(), 0);
    writer.write(&vec![7u8; 300_000]).await.unwrap();
    let start = std::time::Instant::now();
    while std::fs::metadata(&local).unwrap().len() != 300_000 && start.elapsed() < std::time::Duration::from_secs(5) {
        smol::Timer::after(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(std::fs::metadata(&local).unwrap().len(), 300_000, "ціль пишеться потоком");
    assert_eq!(files_under(spool), Vec::<std::path::PathBuf>::new(), "без копії в /tmp хоста");
    let written = writer.abort().await.unwrap();
    assert!(written.touched);
    assert_eq!(written.error, Some(VfsError::Cancelled));
    // Кинутий до першого шматка — ціль не зачеплено.
    std::fs::write(&local, b"old").unwrap();
    let writer = host.files().open_writer(&path, WriteMode::Replace, false, false, None).await.unwrap();
    let written = writer.abort().await.unwrap();
    assert!(!written.touched);
    assert_eq!(std::fs::read(&local).unwrap(), b"old");
    // Нема права — відмова до передачі, ціль не чіпали (FL-2.2, крок 1).
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o444)).unwrap();
    // root пише будь-що: перевірці права нема чого відмовляти.
    if std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&local).unwrap()) != 0 {
        let refused = host.files().open_writer(&path, WriteMode::Replace, false, false, None).await.err();
        assert_eq!(refused, Some(VfsError::PermissionDenied));
        assert_eq!(host.files().write_all(&path, b"new").await, Err(VfsError::PermissionDenied), "Save block, злиття й решта — так само");
        assert_eq!(std::fs::read(&local).unwrap(), b"old");
    }
    std::fs::remove_file(&local).unwrap();
}

/// Два каталоги з парами однакового розміру: `same` — той самий вміст,
/// `diff` — інший байт за першим шматком.
fn compare_dirs(root: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let (a, b) = (root.join("cmp-a"), root.join("cmp-b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let data = vec![9u8; 700_000];
    let mut other = data.clone();
    other[690_000] = 0;
    for (dir, diff) in [(&a, &data), (&b, &other)] {
        std::fs::write(dir.join("same"), &data).unwrap();
        std::fs::write(dir.join("diff"), diff).unwrap();
    }
    (a, b)
}

/// Compare directories, Thorough (OP-8.1): вміст порівнює Opsbox, Pult
/// отримує хід для вікна, `Finished` і імена різних пар.
async fn compare_in(host: &mc_session::Host, left: &mc_vfs::VfsPath, right: &mc_vfs::VfsPath) -> mc_fileops::Compared {
    use futures::StreamExt as _;
    let (progress, events) = futures::channel::mpsc::unbounded();
    let items = [("same".into(), 700_000), ("diff".into(), 700_000)];
    let compared = host.operations().compare(left, right, &items, mc_fileops::Cancel::new(), progress).await;
    let events: Vec<mc_fileops::Progress> = events.collect().await;
    assert!(matches!(events.first(), Some(mc_fileops::Progress::Total(2))), "{events:?}");
    assert!(matches!(events.last(), Some(mc_fileops::Progress::Finished { errors: 0, .. })), "{events:?}");
    compared
}

async fn compare_place(host: &mc_session::Host, dir: &std::path::Path) {
    let (a, b) = compare_dirs(dir);
    let compared = compare_in(host, &mc_vfs::VfsPath::Local(a.clone()), &mc_vfs::VfsPath::Local(b.clone())).await;
    assert_eq!(compared, mc_fileops::Compared::Done(vec!["diff".into()]));
    // Abort посеред великого файла: кнопка вікна доходить до Opsbox, той
    // кидає читання, вікно отримує кінець без підсумку.
    let size: u64 = 1 << 32;
    for dir in [&a, &b] {
        std::fs::File::create(dir.join("big")).unwrap().set_len(size).unwrap();
    }
    let (progress, mut events) = futures::channel::mpsc::unbounded();
    let cancel = mc_fileops::Cancel::new();
    let comparing = host.operations().compare(&mc_vfs::VfsPath::Local(a.clone()), &mc_vfs::VfsPath::Local(b.clone()), &[("big".into(), size)], cancel.clone(), progress);
    let watch = async {
        use futures::StreamExt as _;
        let mut pressed = None;
        while let Some(event) = events.next().await {
            if let mc_fileops::Progress::Bytes { file, .. } = event
                && pressed.is_none()
            {
                pressed = Some(file);
                cancel.cancel();
            }
            if matches!(event, mc_fileops::Progress::Finished { .. }) {
                break;
            }
        }
        pressed
    };
    let (compared, pressed) = futures::join!(comparing, watch);
    assert!(pressed.is_some_and(|file| file < size), "{pressed:?}");
    assert_eq!(compared, mc_fileops::Compared::Cancelled);
    std::fs::remove_dir_all(a).unwrap();
    std::fs::remove_dir_all(b).unwrap();
}

/// Те саме на SFTP (`ZMC_TEST_SFTP`): читає Opsbox своїм з'єднанням, а не
/// той, хто питає.
async fn sftp_compare(host: &mc_session::Host, target: &str) {
    let Some((mc_vfs::VfsPath::Sftp { server, .. }, _)) = mc_vfs::VfsPath::parse_sftp_with_password(target) else { panic!("ZMC_TEST_SFTP") };
    host.vfs().connect(&server, true, None, true).await.unwrap();
    let root = std::env::temp_dir().join(format!("zmc-sftp-cmp-{}", std::process::id()));
    let (a, b) = compare_dirs(&root);
    let sftp = |path: &std::path::Path| mc_vfs::VfsPath::Sftp { server: server.clone(), path: path.to_string_lossy().into_owned() };
    assert_eq!(compare_in(host, &sftp(&a), &sftp(&b)).await, mc_fileops::Compared::Done(vec!["diff".into()]));
    assert_eq!(compare_in(host, &sftp(&a), &mc_vfs::VfsPath::Local(b.clone())).await, mc_fileops::Compared::Done(vec!["diff".into()]));
    std::fs::remove_dir_all(root).unwrap();
}

/// Те саме на одному хості `ops://` (`ZMC_TEST_OPS`): порівнює Opsbox
/// хоста; і `ops://` проти диска табору.
async fn ops_compare(host: &mc_session::Host, target: &str) {
    let Some((mc_vfs::VfsPath::Sftp { server, .. }, _)) = mc_vfs::VfsPath::parse_sftp_with_password(target) else { panic!("ZMC_TEST_OPS") };
    host.vfs().connect(&server, true, None, true).await.unwrap();
    let root = std::env::temp_dir().join(format!("zmc-ops-cmp-{}", std::process::id()));
    let (a, b) = compare_dirs(&root);
    let ops = |path: &std::path::Path| mc_vfs::VfsPath::Ops { server: server.clone(), path: path.to_string_lossy().into_owned() };
    assert_eq!(compare_in(host, &ops(&a), &ops(&b)).await, mc_fileops::Compared::Done(vec!["diff".into()]));
    assert_eq!(compare_in(host, &ops(&a), &mc_vfs::VfsPath::Local(b.clone())).await, mc_fileops::Compared::Done(vec!["diff".into()]));
    std::fs::remove_dir_all(root).unwrap();
}

/// Запис на `ops://` (`ZMC_TEST_OPS` — `користувач@машина:порт` тестового
/// sshd, що на тій самій машині): Opsbox табору пише потік у Opsbox хоста
/// (`ops_client::upload`), той — у ціль, без копії в своєму `TMPDIR`
/// (`ZMC_TEST_OPS_TMP`); Resume — від довжини цілі на хості, право — до
/// передачі, кинутий потік — ціль відкрита.
async fn ops_write_place(host: &mc_session::Host, target: &str) {
    use mc_vfs::{VfsError, VfsPath, WriteMode};
    let Some((VfsPath::Sftp { server, .. }, _)) = VfsPath::parse_sftp_with_password(target) else { panic!("ZMC_TEST_OPS") };
    host.vfs().connect(&server, true, None, true).await.unwrap();
    let dir = std::env::temp_dir().join(format!("zmc-ops-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let local = dir.join("w.bin");
    let path = VfsPath::Ops { server, path: local.to_string_lossy().into_owned() };
    let spool = std::env::var("ZMC_TEST_OPS_TMP").ok().map(std::path::PathBuf::from);
    // Потоком: ціль росте, поки шматки йдуть, а в `TMPDIR` хоста — нічого.
    let writer = host.files().open_writer(&path, WriteMode::Replace, false, false, None).await.unwrap();
    let block = vec![5u8; 1 << 20];
    for _ in 0..3 {
        writer.write(&block).await.unwrap();
    }
    let start = std::time::Instant::now();
    while std::fs::metadata(&local).map_or(0, |m| m.len()) < 2 << 20 && start.elapsed() < std::time::Duration::from_secs(10) {
        smol::Timer::after(std::time::Duration::from_millis(20)).await;
    }
    assert!(std::fs::metadata(&local).unwrap().len() >= 2 << 20, "ціль на хості пишеться потоком");
    if let Some(spool) = &spool {
        assert_eq!(files_under(spool), Vec::<std::path::PathBuf>::new(), "без копії в /tmp хоста");
    }
    writer.write(&block).await.unwrap();
    let written = writer.finish(&Default::default()).await.unwrap();
    assert_eq!((written.touched, written.error), (true, None));
    assert_eq!(std::fs::metadata(&local).unwrap().len(), 4 << 20);
    // Resume: довжину цілі називає хост.
    std::fs::write(&local, b"0123").unwrap();
    let writer = host.files().open_writer(&path, WriteMode::Resume, false, false, None).await.unwrap();
    assert_eq!(writer.offset(), 4);
    writer.write(b"456789").await.unwrap();
    assert_eq!(writer.finish(&Default::default()).await.unwrap().error, None);
    assert_eq!(std::fs::read(&local).unwrap(), b"0123456789");
    // Кинутий після шматка — ціль відкрита, недописана; до шматка — не
    // зачеплена.
    let writer = host.files().open_writer(&path, WriteMode::Replace, false, false, None).await.unwrap();
    writer.write(b"abc").await.unwrap();
    let start = std::time::Instant::now();
    while std::fs::read(&local).unwrap() != b"abc" && start.elapsed() < std::time::Duration::from_secs(10) {
        smol::Timer::after(std::time::Duration::from_millis(20)).await;
    }
    let written = writer.abort().await.unwrap();
    assert!(written.touched, "{written:?}");
    assert_eq!(written.error, Some(VfsError::Cancelled));
    std::fs::write(&local, b"old").unwrap();
    let written = host.files().open_writer(&path, WriteMode::Replace, false, false, None).await.unwrap().abort().await.unwrap();
    assert!(!written.touched, "{written:?}");
    assert_eq!(std::fs::read(&local).unwrap(), b"old");
    // Нема права — відмова до передачі.
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o444)).unwrap();
    if std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&local).unwrap()) != 0 {
        assert_eq!(host.files().open_writer(&path, WriteMode::Replace, false, false, None).await.err(), Some(VfsError::PermissionDenied));
        assert_eq!(host.files().write_all(&path, b"new").await, Err(VfsError::PermissionDenied));
        assert_eq!(std::fs::read(&local).unwrap(), b"old");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Операція до кінця: `Finished` і помилки за дорогою (запити рушія —
/// помилка тесту).
async fn run_op(op: impl std::future::Future<Output = ()>, mut events: futures::channel::mpsc::UnboundedReceiver<mc_fileops::Progress>, mut requests: futures::channel::mpsc::UnboundedReceiver<mc_session::OpAsk>) -> usize {
    use futures::StreamExt as _;
    op.await;
    if let Ok(mc_session::OpAsk::Ask { ask, .. }) = requests.try_recv() {
        panic!("запит рушія: {ask:?}");
    }
    let mut errors = None;
    while let Some(event) = events.next().await {
        if let mc_fileops::Progress::Finished { errors: e, .. } = event {
            errors = Some(e);
        }
    }
    errors.expect("кінець операції")
}

/// Частина I бігджобу entities на хості `ops://` (`ZMC_TEST_OPS`):
/// - F5 з `ops://h/x.tar` у каталог того самого хоста йде на хості
///   (EN-3): у таборі нема ні копії архіву, ні члена (`camp_tmp`);
/// - розріджений образ з диска на `ops://` лишається розрідженим (EN-2.2);
/// - F8 і F6 розділу документа Markdown на `ops://` — без «Document has
///   changed» (EN-3.2: документ на хості виконує табір).
async fn ops_entities(host: &mc_session::Host, target: &str, camp_tmp: &std::path::Path) {
    use mc_vfs::VfsPath;
    let Some((VfsPath::Sftp { server, .. }, _)) = VfsPath::parse_sftp_with_password(target) else { panic!("ZMC_TEST_OPS") };
    host.vfs().connect(&server, true, None, true).await.unwrap();
    let dir = std::env::temp_dir().join(format!("zmc-ops-entities-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let ops = |path: &std::path::Path| VfsPath::Ops { server: server.clone(), path: path.to_string_lossy().into_owned() };
    let copy = async |sources: Vec<VfsPath>, target: VfsPath, mode: mc_fileops::Mode| {
        let (progress, events) = futures::channel::mpsc::unbounded();
        let (requests, asked) = futures::channel::mpsc::unbounded();
        let op = host.operations().copy(&sources, &target, mode, &mc_fileops::Masks::default(), mc_fileops::Options::default(), mc_fileops::Cancel::new(), progress, requests);
        run_op(op, events, asked).await
    };
    let tmp_files = || files_under(camp_tmp).into_iter().filter(|path| path.to_string_lossy().contains("/tmp-")).collect::<Vec<_>>();

    // F5 з архіву хоста в каталог хоста — на хості.
    let big = vec![3u8; 2 << 20];
    std::fs::write(dir.join("src/big"), &big).unwrap();
    let tar = dir.join("a.tar");
    assert!(std::process::Command::new("tar").arg("-cf").arg(&tar).arg("-C").arg(dir.join("src")).arg("big").status().unwrap().success());
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let member = VfsPath::Archive { file: Box::new(ops(&tar)), inner: "big".into() };
    assert_eq!(copy(vec![member], ops(&dir.join("out")), mc_fileops::Mode::Copy).await, 0);
    assert_eq!(std::fs::read(dir.join("out/big")).unwrap(), big);
    assert_eq!(tmp_files(), Vec::<std::path::PathBuf>::new(), "табір не копіював архіву й члена");

    // Дірки: з диска табору на хост.
    use std::os::unix::fs::MetadataExt as _;
    let sparse = dir.join("src/sparse.img");
    {
        use std::io::{Seek as _, Write as _};
        let mut file = std::fs::File::create(&sparse).unwrap();
        file.write_all(b"head").unwrap();
        file.seek(std::io::SeekFrom::Start(16 << 20)).unwrap();
        file.write_all(b"tail").unwrap();
    }
    if std::fs::metadata(&sparse).unwrap().blocks() * 512 < 1 << 20 {
        assert_eq!(copy(vec![VfsPath::Local(sparse.clone())], ops(&dir.join("out")), mc_fileops::Mode::Copy).await, 0);
        let copied = std::fs::metadata(dir.join("out/sparse.img")).unwrap();
        assert_eq!(copied.len(), std::fs::metadata(&sparse).unwrap().len());
        assert!(copied.blocks() * 512 < 1 << 20, "на хості розріджене: {} блоків", copied.blocks());
    }

    // F8 і F6 розділу документа на хості: знімок будує лістинг табору.
    let doc = dir.join("doc.md");
    std::fs::write(&doc, "# A\nперший\n# B\nдругий\n").unwrap();
    let root = VfsPath::Markdown { file: Box::new(ops(&doc)), inner: String::new() };
    let names = |listing: mc_session::Listing| listing.entries.iter().map(|e| e.name.to_string_lossy().into_owned()).collect::<Vec<_>>();
    let shown = names(host.panel().read_dir(&root, true).await.unwrap());
    assert_eq!(shown.len(), 2, "{shown:?}");
    let section = |name: &str| VfsPath::Markdown { file: Box::new(ops(&doc)), inner: name.to_string() };
    let (progress, events) = futures::channel::mpsc::unbounded();
    let (requests, asked) = futures::channel::mpsc::unbounded();
    let op = host.operations().delete(&[section(&shown[1])], mc_fileops::Cancel::new(), progress, requests);
    assert_eq!(run_op(op, events, asked).await, 0, "F8 розділу");
    assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# A\nперший\n");
    let shown = names(host.panel().read_dir(&root, true).await.unwrap());
    assert_eq!(copy(vec![section(&shown[0])], ops(&dir.join("out")), mc_fileops::Mode::Move).await, 0, "F6 розділу");
    assert_eq!(std::fs::read_to_string(&doc).unwrap(), "");
    assert!(std::fs::read_dir(dir.join("out")).unwrap().flatten().any(|e| std::fs::read_to_string(e.path()).is_ok_and(|t| t.contains("перший"))));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Частина II бігджобу entities (EN-7): тотожність файла за машиною —
/// F5 файла між `sftp://h` і `ops://h` того самого каталогу, також
/// `sftp://користувач@h`, — «are the same file», файл цілий; копія каталогу
/// `sftp://h/a` у `ops://h/a/sub` — «Cannot copy directory into itself».
async fn same_machine(host: &mc_session::Host, target: &str) {
    use futures::StreamExt as _;
    use mc_vfs::VfsPath;
    let Some((VfsPath::Sftp { server, .. }, _)) = VfsPath::parse_sftp_with_password(target) else { panic!("ZMC_TEST_OPS") };
    host.vfs().connect(&server, true, None, true).await.unwrap();
    host.vfs().connect(&server, false, None, true).await.unwrap();
    let dir = std::env::temp_dir().join(format!("zmc-same-machine-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("a/sub")).unwrap();
    std::fs::write(dir.join("a/f"), "дані").unwrap();
    let text = |path: &std::path::Path| path.to_string_lossy().into_owned();
    let sftp = |path: &std::path::Path| VfsPath::Sftp { server: server.clone(), path: text(path) };
    let ops = |path: &std::path::Path| VfsPath::Ops { server: server.clone(), path: text(path) };
    let failures = async |sources: Vec<VfsPath>, target: VfsPath| {
        let (progress, events) = futures::channel::mpsc::unbounded();
        let (requests, mut asked) = futures::channel::mpsc::unbounded::<mc_session::OpAsk>();
        let op = host.operations().copy(&sources, &target, mc_fileops::Mode::Copy, &mc_fileops::Masks::default(), mc_fileops::Options::default(), mc_fileops::Cancel::new(), progress, requests);
        // Питання рушія — Skip: «каталог у самого себе» питає, як помилку.
        let answer = async {
            match asked.next().await? {
                mc_session::OpAsk::Ask { ask: mc_fileops::Request::Error { text, reply }, .. } => {
                    let _ = reply.send(mc_fileops::OnError::Skip);
                    Some(text)
                }
                mc_session::OpAsk::Ask { ask, .. } => panic!("запит рушія: {ask:?}"),
                mc_session::OpAsk::Closed { request } => panic!("закрито {request}"),
            }
        };
        let ((), asked_text) = futures::join!(op, answer);
        let failed: Vec<String> = events.filter_map(|event| async move { match event { mc_fileops::Progress::Failed { error, .. } => Some(error), _ => None } }).collect().await;
        (failed, asked_text)
    };
    // Той самий файл через різні маршрути.
    let (failed, _) = failures(vec![sftp(&dir.join("a/f"))], ops(&dir.join("a"))).await;
    assert!(failed.iter().any(|text| text.contains("are the same file")), "{failed:?}");
    let with_user = VfsPath::Sftp { server: mc_vfs::Server { user: Some(std::env::var("USER").unwrap_or_default()), ..server.clone() }, path: text(&dir.join("a/f")) };
    let (failed, _) = failures(vec![with_user], ops(&dir.join("a"))).await;
    assert!(failed.iter().any(|text| text.contains("are the same file")), "{failed:?}");
    assert_eq!(std::fs::read_to_string(dir.join("a/f")).unwrap(), "дані", "файл цілий");
    // Каталог у самого себе через різні маршрути.
    let (_, asked) = failures(vec![sftp(&dir.join("a"))], ops(&dir.join("a/sub"))).await;
    assert!(asked.is_some_and(|text| text.starts_with("Cannot copy directory into itself")), "питання про каталог у себе");
    assert!(!dir.join("a/sub/a").exists(), "копія в себе не почалась");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Дві сесії над одним файлом (bigjob screen-cache): буфер один, правки
/// однієї доходять до другої, запис пише основну копію; Save As спільного
/// буфера відщеплює пункт; закритий пункт зменшує лічильник, і незбережене
/// пропадає лише з останнім пунктом.
async fn documents(host: &mc_session::Host, host2: &mc_session::Host, dir: &mc_vfs::VfsPath) {
    use futures::StreamExt as _;
    use mc_session::document::{Event, SaveOptions, Saved};
    let path = dir.join("doc.txt");
    host.files().write_all(&path, "один\nдва\n".as_bytes()).await.unwrap();
    let replica = |opened: &Doc| {
        let mut buffer = text::Buffer::new_normalized(
            clock::ReplicaId::new(opened.replica),
            text::BufferId::new(opened.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(opened.text.as_str()),
        );
        buffer.apply_ops(opened.ops.iter().cloned());
        buffer
    };
    let (a, _events_a) = open_doc(host, &path).await;
    let (b, mut events_b) = open_doc(host2, &path).await;
    assert_ne!(a.replica, b.replica);
    // Той самий файл у тій самій сесії — той самий пункт.
    assert_eq!(host.documents().add(&path.clone().into(), mc_session::document::EntryHow::View).reply.await.unwrap(), (a.entry, true));
    let (mut buffer_a, mut buffer_b) = (replica(&a), replica(&b));
    let op = buffer_a.edit([(0..0, "нуль\n")]);
    a.document.edit(&[op], &[0]).await;
    match events_b.next().await.unwrap() {
        Event::Ops(ops) => buffer_b.apply_ops(ops),
        _ => panic!("чекали правку"),
    }
    assert_eq!(buffer_b.text(), "нуль\nодин\nдва\n");
    let options = SaveOptions { check_modified: true };
    assert!(matches!(a.document.save(&options).await.unwrap(), Saved::Saved(_)));
    assert_eq!(host.files().read_all(&path).await.unwrap(), "нуль\nодин\nдва\n".as_bytes());
    assert!(matches!(events_b.next().await.unwrap(), Event::State(..)), "друга репліка знає про запис");
    // Save As у першій сесії: друга лишається на старому файлі, правки між
    // ними більше не ходять.
    let other = dir.join("doc2.txt");
    let op = buffer_a.edit([(0..0, "as\n")]);
    a.document.edit(&[op], &[0]).await;
    match events_b.next().await.unwrap() {
        Event::Ops(ops) => buffer_b.apply_ops(ops),
        _ => panic!("чекали правку"),
    }
    assert!(matches!(a.document.save_as(&other, 0, &options).await.unwrap(), Saved::Saved(_)));
    assert_eq!(host.files().read_all(&other).await.unwrap(), "as\nнуль\nодин\nдва\n".as_bytes());
    let op = buffer_a.edit([(0..0, "лише a\n")]);
    a.document.edit(&[op], &[0]).await;
    let (c, _events_c) = open_doc(host, &path).await;
    assert_ne!(c.entry, a.entry, "пункт a тепер про інший файл");
    assert_eq!(replica(&c).text(), "as\nнуль\nодин\nдва\n", "старий файл — без правок після Save As");
    host.documents().entry(c.entry).close(false, None).await.unwrap();
    // Save As поверх файла, відкритого іншим документом зі змінами, — відмова.
    assert!(b.document.save_as(&other, 0, &options).await.is_err());
    assert!(matches!(b.document.save(&options).await.unwrap(), Saved::Saved(_)));
    assert_eq!(host.files().read_all(&path).await.unwrap(), "as\nнуль\nодин\nдва\n".as_bytes(), "друга репліка пише старий файл");
    host.documents().entry(a.entry).close(true, None).await.unwrap();
    host.files().remove(&other).await.unwrap();
    // Змінений буфер у двох сесіях: закрито пункт однієї — буфер живе з
    // правками для другої, і вихід першої про нього не питав би.
    let (d, _events_d) = open_doc(host, &path).await;
    let op = buffer_b.edit([(0..0, "чернетка\n")]);
    b.document.edit(&[op], &[0]).await;
    assert!(host2.documents().closing().await.unwrap().is_empty(), "буфер стоїть ще в іншій сесії");
    assert!(host.documents().closing().await.unwrap().is_empty());
    let listed = host2.documents().list().await.unwrap();
    assert!(listed.iter().any(|entry| entry.entry == b.entry && entry.dirty && entry.others == 1));
    host2.documents().entry(b.entry).close(false, None).await.unwrap();
    assert_eq!(host.documents().closing().await.unwrap().iter().map(|entry| entry.entry).collect::<Vec<_>>(), vec![d.entry], "тепер пункт d — останній");
    // Вікно відпускає репліку пункту d, як закритий редактор: поки воно її
    // тримає, друге відкриття пункту — відмова (R-27).
    drop((d.document, _events_d));
    let (again, _events) = open_doc(host, &path).await;
    assert_eq!(again.entry, d.entry);
    assert_eq!(replica(&again).text(), "чернетка\nas\nнуль\nодин\nдва\n", "правки живуть, поки буфер у списку");
    // Останній пункт закрито — незбережене пропало, файл той самий.
    host.documents().entry(d.entry).close(false, None).await.unwrap();
    let (fresh, _events) = open_doc(host, &path).await;
    assert_eq!(replica(&fresh).text(), "as\nнуль\nодин\nдва\n", "лічильник дійшов до нуля — правки викинуто");
    host.documents().entry(fresh.entry).close(false, None).await.unwrap();
    host.files().remove(&path).await.unwrap();
}

/// Документ і його місце (bigjob place-io OP-3): перечитування файла, що
/// став не UTF-8, не вносить знаків заміни; Save As файла без права запису
/// дає репліці подію «місце дає запис»; переноси Save As не лишаються в
/// документі, з якого записано, ні в гілці Joined, ні при помилці.
async fn document_place(host: &mc_session::Host, host2: &mc_session::Host, dir: &mc_vfs::VfsPath) {
    use mc_session::document::{Event, SaveOptions, Saved};
    let options = SaveOptions { check_modified: true };
    let deadline = || std::time::Instant::now() + std::time::Duration::from_secs(10);
    let text_of = |opened: &Doc| {
        let mut buffer = text::Buffer::new_normalized(
            clock::ReplicaId::new(opened.replica),
            text::BufferId::new(opened.buffer_id).unwrap(),
            text::LineEnding::Unix,
            text::Rope::from(opened.text.as_str()),
        );
        buffer.apply_ops(opened.ops.iter().cloned());
        buffer.text()
    };

    // Файл переписали в cp1251: буфер лишається, Pult знає причину,
    // запис питає «modified in the meantime».
    let path = dir.join("reload.txt");
    host.files().write_all(&path, "один\n".as_bytes()).await.unwrap();
    let (a, mut events_a) = open_doc(host, &path).await;
    host.files().write_all(&path, &[0xEF, 0xF0, 0xE8, b'\n']).await.unwrap();
    let mut reason = None;
    while let Some(event) = next(&mut events_a, deadline()).await {
        if let Event::State(state) = event
            && state.unreadable.is_some()
        {
            reason = state.unreadable;
            break;
        }
    }
    assert!(reason.is_some(), "перечитування, що не декодується, — подія");
    let (b, _events_b) = open_doc(host2, &path).await;
    assert_eq!(text_of(&b), "один\n", "буфер без U+FFFD");
    // Друга репліка дізнається причину з відкриття (codeReview261011 R-07).
    assert_eq!(b.unreadable, reason, "причина — і в стані відкриття");
    assert!(matches!(a.document.save(&options).await.unwrap(), Saved::Modified));
    // Перезапис скидає причину: на диску тепер текст буфера (R-06).
    let force = SaveOptions { check_modified: false };
    assert!(matches!(a.document.save(&force).await.unwrap(), Saved::Saved(_)));
    host2.documents().entry(b.entry).close(false, None).await.unwrap();
    let (c, _events_c) = open_doc(host2, &path).await;
    assert_eq!(c.unreadable, None, "після запису причини нема");
    host.documents().entry(a.entry).close(false, None).await.unwrap();
    host2.documents().entry(c.entry).close(false, None).await.unwrap();
    host.files().remove(&path).await.unwrap();

    // Save As файла без права запису: нове місце дає запис.
    let ro = dir.join("ro.txt");
    host.files().write_all(&ro, b"ro\n").await.unwrap();
    let ro_local = ro.as_local().unwrap().to_path_buf();
    std::fs::set_permissions(&ro_local, std::os::unix::fs::PermissionsExt::from_mode(0o444)).unwrap();
    let (a, mut events_a) = open_doc(host, &ro).await;
    // root пише й у файл 0444 — тоді ознака не міняється і події нема.
    if !a.writable {
        let copy = dir.join("ro-copy.txt");
        assert!(matches!(a.document.save_as(&copy, 0, &options).await.unwrap(), Saved::Saved(_)));
        let mut writable = None;
        while let Some(event) = next(&mut events_a, deadline()).await {
            // Станом: спершу «збережено», потім нове місце (EN-9.1).
            if let Event::State(state) = event
                && state.writable
            {
                writable = Some(true);
                break;
            }
        }
        assert_eq!(writable, Some(true), "після Save As місце дає запис");
        host.documents().entry(a.entry).close(false, None).await.unwrap();
        host.files().remove(&copy).await.unwrap();
    } else {
        host.documents().entry(a.entry).close(false, None).await.unwrap();
    }
    host.files().remove(&ro).await.unwrap();

    // Файл 0444, `chmod u+w`, Save As з тим самим ім'ям: місце рахується
    // заново й для того самого шляху (codeReview261011 R-05).
    let same = dir.join("ro-same.txt");
    host.files().write_all(&same, b"ro\n").await.unwrap();
    let same_local = same.as_local().unwrap().to_path_buf();
    std::fs::set_permissions(&same_local, std::os::unix::fs::PermissionsExt::from_mode(0o444)).unwrap();
    let (a, mut events_a) = open_doc(host, &same).await;
    if !a.writable {
        std::fs::set_permissions(&same_local, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        assert!(matches!(a.document.save_as(&same, 0, &options).await.unwrap(), Saved::Saved(_)));
        let mut writable = None;
        while let Some(event) = next(&mut events_a, deadline()).await {
            // Станом: спершу «збережено», потім нове місце (EN-9.1).
            if let Event::State(state) = event
                && state.writable
            {
                writable = Some(true);
                break;
            }
        }
        assert_eq!(writable, Some(true), "Save As з тим самим ім'ям знімає [read-only]");
    }
    host.documents().entry(a.entry).close(false, None).await.unwrap();
    host.files().remove(&same).await.unwrap();

    // Переноси, змінені однією реплікою, — подією другій: та пише й
    // показує тим самим форматом (archReview261011 §9.6).
    let fmt = dir.join("format.txt");
    host.files().write_all(&fmt, b"a\nb\n").await.unwrap();
    let (a, _events_a) = open_doc(host, &fmt).await;
    let (b, mut events_b) = open_doc(host2, &fmt).await;
    a.document.set_line_breaks(2).await;
    let mut format = None;
    while let Some(event) = next(&mut events_b, deadline()).await {
        if let Event::State(state) = event {
            format = Some((state.line_breaks, state.charset));
            break;
        }
    }
    assert_eq!(format, Some((mc_session::document::LineBreaks::Windows, None)), "друга репліка знає переноси");
    host.documents().entry(a.entry).close(false, None).await.unwrap();
    host2.documents().entry(b.entry).close(false, None).await.unwrap();
    host.files().remove(&fmt).await.unwrap();

    // CR LF у двох сесіях: Save As у LF з першої — помилка, відщеплення,
    // Joined — F2 з другої пише вихідний файл CR LF.
    let crlf = dir.join("crlf.txt");
    host.files().write_all(&crlf, b"a\r\nb\r\n").await.unwrap();
    let (a, mut events_a) = open_doc(host, &crlf).await;
    let (b, _events_b) = open_doc(host2, &crlf).await;
    assert!(a.document.save_as(&dir.join("no-such-dir/x.txt"), 1, &options).await.is_err());
    assert!(matches!(b.document.save(&options).await.unwrap(), Saved::Saved(_)));
    assert_eq!(host.files().read_all(&crlf).await.unwrap(), b"a\r\nb\r\n", "помилка не лишила LF");
    let split = dir.join("split.txt");
    while events_a.try_recv().is_ok() {}
    assert!(matches!(a.document.save_as(&split, 1, &options).await.unwrap(), Saved::Saved(_)));
    // SO-6.2: перша подія стану відщепленого документа — уже з новим
    // місцем, відбитком і без спільності, а не проміжний стан.
    let mut first = None;
    while let Some(event) = next(&mut events_a, deadline()).await {
        if let Event::State(state) = event {
            first = Some(state);
            break;
        }
    }
    let first = first.expect("стан після Save As");
    assert_eq!(first.path, split.clone().into());
    assert!(first.mtime != 0, "відбиток уже стоїть");
    assert!(!first.shared, "відщеплений — лише в одному пункті");
    assert_eq!(host.files().read_all(&split).await.unwrap(), b"a\nb\n");
    assert!(matches!(a.document.save(&options).await.unwrap(), Saved::Saved(_)));
    assert_eq!(host.files().read_all(&split).await.unwrap(), b"a\nb\n", "відщеплений документ пише LF");
    assert!(matches!(b.document.save(&options).await.unwrap(), Saved::Saved(_)));
    assert_eq!(host.files().read_all(&crlf).await.unwrap(), b"a\r\nb\r\n", "відщеплення не лишило LF");
    // Joined: Save As у файл, відкритий іншим пунктом без правок, — пункт
    // переходить на той документ; буфер CR LF лишається пункту `d`.
    let (d, _events_d) = open_doc(host, &crlf).await;
    let joined = dir.join("joined.txt");
    host.files().write_all(&joined, b"x\n").await.unwrap();
    let (j, _events_j) = open_doc(host, &joined).await;
    assert!(matches!(b.document.save_as(&joined, 1, &options).await.unwrap(), Saved::Joined(_)));
    assert_eq!(host.files().read_all(&joined).await.unwrap(), b"a\nb\n");
    let listed = host2.documents().list().await.unwrap();
    assert_eq!(listed.iter().find(|entry| entry.entry == b.entry).map(|entry| entry.place.clone()), Some(joined.clone().into()), "пункт b — на файлі Joined");
    assert!(matches!(d.document.save(&options).await.unwrap(), Saved::Saved(_)));
    assert_eq!(host.files().read_all(&crlf).await.unwrap(), b"a\r\nb\r\n", "Joined не лишив LF");
    for entry in [a.entry, d.entry, j.entry] {
        host.documents().entry(entry).close(false, None).await.unwrap();
    }
    host2.documents().entry(b.entry).close(false, None).await.unwrap();
    for file in [crlf, joined, split] {
        host.files().remove(&file).await.unwrap();
    }
}

/// Документ на сервері SFTP: Opsbox читає й пише файл сам.
async fn sftp_document(host: &mc_session::Host, target: &str) {
    use mc_session::document::{SaveOptions, Saved};
    let (base, _) = mc_vfs::VfsPath::parse_sftp_with_password(target).unwrap();
    let mc_vfs::VfsPath::Sftp { server, .. } = base else { panic!() };
    let path = mc_vfs::VfsPath::Sftp { server, path: format!("/tmp/zmc-doc-{}.txt", std::process::id()) };
    host.files().write_all(&path, b"remote\n").await.unwrap();
    let (opened, _events) = open_doc(host, &path).await;
    assert_eq!(opened.text, "remote\n");
    let mut buffer = text::Buffer::new_normalized(
        clock::ReplicaId::new(opened.replica),
        text::BufferId::new(opened.buffer_id).unwrap(),
        text::LineEnding::Unix,
        text::Rope::from(opened.text.as_str()),
    );
    let op = buffer.edit([(0..0, "edited ")]);
    opened.document.edit(&[op], &[0]).await;
    let options = SaveOptions { check_modified: true };
    assert!(matches!(opened.document.save(&options).await.unwrap(), Saved::Saved(_)));
    assert_eq!(host.files().read_all(&path).await.unwrap(), b"edited remote\n");
    host.documents().entry(opened.entry).close(true, None).await.unwrap();
    host.files().remove(&path).await.unwrap();
}

/// Runner (SPEC §37, SL-11): Run у терміналі, питання програми,
/// доповнення від bash, розбір програм рядка, повнота рядка.
async fn runs(host: &mc_session::Host, dir: &std::path::Path) {
    use mc_session::run::{Origin, RunEvent, RunSpec};
    let (runner, _events) = host.runner(0);
    let spec = |cmd: &str| RunSpec {
        cmd: cmd.to_string(),
        dir: dir.to_path_buf(),
        origin: Origin::EnterOnFile,
        keep_output: true,
        cols: 80,
        rows: 24,
        palette: None,
        prompt: String::new(),
        log_exceptions: vec!["sleep".into()],
        chat: String::new(),
    };
    let deadline = || std::time::Instant::now() + std::time::Duration::from_secs(20);
    let finished = |mut events: futures::channel::mpsc::UnboundedReceiver<RunEvent>| async move {
        let until = deadline();
        let mut waiting = None;
        while let Some(event) = next(&mut events, until).await {
            match event {
                RunEvent::Finished(finished) => return (finished, waiting),
                RunEvent::Waiting { question, .. } => waiting = Some(question),
                _ => {}
            }
        }
        panic!("Run не скінчився");
    };
    // Код виходу, рядки виводу — stdout і stderr разом на pty.
    let (run, _, _, events) = runner.run(&spec("echo hi; echo err >&2; pwd; exit 3")).await.unwrap();
    let (done, _) = finished(events).await;
    assert_eq!((done.exit, done.lines), (3, 3));
    let (lines, total) = run.lines(0, 10).await.unwrap();
    let text: Vec<String> = lines.iter().map(|l| String::from_utf8_lossy(l).into_owned()).collect();
    assert_eq!(total, 3, "{text:?}");
    assert!(text.contains(&"hi".to_string()) && text.contains(&"err".to_string()), "{text:?}");
    assert!(text.contains(&dir.to_string_lossy().into_owned()), "каталог Run: {text:?}");
    // Виняток Main log — програма рядка, а не будь-яке слово
    // (codeReview261009 #9).
    let (_, _, keep, events) = runner.run(&spec("echo sleep")).await.unwrap();
    finished(events).await;
    assert!(keep, "слово-аргумент не робить виняток");
    let (_, _, keep, events) = runner.run(&spec("sleep 0; echo x")).await.unwrap();
    finished(events).await;
    assert!(!keep, "програма з переліку — виняток");
    // Питання програми: `read -p` на терміналі, відповідь — рядком.
    let (run, _, _, mut events) = runner.run(&spec("read -p 'Name? ' x; echo \"got $x\"")).await.unwrap();
    let until = deadline();
    loop {
        match next(&mut events, until).await.expect("питання") {
            RunEvent::Waiting { question, has_question, .. } => {
                assert_eq!((question.as_str(), has_question), ("Name? ", true));
                break;
            }
            RunEvent::Finished(_) => panic!("скінчився без питання"),
            _ => {}
        }
    }
    run.input(b"bob\r").await;
    let (done, _) = finished(events).await;
    assert_eq!(done.exit, 0);
    let (lines, _) = run.lines(0, 10).await.unwrap();
    assert!(lines.iter().any(|l| mc_text_strip(l) == b"got bob"), "{:?}", lines.iter().map(|l| String::from_utf8_lossy(l)).collect::<Vec<_>>());
    // Секрет (`read -s`): відлуння вимкнене — ознака Terminal (SL-11.4).
    let (run, _, _, mut events) = runner.run(&spec("read -s -p 'Password: ' x; echo \"len ${#x}\"")).await.unwrap();
    let until = deadline();
    loop {
        match next(&mut events, until).await.expect("питання-секрет") {
            RunEvent::Waiting { question, secret, .. } => {
                assert_eq!((question.as_str(), secret), ("Password: ", true));
                break;
            }
            RunEvent::Finished(_) => panic!("скінчився без питання"),
            _ => {}
        }
    }
    run.input(b"abc\r").await;
    let (done, _) = finished(events).await;
    assert_eq!(done.exit, 0);
    // Кінцевий вигляд екрана — `\r` переписує рядок.
    let (run, _, _, events) = runner.run(&spec("printf 'aaa\\rb\\n'; tty >/dev/null && echo tty")).await.unwrap();
    let (done, _) = finished(events).await;
    assert_eq!(done.exit, 0);
    let (lines, _) = run.lines(0, 10).await.unwrap();
    let text: Vec<String> = lines.iter().map(|l| String::from_utf8_lossy(&mc_text_strip(l)).into_owned()).collect();
    assert_eq!(text, vec!["baa", "tty"]);
    // Вкладений bash живе, поки не вийдуть.
    let (run, _, _, mut events) = runner.run(&spec("bash")).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while let Some(event) = next(&mut events, until).await {
        if let RunEvent::Finished(done) = event {
            let (lines, _) = run.lines(0, 50).await.unwrap();
            panic!("вкладений bash вийшов одразу: {done:?} {:?}", lines.iter().map(|l| String::from_utf8_lossy(l).into_owned()).collect::<Vec<_>>());
        }
    }
    run.input(b"exit\r").await;
    finished(events).await;
    // Розбір програм рядка робочим шляхом (Runner.programs прибрано,
    // OP-8.10): `cat` усередині `sh -c` — виняток Main log, тож вивід не
    // зберігається.
    let excepted = RunSpec { log_exceptions: vec!["cat".into()], ..spec("ls | sh -c 'cat'") };
    let (_, _, keep, events) = runner.run(&excepted).await.unwrap();
    assert!(!keep, "розбір знайшов cat за sh -c");
    finished(events).await;
    // Повнота рядка (SL-5.6): неповні — незакриті лапки, `\` у кінці,
    // here-document; синтаксична помилка — повний рядок.
    for (line, complete) in [("echo 'a", false), ("echo a \\", false), ("cat <<EOF", false), ("if true; then", false), ("echo a\\\\", true), ("echo 'a\\'", true), ("ls !(x)", true), ("fi", true), ("echo ok", true)] {
        assert_eq!(runner.parse(line).await.unwrap(), complete, "{line:?}");
    }
    let completion = runner.complete("ech", 3, dir).await.expect("доповнення");
    assert!(completion.candidates.iter().any(|c| c == "echo"), "{completion:?}");
    // Середовище хоста — зі знімка Parent (Runner.variable прибрано).
    let env = runner.environment().await.expect("Parent готовий");
    assert_eq!(env.iter().find(|(name, _)| name == "HOME").map(|(_, value)| value.clone()), std::env::var("HOME").ok());
    assert_eq!(runner.list().await.unwrap().len(), 8);
}

fn mc_text_strip(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < line.len() {
        if line[i] == 0x1b {
            while i < line.len() && !line[i].is_ascii_alphabetic() {
                i += 1;
            }
            i += 1;
            continue;
        }
        out.push(line[i]);
        i += 1;
    }
    out
}

async fn next<T>(events: &mut futures::channel::mpsc::UnboundedReceiver<T>, deadline: std::time::Instant) -> Option<T> {
    use futures::StreamExt as _;
    let wait = deadline.saturating_duration_since(std::time::Instant::now());
    let event = events.next();
    let timer = smol::Timer::after(wait);
    futures::pin_mut!(event, timer);
    match futures::future::select(event, timer).await {
        futures::future::Either::Left((event, _)) => event,
        futures::future::Either::Right(_) => None,
    }
}

/// Відкритий документ для тестів: пункт, поля відкриття разом зі знімком
/// стану.
struct Doc {
    entry: u64,
    document: mc_session::document::Document,
    replica: u16,
    buffer_id: u64,
    text: String,
    ops: Vec<text::Operation>,
    writable: bool,
    unreadable: Option<String>,
}

async fn open_doc(host: &mc_session::Host, path: &mc_vfs::VfsPath) -> (Doc, futures::channel::mpsc::UnboundedReceiver<mc_session::document::Event>) {
    let mc_session::Found { object, reply } = host.documents().add(&path.clone().into(), mc_session::document::EntryHow::Edit);
    let (entry, _) = reply.await.unwrap();
    let (opened, document, _sender, events) = object.open("", 0).await.unwrap();
    let doc = Doc {
        entry,
        document,
        replica: opened.replica,
        buffer_id: opened.buffer_id,
        text: opened.text,
        ops: opened.ops,
        writable: opened.state.writable,
        unreadable: opened.state.unreadable,
    };
    (doc, events)
}
