//! Контракт файлових операцій із каркасом (§12.2–§12.7 специфікації):
//! правила перезапису, питання, опції й маски. Рушій — `engine.rs`.

use std::path::PathBuf;

use futures::channel::oneshot;

/// Що робити з існуючим файлом призначення (F-3.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overwrite {
    /// Рішення про один файл.
    Yes,
    No,
    /// Дописати джерело в кінець наявного файлу.
    Append,
    /// Докачати: писати з того місця, на якому обірвалося.
    Reget,
    /// Рішення про всі наступні конфлікти.
    All,
    /// Перезаписати, якщо наявний старіший за джерело.
    Older,
    None,
    /// Перезаписати, якщо наявний менший за джерело.
    Smaller,
    /// Перезаписати, якщо розміри різні.
    SizeDiffers,
    Abort,
}

impl Overwrite {
    /// Чи це рішення про всі наступні конфлікти, а не про один файл.
    pub(crate) fn is_policy(self) -> bool {
        matches!(
            self,
            Overwrite::All
                | Overwrite::Older
                | Overwrite::None
                | Overwrite::Smaller
                | Overwrite::SizeDiffers
        )
    }

    /// Застосовує правило «для всіх» до конкретної пари файлів.
    pub(crate) fn decide(self, source: &FileInfo, target: &FileInfo) -> Overwrite {
        match self {
            Overwrite::All => Overwrite::Yes,
            Overwrite::None => Overwrite::No,
            Overwrite::Older if target.mtime < source.mtime => Overwrite::Yes,
            Overwrite::Smaller if target.size < source.size => Overwrite::Yes,
            Overwrite::SizeDiffers if target.size != source.size => Overwrite::Yes,
            Overwrite::Older | Overwrite::Smaller | Overwrite::SizeDiffers => Overwrite::No,
            other => other,
        }
    }
}

/// Відповідь на конфлікт: сама дія і стан прапорця «не перезаписувати
/// порожнім файлом». Прапорець живе в діалозі, але діє на всі наступні
/// файли, як `dont_overwrite_with_zero` у `file_op_context` MC.
#[derive(Debug, Clone, Copy)]
pub struct Answer {
    pub overwrite: Overwrite,
    pub skip_zero_length: bool,
}

impl From<Overwrite> for Answer {
    fn from(overwrite: Overwrite) -> Self {
        Self {
            overwrite,
            skip_zero_length: false,
        }
    }
}

/// Відомості про файл для діалогу конфлікту (F-3.9).
#[derive(Debug, Clone)]
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
    /// Каталог: для нього MC не пропонує `Append` і `Reget`.
    pub is_dir: bool,
}

impl FileInfo {
    /// Кнопки `Append` і `Reget` у діалозі конфлікту (`overwrite_query_dialog`,
    /// `filegui.c:531`): дописувати можна лише у файл, а докачувати — лише
    /// непорожній і коротший за джерело.
    pub fn resume_choices(source: &FileInfo, target: &FileInfo) -> (bool, bool) {
        let append = !target.is_dir;
        let reget = append && target.size != 0 && source.size > target.size;
        (append, reget)
    }
}

/// Запит задачі до UI. Задача чекає на відповідь і не малює нічого сама (I-12.3).
#[derive(Debug)]
pub enum Request {
    Conflict {
        source: FileInfo,
        target: FileInfo,
        reply: oneshot::Sender<Answer>,
    },
    /// Помилка на конкретному записі (F-3.15). `text` — готовий текст
    /// запитання, як його складає `file_error`: дія, шлях і
    /// `unix_error_string` окремими рядками.
    Error {
        text: String,
        reply: oneshot::Sender<crate::OnError>,
    },
    /// Каталог для видалення не порожній (`query_recursive`, `file.c:978`).
    Recursive {
        path: PathBuf,
        reply: oneshot::Sender<Recursive>,
    },
    /// Питання з текстом задачі; заголовок і кнопки — за видом (SPEC
    /// §45.3). Відповідь — номер кнопки.
    Query {
        kind: QueryKind,
        text: String,
        reply: oneshot::Sender<usize>,
    },
}

/// Відповідь на Query без кнопки (Esc): та сама «відсутня відповідь», що й
/// закритий `reply`, але явна — закритий `reply` у Pult означає «діалог
/// знято ззовні» (SPEC transitions TS-1.5).
pub const QUERY_NO_ANSWER: usize = usize::MAX;

