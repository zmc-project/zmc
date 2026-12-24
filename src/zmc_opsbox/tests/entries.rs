//! Пункт списку сесії — `Entry` (bigjob opsbox-protocol PT-5.8–PT-5.13,
//! PT-10.5, R-135) на справжньому Opsbox: `Documents.add` і конвеєром
//! `open` чи `view` — одне очікування з позицією з `filepos`; поріг «File is
//! too large» — у самому `open`; позиція пишеться в `close` і `savePos`;
//! невідомий номер — об'єкт-відмова, закриття на якому нічого не робить.

// Тест готує файли прямим записом (bigjob place-io OP-1.4).
#![allow(clippy::disallowed_methods)]

mod common;


use mc_session::document::EntryHow;
use mc_session::{CampLink, Found, Host, Take};
use mc_textfile::FilePos;
use mc_vfs::{DocPlace, VfsError, VfsPath};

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
        let id = format!("entries-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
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

/// Два вікна того самого Opsbox: дві сесії, у кожної свій список пунктів.
fn run_two(test: impl AsyncFnOnce(Host, Host, std::path::PathBuf)) {
    let opsbox = Opsbox::new();
    let dir = opsbox.dir();
    std::fs::create_dir_all(&dir).unwrap();
    let ex = smol::LocalExecutor::new();
    smol::block_on(ex.run(async {
        let (camp, _child) = opsbox.connect(&ex).await;
        let (camp2, _child2) = opsbox.connect(&ex).await;
        let first = host(&camp).await;
        let second = camp2.take(Take::New, 2).await.unwrap().host;
        test(first, second, dir).await;
    }));
}

fn place(path: &std::path::Path) -> DocPlace {
    VfsPath::Local(path.to_path_buf()).into()
}

fn pos(line: i64) -> FilePos {
    FilePos { line, column: 2, offset: 10 * line as u64, bookmarks: vec![1, 3] }
}

/// Позиція, з якою відкривається місце `path`: пункт заново, `open`
/// конвеєром, пункт — геть.
async fn opened_pos(host: &Host, path: &std::path::Path) -> Option<FilePos> {
    let Found { object, reply } = host.documents().add(&place(path), EntryHow::Edit);
    let (opened, ..) = object.open("", 0).await.unwrap();
    reply.await.unwrap();
    object.close(false, None).await.unwrap();
    opened.pos
}

/// PT-5.9, PT-5.11: `add` і конвеєром `open` без очікування між ними — одна
/// відповідь з текстом, розміром і позицією; `close` з позицією — наступне
/// відкриття бере її; `savePos` без закриття — теж.
#[test]
fn f4_одним_очікуванням_з_позицією() {
    run(async |host, dir| {
        let file = dir.join("doc.txt");
        std::fs::write(&file, "один\nдва\n").unwrap();
        let Found { object: entry, reply } = host.documents().add(&place(&file), EntryHow::Edit);
        let opened = entry.open("", 0);
        let ((number, existed), (opened, ..)) = (reply.await.unwrap(), opened.await.unwrap());
        assert!(!existed);
        assert_eq!(opened.text, "один\nдва\n");
        assert_eq!(opened.size, "один\nдва\n".len() as u64);
        assert_eq!(opened.pos, Some(FilePos::default()), "запису ще нема — позиція на початку");
        entry.close(false, Some(&pos(7))).await.unwrap();
        assert!(host.documents().list().await.unwrap().iter().all(|info| info.entry != number), "пункт закрито");
        assert_eq!(opened_pos(&host, &file).await, Some(pos(7)), "позиція з `close`");
        let Found { object: entry, reply } = host.documents().add(&place(&file), EntryHow::Edit);
        reply.await.unwrap();
        entry.save_pos(&pos(12)).await;
        assert_eq!(opened_pos(&host, &file).await, Some(pos(12)), "позиція з `savePos`, пункт не закрито");
        entry.close(false, None).await.unwrap();
        assert_eq!(opened_pos(&host, &file).await, Some(pos(12)), "`close` без позиції її не чіпає");
    });
}

/// PT-5.9: `open` з порогом менше розміру — `tooLarge` з розміром, документа
/// нема; на тому самому пункті без порогу — відкрито.
#[test]
fn великий_файл_too_large() {
    run(async |host, dir| {
        let file = dir.join("big.txt");
        std::fs::write(&file, "x".repeat(5000)).unwrap();
        let Found { object: entry, reply } = host.documents().add(&place(&file), EntryHow::Edit);
        let refused = entry.open("", 4096);
        reply.await.unwrap();
        assert!(matches!(refused.await, Err(VfsError::TooLarge(5000))));
        assert!(host.documents().list().await.unwrap().iter().all(|info| !info.dirty && info.others == 0));
        let (opened, ..) = entry.open("", 0).await.unwrap();
        assert_eq!(opened.text.len(), 5000);
        entry.close(false, None).await.unwrap();
    });
}

/// PT-5.10: `add` і конвеєром `view` — файл переглядача, початок і позиція
/// одним очікуванням; сторінки — з отриманого файла.
#[test]
fn f3_одним_очікуванням() {
    run(async |host, dir| {
        let file = dir.join("view.txt");
        std::fs::write(&file, "рядок\n".repeat(100)).unwrap();
        let Found { object: entry, reply } = host.documents().add(&place(&file), EntryHow::View);
        entry.close(false, Some(&pos(30))).await.unwrap();
        reply.await.unwrap();
        let Found { object: entry, reply } = host.documents().add(&place(&file), EntryHow::View);
        let Found { object: view, reply: viewed } = entry.view();
        let page = view.read(0, "рядок\n".len() as u64);
        let ((_, existed), viewed) = (reply.await.unwrap(), viewed.await.unwrap());
        assert!(!existed);
        assert_eq!(viewed.probe.size, ("рядок\n".len() * 100) as u64);
        assert_eq!(viewed.pos, Some(pos(30)));
        assert_eq!(page.await.unwrap(), "рядок\n".as_bytes().to_vec());
        // Безіменний пункт і файл, якого нема: показ без файла (`missing`,
        // SPEC instant-open FO-7.1), позиції нема.
        let Found { object: unnamed, reply } = host.documents().add(&DocPlace::Unnamed, EntryHow::Edit);
        reply.await.unwrap();
        let shown = unnamed.view().reply.await.unwrap();
        assert!(shown.probe.missing && shown.probe.head.is_empty() && shown.probe.size == 0);
        let Found { object: absent, reply } = host.documents().add(&place(&dir.join("absent.txt")), EntryHow::Edit);
        reply.await.unwrap();
        assert!(absent.view().reply.await.unwrap().probe.missing);
        absent.close(false, None).await.unwrap();
        let (opened, ..) = unnamed.open("", 0).await.unwrap();
        assert_eq!(opened.pos, None);
        unnamed.close(true, Some(&pos(3))).await.unwrap();
        entry.close(false, None).await.unwrap();
    });
}

/// PT-5.8, PT-2.15, PT-2.30: невідомий номер — об'єкт-відмова: `close`,
/// `setHow` і `savePos` нічого не роблять, `open` і `view` — `notFound`.
#[test]
fn невідомий_пункт_відмова() {
    run(async |host, dir| {
        let file = dir.join("kept.txt");
        std::fs::write(&file, "x\n").unwrap();
        let Found { object: _kept, reply } = host.documents().add(&place(&file), EntryHow::Edit);
        let (number, _) = reply.await.unwrap();
        let unknown = host.documents().entry(number + 100);
        unknown.close(true, Some(&pos(5))).await.unwrap();
        unknown.set_how(EntryHow::View).await.unwrap();
        unknown.save_pos(&pos(5)).await;
        assert!(matches!(unknown.open("", 0).await, Err(VfsError::NotFound)));
        assert!(matches!(unknown.view().reply.await, Err(VfsError::NotFound)));
        let list = host.documents().list().await.unwrap();
        assert_eq!(list.iter().map(|info| (info.entry, info.how)).collect::<Vec<_>>(), [(number, EntryHow::Edit)], "чужий пункт не зачеплено");
    });
}

/// PT-5.13, PT-2.3: пункт, знайдений за номером конвеєром (`Documents.entry`,
/// як черга звільнень після переприв'язки), — `savePos` і `close` на ньому
/// без очікування між ними в обох порядках: незалежних викликів протокол не
/// впорядковує, тож правильність тримає сам пункт — закритий пункт позиції
/// не пише, і остання позиція — з `close`.
#[test]
fn позиція_закриття_остання() {
    run(async |host, dir| {
        let file = dir.join("order.txt");
        std::fs::write(&file, "x\n").unwrap();
        for round in 0..20 {
            let Found { object: _added, reply } = host.documents().add(&place(&file), EntryHow::Edit);
            let (number, _) = reply.await.unwrap();
            let entry = host.documents().entry(number);
            let (close, save) = if round % 2 == 0 {
                let save = entry.save_pos(&pos(1000 + round));
                (entry.close(false, Some(&pos(round + 1))), save)
            } else {
                let close = entry.close(false, Some(&pos(round + 1)));
                (close, entry.save_pos(&pos(1000 + round)))
            };
            let (closed, ()) = futures::join!(close, save);
            closed.unwrap();
            assert_eq!(opened_pos(&host, &file).await, Some(pos(round + 1)), "крок {round}: позиція — з `close`");
        }
    });
}

/// Текст репліки: основа з відкриття і правки поверх неї.
fn replica_text(opened: &mc_session::document::Opened) -> text::Buffer {
    let mut buffer = text::Buffer::new_normalized(
        clock::ReplicaId::new(opened.replica),
        text::BufferId::new(opened.buffer_id).unwrap(),
        text::LineEnding::Unix,
        text::Rope::from(opened.text.as_str()),
    );
    buffer.apply_ops(opened.ops.iter().cloned());
    buffer
}

/// PT-5.12: Save As у файл, відкритий іншим пунктом без правок, — відповідь
/// запису несе репліку того документа для пункту екрана: текст, знімок і
/// об'єкт документа, правка на якому доходить до пункту іншої сесії, — без
/// окремого `open`. Пункт тієї самої сесії на тому місці знято тим самим
/// кроком (EK-1.3, SPEC save-end SE-4.1): номер — у відповіді, документ живе
/// пунктом, що перейшов.
#[test]
fn save_as_joined_зі_станом() {
    use futures::StreamExt as _;
    use mc_session::document::{Event, SaveOptions, Saved};
    run_two(async |host, other, dir| {
        let (from, to) = (dir.join("from.txt"), dir.join("to.txt"));
        std::fs::write(&from, "новий\n").unwrap();
        std::fs::write(&to, "старий\n").unwrap();
        let open = async |host: &Host, path: &std::path::Path| {
            let Found { object, reply } = host.documents().add(&place(path), EntryHow::Edit);
            let opened = object.open("", 0).await.unwrap();
            (reply.await.unwrap().0, opened)
        };
        let (a, (_, document_a, _, _)) = open(&host, &from).await;
        let (b, _opened_b) = open(&host, &to).await;
        let (c, (_, _document_c, _sender_c, mut events_c)) = open(&other, &to).await;
        let saved = document_a.save_as(&VfsPath::Local(to.clone()), 0, &SaveOptions { check_modified: true }).await.unwrap();
        assert_eq!(saved.dropped(), [b], "двійник цієї сесії знято");
        let Saved::Joined(joined) = saved else { panic!("чекали Joined, а не {saved:?}") };
        let (opened, document, _events) = joined.replica().expect("репліка в самій відповіді");
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "новий\n");
        assert_eq!(opened.state.path, place(&to));
        let mut buffer = replica_text(&opened);
        assert_eq!(buffer.text(), "новий\n", "репліка — документа, у який влився запис");
        let list = host.documents().list().await.unwrap();
        assert_eq!(list.iter().map(|info| (info.entry, info.place.clone(), info.others)).collect::<Vec<_>>(), [(a, place(&to), 1)], "на місці один пункт сесії; документ спільний із пунктом іншої сесії");
        let list = other.documents().list().await.unwrap();
        assert_eq!(list.iter().map(|info| info.entry).collect::<Vec<_>>(), [c], "іншої сесії не зачеплено");
        // Правка через об'єкт документа з відповіді доходить до пункту c:
        // документ той самий.
        let op = buffer.edit([(0..0, "+")]);
        document.edit(&[op], &[1]).await;
        loop {
            match events_c.next().await.expect("подія пункту c") {
                Event::Ops(_) => break,
                _ => continue,
            }
        }
        host.documents().entry(a).close(true, None).await.unwrap();
        other.documents().entry(c).close(true, None).await.unwrap();
    });
}

