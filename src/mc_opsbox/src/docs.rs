//! Документи редактора (P-6.3). Основна копія кожного відкритого файла — тут:
//! буфер крейта `text` (репліка 0). Кожне відкриття в Pult — окрема репліка
//! з власним номером; її правки приходять операціями, застосовуються до
//! основної копії й розсилаються іншим реплікам того самого файла. Запис на
//! диск — тут же, з основної копії. Історію Undo й чернетку веде журнал
//! документа (`journal`, bigjob doc-journal): кожна правка — на диск одразу,
//! чернетка мусить пережити падіння саме тоді, коли Pult відключений (PRD §11).
//!
//! Будова (DR-439): документ (`doc`) тримає вміст і порядок, реєстр
//! (`registry`) — «одне місце — один документ» і життя документа за
//! прив'язками пунктів, репліка (`replica`) — ручку вікна на документ, пункт
//! і список сесії (`entry`) — що відкрито в сесії. Поля кожного недосяжні
//! поза його модулем.

mod doc;
mod entry;
mod registry;
mod replica;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use uuid::Uuid;

use clock::ReplicaId;
use mc_textfile::{Charset, Reading, TextFormat};
use mc_vfs::{DocPlace, Stamp, VfsError, VfsPath};
use text::BufferId;

use crate::journal::{self, Journal};
use crate::server::spawn_local;
use crate::vfs_calls::{blocking, cancellable};
use doc::{Doc, Place, journal_format};
use entry::{DocsHubImpl, SessionList, restore_lists};
use registry::{Docs, drafts_opened, drafts_ready};

/// Відбиток файла на хості (TS-7.1): час зміни з наносекундами, де
/// провайдер їх дає, і розмір; `None` — файла нема. Чужа зміна на `ops://` в
/// ту саму секунду, що й наш запис, теж помітна.
fn stamp_of(path: &VfsPath) -> Option<Stamp> {
    mc_vfs::block_on(mc_vfs::metadata(path, true)).ok().map(|meta| Stamp::of(&meta))
}

/// Дії з файлом чернетки — у черзі чернеток (`draft_io`).
fn draft_sink() -> journal::DiskSink {
    Rc::new(|disk: journal::Disk| spawn_local(draft_io(move || disk.run())))
}

/// Чернетки валізи: `$XDG_STATE_HOME/zmc/drafts/<ключ валізи>/` (P-6.3),
/// ключ — UUID валізи чи `none`. Файл чернетки — `<номер документа>.draft`
/// (`journal`).
#[derive(Clone)]
pub struct Drafts {
    dir: PathBuf,
}

fn drafts_base() -> PathBuf {
    crate::paths::state_dir().join("drafts")
}

impl Drafts {
    pub fn of(valise: &str) -> Self {
        Drafts { dir: drafts_base().join(valise) }
    }

    /// Чернетки всіх валіз.
    fn all() -> Vec<Self> {
        let Ok(entries) = std::fs::read_dir(drafts_base()) else {
            return Vec::new();
        };
        entries.flatten().map(|entry| Drafts { dir: entry.path() }).collect()
    }

    fn dir(&self) -> PathBuf {
        self.dir.clone()
    }

    /// Файли чернеток документів.
    fn files(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|ext| ext == journal::DRAFT_EXT)).collect()
    }
}

/// Дії з чернетками — однією чергою в одному потоці, по порядку: запис,
/// прибирання й читання при відкритті не обганяють одне одного. Інакше
/// «прибрати» чистого документа, відкритого щойно знову, виконувалось би після
/// запису чернетки, що йшов раніше, і чернетка губилась.
pub(crate) fn draft_io<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> impl std::future::Future<Output = T> {
    let (tx, rx) = futures::channel::oneshot::channel();
    draft_job(move || {
        let _ = tx.send(job());
    });
    async move { rx.await.expect("draft queue") }
}

