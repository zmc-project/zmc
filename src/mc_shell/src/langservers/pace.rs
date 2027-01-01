//! Коли індекс оновити самому (doc/SPEC-zmc.md §33, LC-4.5, DR-556): змінені
//! рядки × хвилини від індексації перейшли поріг, а зміни стихли. Скільки
//! змінилося, каже lscode (`lscode.changes`): від якого стану файлів лічити,
//! знає лише той, хто їх індексував.

use super::*;
use mc_lsp::client::Changes;

/// Як часто питати lscode.
const EVERY: std::time::Duration = std::time::Duration::from_secs(60);
/// Скільки чекати, поки зміни стихнуть: агент, що пише годинами, реіндексу
/// не відкладає без кінця.
const PATIENCE: i64 = 30 * 60;

/// Стан рішення для кореня.
#[derive(Default)]
pub(super) struct Pace {
    /// Скільки рядків було минулого разу: те саме число — зміни стихли.
    lines: Option<u64>,
    /// Відколи поріг перейдено.
    over: Option<i64>,
    /// Коли реіндекс просили востаннє: невдалий не повторюється щохвилини.
    tried: Option<i64>,
    /// Весь проєкт уже просили, а відліку lscode й далі не має.
    whole: bool,
}

/// Що індексувати.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Due {
    Whole,
    Files(Vec<String>),
}

impl Pace {
    /// `indexed` — час індексу, `now` — зараз, секунди Unix.
    pub(super) fn due(&mut self, changes: Changes, indexed: Option<i64>, now: i64, threshold: u64) -> Option<Due> {
        let (lines, files) = match changes {
            Changes::Unknown => {
                let first = !std::mem::replace(&mut self.whole, true);
                self.tried = Some(now);
                return first.then_some(Due::Whole);
            }
            Changes::Known { lines, files } => (lines, files),
        };
        self.whole = false;
        let calm = self.lines.replace(lines) == Some(lines);
        // Час індексу невідомий — лічимо від першої перевірки.
        let since = indexed.max(self.tried).unwrap_or_else(|| *self.tried.insert(now));
        let minutes = (now - since).max(0) as u64 / 60;
        if files.is_empty() || lines.saturating_mul(minutes) < threshold {
            self.over = None;
            return None;
        }
        let over = *self.over.get_or_insert(now);
        if !calm && now - over < PATIENCE {
            return None;
        }
        *self = Self { tried: Some(now), ..Self::default() };
        Some(Due::Files(files))
    }
}