/// EK-1.3, SPEC save-end SE-4.1: Save As у файл, відкритий у цій сесії F3 без
/// буфера, — пункт, що перейшов, на місці один, а пункт перегляду знято тим
/// самим кроком; пункт іншої сесії на тому самому місці лишається.
#[test]
fn save_as_знімає_пункт_перегляду_цієї_сесії() {
    use mc_session::document::{SaveOptions, Saved};
    run_two(async |host, other, dir| {
        let (from, to) = (dir.join("from.txt"), dir.join("to.txt"));
        std::fs::write(&from, "новий\n").unwrap();
        std::fs::write(&to, "старий\n").unwrap();
        let Found { object: entry_a, reply } = host.documents().add(&place(&from), EntryHow::Edit);
        let (_, document_a, _, _) = entry_a.open("", 0).await.unwrap();
        let (a, _) = reply.await.unwrap();
        let (viewed, _) = host.documents().add(&place(&to), EntryHow::View).reply.await.unwrap();
        let (kept, _) = other.documents().add(&place(&to), EntryHow::View).reply.await.unwrap();
        let saved = document_a.save_as(&VfsPath::Local(to.clone()), 0, &SaveOptions { check_modified: true }).await.unwrap();
        assert!(matches!(saved, Saved::Saved(_)), "{saved:?}");
        assert_eq!(saved.dropped(), [viewed]);
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "новий\n");
        let list = host.documents().list().await.unwrap();
        assert_eq!(list.iter().map(|info| (info.entry, info.place.clone())).collect::<Vec<_>>(), [(a, place(&to))]);
        let list = other.documents().list().await.unwrap();
        assert_eq!(list.iter().map(|info| info.entry).collect::<Vec<_>>(), [kept]);
        // Запис на своє місце нікого не знімає.
        let saved = document_a.save(&SaveOptions { check_modified: true }).await.unwrap();
        assert!(saved.dropped().is_empty());
        host.documents().entry(a).close(true, None).await.unwrap();
    });
}

