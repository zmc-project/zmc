//! Файл переглядача — `ViewFile` (bigjob opsbox-protocol PT-6.23, PT-6.24,
//! PT-10.5, R-134) на справжньому Opsbox: `Viewer.open` знаходить файл, а
//! сторінки, рядки й новий розмір — на знайденому; підмінений файл —
//! `changed`, що виріс на місці — той самий. Вивід команди фільтрованого
//! перегляду — `ViewFile` з `Filter.output` (PT-6.25, R-136).

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

mod common;

use std::io::Write as _;

use mc_session::{CampLink, Found, Host, Take};
use mc_vfs::{VfsError, VfsPath};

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
        let id = format!("viewer-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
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

/// Файл підмінено `mv` між сторінками — `changed` на кожному методі, а не
/// сторінки іншого файла; знайдений наново — новий уміст.
#[test]
fn підмінений_файл_changed() {
    run(async |host, dir| {
        let file = dir.join("log.txt");
        let first: Vec<u8> = (0..300_000u32).map(|i| b'a' + (i % 26) as u8).collect();
        std::fs::write(&file, &first).unwrap();
        // Сторінка конвеєром, не чекаючи відповіді знаходження.
        let Found { object: view, reply } = host.viewer().open(&local(&file));
        let page = view.read(0, mc_viewer::PAGE);
        assert_eq!(reply.await.unwrap().size, first.len() as u64);
        assert_eq!(page.await.unwrap(), first[..mc_viewer::PAGE as usize].to_vec());
        let other = dir.join("other.txt");
        std::fs::write(&other, b"second file\n").unwrap();
        std::fs::rename(&other, &file).unwrap();
        assert!(matches!(view.read(mc_viewer::PAGE, mc_viewer::PAGE).await, Err(VfsError::Changed(_))));
        assert!(matches!(view.probe().await, Err(VfsError::Changed(_))));
        assert!(matches!(view.line_of(100).await, Err(VfsError::Changed(_))));
        assert!(matches!(view.line_offset(3).await, Err(VfsError::Changed(_))));
        let options = mc_textfile::search::SearchOptions::default();
        assert!(matches!(view.search("x", &options, 0, 10, "").await, Err(VfsError::Changed(_))));
        let again = host.viewer().open(&local(&file));
        assert_eq!(again.reply.await.unwrap().head, b"second file\n".to_vec());
    });
}

/// Файл, що росте на місці, — `probe` з новим розміром, без `changed`;
/// дописане читається з того самого об'єкта.
#[test]
fn файл_росте_на_місці() {
    run(async |host, dir| {
        let file = dir.join("grow.txt");
        std::fs::write(&file, b"one\ntwo\n").unwrap();
        let Found { object: view, reply } = host.viewer().open(&local(&file));
        assert_eq!(reply.await.unwrap().size, 8);
        assert_eq!(view.line_of(8).await.unwrap(), 2);
        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"three\n").unwrap();
        let probe = view.probe().await.unwrap();
        assert_eq!(probe.size, 14);
        assert_eq!(probe.head, b"one\ntwo\nthree\n".to_vec());
        assert_eq!(view.read(8, 6).await.unwrap(), b"three\n".to_vec());
        assert_eq!(view.line_of(14).await.unwrap(), 3);
        assert_eq!(view.line_offset(3).await.unwrap(), 8);
    });
}

/// Частини документа Markdown (bigjob markdown-render MR-4.4): навколо місця,
/// заголовок за slug, версія за текстом — переписаний на місці файл дає нову,
/// той самий текст — ту саму; підмінений — `changed`; не UTF-8 — `Plain`.
#[test]
fn частини_markdown() {
    use mc_markdown::{Answer, At};
    run(async |host, dir| {
        let file = dir.join("doc.md");
        let first = "# One\n\ntext\n\n## Two\n\n[a]: /1\n";
        std::fs::write(&file, first).unwrap();
        let Found { object: view, reply } = host.viewer().open(&local(&file));
        // Конвеєром, не чекаючи відповіді знаходження.
        let asked = view.markdown(&At::Line(2), 0, 0, 0, false);
        reply.await.unwrap();
        let Answer::Parts(parts) = asked.await.unwrap() else { panic!() };
        assert_eq!((parts.line, parts.first_line, parts.lines, parts.text), (2, 2, 8, vec!["text\n\n".to_string()]));
        assert_eq!(parts.definitions, "[a]: /1\n");
        let Answer::Parts(two) = view.markdown(&At::Heading("two".into()), 99, 0, parts.version, false).await.unwrap() else { panic!() };
        assert_eq!((two.line, two.first_line, two.version, two.definitions.as_str()), (4, 0, parts.version, ""));
        assert_eq!(view.markdown(&At::Heading("no".into()), 0, 0, 0, false).await.unwrap(), Answer::NoSuchPlace);
        // Той самий файл переписано на місці: версія нова, тоді знову колишня.
        std::fs::write(&file, "new\n\ntext\n").unwrap();
        let Answer::Parts(new) = view.markdown(&At::Line(0), 0, 99, parts.version, false).await.unwrap() else { panic!() };
        assert_ne!(new.version, parts.version);
        assert_eq!(new.text.concat(), "new\n\ntext\n");
        std::fs::write(&file, first).unwrap();
        let Answer::Parts(back) = view.markdown(&At::Line(0), 0, 0, 0, true).await.unwrap() else { panic!() };
        assert_eq!(back.version, parts.version);
        std::fs::write(&file, b"\xff\xfe").unwrap();
        assert_eq!(view.markdown(&At::Line(0), 0, 0, 0, false).await.unwrap(), Answer::Plain);
        let other = dir.join("other.md");
        std::fs::write(&other, b"other\n").unwrap();
        std::fs::rename(&other, &file).unwrap();
        assert!(matches!(view.markdown(&At::Line(0), 0, 0, 0, false).await, Err(VfsError::Changed(_))));
    });
}

