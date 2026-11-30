//! Порівняння вмісту однойменних файлів двох каталогів — режим Thorough
//! у Compare directories (`compare_files`, `mc/src/filemanager/cmd.c:169`).
//! Які пари порівнювати, вирішують розмір і час у панелі
//! (`mc_panel::compare_dirs`); тут лише байти. Читає `mc_vfs::read`
//! шматками з обох файлів разом — будь-яке місце, жоден файл не лежить у
//! пам'яті цілком. Хід — у канал вікна прогресу, кнопки — `Cancel`.

use std::ffi::OsString;
use std::path::PathBuf;

use futures::channel::mpsc::UnboundedSender;
use mc_vfs::VfsPath;

use crate::{Cancel, Paced, Progress};

/// Шматок, що читається з кожного файла за раз.
const CHUNK: usize = 1024 * 1024;

/// Чим скінчилось порівняння.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compared {
    /// Імена пар, чий вміст різний.
    Done(Vec<OsString>),
    /// Abort у вікні прогресу: результату нема, позначки не міняються.
    Cancelled,
    /// Порівняння не відбулось (хост `ops://` недосяжний, обрив з
    /// Opsbox): помилка з видом (OP-8.10).
    Failed(mc_vfs::VfsError),
}

/// Пари `left/name` і `right/name` з `items` (ім'я й спільний розмір):
/// які з них різні. Помилка відкриття чи читання будь-якого боку — «різні»,
/// як `compare_files` (`result = -1`, `cmd.c:173`). Skip у вікні прогресу
/// знімає поточну пару без відповіді — вона теж «різна»: однаковість не
/// підтверджено.
pub async fn compare(
    left: VfsPath,
    right: VfsPath,
    items: Vec<(OsString, u64)>,
    cancel: Cancel,
    progress: UnboundedSender<Progress>,
) -> Compared {
    // Хід у файлі — з темпом, як у рушія копіювання (OP-8.1).
    let progress = Paced::new(progress);
    progress.send(Progress::Total(items.len()));
    progress.send(Progress::TotalBytes(items.iter().map(|(_, size)| size).sum()));
    let mut differ = Vec::new();
    let mut overall = 0;
    for (index, (name, size)) in items.into_iter().enumerate() {
        cancel.next_item();
        let (a, b) = (left.join(&name), right.join(&name));
        let shown = |path: &VfsPath| PathBuf::from(path.display());
        progress.send(Progress::Started { source: shown(&a), target: shown(&b), bytes: size });
        match same(&a, &b, &cancel, &progress, overall).await {
            Ok(true) => {}
            Ok(false) => differ.push(name),
            Err(()) if cancel.take_skipped() => differ.push(name),
            Err(()) => return Compared::Cancelled,
        }
        overall += size;
        progress.send(Progress::Bytes { file: size, overall });
        progress.send(Progress::Item { path: shown(&a), done: index + 1 });
    }
    Compared::Done(differ)
}

/// Чи однаковий вміст `a` і `b`; `Err` — Abort чи Skip між шматками.
async fn same(a: &VfsPath, b: &VfsPath, cancel: &Cancel, progress: &Paced, overall: u64) -> Result<bool, ()> {
    let (Ok(mut ra), Ok(mut rb)) = futures::join!(mc_vfs::read(a, 0, 0), mc_vfs::read(b, 0, 0)) else {
        return Ok(false);
    };
    let mut file = 0;
    loop {
        cancel.check().await.map_err(drop)?;
        // `next` віддає коротший шматок лише на кінці файла: різна довжина
        // шматків — різна довжина файлів.
        let (Ok(x), Ok(y)) = futures::join!(ra.next(CHUNK), rb.next(CHUNK)) else {
            return Ok(false);
        };
        if x != y {
            return Ok(false);
        }
        if x.is_empty() {
            return Ok(true);
        }
        file += x.len() as u64;
        progress.send(Progress::Bytes { file, overall: overall + file });
    }
}
