//! Тести рушія (SPEC §39.8): старі тести локальних рушіїв
//! копіювання й видалення — тепер на одному рушії через локальний провайдер.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;

use crate::{Cancel, Masks, Mode, Options, Overwrite, Progress, Recursive, Request};

/// Рушій з локальними шляхами — як кликали старий локальний.
#[allow(clippy::too_many_arguments)]
async fn copy(
    sources: Vec<PathBuf>,
    target: PathBuf,
    mode: Mode,
    masks: Masks,
    options: Options,
    cancel: Cancel,
    progress: futures::channel::mpsc::UnboundedSender<Progress>,
    requests: futures::channel::mpsc::UnboundedSender<Request>,
) {
    let sources = sources.into_iter().map(mc_vfs::VfsPath::Local).collect();
    crate::copy(sources, mc_vfs::VfsPath::Local(target), mode, masks, options, cancel, progress, requests).await
}

async fn delete(targets: Vec<PathBuf>, cancel: Cancel, progress: futures::channel::mpsc::UnboundedSender<Progress>, requests: futures::channel::mpsc::UnboundedSender<Request>) {
    crate::delete(targets.into_iter().map(mc_vfs::VfsPath::Local).collect(), cancel, progress, requests).await
}

mod old_copy {
    use super::*;
    use crate::FileInfo;
    use std::fs::File;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::path::Path;

    use futures::{StreamExt, channel::mpsc::unbounded, executor::block_on};

    /// Копіює, відповідаючи на всі конфлікти заданим рішенням.
    fn run_copy(sources: Vec<PathBuf>, target: PathBuf, mode: Mode, options: Options) -> usize {
        let (ptx, prx) = unbounded();
        let (rtx, mut rrx) = unbounded::<Request>();
        let task = copy(
            sources,
            target,
            mode,
            Masks::default(),
            options,
            Cancel::new(),
            ptx,
            rtx,
        );
        let answering = async move {
            while let Some(request) = rrx.next().await {
                match request {
                    Request::Conflict { reply, .. } => {
                        let _ = reply.send(Overwrite::Yes.into());
                    }
                    Request::Error { reply, .. } => {
                        let _ = reply.send(crate::OnError::Skip);
                    }
                    // Недописаний файл — Keep, ціль лише для читання — No.
                    Request::Query { reply, .. } => {
                        let _ = reply.send(1);
                    }
                    Request::Recursive { reply, .. } => {
                        let _ = reply.send(Recursive::Yes);
                    }
                }
            }
        };
        block_on(async { futures::join!(task, answering) });
        block_on(prx.collect::<Vec<_>>())
            .iter()
            .filter(|p| matches!(p, Progress::Failed { .. }))
            .count()
    }

    fn run(sources: Vec<PathBuf>, target: PathBuf, mode: Mode, answer: Overwrite) -> usize {
        let (ptx, prx) = unbounded();
        let (rtx, mut rrx) = unbounded::<Request>();
        let cancel = Cancel::new();
        let task = copy(
            sources,
            target,
            mode,
            Masks::default(),
            Options::default(),
            cancel,
            ptx,
            rtx,
        );
        let answering = async move {
            while let Some(request) = rrx.next().await {
                match request {
                    Request::Conflict { reply, .. } => {
                        let _ = reply.send(answer.into());
                    }
                    Request::Error { reply, .. } => {
                        let _ = reply.send(crate::OnError::Skip);
                    }
                    // Недописаний файл — Keep, ціль лише для читання — No.
                    Request::Query { reply, .. } => {
                        let _ = reply.send(1);
                    }
                    Request::Recursive { reply, .. } => {
                        let _ = reply.send(Recursive::Yes);
                    }
                }
            }
        };
        block_on(async { futures::join!(task, answering) });
        block_on(prx.collect::<Vec<_>>())
            .iter()
            .filter(|p| matches!(p, Progress::Failed { .. }))
            .count()
    }