/// Завдання в черзі чернеток без відповіді: файли сесій (bigjob screen-cache
/// EK-5.3) ідуть тією самою чергою, що й чернетки.
pub(crate) fn draft_job(job: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let _ = std::thread::Builder::new().name("opsbox-drafts".into()).spawn(move || {
            for job in rx {
                job();
            }
        });
        tx
    });
    let _ = queue.send(Box::new(job));
}

/// Старт потоку документів (DJ-4.2, bigjob screen-cache EK-5.4): чернетки
/// всіх валіз відкриваються документами без звернення до файла, а списки
/// сесій з диска стають на місце — пункт із номером документа чернетки стає
/// в нього одразу, тож лічильник змінених документів правильний з першої
/// миті. Чернеток без пункту тут уже нема: їх зібрала в сесію `persist`.
fn start_drafts(docs: Rc<RefCell<Docs>>, saved: HashMap<u64, crate::persist::FilesFile>) {
    spawn_local(async move {
        let found = draft_io(move || Drafts::all().into_iter().map(|drafts| drafts.files()).collect::<Vec<_>>()).await;
        for files in found {
            for file in files {
                match Journal::recover(&file, draft_sink()) {
                    Some(recovered) => {
                        if let Some(doc) = from_draft(&docs, recovered) {
                            // Стеження й утримання — для будь-якого місця,
                            // як у `find_or_load`: розділ `.md` тримає свій
                            // документ (B-142).
                            Docs::register(&docs, &Rc::new(RefCell::new(doc)));
                        }
                    }
                    None => log::warn!("draft {}: cannot read", file.display()),
                }
            }
        }
        restore_lists(&docs, saved);
        drafts_opened(&docs);
    });
}

/// Документ із чернетки (DJ-4.2): текст, формат, відбиток і історія — з
/// неї, файл не читається. Буфер: основа порожня, текст вставляє одна
/// правка Opsbox, тож `saved` — порожня версія і документ у Pult змінений.
fn from_draft(docs: &Rc<RefCell<Docs>>, recovered: journal::Recovered) -> Option<Doc> {
    let journal::Recovered { journal, text } = recovered;
    let place = match journal.place().as_str() {
        "" => DocPlace::Unnamed,
        stored => DocPlace::Path(VfsPath::parse_stored(stored)?),
    };
    let format = journal.format().clone();
    // Сторінку, якої iconv уже не знає, чернетка не губить: текст у ній уже
    // розшифровано, а запис піде в UTF-8 — про це журнал.
    let charset = Charset::named(&format.charset).unwrap_or_else(|err| {
        log::warn!("draft {}: {err}", journal.place().as_str());
        None
    });
    let format = TextFormat { charset, ..TextFormat::default().with_line_breaks(format.breaks) };
    let id = docs.borrow_mut().next_buffer();
    let mut buffer = text::Buffer::new_normalized(ReplicaId::LOCAL, BufferId::new(id).ok()?, format.line_ending, text::Rope::new());
    let saved = buffer.version();
    buffer.edit([(0..0, text.as_str())]);
    let stamp = journal.stamp();
    // Текст файла на момент читання невідомий: основа зведення трьома
    // сторонами порожня — зміна на диску не зводиться, і F2 спитає «modified
    // in the meantime».
    Some(Doc::new(Place::assumed(place), buffer, saved, format, stamp, String::new(), journal))
}