/// MD-9.3, SPEC section-write SW-1.4: F4 на розділі Markdown — правка, що
/// дописала заголовок того самого рівня, записується, а наступне збереження
/// відмовляє (і з «Save anyway»), а не пише весь текст у першу частину.
#[test]
fn f4_розділу_після_розпаду_відмовляє() {
    use mc_session::document::{SaveOptions, Saved};
    run(async |host, dir| {
        let file = dir.join("doc.md");
        std::fs::write(&file, "# A\nперший\n# B\nдругий\n").unwrap();
        let root = VfsPath::Markdown { file: Box::new(VfsPath::Local(file.clone())), inner: String::new() };
        host.panel().read_dir(&root, true).await.unwrap();
        let section = DocPlace::Path(root.join("01 A.md"));
        let Found { object: edit, reply } = host.documents().add(&section, EntryHow::Edit);
        let (opened, document, _, _) = edit.open("", 0).await.unwrap();
        let entry = reply.await.unwrap().0;
        let mut buffer = replica_text(&opened);
        let end = buffer.len();
        let op = buffer.edit([(end..end, "# Next\nще\n")]);
        document.edit(&[op], &[1]).await;
        let saved = document.save(&SaveOptions { check_modified: true }).await.unwrap();
        assert!(matches!(saved, Saved::Saved(_)), "{saved:?}");
        let split = "# A\nперший\n# Next\nще\n# B\nдругий\n";
        assert_eq!(std::fs::read_to_string(&file).unwrap(), split);
        let end = buffer.len();
        let op = buffer.edit([(end..end, "і ще\n")]);
        document.edit(&[op], &[2]).await;
        for check_modified in [true, false] {
            let refused = document.save(&SaveOptions { check_modified }).await;
            assert!(matches!(&refused, Err(VfsError::Io(text)) if text.contains("no longer where it was")), "{refused:?}");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), split, "документ не змінено");
        host.documents().entry(entry).close(true, None).await.unwrap();
    });
}