    #[test]
    fn маска_перейменовує_верхній_рівень() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("нотатки.txt"), "x").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        let (ptx, _prx) = unbounded();
        let (rtx, _rrx) = unbounded();
        block_on(copy(
            vec![dir.path().join("нотатки.txt")],
            dst.clone(),
            Mode::Copy,
            Masks {
                source: "*.txt".into(),
                target: "\\1.bak".into(),
            },
            Options::default(),
            Cancel::new(),
            ptx,
            rtx,
        ));
        assert!(dst.join("нотатки.bak").exists(), "маска мала перейменувати");
    }

    #[test]
    fn копіює_дерево_зі_структурою_і_правами() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir_all(src.join("під")).unwrap();
        std::fs::write(src.join("під/файл"), "вміст").unwrap();
        std::fs::set_permissions(
            src.join("під/файл"),
            std::fs::Permissions::from_mode(0o640),
        )
        .unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        let errors = run(vec![src.clone()], dst.clone(), Mode::Copy, Overwrite::Yes);
        assert_eq!(errors, 0);
        let copied = dst.join("з/під/файл");
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "вміст");
        assert_eq!(
            std::fs::metadata(&copied).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(src.exists(), "копіювання не чіпає джерело");
    }

    /// Копіювання одного файлу з наперед заданою відповіддю на конфлікт.
    fn run_answer(source: &Path, target_dir: &Path, answer: Overwrite) {
        let (ptx, prx) = unbounded();
        let (rtx, mut rrx) = unbounded::<Request>();
        let task = copy(
            vec![source.to_path_buf()],
            target_dir.to_path_buf(),
            Mode::Copy,
            Masks::default(),
            Options::default(),
            Cancel::new(),
            ptx,
            rtx,
        );
        let answering = async move {
            while let Some(request) = rrx.next().await {
                match request {
                    Request::Conflict { reply, .. } => {
                        let _ = reply.send(answer.into());
                    }
                    Request::Error { reply, .. } => {
                        let _ = reply.send(crate::OnError::Skip);
                    }
                    // Недописаний файл — Keep, ціль лише для читання — No.
                    Request::Query { reply, .. } => {
                        let _ = reply.send(1);
                    }
                    Request::Recursive { reply, .. } => {
                        let _ = reply.send(Recursive::Yes);
                    }
                }
            }
        };
        block_on(async { futures::join!(task, answering) });
        let _ = block_on(prx.collect::<Vec<_>>());
    }

    #[test]
    fn нечитане_джерело_не_чіпає_наявної_цілі() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("ф"), "нове").unwrap();
        std::fs::set_permissions(src.join("ф"), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(src.join("ф")).is_ok() {
            // root читає все — перевіряти нема чого.
            return;
        }
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(dst.join("ф"), "старе").unwrap();

        run_answer(&src.join("ф"), &dst, Overwrite::Yes);
        assert_eq!(std::fs::read_to_string(dst.join("ф")).unwrap(), "старе");
    }

    #[test]
    fn розріджений_файл_лишається_розрідженим() {
        use std::os::unix::fs::{FileExt as _, MetadataExt as _};
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("образ");
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        let file = File::create(&src).unwrap();
        file.set_len(16 << 20).unwrap();
        file.write_at(b"head", 0).unwrap();
        file.write_at(b"middle", 8 << 20).unwrap();
        drop(file);
        let meta = std::fs::metadata(&src).unwrap();
        if meta.blocks().saturating_mul(512) >= meta.len() {
            // ФС без дірок (tmpfs старих ядер тощо) — перевіряти нема що.
            return;
        }

        assert_eq!(run_copy(vec![src.clone()], dst.clone(), Mode::Copy, Options::default()), 0);
        let copy = dst.join("образ");
        assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&src).unwrap());
        let meta = std::fs::metadata(&copy).unwrap();
        assert_eq!(meta.len(), 16 << 20);
        assert!(meta.blocks() * 512 < 1 << 20, "копія заповнила дірки: {} блоків", meta.blocks());
    }

    #[test]
    fn append_дописує_джерело_в_кінець() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("нове");
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(&src, b"BBB").unwrap();
        std::fs::write(dst.join("нове"), b"AAA").unwrap();

        run_answer(&src, &dst, Overwrite::Append);
        assert_eq!(std::fs::read(dst.join("нове")).unwrap(), b"AAABBB");
    }

    #[test]
    fn reget_дописує_лише_хвіст() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("нове");
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(&src, b"AAABBB").unwrap();
        // Обірване копіювання лишило перші три байти.
        std::fs::write(dst.join("нове"), b"AAA").unwrap();

        run_answer(&src, &dst, Overwrite::Reget);
        assert_eq!(std::fs::read(dst.join("нове")).unwrap(), b"AAABBB");
    }

    #[test]
    fn правило_older_питає_лише_раз_і_дивиться_на_дату() {
        let older = FileInfo {
            path: PathBuf::from("старий"),
            size: 10,
            mtime: 100,
            is_dir: false,
        };
        let newer = FileInfo {
            path: PathBuf::from("новий"),
            size: 10,
            mtime: 200,
            is_dir: false,
        };
        // Наявний старіший за джерело — перезаписуємо.
        assert_eq!(Overwrite::Older.decide(&newer, &older), Overwrite::Yes);
        // Наявний свіжіший — лишаємо.
        assert_eq!(Overwrite::Older.decide(&older, &newer), Overwrite::No);
        assert!(Overwrite::Older.is_policy());
        assert!(!Overwrite::Append.is_policy());
    }

    #[test]
    fn правила_smaller_і_size_differs_дивляться_на_розмір() {
        let small = FileInfo {
            path: PathBuf::from("малий"),
            size: 5,
            mtime: 0,
            is_dir: false,
        };
        let big = FileInfo {
            path: PathBuf::from("великий"),
            size: 50,
            mtime: 0,
            is_dir: false,
        };
        assert_eq!(Overwrite::Smaller.decide(&big, &small), Overwrite::Yes);
        assert_eq!(Overwrite::Smaller.decide(&small, &big), Overwrite::No);
        assert_eq!(Overwrite::SizeDiffers.decide(&big, &small), Overwrite::Yes);
        assert_eq!(Overwrite::SizeDiffers.decide(&big, &big), Overwrite::No);
    }

    #[test]
    fn відмова_від_перезапису_лишає_призначення_недоторканим() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("ф"), "нове").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir_all(dst.join("з")).unwrap();
        std::fs::write(dst.join("з/ф"), "старе").unwrap();

        run(vec![src], dst.clone(), Mode::Copy, Overwrite::No);
        assert_eq!(std::fs::read_to_string(dst.join("з/ф")).unwrap(), "старе");
    }

    /// R-11: два каталоги з тим самим іменем зливаються в щойно створений;
    /// ціль другого файла вже зайнята першим — питання, а не мовчазний
    /// перезапис, і відмова лишає друге джерело на місці.
    #[test]
    fn зайняте_імʼя_у_свіжому_каталозі_питає() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("1/д"), dir.path().join("2/д"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        std::fs::write(one.join("ф"), "перший").unwrap();
        std::fs::write(two.join("ф"), "другий").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        run(vec![one.clone(), two.clone()], dst.clone(), Mode::Move, Overwrite::No);
        assert_eq!(std::fs::read_to_string(dst.join("д/ф")).unwrap(), "перший");
        assert!(!one.join("ф").exists(), "перенесене джерело прибрано");
        assert_eq!(std::fs::read_to_string(two.join("ф")).unwrap(), "другий", "відмовлене джерело лишилось");
    }

    /// R-37: Move симлінка поверх наявного файла з відповіддю Append — для
    /// симлінка це відмова: ціль ціла, посилання лишається в джерелі.
    #[test]
    fn append_на_симлінку_при_move_не_затирає_ціль() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::os::unix::fs::symlink("кудись", src.join("л")).unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(dst.join("л"), "вміст").unwrap();

        run(vec![src.join("л")], dst.clone(), Mode::Move, Overwrite::Append);
        assert_eq!(std::fs::read_to_string(dst.join("л")).unwrap(), "вміст");
        assert!(src.join("л").symlink_metadata().is_ok(), "джерело лишилось");
    }

    #[test]
    fn жорсткі_посилання_лишаються_посиланнями() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("один"), b"x").unwrap();
        std::fs::hard_link(src.join("один"), src.join("два")).unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        run(vec![src], dst.clone(), Mode::Copy, Overwrite::Yes);
        let a = std::fs::metadata(dst.join("з/один")).unwrap();
        let b = std::fs::metadata(dst.join("з/два")).unwrap();
        assert_eq!(a.ino(), b.ino(), "копія має зберегти жорстке посилання");
    }

    #[test]
    fn переміщення_видаляє_джерело() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("ф"), b"x").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        run(vec![src.clone()], dst.clone(), Mode::Move, Overwrite::Yes);
        assert!(dst.join("з/ф").exists());
        assert!(!src.exists(), "після переміщення джерела не лишається");
    }

    #[test]
    fn копіювання_в_наявний_каталог_зливає_вміст() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir_all(src.join("під")).unwrap();
        std::fs::write(src.join("під/новий"), "н").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir_all(dst.join("з/під")).unwrap();
        std::fs::write(dst.join("з/старий"), "с").unwrap();

        let errors = run(vec![src.clone()], dst.clone(), Mode::Copy, Overwrite::Yes);
        assert_eq!(errors, 0);
        assert_eq!(std::fs::read_to_string(dst.join("з/під/новий")).unwrap(), "н");
        assert!(dst.join("з/старий").exists(), "злиття не чіпає наявного");
    }

    #[test]
    fn переміщення_в_наявний_каталог_зливає_і_видаляє_джерело() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir_all(src.join("під")).unwrap();
        std::fs::write(src.join("під/ф"), "н").unwrap();
        std::fs::write(src.join("верх"), "в").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir_all(dst.join("з")).unwrap();

        let errors = run(vec![src.clone()], dst.clone(), Mode::Move, Overwrite::Yes);
        assert_eq!(errors, 0);
        assert_eq!(std::fs::read_to_string(dst.join("з/під/ф")).unwrap(), "н");
        assert_eq!(std::fs::read_to_string(dst.join("з/верх")).unwrap(), "в");
        assert!(!src.exists(), "перенесене джерело зникає");
    }

    #[test]
    fn переміщення_з_відмовою_лишає_джерело() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("конфлікт"), "нове").unwrap();
        std::fs::write(src.join("вільний"), "x").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir_all(dst.join("з")).unwrap();
        std::fs::write(dst.join("з/конфлікт"), "старе").unwrap();

        run(vec![src.clone()], dst.clone(), Mode::Move, Overwrite::No);
        assert_eq!(std::fs::read_to_string(dst.join("з/конфлікт")).unwrap(), "старе");
        assert_eq!(
            std::fs::read_to_string(src.join("конфлікт")).unwrap(),
            "нове",
            "неперенесене джерело лишається"
        );
        assert!(!src.join("вільний").exists(), "перенесене зникає");
        assert!(dst.join("з/вільний").exists());
    }

    #[test]
    fn переміщення_файлу_питає_про_перезапис() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("ф");
        std::fs::write(&src, "нове").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(dst.join("ф"), "старе").unwrap();

        run(vec![src.clone()], dst.clone(), Mode::Move, Overwrite::No);
        assert_eq!(std::fs::read_to_string(dst.join("ф")).unwrap(), "старе");
        assert!(src.exists(), "відмова лишає джерело");

        run(vec![src.clone()], dst.clone(), Mode::Move, Overwrite::Yes);
        assert_eq!(std::fs::read_to_string(dst.join("ф")).unwrap(), "нове");
        assert!(!src.exists());
    }

    #[test]
    fn каталог_не_переміщується_в_свій_підкаталог() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("ф"), "x").unwrap();

        let errors = run(vec![src.clone()], src.join("sub"), Mode::Move, Overwrite::Yes);
        assert_eq!(errors, 1, "помилка «Cannot move directory»");
        assert_eq!(std::fs::read_to_string(src.join("ф")).unwrap(), "x");
        assert!(!src.join("sub/a").exists(), "нічого не скопійовано");
    }

    #[test]
    fn симлінк_не_затирає_файл_без_питання() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::os::unix::fs::symlink("куди", src.join("config")).unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir_all(dst.join("з")).unwrap();
        std::fs::write(dst.join("з/config"), "файл").unwrap();

        run(vec![src], dst.clone(), Mode::Copy, Overwrite::No);
        assert_eq!(std::fs::read_to_string(dst.join("з/config")).unwrap(), "файл");
    }

    #[test]
    fn імя_не_в_utf8_копіюється_байт_у_байт() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let name = std::ffi::OsStr::from_bytes(b"a\xff.txt");
        let src = dir.path().join(name);
        std::fs::write(&src, b"x").unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        run(vec![src.clone()], dst.clone(), Mode::Copy, Overwrite::Yes);
        assert!(dst.join(name).exists(), "те саме ім'я, а не з U+FFFD");
    }

    #[test]
    fn клон_і_резерв_місця_не_псують_вмісту() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("ф");
        std::fs::write(&src, vec![7u8; 100_000]).unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        let options = Options {
            cloning: true,
            preallocate: true,
            ..Options::default()
        };
        run_copy(vec![src], dst.clone(), Mode::Copy, options);
        assert_eq!(std::fs::read(dst.join("ф")).unwrap(), vec![7u8; 100_000]);
    }

    #[test]
    fn fifo_відтворюється_а_не_читається() {
        use std::os::unix::fs::FileTypeExt as _;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        let fifo = std::ffi::CString::new(src.join("труба").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        let errors = run(vec![src], dst.clone(), Mode::Copy, Overwrite::Yes);
        assert_eq!(errors, 0);
        let meta = std::fs::symlink_metadata(dst.join("з/труба")).unwrap();
        assert!(meta.file_type().is_fifo());
    }

    #[test]
    fn петля_посилань_не_копіюється_без_кінця() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("ф"), "x").unwrap();
        std::os::unix::fs::symlink("..", src.join("петля")).unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        let options = Options {
            follow_links: true,
            ..Options::default()
        };
        let errors = run_copy(vec![src], dst.clone(), Mode::Copy, options);
        assert!(dst.join("з/ф").exists());
        // `..` веде в корінь теки тесту: у ньому знову `з`, а в тому — петля.
        assert!(errors >= 1, "петля має дати помилку");
        assert!(!dst.join("з/петля/з/петля/з/петля").exists());
    }

    #[test]
    fn час_зберігається_і_для_файла_лише_для_читання() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("ф");
        std::fs::write(&src, "x").unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::File::options()
            .write(true)
            .open(&src)
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o444)).unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        run(vec![src], dst.clone(), Mode::Copy, Overwrite::Yes);
        assert_eq!(std::fs::metadata(dst.join("ф")).unwrap().mtime(), 1_000_000_000);
    }

    #[test]
    fn стабільне_посилання_переписується_під_нове_місце() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir_all(src.join("під")).unwrap();
        std::fs::write(src.join("ціль"), b"x").unwrap();
        // Посилання з підкаталогу на файл рівнем вище.
        std::os::unix::fs::symlink("../ціль", src.join("під/лінк")).unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir_all(&dst).unwrap();

        let options = Options {
            stable_symlinks: true,
            ..Options::default()
        };
        run_copy(vec![src.clone()], dst.clone(), Mode::Copy, options);

        // Ціль лишилася на старому місці, тому посилання має вести назад туди.
        let link = std::fs::read_link(dst.join("з/під/лінк")).unwrap();
        let resolved = dst.join("з/під").join(&link);
        assert_eq!(
            std::fs::canonicalize(resolved).unwrap(),
            std::fs::canonicalize(src.join("ціль")).unwrap(),
            "посилання {link:?} має вести на ту саму ціль"
        );
    }

    #[test]
    fn симлінк_копіюється_як_симлінк() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("з");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("ціль"), b"x").unwrap();
        std::os::unix::fs::symlink("ціль", src.join("лінк")).unwrap();
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();

        run(vec![src], dst.clone(), Mode::Copy, Overwrite::Yes);
        let meta = std::fs::symlink_metadata(dst.join("з/лінк")).unwrap();
        assert!(meta.is_symlink(), "посилання має лишитись посиланням");
    }
}

mod old_delete {
    use super::*;

    use futures::{StreamExt, channel::mpsc::unbounded};

    /// Видалення з наперед заданою відповіддю на питання про непорожній каталог.
    fn delete_answering(targets: Vec<PathBuf>, cancel: Cancel, answer: Recursive) -> Vec<Progress> {
        let (tx, rx) = unbounded();
        let (rtx, mut rrx) = unbounded::<Request>();
        let answering = async move {
            while let Some(request) = rrx.next().await {
                if let Request::Recursive { reply, .. } = request {
                    let _ = reply.send(answer);
                }
            }
        };
        futures::executor::block_on(async { futures::join!(delete(targets, cancel, tx, rtx), answering) });
        futures::executor::block_on(rx.collect::<Vec<_>>())
    }

    #[test]
    fn видаляє_дерево_цілком() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("дерево");
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        std::fs::write(root.join("a/b/c/файл"), b"x").unwrap();
        std::fs::write(root.join("a/верх"), b"x").unwrap();

        let events = delete_answering(vec![root.clone()], Cancel::new(), Recursive::Yes);
        assert!(!root.exists(), "корінь має зникнути");
        assert!(matches!(
            events.last(),
            Some(Progress::Finished { errors: 0, .. })
        ));
    }

    /// Abort у питанні про непорожній каталог — підсумок рушія «перервано»,
    /// а не «скінчено без помилок»: позначки лишаються, `zmc-cmd` дістає
    /// відмову. Вікно прапорця не піднімає — підсумок каже сам рушій.
    #[test]
    fn abort_у_питанні_про_непорожній_каталог_перериває() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("дерево");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("файл"), b"x").unwrap();
        let events = delete_answering(vec![root.clone()], Cancel::new(), Recursive::Abort);
        assert!(root.exists());
        assert!(matches!(events.last(), Some(Progress::Finished { errors: 0, aborted: true, .. })), "{events:?}");
    }

    /// Abort у питанні про помилку видалення — підсумок «перервано», хоч
    /// вікно лише відповіло (питання без відповіді — теж Abort).
    #[test]
    fn abort_у_помилці_видалення_перериває() {
        use std::os::unix::fs::PermissionsExt as _;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("замкнений");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("файл"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let events = delete_answering(vec![locked.join("файл")], Cancel::new(), Recursive::Yes);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Abort — «перервано», а не помилка кроку (R-103).
        assert!(matches!(events.last(), Some(Progress::Finished { errors: 0, aborted: true, .. })), "{events:?}");
    }

    #[test]
    fn симлінк_видаляється_а_ціль_лишається() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("ціль");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("всередині"), b"x").unwrap();
        let link = dir.path().join("лінк");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let (tx, _rx) = unbounded();
        let (rtx, _rrx) = unbounded();
        futures::executor::block_on(delete(vec![link.clone()], Cancel::new(), tx, rtx));

        assert!(!link.exists(), "посилання має зникнути");
        assert!(target.join("всередині").exists(), "ціль чіпати не можна");
    }

    #[test]
    fn скасування_зупиняє_обхід() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("дерево");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..50 {
            std::fs::write(root.join(format!("f{i}")), b"x").unwrap();
        }
        let cancel = Cancel::new();
        cancel.cancel();
        delete_answering(vec![root.clone()], cancel, Recursive::Yes);
        assert!(root.exists(), "скасована операція не має нічого видаляти");
    }

    #[test]
    fn непорожній_каталог_питає_і_no_лишає_його() {
        let dir = tempfile::tempdir().unwrap();
        let full = dir.path().join("повний");
        std::fs::create_dir(&full).unwrap();
        std::fs::write(full.join("ф"), b"x").unwrap();
        let empty = dir.path().join("порожній");
        std::fs::create_dir(&empty).unwrap();
        let events = delete_answering(vec![full.clone(), empty.clone()], Cancel::new(), Recursive::No);
        assert!(full.join("ф").exists(), "No лишає непорожній каталог");
        assert!(!empty.exists(), "порожній видаляється без питання");
        // TA-5.3 (R-84): лишений каталог — пропуск, позначки лишаються.
        assert!(matches!(events.last(), Some(Progress::Finished { errors: 0, aborted: false, skipped: true })), "{events:?}");
    }
}