/// Читає файл у новий документ; номер — `id`, а нема — новий.
///
/// Декодування й буфер — теж у пулі, а не тут: потік документів один на всі
/// сесії, і великий файл спинив би в ньому всі документи й саме закриття
/// свого екрана (FO-7.8). Кинуте майбутнє спиняє роботу між кроками.
async fn load(docs: &Rc<RefCell<Docs>>, drafts: Drafts, path: DocPlace, fallback: Option<Charset>, id: Option<Uuid>) -> Result<Doc, VfsError> {
    let read_path = path.clone();
    let buffer_id = BufferId::new(docs.borrow_mut().next_buffer()).map_err(|err| VfsError::Io(err.to_string()))?;
    let (place, stamp, text, format, buffer) = cancellable(move |transfer| {
        let place = Place::probe(read_path.clone());
        let (bytes, stamp) = match &read_path {
            // Файл без імені — порожній документ; запишеться в Save As.
            DocPlace::Unnamed => (Vec::new(), None),
            DocPlace::Path(other) => {
                let stamp = stamp_of(other);
                match mc_vfs::block_on(mc_vfs::read_all_under(other, transfer)) {
                    Ok(bytes) => (bytes, stamp),
                    Err(VfsError::NotFound) => (Vec::new(), None),
                    Err(err) => return Err(err),
                }
            }
        };
        transfer.control.check_blocking()?;
        let (text, format) = mc_textfile::decode(bytes, Reading::Detect(fallback.as_ref())).map_err(VfsError::Io)?.into_parts();
        transfer.control.check_blocking()?;
        let buffer = text::Buffer::new_normalized(ReplicaId::LOCAL, buffer_id, format.line_ending, text::Rope::from(text.as_str()));
        Ok((place, stamp, text, format, buffer))
    })
    .await?;
    let saved = buffer.version();
    let journal = Journal::new(id.unwrap_or_else(Uuid::new_v4), path.stored(), journal_format(&format), stamp, drafts.dir(), draft_sink());
    Ok(Doc::new(place, buffer, saved, format, stamp, text, journal))
}

/// Стеження за файлом документа й утримання його місця: змінений на диску
/// файл перечитується (`reload`).
fn watch_file(doc: &Rc<RefCell<Doc>>) {
    let guard = file_guard(doc);
    let hold = match doc.borrow().path() {
        DocPlace::Path(path) => Some(mc_vfs::hold(path)),
        _ => None,
    };
    doc.borrow_mut().set_watch(guard, hold);
}

/// Стеження за локальним файлом документа. Кінець стеження каталогу
/// (каталог видалили й створили наново, `git checkout`) — документ ставить
/// його наново за своїм шляхом, щойно каталог є, і перечитує файл (SO-6.1,
/// doc-queue DQ-3.1, R-38).
fn file_guard(doc: &Rc<RefCell<Doc>>) -> Option<crate::watch::Guard> {
    let DocPlace::Path(VfsPath::Local(path)) = doc.borrow().path().clone() else { return None };
    let (changed, ended) = (Rc::downgrade(doc), Rc::downgrade(doc));
    crate::watch::file(
        &path,
        move || {
            if let Some(doc) = changed.upgrade() {
                spawn_local(reload(doc));
            }
        },
        move || {
            spawn_local(rewatch(ended.clone()));
        },
    )
}

/// Стеження документа скінчилось: спроба наново раз на `REWATCH`, доки
/// документ відкритий; вдала — і перечитування.
async fn rewatch(doc: std::rc::Weak<RefCell<Doc>>) {
    loop {
        smol::Timer::after(REWATCH).await;
        let Some(doc) = doc.upgrade() else { return };
        if doc.borrow().is_closed() {
            return;
        }
        doc.borrow_mut().rewatch(None);
        let guard = file_guard(&doc);
        if guard.is_some() {
            doc.borrow_mut().rewatch(guard);
            spawn_local(reload(doc));
            return;
        }
    }
}

/// Як часто документ пробує поставити стеження наново (DQ-3.1).
const REWATCH: std::time::Duration = std::time::Duration::from_secs(2);

