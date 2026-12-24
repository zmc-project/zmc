//! Пошук файлів (§14 специфікації).
//!
//! Обхід іде у фоні, результати віддаються порціями (I-14.3), пошук
//! скасовний (F-4.9), цикли симлінків не вішають обхід (I-14.4).

use std::{
    collections::HashSet,
    io::{BufRead, Read},
    time::{Duration, Instant},
};

use futures::channel::mpsc::UnboundedSender;
use mc_vfs::Control;
use mc_vfs::{Space, VfsPath};

/// Знахідка: запис каталогу `dir` на ім'я `name`; для пошуку за вмістом —
/// ще й номер рядка зі збігом (`find_add_match`, `find.c:900`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub dir: VfsPath,
    /// Ім'я — байтами, як на диску (SPEC path-forms PF-4.1, R-10): показ —
    /// окремо, [`Hit::label`].
    pub name: std::ffi::OsString,
    pub line: Option<usize>,
    /// Знахідка — каталог (F3/F4 на ній нічого не роблять).
    pub is_dir: bool,
}

impl Hit {
    pub fn path(&self) -> VfsPath {
        self.dir.join(&self.name)
    }

    /// Рядок у списку результатів: ім'я з відступом, для вмісту —
    /// `рядок:ім'я` (`insert_file`, `search_content`).
    pub fn label(&self) -> String {
        match self.line {
            Some(line) => format!("    {line}:{}", self.name.to_string_lossy()),
            None => format!("    {}", self.name.to_string_lossy()),
        }
    }
}

/// Порція результатів або звіт про стан (F-4.6).
#[derive(Debug, Clone)]
pub enum Found {
    /// Де саме зараз шукаємо — для рядка стану.
    Scanning(VfsPath),
    Batch(Vec<Hit>),
    /// `ignored` — скільки каталогів пропущено як ігноровані.
    Finished { total: usize, ignored: usize },
    /// Пошук не почався чи обірвався (пошук у Opsbox): текст — людині.
    Failed(String),
}

#[derive(Debug, Clone)]
/// Параметри пошуку — опції діалогу `find_parameters` MC (`find.c:564`).
/// Значення за замовчуванням — ті, що `find_load_options` бере без конфігу.
pub struct Query {
    /// Звідки шукати: будь-який провайдер — диск, архів, сервер.
    pub start: VfsPath,
    /// Маска імені; порожня — усі файли.
    pub name_mask: String,
    /// Маска — шаблон shell на все ім'я (`MC_SEARCH_T_GLOB`,
    /// `is_entire_line`); інакше регулярка, що шукається будь-де в імені.
    pub shell_patterns: bool,
    pub name_case_sensitive: bool,
    pub recursive: bool,
    pub follow_symlinks: bool,
    pub skip_hidden: bool,
    /// Каталоги, куди не заходити (`find_ignore_dir_search`).
    pub ignore_dirs: Vec<String>,
    /// Що шукати у вмісті; порожнє — не шукати (F-4.4).
    pub content: String,
    pub content_regex: bool,
    pub content_case_sensitive: bool,
    pub whole_words: bool,
    pub first_hit: bool,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            start: VfsPath::Local(".".into()),
            name_mask: String::new(),
            shell_patterns: true,
            name_case_sensitive: true,
            recursive: true,
            follow_symlinks: false,
            skip_hidden: false,
            ignore_dirs: Vec::new(),
            content: String::new(),
            content_regex: false,
            content_case_sensitive: true,
            whole_words: false,
            first_hit: false,
        }
    }
}

/// Неправильна регулярка в імені чи вмісті — діалог не закривається
/// (`MSG_VALIDATE`, `find.c:506`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadRegex {
    Name,
    Content,
}

/// Зібрані з запиту перевірки імені й вмісту.
struct Matcher {
    name: NameMatch,
    content: Option<regex::bytes::Regex>,
}

enum NameMatch {
    All,
    Glob { mask: String, case_sensitive: bool },
    Regex(regex::Regex),
}