/// Файл не відкрився — кожен метод об'єкта-відмови відповідає тією самою
/// помилкою (PT-2.30).
#[test]
fn відмова_відкриття() {
    run(async |host, dir| {
        let Found { object: view, reply } = host.viewer().open(&local(&dir.join("missing")));
        let read = view.read(0, 10);
        assert_eq!(reply.await.err(), Some(VfsError::NotFound));
        assert_eq!(read.await.err(), Some(VfsError::NotFound));
        assert_eq!(view.probe().await.err(), Some(VfsError::NotFound));
        assert_eq!(view.line_of(1).await.err(), Some(VfsError::NotFound));
        // Каталог — не звичайний файл (`mcview_load`).
        let dir_view = host.viewer().open(&local(&dir));
        assert_eq!(dir_view.reply.await.err(), Some(VfsError::Unsupported));
        assert_eq!(dir_view.object.read(0, 1).await.err(), Some(VfsError::Unsupported));
    });
}

/// R-136, PT-6.25: `runFiltered` і конвеєром `output` на його `Filter`, без
/// очікування між ними; сторінки виводу читаються з того самого `ViewFile`
/// на кожне `grew`. `getFilter` невідомого номера — `forget` нічого не
/// робить, `output` — `notFound`; `forget` на `getFilter` своєї — команди й
/// файла виводу нема. Команда, що не запустилась, — об'єкт-відмова з тією
/// самою помилкою.
#[test]
fn вивід_фільтра_з_view_file() {
    run(async |host, dir| {
        use futures::StreamExt as _;
        use mc_session::launch::{FilterEnd, FilterEvent};
        let (events, mut received) = futures::channel::mpsc::unbounded();
        let Found { object: filter, reply } = host.viewer().run_filtered("for i in 1 2 3; do echo line$i; sleep 0.3; done", &dir, &[], events);
        let Found { object: output, reply: probe } = filter.output();
        let id = reply.await.unwrap();
        probe.await.unwrap();
        let expected = b"line1\nline2\nline3\n";
        let watched = async {
            let mut pages = 0;
            while let Some(event) = received.next().await {
                match event {
                    FilterEvent::Grew(size) => {
                        let page = output.read(0, size).await.unwrap();
                        assert_eq!(page.len() as u64, size, "сторінка до розміру з `grew`");
                        assert!(expected.starts_with(&page), "{page:?}");
                        pages += 1;
                    }
                    FilterEvent::Finished { end, .. } => return Some((end, pages)),
                }
            }
            None
        };
        let timeout = async {
            smol::Timer::after(std::time::Duration::from_secs(10)).await;
            None
        };
        let (end, pages) = smol::future::or(watched, timeout).await.expect("кінець команди");
        assert_eq!(end, FilterEnd::Exited(0));
        assert!(pages >= 1);
        assert_eq!(output.read(0, 0).await.unwrap(), expected.to_vec());
        // Невідомий номер — відмова: `forget` мовчить, `output` — `notFound`.
        let unknown = host.viewer().get_filter(id + 100);
        unknown.forget().await.unwrap();
        assert_eq!(unknown.output().reply.await.err(), Some(VfsError::NotFound));
        // Своя за номером: `forget` — команди й файла виводу нема.
        host.viewer().get_filter(id).forget().await.unwrap();
        assert_eq!(filter.output().reply.await.err(), Some(VfsError::NotFound));
        assert_eq!(output.read(0, 0).await.err(), Some(VfsError::NotFound));
        // Не запустилась (каталогу нема) — та сама помилка на `output`.
        let (events, _received) = futures::channel::mpsc::unbounded();
        let Found { object: refused, reply } = host.viewer().run_filtered("true", &dir.join("missing"), &[], events);
        let err = reply.await.err();
        assert!(err.is_some());
        assert_eq!(refused.output().reply.await.err(), err);
        refused.forget().await.unwrap();
    });
}
