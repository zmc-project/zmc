//! Backup file (SPEC §45.5): резервна копія файла на вимогу — з редактора,
//! переглядача й на файлі в панелі. Копіюється вміст файла на місці (той,
//! що на диску, а не незбережений буфер) поруч, з іменем за шаблоном
//! `backup_name`: `{name}` — ім'я файла, `{n}` — наступний вільний номер,
//! `{date}` і `{time}` — коли зроблено копію. Копія — звичайна операція
//! Copy (F5) з тією самою гарантією запису й тим самим питанням перед
//! перезаписом.

use super::*;

/// Ім'я копії за шаблоном.
fn backup_name(template: &str, name: &str, n: usize, (date, time): (&str, &str)) -> String {
    template.replace("{name}", name).replace("{n}", &n.to_string()).replace("{date}", date).replace("{time}", time)
}

/// Місцеві дата й час: `2026-10-10`, `153012`.
fn now() -> (String, String) {
    // SAFETY: `time` і `localtime_r` пишуть лише в наші змінні.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    (
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
        format!("{:02}{:02}{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec),
    )
}

/// Скільки номерів пробувати, шукаючи вільний `{n}`.
const MAX_NUMBER: usize = 10_000;

impl McShell {
    /// Файл для Backup file: екран файла чи файл під курсором панелі.
    fn backup_source(&self) -> Option<mc_vfs::VfsPath> {
        if let Some(file) = self.file() {
            return file.named().cloned();
        }
        let entry = self.list(self.active).selected()?;
        (!entry.is_dir() && !entry.is_parent).then(|| entry.path())
    }

    pub(crate) fn backup_file(&mut self, _: &BackupFile, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.backup_source() else {
            return;
        };
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        // Архів поки не пишеться: місце каже, а не вид шляху.
        if !mc_vfs::caps(&dir).write {
            self.modals.error(format!("Cannot make a backup copy\n{}\nThe place is read-only", path.display()));
            cx.notify();
            return;
        }
        let template = self.conf.config().editor.backup_name.clone();
        let name = name.to_string_lossy().into_owned();
        let numbered = template.contains("{n}");
        // Дія людини: під час обриву — пояснення, а не тиша (SO-1.4).
        let work = move |host: mc_session::Session| async move {
            let (date, time) = now();
            if !numbered {
                return Some(backup_name(&template, &name, 0, (&date, &time)));
            }
            // Наступний вільний номер: наявні копії не перезаписуються.
            for n in 1..=MAX_NUMBER {
                let candidate = backup_name(&template, &name, n, (&date, &time));
                if matches!(host.files().metadata(&dir.join(&candidate), false).await, Err(mc_vfs::VfsError::NotFound)) {
                    return Some(candidate);
                }
            }
            None
        };
        let source = path.clone();
        self.call_result(self.link_target(), crate::call::Call::action(), work, move |this, chosen, cx| {
            let Some(copy) = chosen else {
                this.modals.error(format!("Cannot make a backup copy\n{}\nNo free name", source.display()));
                return;
            };
            let Some(dir) = source.parent() else { return };
            let masks = mc_fileops::Masks { source: "*".into(), target: copy };
            let target = crate::operations::Target { path: source, is_dir: false };
            let origin = crate::fsop::Origin { dir: dir.clone(), marks: None };
            this.start_copy(mc_fileops::Mode::Copy, vec![target], dir, masks, mc_fileops::Options::default(), false, origin, cx);
        }, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn шаблон_імені() {
        let at = ("2026-10-10", "153012");
        assert_eq!(backup_name("{name}.{n}.bak", "notes.txt", 2, at), "notes.txt.2.bak");
        assert_eq!(backup_name("{name}~", "notes.txt", 0, at), "notes.txt~");
        assert_eq!(backup_name("{name}.{date}_{time}~", "a", 0, at), "a.2026-10-10_153012~");
    }
}