/// R-36: помилка, після якої Retry вдався, не лічиться — операція кінчається
/// без помилок, а невдалий повтор лічиться один раз.
mod retry {
    use super::*;
    use crate::OnError;
    use futures::{StreamExt as _, channel::mpsc::unbounded};
    use std::os::unix::fs::PermissionsExt as _;

    fn chmod(path: &std::path::Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn root() -> bool {
        // SAFETY: `geteuid` нічого не змінює.
        unsafe { libc::geteuid() == 0 }
    }

    /// Відповідає на питання про помилку: перше — `fix()` і Retry, далі —
    /// `then`. Повертає хід операції.
    fn answering(run: impl std::future::Future<Output = ()>, mut rrx: futures::channel::mpsc::UnboundedReceiver<Request>, prx: futures::channel::mpsc::UnboundedReceiver<Progress>, fix: impl Fn(), then: OnError) -> Vec<Progress> {
        let answers = async move {
            let mut first = true;
            while let Some(request) = rrx.next().await {
                match request {
                    Request::Error { reply, .. } => {
                        let answer = if first { fix(); OnError::Retry } else { then };
                        first = false;
                        let _ = reply.send(answer);
                    }
                    Request::Conflict { reply, .. } => {
                        let _ = reply.send(Overwrite::Yes.into());
                    }
                    Request::Query { reply, .. } => {
                        let _ = reply.send(1);
                    }
                    Request::Recursive { reply, .. } => {
                        let _ = reply.send(Recursive::Yes);
                    }
                }
            }
        };
        futures::executor::block_on(async { futures::join!(run, answers) });
        futures::executor::block_on(prx.collect::<Vec<_>>())
    }

    fn failed(events: &[Progress]) -> usize {
        events.iter().filter(|event| matches!(event, Progress::Failed { .. })).count()
    }

    #[test]
    fn вдалий_повтор_копіювання_не_помилка() {
        if root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("джерело");
        std::fs::write(&source, b"x").unwrap();
        chmod(&source, 0o000);
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        let (ptx, prx) = unbounded();
        let (rtx, rrx) = unbounded();
        let run = copy(vec![source.clone()], dst.clone(), Mode::Copy, Masks::default(), Options::default(), Cancel::new(), ptx, rtx);
        let events = answering(run, rrx, prx, || chmod(&source, 0o644), OnError::Skip);
        // Права цілі — з відомостей джерела до повтору: читаємо, сам дав.
        chmod(&dst.join("джерело"), 0o644);
        assert_eq!(std::fs::read(dst.join("джерело")).unwrap(), b"x");
        assert_eq!(failed(&events), 0, "{events:?}");
        assert!(matches!(events.last(), Some(Progress::Finished { errors: 0, .. })), "{events:?}");
    }

    #[test]
    fn невдалий_повтор_лічиться_один_раз() {
        if root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("джерело");
        std::fs::write(&source, b"x").unwrap();
        chmod(&source, 0o000);
        let dst = dir.path().join("у");
        std::fs::create_dir(&dst).unwrap();
        let (ptx, prx) = unbounded();
        let (rtx, rrx) = unbounded();
        let run = copy(vec![source.clone()], dst.clone(), Mode::Copy, Masks::default(), Options::default(), Cancel::new(), ptx, rtx);
        let events = answering(run, rrx, prx, || {}, OnError::Skip);
        chmod(&source, 0o644);
        assert_eq!(failed(&events), 1, "{events:?}");
        assert!(matches!(events.last(), Some(Progress::Finished { errors: 1, .. })), "{events:?}");
    }

    #[test]
    fn вдалий_повтор_видалення_не_помилка() {
        if root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("каталог");
        std::fs::create_dir(&parent).unwrap();
        let file = parent.join("ф");
        std::fs::write(&file, b"x").unwrap();
        chmod(&parent, 0o555);
        let (ptx, prx) = unbounded();
        let (rtx, rrx) = unbounded();
        let run = delete(vec![file.clone()], Cancel::new(), ptx, rtx);
        let events = answering(run, rrx, prx, || chmod(&parent, 0o755), OnError::Skip);
        chmod(&parent, 0o755);
        assert!(!file.exists());
        assert_eq!(failed(&events), 0, "{events:?}");
        assert!(matches!(events.last(), Some(Progress::Finished { errors: 0, .. })), "{events:?}");
    }
}

/// Що рушій спитав і що повідомив: для перевірки сценаріїв.
#[derive(Default, Debug)]
struct Ran {
    conflicts: usize,
    /// Тексти питань про помилку.
    errors: Vec<String>,
    /// Тексти питань задачі (недописаний файл, ціль лише для читання).
    queries: Vec<String>,
    /// `Failed` у ході — помилки операції.
    failed: Vec<String>,
    /// Увесь хід операції, по порядку.
    events: Vec<Progress>,
    /// Підсумок рушія: операцію перервано.
    aborted: bool,
}

thread_local! {
    /// Відповідь `run_vfs` на «Incomplete file was retrieved»: 0 — Delete, 1 — Keep.
    static INCOMPLETE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Відповідь на питання про ціль лише для читання: 0 — Yes, 1 — No.
    static READ_ONLY: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
}

/// Рушій над будь-якими провайдерами: відповіді — `conflict` на перезапис,
/// `error` на помилку. `on_bytes` — що зробити з `Cancel` посеред файла
/// (Skip, Abort): рушій тоді йде в окремому потоці під паузою (Suspend), і
/// дія стається після першого шматка, поки передача стоїть.
fn run_vfs(sources: Vec<mc_vfs::VfsPath>, target: mc_vfs::VfsPath, mode: Mode, options: Options, conflict: Overwrite, error: crate::OnError, on_bytes: Option<fn(&Cancel)>) -> Ran {
    use futures::StreamExt as _;
    let (ptx, mut prx) = futures::channel::mpsc::unbounded();
    let (rtx, mut rrx) = futures::channel::mpsc::unbounded::<Request>();
    let cancel = Cancel::new();
    if on_bytes.is_some() {
        cancel.set_suspended(true);
    }
    let engine = {
        let cancel = cancel.clone();
        std::thread::spawn(move || futures::executor::block_on(crate::copy(sources, target, mode, Masks::default(), options, cancel, ptx, rtx)))
    };
    let ran = std::cell::RefCell::new(Ran::default());
    let answering = async {
        while let Some(request) = rrx.next().await {
            match request {
                Request::Conflict { reply, .. } => {
                    ran.borrow_mut().conflicts += 1;
                    let _ = reply.send(conflict.into());
                }
                Request::Error { text, reply } => {
                    ran.borrow_mut().errors.push(text);
                    let _ = reply.send(error);
                }
                // Недописаний файл — за `INCOMPLETE` (типово Delete), ціль лише
                // для читання — за `READ_ONLY` (типово No).
                Request::Query { kind, text, reply } => {
                    ran.borrow_mut().queries.push(text);
                    let answer = match kind {
                        crate::QueryKind::Incomplete => INCOMPLETE.get(),
                        crate::QueryKind::ReadOnly => READ_ONLY.get(),
                        crate::QueryKind::Failed => 0,
                    };
                    // `usize::MAX` — відповіді не буде: сесію закрито (OP-8.7).
                    if answer == usize::MAX {
                        Request::Query { kind, text: String::new(), reply }.abort();
                    } else {
                        let _ = reply.send(answer);
                    }
                }
                Request::Recursive { reply, .. } => {
                    let _ = reply.send(Recursive::Yes);
                }
            }
        }
    };
    let watching = async {
        let mut fired = false;
        while let Some(event) = prx.next().await {
            ran.borrow_mut().events.push(event.clone());
            match event {
                Progress::Bytes { .. } if !fired => {
                    if let Some(on_bytes) = on_bytes {
                        on_bytes(&cancel);
                        cancel.set_suspended(false);
                        fired = true;
                    }
                }
                Progress::Failed { error, .. } => ran.borrow_mut().failed.push(error),
                _ => {}
            }
        }
    };
    futures::executor::block_on(async { futures::join!(answering, watching) });
    engine.join().unwrap();
    let mut ran = ran.into_inner();
    ran.aborted = matches!(ran.events.last(), Some(Progress::Finished { aborted: true, .. }));
    ran
}

fn local(path: &std::path::Path) -> mc_vfs::VfsPath {
    mc_vfs::VfsPath::Local(path.to_path_buf())
}

/// Сценарії з пунктів code review (SPEC §39, VO-8.1) на локальному
/// провайдері.
mod scenarios {
    use super::*;
    use crate::OnError;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    fn chmod(path: &std::path::Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Права не діють на root: сценарії з «не читається» тоді не перевірити.
    fn root() -> bool {
        // SAFETY: `geteuid` нічого не змінює.
        unsafe { libc::geteuid() == 0 }
    }

    #[test]
    fn каталог_не_копіюється_в_свій_підкаталог() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::write(a.join("f"), b"x").unwrap();
        let ran = run_vfs(vec![local(&a)], local(&a.join("sub")), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.errors.iter().any(|e| e.starts_with("Cannot copy directory into itself")), "{ran:?}");
        assert!(!a.join("sub/a").exists());
    }

