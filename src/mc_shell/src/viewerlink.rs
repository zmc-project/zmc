//! Простий переглядач у Pult (P-6.2): файл лежить на хості Opsbox. Сторінки
//! навколо показаного Pult просить наперед; крок, якому сторінок забракло,
//! чекає в черзі й повторюється, коли вони прийдуть. Далекі переходи
//! («Goto line») рахує Opsbox на своєму файлі.
//!
//! Файл переглядача — об'єкт `ViewFile` (bigjob opsbox-protocol PT-6.23,
//! PT-6.24): екран тримає його разом із переглядачем, і сторінки, переходи
//! та пошук ідуть на ньому, а не за шляхом. Файл підмінено (`Changed`) чи
//! об'єкт помер з обривом (`Lost`) — переглядач знаходить файл наново тим
//! самим знаходженням (`Viewer.open`, для виводу команди фільтрованого
//! перегляду — `Filter.output`) і показує його перечитаним з того самого
//! місця.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use mc_viewer::{PAGE, Viewer};

use mc_session::{Found, Probe, ViewFile};
use mc_vfs::{VfsError, VfsPath, VfsResult};

use super::*;
use crate::views::FileView;

/// Крок переглядача (прокрутка, перехід), що може чекати сторінок.
type ViewerStep = Rc<dyn Fn(&mut Viewer)>;

/// Скільки сторінок за один запит.
const FETCH_PAGES: u64 = 16;

#[derive(Default)]
pub(crate) struct ViewerLink {
    /// Номер переглядача → кроки, що чекають сторінок, по порядку.
    steps: HashMap<u64, VecDeque<ViewerStep>>,
    /// Сторінки в дорозі: (номер переглядача, сторінка).
    inflight: HashSet<(u64, u64)>,
    /// Сторінки, яких прочитати не вдалось: їх не просять наново самі
    /// собою — помилку показано раз, і показ чи prefetch не просить їх на
    /// кожному кадрі. Наступний крок людини в цьому переглядачі пробує знову
    /// (OP-2.5).
    failed: HashSet<(u64, u64)>,
    /// Останнє покоління файла переглядача (`ViewSource`).
    generation: u64,
}

/// Файл переглядача екрана (PT-6.23): `ViewFile` для переглядача `viewer`.
/// Покоління міняє кожне знаходження: відповідь, що прийшла з файла
/// попереднього покоління, вже не про показане.
pub(crate) struct ViewSource {
    viewer: u64,
    file: ViewFile,
    generation: u64,
}

/// Чим переглядач знаходить свій файл (PT-6.24): файл — за шляхом
/// (`Viewer.open`), вивід команди фільтрованого перегляду — її `output`
/// (`Filter.output`; шляху виводу Pult не знає, PT-12.28).
#[derive(Clone)]
pub(crate) enum ViewOrigin {
    Path(VfsPath),
    /// `shown` — що називати в повідомленні (команда).
    Filter { mirror: mc_session::launch::FilterMirror, shown: String },
}

impl ViewOrigin {
    /// Знаходження файла конвеєром: файл — одразу, відповідь — розмір і
    /// перша сторінка.
    fn find(&self, host: &mc_session::Session) -> Found<ViewFile, Probe> {
        match self {
            ViewOrigin::Path(path) => host.viewer().open(path),
            ViewOrigin::Filter { mirror, .. } => mirror.output(),
        }
    }

    /// Що назвати в повідомленні про помилку.
    pub(crate) fn shown(&self) -> String {
        match self {
            ViewOrigin::Path(path) => path.display(),
            ViewOrigin::Filter { shown, .. } => shown.clone(),
        }
    }
}

/// Виклик `act` на файлі переглядача (PT-6.24). Файл підмінено чи об'єкт
/// мертвий після обриву — файл знаходиться наново тим самим знаходженням
/// (`origin`) і виклик іде раз ще на знайденому (конвеєром); тоді разом із
/// відповіддю — знайдений файл і його перша сторінка, щоб показ перечитався.
pub(crate) async fn on_view_file<T, F>(host: Option<mc_session::Session>, origin: ViewOrigin, file: ViewFile, act: impl Fn(&ViewFile) -> F) -> (VfsResult<T>, Option<(ViewFile, Probe)>)
where
    F: std::future::Future<Output = VfsResult<T>>,
{
    let done = act(&file).await;
    let host = match (&done, host) {
        (Err(VfsError::Changed(_) | VfsError::Lost(_)), Some(host)) => host,
        _ => return (done, None),
    };
    let Found { object, reply } = origin.find(&host);
    let again = act(&object);
    match reply.await {
        Ok(probe) => (again.await, Some((object, probe))),
        Err(err) => (Err(err), None),
    }
}

