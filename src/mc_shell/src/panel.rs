//! Панель вікна (bigjob entities EN-13): бік і вміст, що на ньому стоїть.
//!
//! Межа — як у MC: Ctl-u у звичайній гілці (`layout.c:1251`) міняє місцями
//! лише вміст — каталог, лістинг, позначки, курсор, `lwd`, панелізацію — разом
//! із його задачами; режим, сортування, формат, фільтр, `show_hidden` і
//! історія каталогів лишаються на боці. З `simple_swap` чи коли одна з
//! панелей не Listing боки міняються цілком.
//!
//! Відповідь фонової задачі адресується вмісту — його стабільним номером, а
//! не стороною: Ctl-u під час повільного читання не кладе прочитане на
//! чужий бік.

use mc_panel::FileList;

use crate::navigation::PanelMode;

/// Вміст панелі: його задачі й те, що належить переходу.
pub(crate) struct PanelContent {
    /// Стабільний номер вмісту: адресат відповідей його задач.
    pub(crate) id: u64,
    /// Покоління переходів: новий перехід робить відповіді старих
    /// застарілими; перечитування його не чіпає (AO-1.1).
    pub(crate) nav: u64,
    /// Покоління перечитувань: старіше перечитування, що прийшло другим, не
    /// перекриває новішого (codeReview261006 #77).
    pub(crate) reload: u64,
    /// Каталог вмісту в Opsbox (P-6.1, PT-6.21): відкритий `Dir` зі
    /// стеженням; новий — на кожному переході й з'єднанні.
    pub(crate) watch: Option<PanelDir>,
    /// Перехід, що йде: новий його замінює, а відпущена задача скасовується
    /// разом зі своєю відповіддю й знімає свій typeahead (EN-13.2).
    pub(crate) loading: Option<gpui::Task<()>>,
    /// `loading` — саме перехід, що ще не прийшов (R-144): перечитування
    /// його не кидає, перехід сам принесе свіжий лістинг.
    pub(crate) navigating: bool,
    /// Прихований `cd` у каталог переходу, що йде (PT-3.25): Esc і новий
    /// перехід кидають його разом із переходом — інакше на завислій ФС він
    /// тримав би чергу мосту Shell (R-31).
    pub(crate) hiding: Option<futures::channel::oneshot::Sender<()>>,
    /// Перечитування за стеженням, що йде: нове замінює попереднє.
    pub(crate) reloading: Option<gpui::Task<()>>,
}

/// Каталог панелі в Opsbox (PT-6.21): відкритий `Dir`, стеження за ним і
/// задача, що слухає зміни. Перечитування на зміну — `Dir.list`, прихований
/// `cd` — `Shell.hide` з цим `Dir`; Ctl-u бере його разом із вмістом.
pub(crate) struct PanelDir {
    /// Логічний шлях каталогу (`Listing.path`).
    pub(crate) path: mc_vfs::VfsPath,
    pub(crate) dir: mc_session::Dir,
    pub(crate) _watch: mc_session::DirWatch,
    pub(crate) _task: gpui::Task<()>,
}

impl PanelContent {
    fn new(id: u64) -> Self {
        Self { id, nav: 0, reload: 0, watch: None, loading: None, navigating: false, hiding: None, reloading: None }
    }

    /// Задачі, що ще йдуть, — геть: перехід чи перечитування в `loading`
    /// кидається разом зі своєю відповіддю («panel went elsewhere») і
    /// typeahead; перечитування старим `Dir` — теж застаріле (R-37).
    fn drop_tasks(&mut self) {
        self.loading = None;
        self.reloading = None;
        self.navigating = false;
        self.hiding = None;
    }

    /// Новий перехід (AO-1.1): задачі, що йдуть, — геть, покоління переходів
    /// — наступне; відповіді, адресовані «панелі без нового переходу»,
    /// застарівають.
    pub(crate) fn begin_nav(&mut self) -> u64 {
        self.drop_tasks();
        self.nav += 1;
        self.nav
    }

    /// Нове перечитування того самого каталогу (AO-1.2): задачі, що йдуть, —
    /// геть, покоління перечитувань — наступне, а покоління переходів те
    /// саме: перечитування — не перехід, і підключення до сервера чи пошук
    /// каталогу валізи воно не відкидає (R-33).
    pub(crate) fn begin_reload(&mut self) -> u64 {
        self.drop_tasks();
        self.reload += 1;
        self.reload
    }

    /// Скидання сесії: задачі (з ними й ім'я для курсора, що їде в
    /// переході), стеження й прихований `cd` — геть, усі разом, а не переліком (EN-13.3, R-615);
    /// каталог і лістинг (вони у `FileList`) лишаються, лічильники
    /// поколінь — теж, щоб старі адресати не ожили.
    pub(crate) fn session_reset(&mut self) {
        let (id, nav, reload) = (self.id, self.nav, self.reload);
        *self = Self::new(id);
        (self.nav, self.reload) = (nav, reload);
    }
}

