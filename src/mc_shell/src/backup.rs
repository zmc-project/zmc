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
                return Ok(Some(backup_name(&template, &name, 0, (&date, &time))));
            }
            // Наступний вільний номер: наявні копії не перезаписуються. Збій
            // перевірки — не «зайнято» (CE-3.1): копії тоді нема з причиною.
            for n in 1..=MAX_NUMBER {
                let candidate = backup_name(&template, &name, n, (&date, &time));
                match host.files().metadata(&dir.join(&candidate), false).await {
                    Err(mc_vfs::VfsError::NotFound) => return Ok(Some(candidate)),
                    Err(err) => return Err(err),
                    Ok(_) => {}
                }
            }
            Ok(None)
        };
        let source = path.clone();
        // Виклик `zmc-cmd` чекає кінця копіювання, що стартує вже після
        // відповіді Opsbox (R-141).
        let part = self.command_part();
        self.call_result(self.link_target(), crate::call::Call::action(), work, move |this, chosen, cx| {
            let mut part = part;
            let mut fail = |this: &mut Self, why: String| {
                let text = format!("Cannot make a backup copy\n{}\n{why}", source.display());
                if let Some(part) = part.take() {
                    part.fail(text.clone());
                }
                this.modals.error(text);
            };
            let chosen = chosen.or(|err| {
                fail(this, err.to_string());
                crate::call::Handled::Shown
            });
            let Some(chosen) = chosen else { return };
            let Some(copy) = chosen else {
                fail(this, "No free name".into());
                return;
            };
            let Some(dir) = source.parent() else { return };
            // Готове ім'я копії — маскою, що дає саме його (R-184).
            let masks = mc_fileops::Masks { source: "*".into(), target: mc_fileops::escape_mask(&copy) };
            let target = crate::operations::Target { path: source, is_dir: false };
            let origin = crate::fsop::Origin { dir: dir.clone(), marks: None };
            // Копія вмісту файла (FL-5.1): симлінк дає копію файла, на який
            // веде, а не ще одне посилання (item-target IT-4.1, R-20).
            let options = mc_fileops::Options { follow_links: true, ..mc_fileops::Options::default() };
            this.within_command(part, |this| this.start_copy(mc_fileops::Mode::Copy, vec![target], dir, masks, options, false, origin, cx));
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