    #[test]
    fn другий_жорсткий_лінк_не_чіпляється_до_старої_цілі() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("l1"), b"new").unwrap();
        std::fs::hard_link(src.join("l1"), src.join("l2")).unwrap();
        std::fs::write(dst.join("l1"), b"old").unwrap();
        // На конфлікт першого лінка — No.
        run_vfs(vec![local(&src.join("l1")), local(&src.join("l2"))], local(&dst), Mode::Copy, Options::default(), Overwrite::No, OnError::Skip, None);
        assert_eq!(std::fs::read(dst.join("l1")).unwrap(), b"old");
        assert_eq!(std::fs::read(dst.join("l2")).unwrap(), b"new");
        let (one, two) = (std::fs::metadata(dst.join("l1")).unwrap(), std::fs::metadata(dst.join("l2")).unwrap());
        assert_ne!(one.ino(), two.ino(), "другий лінк — до старої цілі");
    }

    #[test]
    fn переміщення_стабільного_симлінка_веде_туди_ж() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("d")).unwrap();
        std::fs::write(src.join("file"), b"x").unwrap();
        std::os::unix::fs::symlink("../file", src.join("d/link")).unwrap();
        let dst = dir.path().join("dst/x");
        std::fs::create_dir_all(&dst).unwrap();
        let options = Options { stable_symlinks: true, ..Options::default() };
        let ran = run_vfs(vec![local(&src.join("d/link"))], local(&dst), Mode::Move, options, Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        assert!(!src.join("d/link").exists() && std::fs::symlink_metadata(src.join("d/link")).is_err());
        assert_eq!(std::fs::read(dst.join("link")).unwrap(), b"x", "посилання веде на той самий файл");
    }

    #[test]
    fn переміщення_з_follow_links_не_чіпає_справжнього_каталогу() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("f"), b"x").unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::os::unix::fs::symlink(&real, src.join("ldir")).unwrap();
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let options = Options { follow_links: true, ..Options::default() };
        run_vfs(vec![local(&src.join("ldir"))], local(&dst), Mode::Move, options, Overwrite::Yes, OnError::Skip, None);
        assert_eq!(std::fs::read(real.join("f")).unwrap(), b"x", "вміст справжнього каталогу цілий");
        assert!(std::fs::symlink_metadata(dst.join("ldir")).unwrap().is_symlink());
    }

    #[test]
    fn ціль_симлінк_на_джерело_це_той_самий_файл() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("tool"), b"payload").unwrap();
        std::os::unix::fs::symlink(src.join("tool"), dst.join("tool")).unwrap();
        for answer in [Overwrite::Yes, Overwrite::Append] {
            let ran = run_vfs(vec![local(&src.join("tool"))], local(&dst), Mode::Copy, Options::default(), answer, OnError::Skip, None);
            assert!(ran.failed.iter().any(|e| e.contains("are the same file")), "{ran:?}");
            assert_eq!(std::fs::read(src.join("tool")).unwrap(), b"payload");
        }
    }

    fn big(path: &std::path::Path) {
        std::fs::write(path, vec![7u8; 8 << 20]).unwrap();
    }

    #[test]
    fn abort_посеред_файла_питає_про_недописаний() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big");
        big(&src);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let ran = run_vfs(vec![local(&src)], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.cancel()));
        assert!(ran.errors.is_empty() && ran.failed.is_empty(), "{ran:?}");
        assert!(ran.queries.iter().any(|q| q.starts_with("Incomplete file was retrieved")), "{ran:?}");
        assert!(!dst.join("big").exists(), "Delete видалив недописаний");
    }

    /// OP-8.7: сесію закрито під час «Incomplete file» — відповіді нема,
    /// і недописаний файл лишається, а не видаляється кнопкою 0 (Delete).
    #[test]
    fn недописаний_без_відповіді_лишається() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big");
        big(&src);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        INCOMPLETE.set(usize::MAX);
        let ran = run_vfs(vec![local(&src)], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.cancel()));
        INCOMPLETE.set(0);
        assert_eq!(ran.queries.len(), 1, "{ran:?}");
        assert!(dst.join("big").exists(), "недописаний лишився");
    }

    #[test]
    fn недописаний_на_keep_лишається() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big");
        big(&src);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        INCOMPLETE.set(1);
        let ran = run_vfs(vec![local(&src)], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.cancel()));
        INCOMPLETE.set(0);
        assert_eq!(ran.queries.len(), 1, "{ran:?}");
        let kept = std::fs::metadata(dst.join("big")).unwrap().len();
        assert!(kept < 8 << 20, "недописаний лишився: {kept}");
    }

    /// Хід у файлі — не частіше кроку `PACE` (OP-8.1): з диска шматки
    /// біжать тисячами за секунду, і черга до Pult відставала б від
    /// передачі. Останній хід файла не губиться: перед `Item` вікно бачить
    /// файл цілим.
    #[test]
    fn хід_у_файлі_не_частіше_кроку() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big");
        let data: Vec<u8> = (0..64u32 << 20).map(|i| (i % 251) as u8 + 1).collect();
        std::fs::write(&src, &data).unwrap();
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let started = std::time::Instant::now();
        let ran = run_vfs(vec![local(&src)], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        let elapsed = started.elapsed();
        let bytes: Vec<(u64, u64)> = ran
            .events
            .iter()
            .filter_map(|event| match event {
                Progress::Bytes { file, overall } => Some((*file, *overall)),
                _ => None,
            })
            .collect();
        let allowed = elapsed.as_millis() / crate::pace::PACE.as_millis() + 2;
        assert!(bytes.len() as u128 <= allowed, "{} подій ходу за {elapsed:?}", bytes.len());
        let size = data.len() as u64;
        assert_eq!(bytes.last(), Some(&(size, size)), "останній хід — файл цілий");
        let last_bytes = ran.events.iter().rposition(|event| matches!(event, Progress::Bytes { .. })).unwrap();
        let item = ran.events.iter().position(|event| matches!(event, Progress::Item { .. })).unwrap();
        assert!(last_bytes < item, "хід файла — до Item: {:?}", ran.events);
    }

    /// item-target IT-3.1 (R-21): Delete недописаної цілі-симлінка видаляє
    /// файл, у який писали, а посилання лишається.
    #[test]
    fn недописаний_за_симлінком_видаляється_файл_а_не_посилання() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big");
        big(&src);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let real = dir.path().join("real");
        std::fs::write(&real, b"old").unwrap();
        std::os::unix::fs::symlink(&real, dst.join("big")).unwrap();
        let ran = run_vfs(vec![local(&src)], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.cancel()));
        assert!(ran.queries.iter().any(|q| q.starts_with("Incomplete file was retrieved")), "{ran:?}");
        assert!(std::fs::symlink_metadata(dst.join("big")).unwrap().file_type().is_symlink(), "посилання лишилось");
        assert!(!real.exists(), "недописаний файл видалено");
    }

    /// item-target IT-1.4 (R-02): Move між ФС з Replace видаляє ціль на
    /// записі свого пункту — Abort на першому лишає ціль другого.
    #[test]
    fn заміна_між_фс_лише_на_записі_свого_пункту() {
        let dir = tempfile::tempdir().unwrap();
        let Ok(shm) = tempfile::tempdir_in("/dev/shm") else { return };
        if std::fs::metadata(shm.path()).unwrap().dev() == std::fs::metadata(dir.path()).unwrap().dev() {
            return;
        }
        let (a, b) = (shm.path().join("a"), shm.path().join("b"));
        big(&a);
        big(&b);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("a"), b"old-a").unwrap();
        std::fs::write(dst.join("b"), b"old-b").unwrap();
        INCOMPLETE.set(1);
        let ran = run_vfs(vec![local(&a), local(&b)], local(&dst), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.cancel()));
        INCOMPLETE.set(0);
        assert!(ran.aborted, "{ran:?}");
        assert_eq!(std::fs::read(dst.join("b")).unwrap(), b"old-b", "ціль другого запису ціла");
        assert!(a.exists() && b.exists(), "джерела на місці");
    }

    /// Move між ФС, обірваний посередині: джерело на місці за будь-якої
    /// відповіді (SPEC §45.2). Між ФС — на прикладі маршруту через архів не
    /// вийде, тож — Copy-частина переміщення, що не перейменувалось:
    /// джерело не видаляється, бо файл не «Done».
    #[test]
    fn недописаний_не_видаляє_джерело_переміщення() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big");
        big(&src);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        INCOMPLETE.set(1);
        let ran = run_vfs(vec![local(&src)], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.skip()));
        INCOMPLETE.set(0);
        assert_eq!(ran.queries.len(), 1, "{ran:?}");
        assert!(src.exists());
    }

    /// Право писати — до передачі: файл лише для читання не обрізається,
    /// а відмова — питання про помилку, а не мовчки (SPEC §45.2).
    #[test]
    fn ціль_лише_для_читання_відмова_до_передачі() {
        use std::os::unix::fs::PermissionsExt as _;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("f"), b"new").unwrap();
        std::fs::write(dst.join("f"), b"old").unwrap();
        std::fs::set_permissions(dst.join("f"), std::fs::Permissions::from_mode(0o444)).unwrap();
        let ran = run_vfs(vec![local(&src.join("f"))], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.errors.iter().any(|e| e.starts_with("Cannot create target file")), "{ran:?}");
        assert_eq!(std::fs::read(dst.join("f")).unwrap(), b"old");
    }

    /// Abort у питанні про помилку видалення джерела наприкінці Move —
    /// підсумок рушія «перервано»: вікно лише відповідає, перериває рушій.
    #[test]
    fn abort_у_видаленні_джерела_переміщення_перериває() {
        use std::os::unix::fs::PermissionsExt as _;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("f"), b"x").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o555)).unwrap();
        let ran = run_vfs(vec![local(&src.join("f"))], local(&dst), Mode::Move, Options::default(), Overwrite::Yes, OnError::Abort, None);
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ran.errors.iter().any(|e| e.starts_with("Cannot remove file")), "{ran:?}");
        assert!(ran.aborted, "{ran:?}");
    }

    /// Move поверх файла лише для читання — питання, як у `mv`: на No ціль
    /// не змінено, на Yes — замінено (SPEC §45.3).
    #[test]
    fn переміщення_поверх_лише_для_читання_питає() {
        use std::os::unix::fs::PermissionsExt as _;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        for (answer, expect) in [(1, b"old".as_slice()), (0, b"new".as_slice())] {
            let dir = tempfile::tempdir().unwrap();
            let src = dir.path().join("src");
            let dst = dir.path().join("dst");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::create_dir_all(&dst).unwrap();
            std::fs::write(src.join("f"), b"new").unwrap();
            std::fs::write(dst.join("f"), b"old").unwrap();
            std::fs::set_permissions(dst.join("f"), std::fs::Permissions::from_mode(0o444)).unwrap();
            READ_ONLY.set(answer);
            let ran = run_vfs(vec![local(&src.join("f"))], local(&dst), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
            READ_ONLY.set(1);
            assert!(ran.queries.iter().any(|q| q.contains("overriding mode 0444 (r--r--r--)")), "{ran:?}");
            assert_eq!(std::fs::read(dst.join("f")).unwrap(), expect);
            assert!(!ran.aborted, "{ran:?}");
        }
        // Abort — операцію перервано, а не «скінчено без помилок».
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("f"), b"new").unwrap();
        std::fs::write(dst.join("f"), b"old").unwrap();
        std::fs::set_permissions(dst.join("f"), std::fs::Permissions::from_mode(0o444)).unwrap();
        READ_ONLY.set(4);
        let ran = run_vfs(vec![local(&src.join("f"))], local(&dst), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        READ_ONLY.set(1);
        assert_eq!(std::fs::read(dst.join("f")).unwrap(), b"old");
        assert!(src.join("f").exists());
        assert!(ran.aborted, "Abort має перервати операцію: {ran:?}");
    }

    #[test]
    fn skip_посеред_файла_питає_і_лишає_джерело() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big");
        big(&src);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        // Move у межах ФС — `rename` без передачі: пропуск видно на Copy.
        let ran = run_vfs(vec![local(&src)], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.skip()));
        assert!(ran.errors.is_empty() && ran.failed.is_empty(), "{ran:?}");
        assert_eq!(ran.queries.len(), 1, "{ran:?}");
        assert!(!dst.join("big").exists(), "Delete видалив недописаний");
        assert!(src.exists(), "пропущене джерело не видаляється");
    }

    #[test]
    fn порожнє_джерело_не_затирає_ціль_з_skip_zero_length() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("f"), b"").unwrap();
        std::fs::write(dst.join("f"), b"data").unwrap();
        let options = Options { skip_zero_length: true, ..Options::default() };
        run_vfs(vec![local(&src.join("f"))], local(&dst), Mode::Copy, options, Overwrite::Yes, OnError::Skip, None);
        assert_eq!(std::fs::read(dst.join("f")).unwrap(), b"data");
    }

    #[test]
    fn follow_links_питає_про_файл_за_посиланням() {
        // З «Follow links» розмір джерела — розмір файла, а не довжина
        // шляху в посиланні: порожній файл за посиланням не затирає ціль.
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dir.path().join("empty"), b"").unwrap();
        std::os::unix::fs::symlink(dir.path().join("empty"), src.join("f")).unwrap();
        std::fs::write(dst.join("f"), b"data").unwrap();
        let options = Options { follow_links: true, skip_zero_length: true, ..Options::default() };
        run_vfs(vec![local(&src.join("f"))], local(&dst), Mode::Copy, options, Overwrite::Yes, OnError::Skip, None);
        assert_eq!(std::fs::read(dst.join("f")).unwrap(), b"data");
    }

    #[test]
    fn stat_цілі_з_помилкою_питає_а_не_перезаписує() {
        if root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("f");
        std::fs::write(&src, b"new").unwrap();
        let closed = dir.path().join("closed");
        std::fs::create_dir_all(&closed).unwrap();
        std::fs::write(closed.join("f"), b"old").unwrap();
        chmod(&closed, 0o600);
        let ran = run_vfs(vec![local(&src)], local(&closed), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        chmod(&closed, 0o700);
        assert!(ran.errors.iter().any(|e| e.starts_with("Cannot stat target file")), "{ran:?}");
        assert_eq!(std::fs::read(closed.join("f")).unwrap(), b"old");
    }

    #[test]
    fn каталог_що_не_читається_питає() {
        if root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("locked")).unwrap();
        std::fs::write(src.join("locked/f"), b"x").unwrap();
        chmod(&src.join("locked"), 0o000);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let ran = run_vfs(vec![local(&src)], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        chmod(&src.join("locked"), 0o700);
        // Копія каталогу бере його права 000: без них тимчасовий каталог не
        // прибрати.
        let _ = std::fs::set_permissions(dst.join("src/locked"), std::fs::Permissions::from_mode(0o700));
        assert!(ran.errors.iter().any(|e| e.starts_with("Cannot read source directory")), "{ran:?}");
    }

    #[test]
    fn append_з_нечитаним_джерелом_лишає_ціль() {
        if root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("f"), b"tail").unwrap();
        chmod(&src.join("f"), 0o000);
        std::fs::write(dst.join("f"), b"head").unwrap();
        let ran = run_vfs(vec![local(&src.join("f"))], local(&dst), Mode::Copy, Options::default(), Overwrite::Append, OnError::Skip, None);
        chmod(&src.join("f"), 0o600);
        assert!(ran.errors.iter().any(|e| e.starts_with("Cannot open source file")), "{ran:?}");
        assert_eq!(std::fs::read(dst.join("f")).unwrap(), b"head");
    }

    /// codeReview261027 R-29: Append із «Preserve attributes» лишає права
    /// наявного файла, як MC (`file.c:2936`).
    #[test]
    fn append_не_міняє_прав_цілі() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("run.sh"), b"echo tail\n").unwrap();
        std::fs::set_permissions(src.join("run.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(dst.join("run.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(dst.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let options = Options { preserve: true, ..Options::default() };
        run_vfs(vec![local(&src.join("run.sh"))], local(&dst), Mode::Copy, options, Overwrite::Append, OnError::Skip, None);
        assert_eq!(std::fs::read(dst.join("run.sh")).unwrap(), b"#!/bin/sh\necho tail\n");
        assert_eq!(std::fs::metadata(dst.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
    }

    /// codeReviewCases261122 R-37: без «Preserve attributes» нова ціль — без
    /// setuid, setgid і sticky, як `cp` (`copy.c:2505`): права джерела від
    /// створення — лише `rwx`.
    #[test]
    fn без_preserve_спеціальні_біти_не_переносяться() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        // Порожній: запис не знімає setuid сам (`file_remove_privs`).
        std::fs::write(src.join("порожній"), b"").unwrap();
        std::fs::set_permissions(src.join("порожній"), std::fs::Permissions::from_mode(0o7755)).unwrap();
        std::fs::write(src.join("повний"), b"x").unwrap();
        std::fs::set_permissions(src.join("повний"), std::fs::Permissions::from_mode(0o1755)).unwrap();
        let options = Options { preserve: false, ..Options::default() };
        run_vfs(vec![local(&src.join("порожній")), local(&src.join("повний"))], local(&dst), Mode::Copy, options, Overwrite::Yes, OnError::Skip, None);
        for name in ["порожній", "повний"] {
            let mode = std::fs::metadata(dst.join(name)).unwrap().permissions().mode();
            assert_eq!(mode & 0o7000, 0, "{name}: {mode:o}");
        }
        // З «Preserve» біти ставляться після закриття — на дописаний файл.
        let kept = dir.path().join("kept");
        std::fs::create_dir_all(&kept).unwrap();
        let options = Options { preserve: true, ..Options::default() };
        run_vfs(vec![local(&src.join("повний"))], local(&kept), Mode::Copy, options, Overwrite::Yes, OnError::Skip, None);
        assert_eq!(std::fs::metadata(kept.join("повний")).unwrap().permissions().mode() & 0o7777, 0o1755);
    }

    /// codeReview261027 R-01: ціль-симлінк оцінюється за посиланням, як
    /// `mc_stat` MC: Append дописує у справжній файл, а симлінк на каталог —
    /// «Cannot overwrite directory», а не збій відкриття.
    #[test]
    fn ціль_симлінк_оцінюється_за_посиланням() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("real-dir")).unwrap();
        std::fs::write(src.join("f"), b"tail").unwrap();
        std::fs::write(src.join("d"), b"data").unwrap();
        std::fs::write(dst.join("real"), b"head").unwrap();
        std::os::unix::fs::symlink("real", dst.join("f")).unwrap();
        std::os::unix::fs::symlink("real-dir", dst.join("d")).unwrap();
        run_vfs(vec![local(&src.join("f"))], local(&dst), Mode::Copy, Options::default(), Overwrite::Append, OnError::Skip, None);
        assert_eq!(std::fs::read(dst.join("real")).unwrap(), b"headtail");
        let ran = run_vfs(vec![local(&src.join("d"))], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.iter().chain(&ran.queries).chain(&ran.errors).all(|e| !e.starts_with("Cannot create")), "{ran:?}");
        assert_eq!(ran.conflicts, 0, "каталог на місці файла — не питання про перезапис: {ran:?}");
        assert!(ran.errors.iter().any(|e| e.starts_with("Cannot overwrite directory\n")), "{ran:?}");
    }

    /// TA-4.2 (R-78): файл на місце каталогу — Copy питає з Retry, як
    /// `copy_file_file`; Move — повідомлення без вибору, як `move_file_file`.
    #[test]
    fn файл_на_місце_каталогу_copy_питає_move_повідомляє() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("report")).unwrap();
        std::fs::write(src.join("report"), b"r").unwrap();
        let ran = run_vfs(vec![local(&src.join("report"))], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert_eq!(ran.errors, [format!("Cannot overwrite directory\n{}", dst.join("report").display())], "{ran:?}");
        let ran = run_vfs(vec![local(&src.join("report"))], local(&dst), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.errors.is_empty(), "{ran:?}");
        assert!(ran.failed.iter().any(|e| e.starts_with("Cannot overwrite directory \"")), "{ran:?}");
        assert!(src.join("report").exists() && dst.join("report").is_dir());
    }

    /// TA-2.2 (R-25): два джерела з однаковим іменем цілі — другий запис
    /// верхнього рівня не переписує цілі, яку щойно створив перший, як `cp`.
    #[test]
    fn ціль_створену_операцією_інший_запис_не_переписує() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, dst) = (dir.path().join("a"), dir.path().join("b"), dir.path().join("dst"));
        for path in [&a, &b, &dst] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(a.join("x"), b"from a").unwrap();
        std::fs::write(b.join("x"), b"from b").unwrap();
        let ran = run_vfs(vec![local(&a.join("x")), local(&b.join("x"))], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert_eq!(std::fs::read(dst.join("x")).unwrap(), b"from a", "перша копія ціла");
        assert_eq!(ran.conflicts, 0, "не питання про перезапис: {ran:?}");
        assert!(ran.failed.iter().any(|e| e.starts_with("Will not overwrite just-created")), "{ran:?}");
        // Move у межах ФС (перейменування): друге джерело лишається.
        std::fs::create_dir_all(dir.path().join("moved")).unwrap();
        let ran = run_vfs(vec![local(&a.join("x")), local(&b.join("x"))], local(&dir.path().join("moved")), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert_eq!(std::fs::read(dir.path().join("moved/x")).unwrap(), b"from a");
        assert!(!a.join("x").exists(), "перше перенесено");
        assert_eq!(std::fs::read(b.join("x")).unwrap(), b"from b", "друге джерело ціле");
        assert!(ran.failed.iter().any(|e| e.starts_with("Will not overwrite just-created")), "{ran:?}");
    }

    /// TA-5.3 (R-84): No на перезапис — свідомий пропуск: помилок нема, але
    /// кінець каже «пропущено», і позначки лишаються.
    #[test]
    fn відмова_від_перезапису_пропуск_у_підсумку() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("f"), b"new").unwrap();
        std::fs::write(src.join("g"), b"g").unwrap();
        std::fs::write(dst.join("f"), b"old").unwrap();
        let ran = run_vfs(vec![local(&src.join("f")), local(&src.join("g"))], local(&dst), Mode::Copy, Options::default(), Overwrite::No, OnError::Skip, None);
        assert!(matches!(ran.events.last(), Some(Progress::Finished { errors: 0, aborted: false, skipped: true })), "{ran:?}");
        let ran = run_vfs(vec![local(&src.join("g"))], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(matches!(ran.events.last(), Some(Progress::Finished { errors: 0, skipped: false, .. })), "{ran:?}");
    }

    /// TA-5.1 (R-76): джерело скінченого запису Move між ФС прибирається
    /// одразу після його останнього пункту — Abort, що прийшов слідом, уже не
    /// лишає перенесеного і в джерелі.
    #[test]
    fn abort_після_запису_переміщення_не_лишає_дубля() {
        use futures::StreamExt as _;
        let dir = tempfile::tempdir().unwrap();
        let Ok(shm) = tempfile::tempdir_in("/dev/shm") else { return };
        if std::fs::metadata(shm.path()).unwrap().dev() == std::fs::metadata(dir.path()).unwrap().dev() {
            return;
        }
        let (a, b) = (shm.path().join("a"), shm.path().join("b"));
        std::fs::write(&a, b"small").unwrap();
        big(&b);
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let (ptx, mut prx) = futures::channel::mpsc::unbounded();
        let (rtx, mut rrx) = futures::channel::mpsc::unbounded::<Request>();
        let cancel = Cancel::new();
        let engine = {
            let (cancel, sources, target) = (cancel.clone(), vec![local(&a), local(&b)], local(&dst));
            std::thread::spawn(move || futures::executor::block_on(crate::copy(sources, target, Mode::Move, Masks::default(), Options::default(), cancel, ptx, rtx)))
        };
        futures::executor::block_on(async {
            let answering = async {
                while let Some(request) = rrx.next().await {
                    if let Request::Query { reply, .. } = request {
                        let _ = reply.send(1);
                    }
                }
            };
            let watching = async {
                while let Some(event) = prx.next().await {
                    if matches!(&event, Progress::Item { path, .. } if path.ends_with("a")) {
                        cancel.cancel();
                    }
                }
            };
            futures::join!(answering, watching);
        });
        engine.join().unwrap();
        assert_eq!(std::fs::read(dst.join("a")).unwrap(), b"small");
        assert!(!a.exists(), "перенесений запис лише в цілі");
        assert!(b.exists(), "неперенесене джерело на місці");
    }
}

