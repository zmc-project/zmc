//! Посилання документа (CS-11.1).

use std::path::Path;

use gpui::{Context, Window};

use crate::McShell;

impl McShell {
    /// Клік на посиланні в переглядачі Markdown (bigjob claude-code-support
    /// CS-11.1): адреса зі схемою — браузеру; шлях — файл у редакторі, з
    /// `#L<n>` — на рядку n, з `#L<n>-L<m>` — рядки n…m блоком. Шлях —
    /// відносно Markdown-файлу, а якщо там файла нема — відносно директорії
    /// проєкту, де Markdown-файл лежить.
    pub(crate) fn open_doc_link(&mut self, url: &str, md: &mc_vfs::VfsPath, window: &mut Window, cx: &mut Context<Self>) {
        if url.contains("://") || url.starts_with("mailto:") {
            cx.open_url(url);
            return;
        }
        let (path, fragment) = url.split_once('#').unwrap_or((url, ""));
        let path = percent_decode(path);
        let (first, last) = line_fragment(fragment);
        // `#розділ` у тому самому документі — прокрутка до заголовка, а не
        // редактор (codeReview261006 #46).
        if path.is_empty() && first.is_none() && !fragment.is_empty() {
            if let Some(view) = self.active_markdown().cloned() {
                self.trail_leave(window, cx);
                view.update(cx, |view, cx| view.go_to_heading(percent_decode(fragment), window, cx));
            }
            return;
        }
        // Кандидати — на тій самій машині, що й документ (B-123): посилання з
        // файла на сервері — файл того самого сервера.
        let mut candidates: Vec<mc_vfs::VfsPath> = Vec::new();
        if path.is_empty() {
            candidates.push(md.clone());
        } else if Path::new(&path).is_absolute() {
            candidates.push(md.with_path_on_machine(Path::new(&path)));
        } else {
            if let Some(dir) = md.parent() {
                candidates.push(path.split('/').filter(|part| !part.is_empty()).fold(dir, |at, part| at.join(part)));
            }
            // Далі — каталог проєкту звіту, а звіт поза проєктами — каталог
            // поточного проєкту (PJ-6.1).
            if let Some(local) = md.as_local() {
                let current = || self.current_project().and_then(|p| self.project_local_dir(&p.name));
                if let Some(project) = self.project_dir_of(local).or_else(current) {
                    candidates.push(mc_vfs::VfsPath::Local(project.join(&path)));
                }
            }
        }
        // Кандидати питаються разом, перший файл серед них — той.
        let work = move |host: mc_session::Session| async move {
            let probes: Vec<_> = candidates.iter().map(|c| (c.clone(), host.files().metadata(c, true))).collect();
            // Кандидата нема — наступний; збій перевірки — не «нема» (CE-3.1).
            for (candidate, probe) in probes {
                match mc_vfs::FoundOr::found(probe.await)? {
                    Some(meta) if !meta.is_dir() => return Ok(Some(candidate)),
                    _ => {}
                }
            }
            Ok::<_, mc_vfs::VfsError>(None)
        };
        // Файл — з екрана, де клацнули посилання, поки він той самий.
        self.call_result_in(self.screen_target(), crate::call::Call::action().context(format!("Cannot open {path}")), work, move |this, found, window, cx| match found.or_report(this, cx) {
            Some(Some(file)) => {
                this.trail_leave(window, cx);
                // Картинку показують, а не правлять.
                if crate::views::is_image(&crate::views::name_of(&file)) {
                    this.open_file(crate::open::OpenRequest::new(file, crate::open::Open::View), window, cx);
                    return;
                }
                let at = crate::open::At::Caret(mc_textfile::place::FilePlace::at_line(u64::from(first.unwrap_or(1)), 0));
                this.open_file(crate::open::OpenRequest::edit(file).at(at).mark(last.filter(|_| first.is_some())), window, cx)
            }
            Some(None) => this.notice(format!("No such file: {path}"), cx),
            None => {}
        }, window, cx);
    }
}

/// `%20` і подібне в шляху посилання — знаки.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = text.get(i + 1..i + 3).and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Фрагмент `L42` чи `L10-L20` (як у GitHub) — рядки з 1.
fn line_fragment(fragment: &str) -> (Option<u32>, Option<u32>) {
    let Some(rest) = fragment.strip_prefix('L') else {
        return (None, None);
    };
    match rest.split_once("-L").or_else(|| rest.split_once('-')) {
        Some((first, last)) => (first.parse().ok(), last.trim_start_matches('L').parse().ok()),
        None => (rest.parse().ok(), None),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn фрагмент_рядків() {
        assert_eq!(super::line_fragment("L42"), (Some(42), None));
        assert_eq!(super::line_fragment("L10-L20"), (Some(10), Some(20)));
        assert_eq!(super::line_fragment("heading"), (None, None));
        assert_eq!(super::line_fragment(""), (None, None));
    }
}