/// SPEC instant-open FO-2.7, FO-11.2: `Entry.view` файла, що має буфер у
/// таборі, — над знімком тексту буфера з незбереженою правкою, і `buffered`.
#[test]
fn показ_файла_з_буфером_над_знімком() {
    run(async |host, dir| {
        let file = dir.join("open.txt");
        std::fs::write(&file, "рядок\r\nдругий\r\n").unwrap();
        let Found { object: edit, reply } = host.documents().add(&place(&file), EntryHow::Edit);
        let (opened, document, _, _) = edit.open("", 0).await.unwrap();
        reply.await.unwrap();
        let mut buffer = replica_text(&opened);
        let op = buffer.edit([(0..0, "+")]);
        document.edit(&[op], &[1]).await;
        // Інший пункт того самого файла (F3 в іншому вікні).
        let Found { object: view, reply } = host.documents().add(&place(&file), EntryHow::View);
        reply.await.unwrap();
        let Found { object: shown, reply: viewed } = view.view();
        let viewed = viewed.await.unwrap();
        assert!(viewed.buffered, "показ — над буфером");
        let bytes = shown.read(0, 0).await.unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), "+рядок\r\nдругий\r\n", "знімок — з правкою, з переносами файла");
        assert_eq!(viewed.probe.size, "+рядок\r\nдругий\r\n".len() as u64);
        assert_eq!(viewed.codepage, "", "документ у UTF-8");
        // Частини Markdown — теж зі знімка (MR-1.3).
        let mc_markdown::Answer::Parts(parts) = shown.markdown(&mc_markdown::At::Line(0), 0, 99, 0, false).await.unwrap() else { panic!() };
        assert_eq!(parts.text.concat(), "+рядок\r\nдругий\r\n");
        view.close(false, None).await.unwrap();
        edit.close(true, None).await.unwrap();
    });
}