impl Query {
    /// Перевіряє регулярки заздалегідь, як `find_check_regexp`.
    pub fn validate(&self) -> Result<(), BadRegex> {
        self.matcher().map(|_| ())
    }

    fn matcher(&self) -> Result<Matcher, BadRegex> {
        let name = if self.name_mask.is_empty() {
            NameMatch::All
        } else if self.shell_patterns {
            NameMatch::Glob {
                mask: self.name_mask.clone(),
                case_sensitive: self.name_case_sensitive,
            }
        } else {
            // `.` бере й перевід рядка в імені, як в обох граматиках решти
            // масок (I-12.8, `G_REGEX_DOTALL` MC, R-79).
            let regex = regex::RegexBuilder::new(&self.name_mask)
                .case_insensitive(!self.name_case_sensitive)
                .dot_matches_new_line(true)
                .build()
                .map_err(|_| BadRegex::Name)?;
            NameMatch::Regex(regex)
        };
        let content = if self.content.is_empty() {
            None
        } else {
            let body = if self.content_regex {
                self.content.clone()
            } else {
                regex::escape(&self.content)
            };
            // Ціле слово: з обох боків не літера, не цифра і не `_`.
            let pattern = if self.whole_words {
                format!(r"(?:^|[^\w])(?:{body})(?:[^\w]|$)")
            } else {
                body
            };
            let regex = regex::bytes::RegexBuilder::new(&pattern)
                .case_insensitive(!self.content_case_sensitive)
                .build()
                .map_err(|_| BadRegex::Content)?;
            Some(regex)
        };
        Ok(Matcher { name, content })
    }

    /// `find_ignore_dir_search` (`find.c:1138`): абсолютний шлях у списку —
    /// збіг із початком шляху каталогу; відносний — будь-де між `/`.
    fn ignored(&self, dir: &VfsPath) -> bool {
        // Шлях усередині провайдера: `/proc` в ігнорованих — і на сервері.
        let dir = match dir {
            VfsPath::Local(path) => path.to_string_lossy().into_owned(),
            VfsPath::Archive { inner, .. } | VfsPath::Markdown { inner, .. } => format!("/{inner}"),
            VfsPath::Sftp { path, .. } | VfsPath::Ops { path, .. } => path.clone(),
        };
        self.ignore_dirs.iter().filter(|i| !i.is_empty()).any(|ignore| {
            let ignore = ignore.trim_end_matches('/');
            if ignore.starts_with('/') {
                dir.strip_prefix(ignore)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            } else {
                dir.match_indices(ignore).any(|(at, _)| {
                    let Some((before, rest)) = dir.split_at_checked(at) else { return false };
                    let rest = rest.strip_prefix(ignore).unwrap_or(rest);
                    before.ends_with('/') && (rest.is_empty() || rest.starts_with('/'))
                })
            }
        })
    }
}

/// Порція: 64 записи або 50 мс, що настане раніше (I-14.3).
const BATCH: usize = 64;
const BATCH_TIMEOUT: Duration = Duration::from_millis(50);

/// Порція знахідок — єдине місце правила I-14.3: 64 записи або 50 мс,
/// що настане раніше, і межа часу діє посеред довгого кроку — читання
/// каталогу чи великого файла (R-77), а не лише між записами.
struct Batcher {
    tx: UnboundedSender<Found>,
    batch: Vec<Hit>,
    start: Instant,
    total: usize,
}

impl Batcher {
    fn new(tx: UnboundedSender<Found>) -> Self {
        Self { tx, batch: Vec::with_capacity(BATCH), start: Instant::now(), total: 0 }
    }

    fn push(&mut self, hit: Hit) {
        self.batch.push(hit);
        if self.batch.len() >= BATCH {
            self.flush();
        }
    }