impl Request {
    /// Відповісти «Abort» (OP-8.7): Conflict, Error і Recursive — їхнім
    /// Abort; Query — закрити `reply`, не надіславши номера: рушій читає
    /// закритий `reply` як відсутню відповідь. Номер 0 у Query — кнопка
    /// (Delete в «Incomplete file»), тож Abort ним бути не може.
    pub fn abort(self) {
        match self {
            Request::Conflict { reply, .. } => {
                let _ = reply.send(Overwrite::Abort.into());
            }
            Request::Error { reply, .. } => {
                let _ = reply.send(crate::OnError::Abort);
            }
            Request::Recursive { reply, .. } => {
                let _ = reply.send(Recursive::Abort);
            }
            Request::Query { reply, .. } => drop(reply),
        }
    }
}

/// Вид питання задачі.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryKind {
    /// «Incomplete file was retrieved» (`file.c:2927`): Delete, Keep.
    Incomplete,
    /// Ціль лише для читання поверх переміщення (як `mv`, `copy.c:1430`):
    /// Yes, No, All, None, Abort.
    ReadOnly,
    /// Помилка, яку повтор не виправить (відкат Append, R-01): Skip, Abort.
    Failed,
}

/// Відповідь на «Directory … is not empty. Delete it recursively?».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recursive {
    Yes,
    No,
    /// Так — і для всіх наступних непорожніх каталогів.
    All,
    /// Ні — і для всіх наступних.
    None,
    Abort,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Copy,
    Move,
}

/// Опції операції (F-3.7).
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Йти за симлінками: копіювати вміст цілі, а не саме посилання.
    pub follow_links: bool,
    /// Зберігати права, власника і часи.
    pub preserve: bool,
    /// Заходити в підкаталог, якщо він уже існує.
    pub dive_into_existing: bool,
    /// Маска джерела — shell-патерн (`*`, `?`). Знято — маска читається як
    /// регулярний вираз, як у MC (`source_easy_patterns`).
    pub shell_patterns: bool,
    /// Відносне посилання переписується так, щоб після копіювання вказувало
    /// на той самий файл (`stable_symlinks`, `make_symlink` у `file.c`).
    pub stable_symlinks: bool,
    /// Порожнє джерело не затирає наявний файл. Вмикається прапорцем у
    /// діалозі конфлікту і діє на всі наступні файли.
    pub skip_zero_length: bool,
    /// Спершу клонувати файл (copy-on-write, `FICLONE`), де ФС уміє
    /// (`file_cloning`, `configuration.conf`).
    pub cloning: bool,
    /// Зарезервувати місце під файл до копіювання (`preallocate_space`).
    pub preallocate: bool,
    /// Питати «File exists» перед заміною (`confirm_overwrite`,
    /// `confirmation.conf overwrite`); ні — наявний файл замінюється мовчки,
    /// як у MC (`file.c:1265`).
    pub confirm_overwrite: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            follow_links: false,
            preserve: true,
            // `file_op_context_new` — `g_new0`: у MC вимкнено.
            dive_into_existing: false,
            shell_patterns: true,
            stable_symlinks: false,
            skip_zero_length: false,
            cloning: false,
            preallocate: false,
            confirm_overwrite: true,
        }
    }
}

/// Пара масок для верхнього рівня операції (F-3.4).
#[derive(Debug, Clone)]
pub struct Masks {
    pub source: String,
    pub target: String,
}

impl Default for Masks {
    fn default() -> Self {
        Self {
            source: "*".into(),
            target: "*".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OP-8.7: Abort питання — закритий `reply`, а не кнопка 0 (у
    /// «Incomplete file» це Delete).
    #[test]
    fn abort_питання_не_кнопка() {
        let (reply, answer) = oneshot::channel();
        Request::Query { kind: QueryKind::Incomplete, text: String::new(), reply }.abort();
        assert!(futures::executor::block_on(answer).is_err());
        let (reply, answer) = oneshot::channel();
        Request::Recursive { path: PathBuf::new(), reply }.abort();
        assert_eq!(futures::executor::block_on(answer).unwrap(), Recursive::Abort);
    }
}