/// SPEC instant-open FO-2.3, FO-11.2 (B-180): знімок документа не в UTF-8
/// закодовано його сторінкою, і відповідь перегляду її називає — вікно над
/// знімком декодується нею, а не простим переглядачем.
#[test]
fn знімок_не_в_utf8_зі_сторінкою_документа() {
    run(async |host, dir| {
        let file = dir.join("cp.txt");
        // «Привіт» у CP1251.
        std::fs::write(&file, [0xCF, 0xF0, 0xE8, 0xE2, 0xB3, 0xF2, b'\n']).unwrap();
        let Found { object: edit, reply } = host.documents().add(&place(&file), EntryHow::Edit);
        edit.open("CP1251", 0).await.unwrap();
        reply.await.unwrap();
        let Found { object: view, reply } = host.documents().add(&place(&file), EntryHow::View);
        reply.await.unwrap();
        let Found { object: shown, reply: viewed } = view.view();
        let viewed = viewed.await.unwrap();
        assert!(viewed.buffered);
        assert_eq!(viewed.codepage, "CP1251");
        assert_eq!(shown.read(0, 0).await.unwrap(), vec![0xCF, 0xF0, 0xE8, 0xE2, 0xB3, 0xF2, b'\n'], "знімок — у сторінці документа");
        view.close(false, None).await.unwrap();
        edit.close(true, None).await.unwrap();
    });
}