/// Той самий рушій на інших провайдерах (VO-8.1): архів tar як джерело й
/// SFTP (`ZMC_TEST_SFTP=користувач@127.0.0.1:2222` — тестовий sshd на цій
/// машині, тож файли сервера видно й локально).
mod providers {
    use super::*;
    use crate::OnError;

    /// Дерево джерела: файли, підкаталог, відносний симлінк.
    pub(super) fn tree(root: &std::path::Path) {
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"alpha").unwrap();
        std::fs::write(root.join("sub/b.txt"), vec![3u8; 300_000]).unwrap();
        std::os::unix::fs::symlink("a.txt", root.join("link")).unwrap();
    }

    fn same_tree(one: &std::path::Path, two: &std::path::Path) {
        assert_eq!(std::fs::read(one.join("a.txt")).unwrap(), std::fs::read(two.join("a.txt")).unwrap());
        assert_eq!(std::fs::read(one.join("sub/b.txt")).unwrap(), std::fs::read(two.join("sub/b.txt")).unwrap());
        assert_eq!(std::fs::read_link(two.join("link")).unwrap(), std::path::PathBuf::from("a.txt"));
    }

    #[test]
    fn tar_у_локальний_копіюється_деревом() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tree");
        tree(&src);
        let archive = dir.path().join("a.tar");
        let made = std::process::Command::new("tar").arg("-cf").arg(&archive).arg("-C").arg(dir.path()).arg("tree").status().unwrap();
        assert!(made.success());
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let source = mc_vfs::VfsPath::Archive { file: Box::new(local(&archive)), inner: "tree".into() };
        let ran = run_vfs(vec![source], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        same_tree(&src, &dst.join("tree"));
    }

    /// Сервер з `ZMC_TEST_SFTP`; не задано — тест нічого не робить, а
    /// задано, та не під'єднався, — падає: тихий пропуск сховав би, що SFTP
    /// не перевірено.
    fn server() -> Option<mc_vfs::Server> {
        let target = std::env::var("ZMC_TEST_SFTP").ok()?;
        let (path, _) = mc_vfs::VfsPath::parse_sftp_with_password(&target).expect("ZMC_TEST_SFTP");
        let mc_vfs::VfsPath::Sftp { server, .. } = path else {
            panic!("ZMC_TEST_SFTP — не SFTP");
        };
        futures::executor::block_on(mc_vfs::sftp::connect(&server, &mc_vfs::ssh::nobody())).expect("під'єднання до тестового SFTP");
        Some(server)
    }

    pub(super) fn shared_server() -> Option<mc_vfs::Server> {
        server()
    }

    pub(super) fn sftp(server: &mc_vfs::Server, path: &std::path::Path) -> mc_vfs::VfsPath {
        mc_vfs::VfsPath::Sftp { server: server.clone(), path: path.to_string_lossy().into_owned() }
    }

    #[test]
    fn sftp_у_обидва_боки_і_на_сервері() {
        let Some(server) = server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let src = dir.path().join("tree");
        tree(&src);
        // Локальний → SFTP.
        let up = dir.path().join("up");
        std::fs::create_dir_all(&up).unwrap();
        let ran = run_vfs(vec![local(&src)], sftp(&server, &up), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        same_tree(&src, &up.join("tree"));
        // SFTP → локальний.
        let down = dir.path().join("down");
        std::fs::create_dir_all(&down).unwrap();
        let ran = run_vfs(vec![sftp(&server, &src)], local(&down), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        same_tree(&src, &down.join("tree"));
        // SFTP → той самий сервер: `cp -R` там само.
        let there = dir.path().join("there");
        std::fs::create_dir_all(&there).unwrap();
        let ran = run_vfs(vec![sftp(&server, &src)], sftp(&server, &there), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        same_tree(&src, &there.join("tree"));
    }

    #[test]
    fn sftp_конфлікт_ні_і_нечитане_джерело_лишають_ціль() {
        let Some(server) = server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("f"), b"new").unwrap();
        std::fs::write(dst.join("f"), b"old").unwrap();
        // Локальний → SFTP, відповідь No.
        let ran = run_vfs(vec![local(&src.join("f"))], sftp(&server, &dst), Mode::Copy, Options::default(), Overwrite::No, OnError::Skip, None);
        assert_eq!(ran.conflicts, 1);
        assert_eq!(std::fs::read(dst.join("f")).unwrap(), b"old");
        // SFTP → локальний, джерело не читається, Overwrite.
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(src.join("f"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let ran = run_vfs(vec![sftp(&server, &src.join("f"))], local(&dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        std::fs::set_permissions(src.join("f"), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!ran.errors.is_empty(), "{ran:?}");
        assert_eq!(std::fs::read(dst.join("f")).unwrap(), b"old", "нечитане джерело не обрізало ціль");
    }

    #[test]
    fn sftp_спецфайл_питає_а_симлінк_питає_про_перезапис() {
        let Some(server) = server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let fifo = std::ffi::CString::new(src.join("pipe").to_string_lossy().as_bytes()).unwrap();
        // SAFETY: шлях — рядок із нулем у кінці.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let ran = run_vfs(vec![local(&src.join("pipe"))], sftp(&server, &dst), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.errors.iter().any(|e| e.starts_with("Cannot create special file")), "{ran:?}");
        std::os::unix::fs::symlink("x", src.join("link")).unwrap();
        std::fs::write(dst.join("link"), b"file").unwrap();
        let ran = run_vfs(vec![local(&src.join("link"))], sftp(&server, &dst), Mode::Copy, Options::default(), Overwrite::No, OnError::Skip, None);
        assert_eq!(ran.conflicts, 1);
        assert_eq!(std::fs::read(dst.join("link")).unwrap(), b"file");
    }

    #[test]
    fn sftp_переміщення_видаляє_лише_перенесене() {
        let Some(server) = server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("moved"), b"m").unwrap();
        std::fs::write(src.join("kept"), b"k").unwrap();
        std::fs::write(dst.join("kept"), b"other").unwrap();
        let ran = run_vfs(vec![local(&src.join("moved")), local(&src.join("kept"))], sftp(&server, &dst), Mode::Move, Options::default(), Overwrite::No, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        assert_eq!(std::fs::read(dst.join("moved")).unwrap(), b"m");
        assert!(!src.join("moved").exists());
        assert_eq!(std::fs::read(src.join("kept")).unwrap(), b"k", "відмова лишає джерело");
        assert_eq!(std::fs::read(dst.join("kept")).unwrap(), b"other");
    }
}

/// mdfs (SPEC §21.5b, приймання §21.9): документ Markdown як каталог розділів — на диску,
/// в архіві й на сервері.
mod markdown {
    use super::*;
    use crate::OnError;
    use mc_vfs::VfsPath;

    const DOC: &str = "intro\n\n# One\ntext one\n\n## A\na\n\n## B\nb\n\n# Two\n```\n# not a heading\n```\ntwo\n";

    fn md(file: VfsPath, inner: &str) -> VfsPath {
        VfsPath::Markdown { file: Box::new(file), inner: inner.into() }
    }

    /// Квиток писця (SPEC section-write SW-1.1): метадані розділу.
    fn seen(section: &VfsPath) -> Option<mc_vfs::Stamp> {
        Some(mc_vfs::Stamp::of(&mc_vfs::block_on(mc_vfs::metadata(section, true)).unwrap()))
    }

    fn names(dir: &VfsPath) -> Vec<String> {
        let entries = mc_vfs::block_on(mc_vfs::read_dir(dir)).unwrap();
        entries.iter().map(|entry| entry.name.to_string_lossy().into_owned()).collect()
    }

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("spec.md");
        std::fs::write(&doc, DOC).unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        (dir, doc, out)
    }

    fn delete(targets: Vec<VfsPath>) -> Ran {
        use futures::StreamExt as _;
        let (ptx, mut prx) = futures::channel::mpsc::unbounded();
        let (rtx, mut rrx) = futures::channel::mpsc::unbounded::<Request>();
        let task = crate::delete(targets, Cancel::new(), ptx, rtx);
        let ran = std::cell::RefCell::new(Ran::default());
        let answering = async {
            while let Some(request) = rrx.next().await {
                match request {
                    // Недописаний файл — Keep, ціль лише для читання — No.
                    Request::Query { reply, .. } => {
                        let _ = reply.send(1);
                    }
                    Request::Recursive { reply, .. } => {
                        let _ = reply.send(Recursive::Yes);
                    }
                    Request::Error { text, reply } => {
                        ran.borrow_mut().errors.push(text);
                        let _ = reply.send(OnError::Skip);
                    }
                    Request::Conflict { reply, .. } => {
                        let _ = reply.send(Overwrite::No.into());
                    }
                }
            }
        };
        let watching = async {
            while let Some(event) = prx.next().await {
                if let Progress::Failed { error, .. } = event {
                    ran.borrow_mut().failed.push(error);
                }
            }
        };
        futures::executor::block_on(async { futures::join!(task, answering, watching) });
        ran.into_inner()
    }

    #[test]
    fn розділи_в_порядку_документа_і_код_не_розділ() {
        let (_dir, doc, _) = setup();
        let root = md(local(&doc), "");
        assert_eq!(names(&root), ["00.md", "01 One", "02 Two.md"]);
        assert_eq!(names(&md(local(&doc), "01 One")), ["00.md", "01 A.md", "02 B.md"]);
        let meta = mc_vfs::block_on(mc_vfs::metadata(&md(local(&doc), "01 One"), false)).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.size, "# One\ntext one\n\n## A\na\n\n## B\nb\n\n".len() as u64);
        assert!(mc_vfs::caps(&root).write);
    }

    #[test]
    fn f5_розділу_з_підрозділами_один_файл_без_номера() {
        let (_dir, doc, out) = setup();
        names(&md(local(&doc), ""));
        let options = Options { preserve: true, ..Options::default() };
        let ran = run_vfs(vec![md(local(&doc), "01 One"), md(local(&doc), "02 Two.md")], local(&out), Mode::Copy, options, Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        assert_eq!(std::fs::read_to_string(out.join("One.md")).unwrap(), "# One\ntext one\n\n## A\na\n\n## B\nb\n\n");
        assert_eq!(std::fs::read_to_string(out.join("Two.md")).unwrap(), "# Two\n```\n# not a heading\n```\ntwo\n");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), DOC, "копіювання документа не чіпає");
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(out.join("One.md")).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0, "каталог розділу виходить звичайним файлом");
    }

    #[test]
    fn f8_розділу_решта_байт_у_байт() {
        let (_dir, doc, _) = setup();
        // Документ тримає панель (EN-1.4): LRU паралельних тестів його не бере.
        let _panel = mc_vfs::hold(&md(local(&doc), ""));
        names(&md(local(&doc), ""));
        let ran = delete(vec![md(local(&doc), "01 One/01 A.md"), md(local(&doc), "02 Two.md")]);
        assert!(ran.failed.is_empty(), "{ran:?}");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "intro\n\n# One\ntext one\n\n## B\nb\n\n");
        // Після запису — індекс заново (MD-9.3).
        assert_eq!(names(&md(local(&doc), "01 One")), ["00.md", "01 B.md"]);
    }

    #[test]
    fn f6_копія_і_вирізання_одним_записом() {
        let (_dir, doc, out) = setup();
        // Документ тримає панель (EN-1.4): LRU паралельних тестів його не бере.
        let _panel = mc_vfs::hold(&md(local(&doc), ""));
        names(&md(local(&doc), ""));
        let ran = run_vfs(vec![md(local(&doc), "00.md"), md(local(&doc), "01 One")], local(&out), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        assert_eq!(std::fs::read_to_string(out.join("00.md")).unwrap(), "intro\n\n");
        assert!(out.join("One.md").exists());
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# Two\n```\n# not a heading\n```\ntwo\n");
    }

    /// TA-2.2 (R-25): два розділи з однаковою назвою дають одне ім'я цілі —
    /// друге не переписує першої копії, і Move вирізає з документа лише
    /// перенесений розділ.
    #[test]
    fn f6_розділів_з_однаковою_назвою_вирізає_лише_перенесене() {
        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("notes.md");
        std::fs::write(&doc, "# One\n## Example\na\n\n## Example\nb\n").unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        // Документ тримає панель (EN-1.4): LRU паралельних тестів його не бере.
        let _panel = mc_vfs::hold(&md(local(&doc), ""));
        assert_eq!(names(&md(local(&doc), "01 One")), ["00.md", "01 Example.md", "02 Example.md"]);
        let ran = run_vfs(vec![md(local(&doc), "01 One/01 Example.md"), md(local(&doc), "01 One/02 Example.md")], local(&out), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.iter().any(|e| e.starts_with("Will not overwrite just-created")), "{ran:?}");
        assert_eq!(std::fs::read_to_string(out.join("Example.md")).unwrap(), "## Example\na\n\n");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "# One\n## Example\nb\n", "лишився неперенесений розділ");
    }

    /// SPEC section-write SW-2.1 (R-23): перевірка непорожнього каталогу
    /// перед F8 читає знімок, а не документ, яким він став: змінений ззовні
    /// документ не вирізається.
    #[test]
    fn f8_каталогу_розділу_після_зміни_ззовні() {
        let (_dir, doc, _) = setup();
        let root = md(local(&doc), "");
        let _panel = mc_vfs::hold(&root);
        mc_vfs::block_on(mc_vfs::read_dir_shown(&root)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let changed = DOC.replace("## A\na\n", "## A\na\nдописано зовні\n");
        std::fs::write(&doc, &changed).unwrap();
        let ran = delete(vec![md(local(&doc), "01 One")]);
        assert!(ran.errors.iter().any(|e| e.contains("Document has changed")), "{ran:?}");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), changed);
    }

    /// I-12.6, TA-5.1 (R-402): Move, перерваний на наступному пункті, вирізає
    /// з документа вже перенесений розділ — його нема і в документі, і в цілі
    /// водночас.
    #[test]
    fn перерваний_move_вирізає_перенесений_розділ() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let (dir, doc, out) = setup();
        // Документ тримає панель (EN-1.4): LRU паралельних тестів його не бере.
        let _panel = mc_vfs::hold(&md(local(&doc), ""));
        names(&md(local(&doc), ""));
        // Другий пункт — файл з іншої ФС, який не читається: Move копіює його
        // й падає на читанні, а людина відповідає Abort.
        let Ok(shm) = tempfile::tempdir_in("/dev/shm") else { return };
        if std::fs::metadata(shm.path()).unwrap().dev() == std::fs::metadata(dir.path()).unwrap().dev() {
            return;
        }
        let locked = shm.path().join("locked");
        std::fs::write(&locked, "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&locked).is_ok() {
            return;
        }
        let ran = run_vfs(vec![md(local(&doc), "02 Two.md"), local(&locked)], local(&out), Mode::Move, Options::default(), Overwrite::Yes, OnError::Abort, None);
        assert!(ran.aborted, "{ran:?}");
        assert!(out.join("Two.md").exists());
        assert!(!std::fs::read_to_string(&doc).unwrap().contains("# Two"), "перенесене вирізано");
    }

    #[test]
    fn f4_збереження_міняє_лише_розділ() {
        let (_dir, doc, _) = setup();
        names(&md(local(&doc), ""));
        let section = md(local(&doc), "01 One/02 B.md");
        mc_vfs::block_on(mc_vfs::write_all(&section, b"## B\nnew b".to_vec(), seen(&section))).unwrap();
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), DOC.replace("## B\nb\n\n", "## B\nnew b\n"));
    }

    #[test]
    fn змінений_іншою_програмою_документ_не_переписується() {
        let (_dir, doc, out) = setup();
        // Документ тримає панель (EN-1.4): LRU паралельних тестів його не бере.
        let _panel = mc_vfs::hold(&md(local(&doc), ""));
        names(&md(local(&doc), ""));
        let ticket = seen(&md(local(&doc), "02 Two.md"));
        let changed = DOC.replace("intro", "INTRO!");
        std::fs::write(&doc, &changed).unwrap();
        let ran = delete(vec![md(local(&doc), "02 Two.md")]);
        assert!(ran.errors.iter().any(|e| e.contains("Document has changed")), "{ran:?}");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), changed);
        // F6 перевіряє до копіювання: копії теж нема (MD-6.3).
        let ran = run_vfs(vec![md(local(&doc), "02 Two.md")], local(&out), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.errors.iter().any(|e| e.contains("Document has changed")), "{ran:?}");
        assert!(!out.join("Two.md").exists());
        let err = mc_vfs::block_on(mc_vfs::write_all(&md(local(&doc), "02 Two.md"), b"x".to_vec(), ticket)).unwrap_err();
        assert_eq!(err.to_string(), "Document has changed");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), changed);
    }

    #[test]
    fn у_документ_не_копіюється() {
        let (_dir, doc, out) = setup();
        std::fs::write(out.join("x.md"), "# X\n").unwrap();
        names(&md(local(&doc), ""));
        let ran = run_vfs(vec![local(&out.join("x.md"))], md(local(&doc), ""), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(!ran.errors.is_empty(), "{ran:?}");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), DOC);
    }

    #[test]
    fn документ_в_архіві_лише_для_читання() {
        let (dir, doc, out) = setup();
        let archive = dir.path().join("a.tar");
        let made = std::process::Command::new("tar").arg("-cf").arg(&archive).arg("-C").arg(dir.path()).arg("spec.md").status().unwrap();
        assert!(made.success());
        let file = VfsPath::Archive { file: Box::new(local(&archive)), inner: "spec.md".into() };
        let root = md(file.clone(), "");
        assert_eq!(names(&root), ["00.md", "01 One", "02 Two.md"]);
        assert!(!mc_vfs::caps(&root).write);
        let ran = run_vfs(vec![md(file.clone(), "01 One")], local(&out), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        assert!(out.join("One.md").exists());
        let ran = delete(vec![md(file.clone(), "02 Two.md")]);
        assert!(!ran.failed.is_empty(), "{ran:?}");
        let section = md(file, "02 Two.md");
        assert!(mc_vfs::block_on(mc_vfs::write_all(&section, b"x".to_vec(), seen(&section))).is_err());
        let _ = doc;
    }

    #[test]
    fn документ_на_sftp() {
        let Some(server) = super::providers::shared_server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let doc = dir.path().join("spec.md");
        std::fs::write(&doc, DOC).unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let file = VfsPath::Sftp { server, path: doc.to_string_lossy().into_owned() };
        assert_eq!(names(&md(file.clone(), "")), ["00.md", "01 One", "02 Two.md"]);
        let ran = run_vfs(vec![md(file.clone(), "01 One")], local(&out), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        assert!(ran.failed.is_empty(), "{ran:?}");
        assert!(out.join("One.md").exists());
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "intro\n\n# Two\n```\n# not a heading\n```\ntwo\n");
    }
}