    /// Минуло 50 мс — непорожня порція йде.
    fn tick(&mut self) {
        if self.start.elapsed() >= BATCH_TIMEOUT {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.batch.is_empty() {
            self.total += self.batch.len();
            let _ = self.tx.unbounded_send(Found::Batch(std::mem::take(&mut self.batch)));
        }
        self.start = Instant::now();
    }

    fn send(&self, found: Found) {
        let _ = self.tx.unbounded_send(found);
    }
}

pub fn search(query: Query, cancel: Control, tx: UnboundedSender<Found>) {
    let Ok(matcher) = query.matcher() else {
        let _ = tx.unbounded_send(Found::Finished { total: 0, ignored: 0 });
        return;
    };
    let mut visited = Visited::default();
    // Старт — теж відвіданий: посилання на нього (`/usr/bin/X11 -> .`) не
    // обходить його вдруге (I-14.4, R-520).
    visited.first_time(&query.start);
    let mut stack = vec![query.start.clone()];
    let mut batcher = Batcher::new(tx);
    let mut ignored = 0usize;
    // Scanning — не частіше за порцію (I-14.3): на віддаленому таборі кожна
    // подія — виклик до Pult, і сотні каталогів за секунду затримували б
    // знахідки (R-150). Шле лише останній каталог.
    let mut scanned_at: Option<Instant> = None;

    // Як `do_search` (`find.c:1215`): записи каталогу в порядку `readdir`,
    // підкаталоги — у стек, наступним береться останній покладений.
    // Обхід — через провайдер: той самий пошук в архіві й на сервері.
    while let Some(dir) = stack.pop() {
        if cancel.is_cancelled() {
            break;
        }
        cancel.wait_while_suspended();
        if scanned_at.is_none_or(|at| at.elapsed() >= BATCH_TIMEOUT) {
            scanned_at = Some(Instant::now());
            batcher.send(Found::Scanning(dir.clone()));
        }
        // Повільний `read_dir` не тримає знахідок, що вже є.
        batcher.tick();

        let Ok(entries) = mc_vfs::block_on(mc_vfs::read_dir(&dir)) else {
            continue;
        };
        for entry in entries {
            if cancel.is_cancelled() {
                break;
            }
            // Suspend — і посеред каталогу (R-218); порція за часом — на
            // кожному записі, а не лише після того, що пройшов маску (I-14.3,
            // R-214).
            cancel.wait_while_suspended();
            batcher.tick();
            let name = entry.name.to_string_lossy().into_owned();
            if query.skip_hidden && name.starts_with('.') {
                continue;
            }
            let path = dir.join(&entry.name);
            // Симлінк — за типом цілі, як `find.c:966`: dotfiles через stow,
            // `/etc/alternatives` (codeReview261006 #30). Битий чи на
            // каталог — не файл.
            let is_file = match entry.meta.file_type {
                mc_vfs::FileType::File => true,
                mc_vfs::FileType::Symlink if matcher.content.is_some() && !entry.stale_link && !entry.link_is_dir => {
                    mc_vfs::block_on(mc_vfs::metadata(&path, true)).is_ok_and(|meta| meta.file_type == mc_vfs::FileType::File)
                }
                _ => false,
            };
            let is_dir = if entry.meta.is_symlink() {
                query.follow_symlinks && entry.link_is_dir
            } else {
                entry.meta.file_type == mc_vfs::FileType::Dir
            };
            if is_dir && query.recursive {
                if query.ignored(&path) {
                    ignored += 1;
                } else if (!query.follow_symlinks && !mc_vfs::caps(&path).inodes) || visited.first_time(&path) {
                    // I-14.4: захист від циклів симлінків. Без «Follow
                    // symlinks» у симлінки пошук не заходить, і циклу нема:
                    // там, де тотожність коштує `realpath` на сервері, її не
                    // питають, як і рушій копіювання (R-82).
                    stack.push(path.clone());
                }
            }
            if !matches_name(&matcher.name, &name) {
                continue;
            }
            match &matcher.content {
                // Без вмісту в результати йде все, що пройшло маску, —
                // і каталоги теж.
                None => batcher.push(Hit {
                    dir: dir.clone(),
                    name: entry.name.clone(),
                    line: None,
                    is_dir: is_dir || entry.link_is_dir,
                }),
                // Вміст шукається лише у звичайних файлах, по збігу на рядок.
                // Кожен збіг — у порцію, щойно знайдено; межа часу — на
                // кожному блоці читання.
                Some(content) if is_file => matching_lines(&path, content, query.first_hit, &cancel, &mut |line| match line {
                    Some(line) => batcher.push(Hit { dir: dir.clone(), name: entry.name.clone(), line: Some(line), is_dir: false }),
                    None => batcher.tick(),
                }),
                Some(_) => {}
            }
            batcher.tick();
        }
    }

    batcher.flush();
    let total = batcher.total;
    batcher.send(Found::Finished { total, ignored });
}

/// Уже обійдені каталоги. Ідентичність — як у рушія копіювання (OP-7.2):
/// де провайдер знає inode (`caps.inodes`: диск, `ops://`) — простір,
/// пристрій та inode, як MC; на сервері SFTP inode нема — шлях без
/// симлінків (`realpath` там само); в архіві й документі симлінків-каталогів
/// нема, циклів теж.
#[derive(Default)]
struct Visited {
    inodes: HashSet<(Space, u64, u64)>,
    paths: HashSet<VfsPath>,
}

impl Visited {
    fn first_time(&mut self, path: &VfsPath) -> bool {
        if mc_vfs::caps(path).inodes {
            return match mc_vfs::block_on(mc_vfs::metadata(path, true)) {
                Ok(meta) => self.inodes.insert((path.space(), meta.dev, meta.inode)),
                Err(_) => false,
            };
        }
        match path {
            VfsPath::Archive { .. } | VfsPath::Markdown { .. } => true,
            _ => match mc_vfs::block_on(mc_vfs::canonicalize(path)) {
                Ok(real) => self.paths.insert(real),
                Err(_) => false,
            },
        }
    }
}

fn matches_name(matcher: &NameMatch, name: &str) -> bool {
    match matcher {
        NameMatch::All => true,
        NameMatch::Glob {
            mask,
            case_sensitive: true,
        } => mc_vfs::glob_match(mask, name),
        NameMatch::Glob { mask, .. } => mc_vfs::glob_match_case(mask, name, false),
        NameMatch::Regex(regex) => regex.is_match(name),
    }
}

/// Найдовший рядок, який розглядається цілком. Довший ріжеться на шматки —
/// інакше бінарний файл без переводів рядка ліг би в пам'ять увесь.
const MAX_LINE: usize = 1 << 20;

/// Номери рядків (з 1), у яких є збіг, — порядково, як `search_content`
/// (`find.c:957`): регулярка й межі слова працюють у межах рядка, порожні
/// рядки пропускаються, з `first_hit` — лише перший.
/// `each(Some(рядок))` — збіг, `each(None)` — прочитано ще блок.
fn matching_lines(path: &VfsPath, content: &regex::bytes::Regex, first_hit: bool, cancel: &Control, each: &mut dyn FnMut(Option<usize>)) {
    // Читання місця (`mc_vfs::read`): член архіву — з кешу провайдера,
    // сервер і розділ документа — шматками, без копії цілого файла.
    if let Ok(reader) = mc_vfs::block_on(mc_vfs::read(path, 0, 0)) {
        matching_lines_in(PlaceReader(reader), content, first_hit, cancel, each);
    }
}

/// Послідовне читання місця як `Read`.
struct PlaceReader(mc_vfs::Source);

impl Read for PlaceReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let chunk = mc_vfs::block_on(self.0.next(buf.len())).map_err(std::io::Error::other)?;
        buf[..chunk.len()].copy_from_slice(&chunk);
        Ok(chunk.len())
    }
}

