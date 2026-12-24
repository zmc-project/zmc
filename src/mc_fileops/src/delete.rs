//! Видалення одним рушієм над провайдером `mc_vfs` (SPEC §39.6).
//! Обхід ітеративний (I-12.19): дерево може бути глибшим за стек, а падіння
//! застосунку від дивного входу заборонене (N-2.5). Помилки виносяться
//! користувачу каналом запитів (F-3.15), а не ковтаються.


use futures::channel::mpsc::UnboundedSender;
use mc_vfs::{VfsError, VfsPath};

use crate::engine::{error_text, shown};
use crate::asker::Asker;
use crate::{Cancel, OnError, Progress, Recursive, Request};

/// Що видаляти: запис чи каталог цілком командою на сервері.
enum Entry {
    Path(VfsPath),
    /// `rm -rf` на тому самому сервері SFTP (VO-6.1); число записів — з
    /// `tree_size`.
    Server(VfsPath, usize),
}

pub async fn delete(targets: Vec<VfsPath>, cancel: Cancel, progress: UnboundedSender<Progress>, requests: UnboundedSender<Request>) {
    // `erase_dir` → `query_recursive` (`file.c:978`): непорожній каталог
    // верхнього рівня — окреме питання; All / None діють до кінця операції.
    let mut policy: Option<Recursive> = None;
    let mut chosen = Vec::with_capacity(targets.len());
    // No чи None — каталог свідомо лишено: позначки лишаються (TA-5.3).
    let mut skipped = false;
    for target in targets {
        let non_empty = match mc_vfs::metadata(&target, false).await {
            Ok(meta) if meta.is_dir() => mc_vfs::read_dir(&target).await.is_ok_and(|entries| !entries.is_empty()),
            _ => false,
        };
        if !non_empty {
            chosen.push(target);
            continue;
        }
        let answer = match policy {
            Some(answer) => answer,
            None => {
                let (tx, rx) = futures::channel::oneshot::channel();
                // Питати нікому — кінець «перервано»: без кінця вікно й
                // `zmc-cmd` чекали б вічно (R-279).
                if requests.unbounded_send(Request::Recursive { path: shown(&target), reply: tx }).is_err() {
                    let _ = progress.unbounded_send(Progress::Finished { errors: 0, aborted: true, skipped: false });
                    return;
                }
                rx.await.unwrap_or(Recursive::Abort)
            }
        };
        match answer {
            Recursive::Yes => chosen.push(target),
            Recursive::No => skipped = true,
            Recursive::All => {
                policy = Some(Recursive::Yes);
                chosen.push(target);
            }
            Recursive::None => {
                policy = Some(Recursive::No);
                skipped = true;
            }
            Recursive::Abort => {
                let _ = progress.unbounded_send(Progress::Finished { errors: 0, aborted: true, skipped: false });
                return;
            }
        }
    }
    // Записи, які провайдер видаляє лише разом (розділи документа Markdown
    // — одним записом документа, MD-7.3; каталог розділу — цілком, з
    // підрозділами, MD-7.1), — одним викликом.
    let (joint, chosen) = mc_vfs::split_joint(chosen, |path| path);
    // Питання про крок і облік — ті самі, що в копіюванні (archReview261122
    // П1): «Ignore all», помилка лічиться лише без повтору, Abort перериває.
    let mut asker = Asker::new(requests, cancel.clone());
    if skipped {
        asker.tally.skip();
    }
    let send = |event: Progress| {
        let _ = progress.unbounded_send(event);
    };
    let mut done = 0usize;
    if !joint.is_empty() {
        send(Progress::Total(joint.len()));
        let together = mc_vfs::Joint::default();
        let removed = asker
            .retry(
                |err| error_text("Cannot remove file", &joint[0], err),
                || mc_vfs::remove_joint(&joint, &together),
                |err| send(Progress::Failed { path: shown(&joint[0]), error: err.to_string() }),
            )
            .await;
        match removed {
            Ok(()) => {
                for path in &joint {
                    done += 1;
                    send(Progress::Item { path: shown(path), done });
                }
            }
            Err(OnError::Abort) => {
                send(asker.verdict());
                return;
            }
            Err(_) => {}
        }
    }
    let all = collect(chosen, &cancel).await;
    let total: usize = all.iter().map(|entry| if let Entry::Server(_, count) = entry { *count } else { 1 }).sum();
    send(Progress::Total(done + total));

    // Видаляємо у зворотному порядку обходу: діти йдуть перед батьками.
    for entry in all.iter().rev() {
        if cancel.is_cancelled() {
            break;
        }
        cancel.next_item();
        let (path, count) = match entry {
            Entry::Path(path) => (path, 1),
            Entry::Server(path, count) => (path, *count),
        };
        done += count;
        // `erase_file` і `erase_dir_iff_empty` (`file.c`): каталог — свій текст.
        let is_dir = std::cell::Cell::new(false);
        let removed = asker
            .retry(
                |err| error_text(if is_dir.get() { "Cannot remove directory" } else { "Cannot remove file" }, path, err),
                || async {
                    let removed = match entry {
                        Entry::Server(path, _) => {
                            is_dir.set(true);
                            mc_vfs::remove_tree(path, &cancel).await
                        }
                        Entry::Path(path) => match mc_vfs::metadata(path, false).await {
                            Ok(meta) if meta.is_dir() => {
                                is_dir.set(true);
                                mc_vfs::remove_dir(path).await
                            }
                            Ok(_) => {
                                is_dir.set(false);
                                mc_vfs::remove_file(path).await
                            }
                            Err(err) => Err(err),
                        },
                    };
                    // Скасування — не помилка кроку: питати нема про що.
                    match removed {
                        Err(VfsError::Cancelled) => Ok(false),
                        other => other.map(|()| true),
                    }
                },
                |err| send(Progress::Failed { path: shown(path), error: err.to_string() }),
            )
            .await;
        if removed == Ok(true) {
            send(Progress::Item { path: shown(path), done });
        }
        // Suspend зупиняє видалення між записами (R-132).
        cancel.wait_while_suspended();
    }
    send(asker.verdict());
}

/// Обхід у глибину без рекурсії. Батьки перед дітьми; видалення йде
/// зворотним порядком. У симлінк на каталог не заходимо: видаляється саме
/// посилання. Каталог на сервері SFTP з командами — цілком, `rm -rf`.
async fn collect(targets: Vec<VfsPath>, cancel: &Cancel) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut stack = targets;
    while let Some(path) = stack.pop() {
        if cancel.is_cancelled() {
            break;
        }
        let Ok(meta) = mc_vfs::metadata(&path, false).await else {
            out.push(Entry::Path(path));
            continue;
        };
        if !meta.is_dir() {
            out.push(Entry::Path(path));
            continue;
        }
        if let Some(count) = mc_vfs::remove_tree_on_server(&path, cancel).await {
            out.push(Entry::Server(path, count));
            continue;
        }
        // Каталог, що не читається, видалиться (чи ні) сам — помилку покаже
        // його видалення.
        let entries = mc_vfs::read_dir(&path).await.unwrap_or_default();
        out.push(Entry::Path(path.clone()));
        for entry in entries {
            stack.push(path.join(&entry.name));
        }
    }
    out
}