/// Особливі місця — не гілки рушія (OP-8.5): розділ документа Markdown
/// (гачки провайдера) і дерево на сервері (`ItemKind::ServerCopy`, маршрут
/// плану) проходять той самий головний цикл, з тим самим ходом, що й
/// звичайний файл.
mod one_loop {
    use super::*;
    use crate::OnError;
    use mc_vfs::VfsPath;

    /// Хід одного головного циклу: один `Total` і один `TotalBytes`, кожен
    /// пункт плану — рівно один `Item`, останній `done` — це `Total`,
    /// перенесені байти — це `TotalBytes`, помилок нема.
    fn one_loop(ran: &Ran, items: usize) {
        assert!(ran.failed.is_empty() && ran.errors.is_empty(), "{ran:?}");
        let totals: Vec<usize> = ran.events.iter().filter_map(|event| if let Progress::Total(n) = event { Some(*n) } else { None }).collect();
        let bytes: Vec<u64> = ran.events.iter().filter_map(|event| if let Progress::TotalBytes(n) = event { Some(*n) } else { None }).collect();
        let done: Vec<usize> = ran.events.iter().filter_map(|event| if let Progress::Item { done, .. } = event { Some(*done) } else { None }).collect();
        let overall = ran.events.iter().filter_map(|event| if let Progress::Bytes { overall, .. } = event { Some(*overall) } else { None }).max().unwrap_or(0);
        assert_eq!(totals.len(), 1, "{:?}", ran.events);
        assert_eq!(bytes.len(), 1, "{:?}", ran.events);
        assert_eq!(done.len(), items, "{:?}", ran.events);
        assert!(done.windows(2).all(|pair| pair[0] < pair[1]), "{:?}", ran.events);
        assert_eq!(done.last().copied(), Some(totals[0]), "{:?}", ran.events);
        assert_eq!(overall, bytes[0], "{:?}", ran.events);
        assert!(matches!(ran.events.last(), Some(Progress::Finished { errors: 0, .. })), "{:?}", ran.events);
    }