impl McShell {
    fn text_viewer_by_id(&mut self, id: u64) -> Option<&mut Viewer> {
        self.all_screens_mut().find_map(|screen| match screen {
            Screen::File(file) => match file.view_mut() {
                Some(FileView::Text(viewer)) if viewer.id == id => Some(&mut **viewer),
                _ => None,
            },
            _ => None,
        })
    }

    /// Крок активного переглядача. Кроки йдуть по черзі: поки попередній
    /// чекає сторінок, наступний стає за ним.
    pub(crate) fn viewer_step(&mut self, step: impl Fn(&mut Viewer) + 'static, cx: &mut Context<Self>) {
        let Some(id) = self.active_text_viewer().map(|viewer| viewer.id) else {
            return;
        };
        // Явний крок людини — нова спроба прочитати те, що не прочиталось
        // (OP-2.5): помилка могла минути (мережа, права).
        self.session.viewer_link.failed.retain(|(viewer, _)| *viewer != id);
        let step: ViewerStep = Rc::new(step);
        let queued = self.session.viewer_link.steps.get(&id).is_some_and(|steps| !steps.is_empty());
        let done = !queued && self.text_viewer_by_id(id).is_some_and(|viewer| viewer.attempt(&*step));
        if !done {
            self.session.viewer_link.steps.entry(id).or_default().push_back(step);
        }
        self.viewer_fetch(cx);
        cx.notify();
    }