impl McShell {
    /// Такт вікна: раз на хвилину — проєкт файла на екрані й поточний.
    pub(crate) fn lsp_pace_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let threshold = u64::from(self.conf.config().editor.reindex_after);
        if threshold == 0 || self.binding.valise().is_none() || self.lsp.paced.is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        let Some(host) = self.quiet() else { return };
        self.lsp.paced = Some(std::time::Instant::now());
        let shown = self.file().filter(|file| !file.not_on_camp_disk()).and_then(|file| self.lsp_project_root(file.host_path()?));
        let current = self.current_project().and_then(|project| self.project_camp_dir(&project.name).ok());
        let mut roots: Vec<PathBuf> = shown.into_iter().chain(current).collect();
        roots.dedup();
        for root in roots {
            if self.lsp.described.contains(&root) {
                self.lscode_quiet(root.clone(), Box::new(move |this, client, window, cx| this.lsp_pace(root, client, threshold, window, cx)), window, cx);
                continue;
            }
            // Опису нема — знаємо; з'явиться, скаже про це Reindex чи Projects.
            if self.lsp.checked.contains(&root) {
                continue;
            }
            let test = format!("test -f {}", sh_quote(&root.join(".lscode.json").to_string_lossy()));
            let check = host.launch().capture(&test, Path::new("/"));
            let link = self.link_target();
            cx.spawn_in(window, async move |this, cx| {
                let Ok((_, _, code)) = check.await else { return };
                this.update(cx, |this, _| {
                    if this.still(&link) {
                        this.lscode_mark_described(&root, code == Some(0));
                        // Опис є — питати одразу, а не за хвилину.
                        if code == Some(0) {
                            this.lsp.paced = None;
                        }
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    /// Перший індекс — за людиною: сам ZMC лише оновлює наявний.
    fn lsp_pace(&mut self, root: PathBuf, client: Arc<Client>, threshold: u64, window: &mut Window, cx: &mut Context<Self>) {
        let ready = self.lscode_index(&root).is_some_and(|index| index.ready && index.indexing.is_none());
        if !client.counts_changes || !ready {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let changes = match client.changes().await {
                Ok(changes) => changes,
                Err(err) => return log::warn!("lscode {}: changes: {err:#}", root.display()),
            };
            let due = this.update(cx, |this, _| {
                let index = this.lscode_index(&root).filter(|index| index.ready && index.indexing.is_none())?;
                this.lsp.paces.entry(root.clone()).or_default().due(changes, index.at, now_timestamp(), threshold)
            });
            let Ok(Some(due)) = due else { return };
            let files = match due {
                Due::Whole => None,
                Due::Files(files) => Some(files),
            };
            log::info!("lscode {}: reindex {}", root.display(), files.as_ref().map_or("all".into(), |files| format!("{} files", files.len())));
            // Людина цього не просила: відмова — в журнал, а не вікном.
            if let Err(err) = client.reindex(files).await {
                log::warn!("lscode {}: reindex: {err:#}", root.display());
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(lines: u64) -> Changes {
        Changes::Known { lines, files: vec!["file:///p/a.rs".into()] }
    }

    #[test]
    fn чим_довше_тим_менше_змін_досить() {
        let due = Some(Due::Files(vec!["file:///p/a.rs".into()]));
        // 300 рядків: десять хвилин при порозі 3000.
        let mut pace = Pace::default();
        assert_eq!(pace.due(changed(300), Some(0), 9 * 60, 3000), None);
        assert_eq!(pace.due(changed(300), Some(0), 10 * 60, 3000), due);
        // 5 рядків — десять годин.
        let mut pace = Pace::default();
        assert_eq!(pace.due(changed(5), Some(0), 599 * 60, 3000), None);
        assert_eq!(pace.due(changed(5), Some(0), 600 * 60, 3000), due);
        // Без змін — ніколи.
        let mut pace = Pace::default();
        let none = || Changes::Known { lines: 0, files: Vec::new() };
        assert_eq!(pace.due(none(), Some(0), 1_000_000, 3000), None);
        assert_eq!(pace.due(none(), Some(0), 2_000_000, 3000), None);
    }

    #[test]
    fn поки_зміни_йдуть_чекаємо_але_не_вічно() {
        let mut pace = Pace::default();
        let start = 60 * 60;
        for minute in 0..30 {
            assert_eq!(pace.due(changed(1000 + minute), Some(0), start + minute as i64 * 60, 3000), None);
        }
        assert!(pace.due(changed(2000), Some(0), start + PATIENCE, 3000).is_some());
    }

    #[test]
    fn невдалий_реіндекс_не_повторюється_щохвилини() {
        let mut pace = Pace::default();
        pace.due(changed(300), Some(0), 600, 3000);
        assert!(pace.due(changed(300), Some(0), 660, 3000).is_some());
        assert_eq!(pace.due(changed(300), Some(0), 720, 3000), None);
        assert_eq!(pace.due(changed(300), Some(0), 780, 3000), None);
        assert!(pace.due(changed(300), Some(0), 660 + 600, 3000).is_some());
    }

    #[test]
    fn відліку_нема_весь_проєкт_один_раз() {
        let mut pace = Pace::default();
        assert_eq!(pace.due(Changes::Unknown, Some(0), 60, 3000), Some(Due::Whole));
        assert_eq!(pace.due(Changes::Unknown, Some(0), 120, 3000), None);
        assert_eq!(pace.due(changed(0), Some(120), 180, 3000), None);
        assert_eq!(pace.due(Changes::Unknown, Some(120), 240, 3000), Some(Due::Whole));
    }
}