    #[test]
    fn розділ_і_дерево_на_сервері_одним_циклом() {
        // Розділи документа: каталог розділу й розділ — два пункти плану,
        // по файлу кожен; Move вирізає обидва одним записом документа.
        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("spec.md");
        let text = "intro\n\n# One\none\n\n## A\na\n\n# Two\ntwo\n";
        std::fs::write(&doc, text).unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let md = |inner: &str| VfsPath::Markdown { file: Box::new(local(&doc)), inner: inner.into() };
        let _panel = mc_vfs::hold(&md(""));
        mc_vfs::block_on(mc_vfs::read_dir(&md(""))).unwrap();
        let ran = run_vfs(vec![md("01 One"), md("02 Two.md")], local(&out), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        one_loop(&ran, 2);
        assert_eq!(std::fs::read_to_string(out.join("One.md")).unwrap(), "# One\none\n\n## A\na\n\n");
        assert_eq!(std::fs::read_to_string(out.join("Two.md")).unwrap(), "# Two\ntwo\n");
        assert_eq!(std::fs::read_to_string(&doc).unwrap(), "intro\n\n");

        // Дерево на тому самому сервері SFTP — один пункт плану на всі
        // записи дерева: Copy (`cp -R`) і Move (`mv`).
        let Some(server) = super::providers::shared_server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let src = dir.path().join("tree");
        super::providers::tree(&src);
        let there = dir.path().join("there");
        std::fs::create_dir_all(&there).unwrap();
        let sftp = |path: &std::path::Path| super::providers::sftp(&server, path);
        let ran = run_vfs(vec![sftp(&src)], sftp(&there), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        one_loop(&ran, 1);
        assert!(there.join("tree/sub/b.txt").exists());
        let moved = dir.path().join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        let ran = run_vfs(vec![sftp(&src)], sftp(&moved), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        one_loop(&ran, 1);
        assert!(moved.join("tree/sub/b.txt").exists() && !src.exists());

        // Move між файловими системами сервера: перейменування не виходить
        // (EXDEV), і дерево йде маршрутом плану `ServerCopy` з
        // `Outcome::Moved` (`mv` на сервері), а не перейменуванням
        // (OP-10.4).
        use std::os::unix::fs::MetadataExt as _;
        let Ok(shm) = tempfile::tempdir_in("/dev/shm") else { return };
        if std::fs::metadata(shm.path()).unwrap().dev() == std::fs::metadata(dir.path()).unwrap().dev() {
            return;
        }
        let far = shm.path().join("tree");
        super::providers::tree(&far);
        let across = dir.path().join("across");
        std::fs::create_dir_all(&across).unwrap();
        let ran = run_vfs(vec![sftp(&far)], sftp(&across), Mode::Move, Options::default(), Overwrite::Yes, OnError::Skip, None);
        one_loop(&ran, 1);
        assert!(ran.failed.is_empty(), "{ran:?}");
        assert!(across.join("tree/sub/b.txt").exists() && !far.exists(), "дерево перенесено між ФС");
    }
}

/// Звіт передачі й керування на маршрутах (SPEC §41.5).
mod transfer {
    use super::*;
    use crate::OnError;

    #[test]
    fn архів_skip_посеред_файла_без_помилки() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big"), vec![5u8; 8 << 20]).unwrap();
        let archive = dir.path().join("a.tar");
        let made = std::process::Command::new("tar").arg("-cf").arg(&archive).arg("-C").arg(dir.path()).arg("big").status().unwrap();
        assert!(made.success());
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let source = mc_vfs::VfsPath::Archive { file: Box::new(local(&archive)), inner: "big".into() };
        let ran = run_vfs(vec![source], local(&out), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.skip()));
        assert!(ran.errors.is_empty() && ran.failed.is_empty(), "{ran:?}");
        assert!(!out.join("big").exists(), "частковий файл прибрано");
    }

    #[test]
    fn архів_abort_посеред_файла() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big"), vec![5u8; 8 << 20]).unwrap();
        let archive = dir.path().join("a.tar");
        let made = std::process::Command::new("tar").arg("-cf").arg(&archive).arg("-C").arg(dir.path()).arg("big").status().unwrap();
        assert!(made.success());
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let source = mc_vfs::VfsPath::Archive { file: Box::new(local(&archive)), inner: "big".into() };
        let ran = run_vfs(vec![source], local(&out), Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, Some(|cancel| cancel.cancel()));
        assert!(ran.errors.is_empty() && ran.failed.is_empty(), "{ran:?}");
        assert!(!out.join("big").exists());
    }