/// Скасування перевіряється на кожному блоці читання: великий файл чи
/// повільний сервер не тримають пошук, який уже скасовано («Again»).
fn matching_lines_in(source: impl Read, content: &regex::bytes::Regex, first_hit: bool, cancel: &Control, each: &mut dyn FnMut(Option<usize>)) {
    let mut reader = std::io::BufReader::with_capacity(256 * 1024, source);
    let mut line = Vec::new();
    let mut number = 0usize;
    // Рядок понад `MAX_LINE` читається шматками, а номер у нього один
    // (codeReview261006-1100 WGF #46).
    let mut continued = false;
    loop {
        line.clear();
        if !continued {
            number += 1;
        }
        continued = false;
        let mut done = false;
        loop {
            if cancel.is_cancelled() {
                return;
            }
            cancel.wait_while_suspended();
            each(None);
            let buf = match reader.fill_buf() {
                Ok(buf) => buf,
                Err(_) => return,
            };
            if buf.is_empty() {
                done = true;
                break;
            }
            let room = MAX_LINE - line.len();
            let take = buf.len().min(room);
            match buf[..take].iter().position(|&b| b == b'\n') {
                Some(at) => {
                    line.extend_from_slice(&buf[..at]);
                    reader.consume(at + 1);
                    break;
                }
                None => {
                    line.extend_from_slice(&buf[..take]);
                    reader.consume(take);
                    if line.len() >= MAX_LINE {
                        continued = true;
                        break;
                    }
                }
            }
        }
        if !line.is_empty() && content.is_match(&line) {
            each(Some(number));
            if first_hit {
                return;
            }
        }
        if done {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;
    use futures::{StreamExt, channel::mpsc::unbounded, executor::block_on};

    fn run(query: Query) -> Vec<std::path::PathBuf> {
        hits(query).into_iter().map(|h| h.path().display().into()).collect()
    }

    fn hits(query: Query) -> Vec<Hit> {
        let (tx, rx) = unbounded();
        search(query, Control::new(), tx);
        block_on(rx.collect::<Vec<_>>())
            .into_iter()
            .filter_map(|f| match f {
                Found::Batch(items) => Some(items),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// 1100 WGF #46: рядок понад `MAX_LINE` — один номер.
    #[test]
    fn довгий_рядок_один_номер() {
        let mut text = vec![b'x'; MAX_LINE + 10];
        text.extend_from_slice("\nціль\n".as_bytes());
        let content = regex::bytes::Regex::new("ціль").unwrap();
        let mut found = Vec::new();
        matching_lines_in(&text[..], &content, false, &Control::new(), &mut |line| found.extend(line));
        assert_eq!(found, vec![2]);
    }

    /// R-77: збіг віддається, щойно знайдено, і посеред читання файла є
    /// нагода відправити порцію — а не лише після всього файла.
    #[test]
    fn збіг_до_кінця_файла() {
        let mut text = "ціль\n".as_bytes().to_vec();
        text.extend(std::iter::repeat_n(b'y', 4 << 20));
        let content = regex::bytes::Regex::new("ціль").unwrap();
        let (mut ticks_after_hit, mut hit) = (0, false);
        matching_lines_in(&text[..], &content, false, &Control::new(), &mut |line| match line {
            Some(_) => hit = true,
            None if hit => ticks_after_hit += 1,
            None => {}
        });
        assert!(hit && ticks_after_hit > 1, "{ticks_after_hit}");
    }

    #[test]
    fn знаходить_за_маскою_рекурсивно() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("під/глибше")).unwrap();
        std::fs::write(dir.path().join("під/глибше/ціль.txt"), "x").unwrap();
        std::fs::write(dir.path().join("інше.md"), "x").unwrap();

        let found = run(Query {
            start: VfsPath::Local(dir.path().to_path_buf()),
            name_mask: "*.txt".into(),
            ..Default::default()
        });
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("ціль.txt"));
    }

    #[test]
    fn шукає_у_вмісті() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "нічого цікавого").unwrap();
        std::fs::write(dir.path().join("b.txt"), "тут є голка всередині").unwrap();

        let found = run(Query {
            start: VfsPath::Local(dir.path().to_path_buf()),
            name_mask: "*".into(),
            content: "голка".into(),
            ..Default::default()
        });
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("b.txt"));
    }

    #[test]
    fn приховані_пропускаються_лише_за_прапорцем() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".таємне"), "x").unwrap();
        let query = Query {
            start: VfsPath::Local(dir.path().to_path_buf()),
            ..Default::default()
        };
        assert_eq!(run(query.clone()).len(), 1);
        assert!(run(Query {
            skip_hidden: true,
            ..query
        })
        .is_empty());
    }

    #[test]
    fn регулярка_імені_шукає_будь_де_а_шаблон_усе_ім_я() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("report.txt"), "x").unwrap();
        let query = Query {
            start: VfsPath::Local(dir.path().to_path_buf()),
            name_mask: "port".into(),
            ..Default::default()
        };
        assert!(run(query.clone()).is_empty());
        assert_eq!(
            run(Query {
                shell_patterns: false,
                ..query
            })
            .len(),
            1
        );
    }

    #[test]
    fn ціле_слово_і_регістр_у_вмісті() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "Needles here\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "one needle, two\n").unwrap();
        let query = Query {
            start: VfsPath::Local(dir.path().to_path_buf()),
            content: "needle".into(),
            ..Default::default()
        };
        assert_eq!(run(query.clone()).len(), 1);
        assert_eq!(
            run(Query {
                content_case_sensitive: false,
                ..query.clone()
            })
            .len(),
            2
        );
        let whole = run(Query {
            content_case_sensitive: false,
            whole_words: true,
            ..query
        });
        assert_eq!(whole.len(), 1);
        assert!(whole[0].ends_with("b.txt"));
    }

    #[test]
    fn ігноровані_каталоги_і_без_рекурсії() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("keep")).unwrap();
        std::fs::create_dir_all(dir.path().join("skip/deep")).unwrap();
        std::fs::write(dir.path().join("keep/a"), "x").unwrap();
        std::fs::write(dir.path().join("skip/deep/b"), "x").unwrap();
        std::fs::write(dir.path().join("top"), "x").unwrap();
        let query = Query {
            start: VfsPath::Local(dir.path().to_path_buf()),
            ignore_dirs: vec!["skip".into()],
            ..Default::default()
        };
        // Каталоги теж знахідки; ігнорований пропускається лише для входу
        // всередину, а сам у списку є (`do_search`): keep, skip, top, keep/a.
        assert_eq!(run(query.clone()).len(), 4);
        assert_eq!(
            run(Query {
                recursive: false,
                ..query
            })
            .len(),
            3
        );
    }

    #[test]
    fn вміст_дає_рядок_на_збіг_і_перший_збіг() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x\nneedle\n\nneedle again\n").unwrap();
        let query = Query {
            start: VfsPath::Local(dir.path().to_path_buf()),
            content: "needle".into(),
            ..Default::default()
        };
        let lines: Vec<_> = hits(query.clone()).iter().map(|h| h.line).collect();
        assert_eq!(lines, vec![Some(2), Some(4)]);
        assert_eq!(hits(query.clone())[0].label(), "    2:a.txt");
        let first: Vec<_> = hits(Query {
            first_hit: true,
            ..query
        })
        .iter()
        .map(|h| h.line)
        .collect();
        assert_eq!(first, vec![Some(2)]);
    }

    #[test]
    fn неправильна_регулярка_відхиляється() {
        let query = Query {
            content: "(".into(),
            content_regex: true,
            ..Default::default()
        };
        assert_eq!(query.validate(), Err(BadRegex::Content));
    }

    #[test]
    fn скасування_зупиняє_пошук() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..100 {
            std::fs::write(dir.path().join(format!("f{i}.txt")), "x").unwrap();
        }
        let cancel = Control::new();
        cancel.cancel();
        let (tx, rx) = unbounded();
        search(
            Query {
                start: VfsPath::Local(dir.path().to_path_buf()),
                name_mask: "*".into(),
                ..Default::default()
            },
            cancel,
            tx,
        );
        let events = block_on(rx.collect::<Vec<_>>());
        let found: usize = events
            .iter()
            .filter_map(|f| match f {
                Found::Batch(items) => Some(items.len()),
                _ => None,
            })
            .sum();
        assert_eq!(found, 0);
    }
}
