//! Видалення одним рушієм над провайдером `mc_vfs` (SPEC §39.6).
//! Обхід ітеративний (I-12.19): дерево може бути глибшим за стек, а падіння
//! застосунку від дивного входу заборонене (N-2.5). Помилки виносяться
//! користувачу каналом запитів (F-3.15), а не ковтаються.


use futures::channel::mpsc::UnboundedSender;
use mc_vfs::{VfsError, VfsPath};

use crate::engine::{error_text, shown};
use crate::{Cancel, OnError, Progress, Recursive, Request, ask_error};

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
                if requests.unbounded_send(Request::Recursive { path: shown(&target), reply: tx }).is_err() {
                    return;
                }
                rx.await.unwrap_or(Recursive::Abort)
            }
        };
        match answer {
            Recursive::Yes => chosen.push(target),
            Recursive::No => {}
            Recursive::All => {
                policy = Some(Recursive::Yes);
                chosen.push(target);
            }
            Recursive::None => policy = Some(Recursive::No),
            Recursive::Abort => {
                let _ = progress.unbounded_send(Progress::Finished { errors: 0, aborted: true });
                return;
            }
        }
    }
    // Записи, які провайдер видаляє лише разом (розділи документа Markdown
    // — одним записом документа, MD-7.3; каталог розділу — цілком, з
    // підрозділами, MD-7.1), — одним викликом.
    let (joint, chosen) = mc_vfs::split_joint(chosen, |path| path);
    let mut errors = 0usize;
    let mut done = 0usize;
    if !joint.is_empty() {
        let _ = progress.unbounded_send(Progress::Total(joint.len()));
        loop {
            match mc_vfs::remove_joint(&joint, &mc_vfs::Joint::default()).await {
                Ok(()) => {
                    for path in &joint {
                        done += 1;
                        let _ = progress.unbounded_send(Progress::Item { path: shown(path), done });
                    }
                    break;
                }
                Err(err) => {
                    // Помилка лічиться, лише коли крок не повторюють: вдалий
                    // повтор не робить операцію невдалою.
                    let answer = ask_error(&requests, &cancel, error_text("Cannot remove file", &joint[0], &err)).await;
                    if answer != OnError::Retry {
                        errors += 1;
                        let _ = progress.unbounded_send(Progress::Failed { path: shown(&joint[0]), error: err.to_string() });
                    }
                    match answer {
                        OnError::Retry => continue,
                        OnError::Abort => {
                            let _ = progress.unbounded_send(Progress::Finished { errors, aborted: true });
                            return;
                        }
                        _ => break,
                    }
                }
            }
        }
    }
    let all = collect(chosen, &cancel).await;
    let total: usize = all.iter().map(|entry| if let Entry::Server(_, count) = entry { *count } else { 1 }).sum();
    let _ = progress.unbounded_send(Progress::Total(done + total));

    let mut ignore_all = false;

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
        loop {
            let (result, is_dir) = match entry {
                Entry::Server(path, _) => (mc_vfs::remove_tree(path, &cancel).await, true),
                Entry::Path(path) => match mc_vfs::metadata(path, false).await {
                    Ok(meta) if meta.is_dir() => (mc_vfs::remove_dir(path).await, true),
                    Ok(_) => (mc_vfs::remove_file(path).await, false),
                    Err(err) => (Err(err), false),
                },
            };
            match result {
                Ok(()) => {
                    let _ = progress.unbounded_send(Progress::Item { path: shown(path), done });
                    break;
                }
                Err(VfsError::Cancelled) => break,
                Err(err) => {
                    let failed = |errors: &mut usize| {
                        *errors += 1;
                        let _ = progress.unbounded_send(Progress::Failed { path: shown(path), error: err.to_string() });
                    };
                    if ignore_all {
                        failed(&mut errors);
                        break;
                    }
                    // `erase_file` і `erase_dir_iff_empty` (`file.c`).
                    let format = if is_dir { "Cannot remove directory" } else { "Cannot remove file" };
                    let answer = ask_error(&requests, &cancel, error_text(format, path, &err)).await;
                    // Помилка лічиться, лише коли крок не повторюють: вдалий
                    // повтор не робить операцію невдалою.
                    if answer != OnError::Retry {
                        failed(&mut errors);
                    }
                    match answer {
                        OnError::Retry => continue,
                        OnError::Skip => break,
                        OnError::IgnoreAll => {
                            ignore_all = true;
                            break;
                        }
                        // `ask_error` уже перервав операцію.
                        OnError::Abort => break,
                    }
                }
            }
        }
    }
    let _ = progress.unbounded_send(Progress::Finished { errors, aborted: cancel.is_cancelled() });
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