    #[test]
    fn sftp_ціль_без_прав_називає_ціль() {
        let Some(server) = super::providers::shared_server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let (src, dst) = (dir.path().join("f"), dir.path().join("locked"));
        std::fs::write(&src, b"data").unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o555)).unwrap();
        let target = mc_vfs::VfsPath::Sftp { server, path: dst.to_string_lossy().into_owned() };
        let ran = run_vfs(vec![local(&src)], target, Mode::Copy, Options::default(), Overwrite::Yes, OnError::Skip, None);
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).unwrap();
        let expected = format!("Cannot create target file\n{}", dst.join("f").display());
        assert!(ran.errors.iter().any(|e| e.contains("Cannot create target file") && e.contains(&dst.join("f").to_string_lossy().into_owned())), "{expected}: {ran:?}");
    }

    /// 261006 #84, 261008 #12: Suspend на SFTP не займає робочих потоків —
    /// дві призупинені передачі, а метадані того самого сервера відповідають.
    #[test]
    fn sftp_пауза_не_займає_потоків() {
        let Some(server) = super::providers::shared_server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let mut controls = Vec::new();
        let mut threads = Vec::new();
        for index in 0..2 {
            let src = dir.path().join(format!("big{index}"));
            std::fs::write(&src, vec![1u8; 16 << 20]).unwrap();
            let target = mc_vfs::VfsPath::Sftp { server: server.clone(), path: dir.path().join(format!("copy{index}")).to_string_lossy().into_owned() };
            let control = Cancel::new();
            control.set_suspended(true);
            controls.push(control.clone());
            threads.push(std::thread::spawn(move || {
                let transfer = mc_vfs::Transfer::new(std::sync::Arc::new(|_| {}), control);
                futures::executor::block_on(mc_vfs::copy_file(&local(&src), &target, mc_vfs::WriteMode::Replace, mc_vfs::TransferOptions::default(), &transfer))
            }));
        }
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let probe = mc_vfs::VfsPath::Sftp { server, path: dir.path().to_string_lossy().into_owned() };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(futures::executor::block_on(mc_vfs::metadata(&probe, true)).is_ok());
        });
        let answered = rx.recv_timeout(std::time::Duration::from_secs(5));
        for control in &controls {
            control.cancel();
        }
        for thread in threads {
            let result = thread.join().unwrap();
            assert!(matches!(result, Err(ref err) if err.error == mc_vfs::VfsError::Cancelled), "{result:?}");
        }
        assert_eq!(answered, Ok(true), "сервер відповідає, поки дві передачі на паузі");
    }
}

/// Порівняння вмісту для Compare directories, Thorough (OP-8.1).
mod compare {
    use std::ffi::OsString;

    use futures::StreamExt as _;
    use mc_vfs::VfsPath;

    use crate::{Cancel, Compared, Progress};

    fn pair(dir: &std::path::Path, name: &str, a: &[u8], b: &[u8]) {
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        std::fs::write(dir.join("a").join(name), a).unwrap();
        std::fs::write(dir.join("b").join(name), b).unwrap();
    }

    fn items(names: &[(&str, u64)]) -> Vec<(OsString, u64)> {
        names.iter().map(|(name, size)| (OsString::from(name), *size)).collect()
    }

    fn sides(root: &std::path::Path) -> (VfsPath, VfsPath) {
        (VfsPath::Local(root.join("a")), VfsPath::Local(root.join("b")))
    }

    /// Однаковий розмір, різний вміст — у другому шматку (шматок — 1 МіБ) і
    /// в самому кінці, за кількома шматками (OP-10.4); нечитаний бік —
    /// «різні», як `compare_files`.
    #[test]
    fn різний_вміст_того_самого_розміру() {
        let dir = tempfile::tempdir().unwrap();
        const SIZE: usize = 2_621_440;
        let big = vec![7u8; SIZE];
        let mut other = big.clone();
        *other.last_mut().unwrap() = 8;
        let mut second = big.clone();
        second[1_500_000] = 9;
        pair(dir.path(), "same", &big, &big);
        pair(dir.path(), "tail", &big, &other);
        pair(dir.path(), "second", &big, &second);
        pair(dir.path(), "gone", b"xy", b"xy");
        std::fs::remove_file(dir.path().join("b/gone")).unwrap();
        let (left, right) = sides(dir.path());
        let (progress, mut events) = futures::channel::mpsc::unbounded();
        let compared = futures::executor::block_on(crate::compare(
            left,
            right,
            items(&[("same", SIZE as u64), ("tail", SIZE as u64), ("second", SIZE as u64), ("gone", 2)]),
            Cancel::new(),
            progress,
        ));
        assert_eq!(compared, Compared::Done(vec![OsString::from("tail"), OsString::from("second"), OsString::from("gone")]));
        let events: Vec<Progress> = futures::executor::block_on(events.by_ref().collect());
        assert!(matches!(events.first(), Some(Progress::Total(4))), "{events:?}");
        assert!(matches!(events.get(1), Some(Progress::TotalBytes(total)) if *total == 3 * SIZE as u64 + 2), "{events:?}");
        assert!(events.iter().any(|e| matches!(e, Progress::Item { done: 4, .. })), "{events:?}");
    }

    /// Великий файл: Abort посеред нього — порівняння кінчається без
    /// підсумку; Skip — пара «різна», далі наступна.
    #[test]
    fn abort_і_skip_посеред_великого_файла() {
        let dir = tempfile::tempdir().unwrap();
        pair(dir.path(), "small", b"x", b"x");
        let size: u64 = 1 << 30;
        for side in ["a", "b"] {
            // Розріджений — створюється миттю, читається нулями.
            std::fs::File::create(dir.path().join(side).join("big")).unwrap().set_len(size).unwrap();
        }
        for skip in [false, true] {
            let (left, right) = sides(dir.path());
            let (progress, mut events) = futures::channel::mpsc::unbounded();
            let cancel = Cancel::new();
            let work = std::thread::spawn({
                let cancel = cancel.clone();
                move || futures::executor::block_on(crate::compare(left, right, items(&[("big", size), ("small", 1)]), cancel, progress))
            });
            let mut pressed = None;
            while let Some(event) = futures::executor::block_on(events.next()) {
                if let Progress::Bytes { file, .. } = event
                    && pressed.is_none()
                {
                    pressed = Some(file);
                    if skip { cancel.skip() } else { cancel.cancel() }
                }
            }
            let compared = work.join().unwrap();
            assert!(pressed.is_some_and(|file| file < size), "кнопка — посеред файла: {pressed:?}");
            if skip {
                assert_eq!(compared, Compared::Done(vec![OsString::from("big")]));
            } else {
                assert_eq!(compared, Compared::Cancelled);
            }
        }
    }

    /// Ті самі пари на SFTP (`ZMC_TEST_SFTP`): читання провайдером
    /// шматками, а не диском того, хто питає.
    #[test]
    fn sftp_і_локальний() {
        let Some(server) = super::providers::shared_server() else { return };
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        // Понад шматок (1 МіБ), різниця — у другому (OP-10.4).
        let big = vec![1u8; 2_500_000];
        let mut other = big.clone();
        other[1_600_000] = 2;
        pair(dir.path(), "same", &big, &big);
        pair(dir.path(), "diff", &big, &other);
        let left = super::providers::sftp(&server, &dir.path().join("a"));
        for right in [VfsPath::Local(dir.path().join("b")), super::providers::sftp(&server, &dir.path().join("b"))] {
            let (progress, _events) = futures::channel::mpsc::unbounded();
            let compared = futures::executor::block_on(crate::compare(
                left.clone(),
                right,
                items(&[("same", 2_500_000), ("diff", 2_500_000)]),
                Cancel::new(),
                progress,
            ));
            assert_eq!(compared, Compared::Done(vec![OsString::from("diff")]));
        }
    }
}