    /// Сторінки, яких переглядачі просять (показ, наперед, кроки), — з
    /// файлів переглядачів в Opsbox.
    pub(crate) fn viewer_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.quiet() else {
            return;
        };
        let mut requests = Vec::new();
        for screen in self.all_screens_mut() {
            if let Screen::File(file) = screen {
                // Сторінки — з файла екрана, а не з підпису переглядача (B-123);
                // дані без файла (`ViewData`) — уже цілком у переглядачі.
                let Some(origin) = file.view_origin() else {
                    continue;
                };
                let Some(FileView::Text(viewer)) = file.view_mut() else {
                    continue;
                };
                viewer.prefetch();
                let wanted = viewer.take_wanted();
                if !wanted.is_empty() {
                    requests.push((viewer.id, origin, viewer.size, wanted));
                }
            }
        }
        for (id, origin, size, wanted) in requests {
            // Крок, що чекає саме непрочитної сторінки, не скінчиться
            // ніколи — кинути його, щоб наступні не стояли за ним. Непрочитна
            // сторінка, якої просить лише показ чи prefetch, кроків не кидає
            // (OP-2.5).
            self.drop_steps_waiting_failed(id);
            let wanted: Vec<u64> = wanted
                .into_iter()
                .filter(|page| !self.session.viewer_link.failed.contains(&(id, *page)) && self.session.viewer_link.inflight.insert((id, *page)))
                .collect();
            if wanted.is_empty() {
                continue;
            }
            let Some((file, generation)) = self.viewer_file(id, &origin, &host) else {
                continue;
            };
            for (first, count) in runs(&wanted) {
                let offset = first * PAGE;
                let len = (count * PAGE).min(size.saturating_sub(offset)).max(1);
                let read = on_view_file(Some(host.clone()), origin.clone(), file.clone(), move |file| file.read(offset, len));
                let shown = origin.shown();
                cx.spawn(async move |this, cx| {
                    let (read, refound) = read.await;
                    this.update(cx, |this, cx| {
                        if !this.viewer_current(id, generation, refound) {
                            // Відповідь файла, якого переглядач уже не
                            // показує: сторінки — наново з нового.
                            for page in first..first + count {
                                this.session.viewer_link.inflight.remove(&(id, page));
                            }
                            this.viewer_fetch(cx);
                            return;
                        }
                        match read {
                            Ok(bytes) => this.viewer_pages(id, first, count, bytes, cx),
                            Err(err) => this.viewer_pages_failed(id, first, count, &shown, err, cx),
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    /// Екран з переглядачем `id`.
    fn viewer_screen_mut(&mut self, id: u64) -> Option<&mut crate::open::FileScreen> {
        self.all_screens_mut().find_map(|screen| match screen {
            Screen::File(file) if matches!(file.view(), Some(FileView::Text(viewer)) if viewer.id == id) => Some(&mut **file),
            _ => None,
        })
    }

    /// Файл переглядача `id` і його покоління. Екран його ще не має —
    /// знаходження `origin` конвеєром, без очікування.
    fn viewer_file(&mut self, id: u64, origin: &ViewOrigin, host: &mc_session::Session) -> Option<(ViewFile, u64)> {
        let next = self.session.viewer_link.generation + 1;
        let screen = self.viewer_screen_mut(id)?;
        if let Some(source) = screen.source.as_ref().filter(|source| source.viewer == id) {
            return Some((source.file.clone(), source.generation));
        }
        let file = origin.find(host).object;
        screen.source = Some(ViewSource { viewer: id, file: file.clone(), generation: next });
        self.session.viewer_link.generation = next;
        Some((file, next))
    }

    /// Файл переглядача `id` для дії людини (перехід, пошук): разом із тим,
    /// чим його знайти наново.
    pub(crate) fn active_view_file(&mut self) -> Option<(u64, ViewOrigin, ViewFile, u64)> {
        let id = self.active_text_viewer()?.id;
        let origin = self.file()?.view_origin()?;
        let host = self.quiet()?;
        let (file, generation) = self.viewer_file(id, &origin, &host)?;
        Some((id, origin, file, generation))
    }

    /// Файл, відкритий для переглядача `viewer`, — новим поколінням: його
    /// кладуть в екран разом із переглядачем.
    pub(crate) fn view_source(&mut self, viewer: u64, file: ViewFile) -> ViewSource {
        self.session.viewer_link.generation += 1;
        ViewSource { viewer, file, generation: self.session.viewer_link.generation }
    }

    /// Відповідь з файла покоління `generation` переглядача `id` — досі про
    /// показане. Файл, знайдений наново (`refound`), стає файлом переглядача:
    /// показ перечитується з того самого місця (PT-6.24). `false` —
    /// переглядач уже показує інший файл, і відповідь кинуто.
    pub(crate) fn viewer_current(&mut self, id: u64, generation: u64, refound: Option<(ViewFile, Probe)>) -> bool {
        let next = self.session.viewer_link.generation + 1;
        let Some(screen) = self.viewer_screen_mut(id) else {
            return false;
        };
        if screen.source.as_ref().is_none_or(|source| source.viewer != id || source.generation != generation) {
            return false;
        }
        let Some((file, probe)) = refound else {
            return true;
        };
        let filter = screen.filter.is_some();
        if let Some(FileView::Text(viewer)) = screen.view_mut() {
            if filter {
                // Вивід фільтра росте: розмір кажуть події команди, а файл,
                // ще порожній, — не файл без розміру.
                let size = viewer.size.max(probe.size);
                viewer.reload(size, if probe.whole { Vec::new() } else { probe.head }, false);
            } else {
                viewer.reload(probe.size, probe.head, probe.whole);
            }
        }
        screen.source = Some(ViewSource { viewer: id, file, generation: next });
        self.session.viewer_link.generation = next;
        self.session.viewer_link.failed.retain(|(viewer, _)| *viewer != id);
        self.viewer_resume(id);
        true
    }

    /// Кроки, що чекали сторінок переглядача `id`, — ще раз: ті, кому
    /// сторінок досі бракує, знову чекають.
    fn viewer_resume(&mut self, id: u64) {
        let mut steps = self.session.viewer_link.steps.remove(&id).unwrap_or_default();
        let Some(viewer) = self.text_viewer_by_id(id) else {
            return;
        };
        while let Some(step) = steps.front() {
            if !viewer.attempt(&**step) {
                break;
            }
            steps.pop_front();
        }
        if !steps.is_empty() {
            self.session.viewer_link.steps.insert(id, steps);
        }
    }

    /// Сторінки прийшли: у переглядач, і кроки, що на них чекали, — далі.
    /// Недочитане, бо файл укоротився, стає порожніми сторінками — кінцем
    /// файла, а не вічним очікуванням. Помилку читання сюди не приносять: вона
    /// позначає сторінки непрочитними й показує «Cannot read» (OP-2.5).
    fn viewer_pages(&mut self, id: u64, first: u64, count: u64, bytes: Vec<u8>, cx: &mut Context<Self>) {
        for page in first..first + count {
            self.session.viewer_link.inflight.remove(&(id, page));
        }
        let Some(viewer) = self.text_viewer_by_id(id) else {
            return;
        };
        let mut chunks = bytes.chunks(PAGE as usize);
        for page in first..first + count {
            viewer.put_page(page, chunks.next().map(<[u8]>::to_vec).unwrap_or_default());
        }
        self.viewer_resume(id);
        self.viewer_fetch(cx);
        cx.notify();
    }

    /// Сторінок прочитати не вдалось (OP-2.3): помилка — людині, як помилка
    /// відкриття, а не порожні сторінки, що виглядали б кінцем файла.
    /// Кроки, що чекали саме на них, кинуто.
    fn viewer_pages_failed(&mut self, id: u64, first: u64, count: u64, shown: &str, err: VfsError, cx: &mut Context<Self>) {
        for page in first..first + count {
            self.session.viewer_link.inflight.remove(&(id, page));
            self.session.viewer_link.failed.insert((id, page));
        }
        self.drop_steps_waiting_failed(id);
        self.viewer_read_error("View", shown, err, cx);
    }

    /// Кроки переглядача `id` кидаються, лише якщо вони чекають непрочитної
    /// сторінки (OP-2.5).
    fn drop_steps_waiting_failed(&mut self, id: u64) {
        let failed: Vec<u64> = self.session.viewer_link.failed.iter().filter(|(viewer, _)| *viewer == id).map(|(_, page)| *page).collect();
        let Some(viewer) = self.text_viewer_by_id(id) else {
            return;
        };
        if failed.iter().any(|page| viewer.waits_for(*page)) {
            viewer.stop_waiting();
            self.session.viewer_link.steps.remove(&id);
        }
    }

    /// Помилка читання файла переглядача: «Cannot read», як «Cannot open»
    /// помилки відкриття (`view_open_error`).
    pub(crate) fn viewer_read_error(&mut self, title: &'static str, shown: &str, err: VfsError, cx: &mut Context<Self>) {
        self.modals.message(title, format!("Cannot read\n{shown}\n{err}"));
        cx.notify();
    }

    /// `mcview_load`: не звичайний файл — «Not a regular file», інше —
    /// «Cannot open».
    pub(crate) fn view_open_error(&mut self, path: &mc_vfs::VfsPath, err: VfsError, cx: &mut Context<Self>) {
        let body = match err {
            VfsError::Unsupported => format!("Cannot view\n{}\nNot a regular file", path.display()),
            err => format!("Cannot open\n{}\n{err}", path.display()),
        };
        self.modals.message("View", body);
        cx.notify();
    }

    /// «Goto»: рядок рахує Opsbox на файлі переглядача, відсоток і зміщення
    /// — сам переглядач.
    pub(crate) fn viewer_goto_line(&mut self, line: u64, cx: &mut Context<Self>) {
        if self.active_text_viewer().is_some_and(Viewer::is_whole) {
            self.viewer_step(move |viewer| viewer.goto_line(line), cx);
            return;
        }
        let Some((id, origin, file, generation)) = self.active_view_file() else {
            return;
        };
        let shown = origin.shown();
        self.call_result(self.screen_target(), crate::call::Call::action().wait(),
            move |host| on_view_file(Some(host), origin, file, move |file| file.line_offset(line)),
            move |this, (offset, refound), cx| {
                if !this.viewer_current(id, generation, refound) {
                    return;
                }
                match offset {
                    Ok(offset) if this.active_text_viewer().is_some_and(|viewer| viewer.id == id) => {
                        this.viewer_step(move |viewer| viewer.goto_offset(offset), cx);
                    }
                    Ok(_) => {}
                    Err(err) => this.viewer_read_error("Goto", &shown, err, cx),
                }
            },
            cx,
        );
    }
}

/// Сторінки підряд — шматками до `FETCH_PAGES`: (перша, скільки).
fn runs(pages: &[u64]) -> Vec<(u64, u64)> {
    let mut sorted = pages.to_vec();
    sorted.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for page in sorted {
        match out.last_mut() {
            Some((first, count)) if *first + *count == page && *count < FETCH_PAGES => *count += 1,
            _ => out.push((page, 1)),
        }
    }
    out
}