/// Перечитує файл, змінений на диску (`Doc::reread`). Перечитування, що не
/// декодується, — як відкриття: текст не замінюється, документ лишається
/// зміненим відносно диска (відбиток старий — запис спитає «modified in the
/// meantime»), а репліки отримують причину (OP-3.2). Хід черги запису
/// (DQ-1.1, R-15): перечитування не стартує посеред власного запису
/// документа, а відбиток звіряється вже під ходом — подія від власного
/// запису застає оновлений відбиток.
async fn reload(doc: Rc<RefCell<Doc>>) {
    let queue = doc.borrow().queue();
    let _turn = queue.turn().await;
    let (path, (known, unreadable), format) = {
        let doc = doc.borrow();
        if doc.is_closed() {
            return;
        }
        (doc.path().clone(), doc.known_stamps(), doc.format().clone())
    };
    let read = blocking(move || {
        let Some(path) = path.path() else {
            return Ok(None);
        };
        let Some(stamp) = stamp_of(path) else {
            return Ok(None);
        };
        if Some(stamp) == known || Some(stamp) == unreadable {
            return Ok(None);
        }
        let bytes = mc_vfs::block_on(mc_vfs::read_all(path))?;
        Ok(Some((mc_textfile::decode(bytes, Reading::As(&format)), stamp)))
    })
    .await;
    let Ok(Some((decoded, stamp))) = read else {
        return;
    };
    match decoded {
        Ok(decoded) => doc.borrow_mut().reread(decoded.into_parts().0, stamp),
        Err(reason) => doc.borrow_mut().unreadable(stamp, reason),
    }
}

/// Потік документів (P-11.2): документи файлів спільні для сесій табору, а
/// сесії живуть кожна у своєму потоці, тож документи й списки сесій — тут, в
/// одному місці. Потік сесії приходить кінцем пари сокетів і номером сесії
/// й говорить `DocsHub`.
pub fn start_thread(saved: HashMap<u64, crate::persist::FilesFile>) {
    let (streams, mut incoming) = futures::channel::mpsc::unbounded::<(std::os::unix::net::UnixStream, u64)>();
    crate::hub::hub().set_docs(streams);
    std::thread::Builder::new()
        .name("opsbox-docs".into())
        .spawn(move || {
            crate::server::run_thread(async move {
                use futures::StreamExt as _;
                let docs: Rc<RefCell<Docs>> = Rc::default();
                start_drafts(docs.clone(), saved);
                while let Some((stream, session)) = incoming.next().await {
                    let docs = docs.clone();
                    spawn_local(async move {
                        let Ok(stream) = smol::Async::new(stream) else {
                            return;
                        };
                        // Списки з диска стають на місце разом із чернетками.
                        drafts_ready(&docs).await;
                        let list: Rc<RefCell<SessionList>> = docs.borrow_mut().list(session);
                        let hub: mc_proto::opsbox_capnp::docs_hub::Client = capnp_rpc::new_client(DocsHubImpl { docs, session, list: list.clone() });
                        crate::server::serve_rpc(stream, hub.client, None).await;
                        // Потік сесії зник, не закривши сесії: репліки — геть,
                        // список лишається.
                        list.borrow().drop_replicas();
                    });
                }
            });
        })
        .expect("потік документів");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Change;

    /// Чернетка файла на сервері відкривається документом без з'єднання
    /// (DJ-4.2): місце не перевіряється, текст і історія — з чернетки, а
    /// документ у Pult змінений.
    #[test]
    fn draft_opens_without_server() {
        let tmp = doc::tests::temp();
        let dir = tmp.path().to_path_buf();
        let place = "sftp://nobody@unreachable.invalid/home/x.txt";
        let mut journal = Journal::new(Uuid::new_v4(), mc_vfs::Stored::read(place), journal::Format { charset: String::new(), breaks: 1 }, None, dir.clone(), Rc::new(journal::Disk::run));
        journal.edited(vec![Change { at: 0, old: String::new(), new: "draft".into() }], (8, 1), 5, || "draft".into());
        let recovered = Journal::recover(&Journal::file_of(&dir, journal.id()), Rc::new(journal::Disk::run)).unwrap();
        let docs: Rc<RefCell<Docs>> = Rc::default();
        let mut doc = from_draft(&docs, recovered).expect("документ із чернетки");
        assert_eq!(doc.path().display(), place);
        assert_eq!(doc.buffer().text(), "draft");
        assert!(doc.dirty());
        assert!(doc.view().1, "у Pult змінений");
        // Історія пережила відновлення.
        doc.undo(8, false).unwrap();
        assert_eq!(doc.buffer().text(), "");
    }
}