/// Бік вікна: режим і список із правилами боку, а на ньому — вміст.
pub(crate) struct PanelSide {
    /// Лістинг: каталог, записи, позначки, курсор — вміст; сортування,
    /// формат, фільтр, `show_hidden`, історія — бік (`FileList::swap_content`).
    pub(crate) list: FileList,
    pub(crate) mode: PanelMode,
    pub(crate) content: PanelContent,
    /// Формат користувача, колонки Brief і mini-status — поля панелі в MC
    /// (`WPanel`): з боком і їдуть (SPEC transitions TS-15). Конфіг — лише
    /// обмін (`formats_from_config`, `formats_to_config`).
    pub(crate) formats: mc_config::PanelFormat,
    /// Швидкий пошук цього боку (`panel->quick_search`).
    pub(crate) quick_search: Option<String>,
    /// Попередній зразок швидкого пошуку (I-11.8): подвійне Ctl-s повторює.
    pub(crate) prev_search: Option<String>,
}

impl PanelSide {
    pub(crate) fn new(list: FileList, id: u64) -> Self {
        Self { list, mode: PanelMode::Listing, content: PanelContent::new(id), formats: Default::default(), quick_search: None, prev_search: None }
    }
}

/// Зупинка швидкого пошуку гасить обидва боки (TS-15): спостерігач клавіш
/// працює після дії, і після Tab він бачить уже новий активний бік.
/// `true` — пошук був.
pub(crate) fn stop_search(panels: &mut [PanelSide; 2]) -> bool {
    let mut stopped = false;
    for panel in panels {
        if let Some(pattern) = panel.quick_search.take() {
            if !pattern.is_empty() {
                panel.prev_search = Some(pattern);
            }
            stopped = true;
        }
    }
    stopped
}

/// Конфіг → боки: формати панелей читаються на старті й при зміні файла.
pub(crate) fn formats_from(panels: &mut [PanelSide; 2], config: &mc_config::Config) {
    for (panel, formats) in panels.iter_mut().zip(&config.panel_formats) {
        panel.formats = formats.clone();
    }
}

/// Боки → конфіг: зміна з інтерфейсу (Listing format, Ctl-u).
pub(crate) fn formats_to(panels: &[PanelSide; 2], config: &mut mc_config::Config) {
    for (formats, panel) in config.panel_formats.iter_mut().zip(panels) {
        *formats = panel.formats.clone();
    }
}

/// Ctl-u (`swap_panels`, `layout.c:1251`): `whole` — боки цілком (з
/// `simple_swap` чи коли одна з панелей не Listing), інакше лише вміст.
pub(crate) fn swap(panels: &mut [PanelSide; 2], whole: bool) {
    let (left, right) = panels.split_at_mut(1);
    let (left, right) = (&mut left[0], &mut right[0]);
    if whole {
        std::mem::swap(left, right);
    } else {
        FileList::swap_content(&mut left.list, &mut right.list);
        std::mem::swap(&mut left.content, &mut right.content);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sides() -> [PanelSide; 2] {
        [PanelSide::new(FileList::new("/"), 1), PanelSide::new(FileList::new("/"), 2)]
    }

    /// SPEC transitions TS-15: Tab під час швидкого пошуку — спостерігач
    /// бачить уже новий активний бік, а згасає пошук на обох.
    #[test]
    fn зупинка_пошуку_гасить_обидва_боки() {
        let mut panels = sides();
        panels[0].quick_search = Some("ab".into());
        // Tab: активний — правий, у нього пошуку нема.
        assert!(stop_search(&mut panels));
        assert!(panels.iter().all(|panel| panel.quick_search.is_none()));
        assert!(!stop_search(&mut panels), "пошуку вже нема");
    }

    /// TS-15: зміна конфігу ззовні — формати на боках; Ctl-u цілком —
    /// формати їдуть із боком і пишуться в конфіг; вмістом — лишаються.
    #[test]
    fn формати_живуть_на_боці() {
        let mut panels = sides();
        let mut config = mc_config::Config::default();
        config.panel_formats[0].user_format = "half name".into();
        config.panel_formats[1].brief_cols = 3;
        formats_from(&mut panels, &config);
        assert_eq!(panels[0].formats.user_format, "half name");
        assert_eq!(panels[1].formats.brief_cols, 3);
        swap(&mut panels, false);
        assert_eq!(panels[0].formats.user_format, "half name", "вмістом — формати лишаються на боці");
        swap(&mut panels, true);
        assert_eq!(panels[1].formats.user_format, "half name", "цілком — їдуть із боком");
        formats_to(&panels, &mut config);
        assert_eq!(config.panel_formats[1].user_format, "half name");
        assert_eq!(config.panel_formats[0].brief_cols, 3);
    }

    /// AO-1.1, AO-1.2: перечитування не міняє покоління переходів — адресат
    /// «панель без нового переходу» його переживає; перехід — ні.
    #[test]
    fn перечитування_не_перехід() {
        let mut content = super::PanelContent::new(1);
        let nav = content.nav;
        let reload = content.begin_reload();
        assert_eq!(content.nav, nav, "перечитування — не перехід");
        assert_eq!(content.reload, reload);
        let next = content.begin_nav();
        assert_ne!(next, nav, "перехід — нове покоління");
        content.session_reset();
        assert_eq!(content.nav, next, "скидання сесії не оживляє старих адресатів");
    }
}
