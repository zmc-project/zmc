//! Панель вікна (bigjob entities EN-13): бік і вміст, що на ньому стоїть.
//!
//! Межа — як у MC: Ctrl+U у звичайній гілці (`layout.c:1251`) міняє місцями
//! лише вміст — каталог, лістинг, позначки, курсор, `lwd`, панелізацію — разом
//! із його задачами; режим, сортування, формат, фільтр, `show_hidden` і
//! історія каталогів лишаються на боці. З `simple_swap` чи коли одна з
//! панелей не Listing боки міняються цілком.
//!
//! Відповідь фонової задачі адресується вмісту — його стабільним номером, а
//! не стороною: Ctrl+U під час повільного читання не кладе прочитане на
//! чужий бік.

use mc_panel::FileList;

use crate::navigation::PanelMode;

/// Вміст панелі: його задачі й те, що належить переходу.
pub(crate) struct PanelContent {
    /// Стабільний номер вмісту: адресат відповідей його задач.
    pub(crate) id: u64,
    /// Покоління переходів: новий перехід робить відповіді старих
    /// застарілими.
    pub(crate) nav: u64,
    /// Покоління перечитувань за стеженням: старіше перечитування, що
    /// прийшло другим, не перекриває новішого (codeReview261006 #77).
    pub(crate) reload: u64,
    /// Ім'я, на яке стати після переходу (F7, перехід до файла), і перехід,
    /// якому воно належить (`None` — ще не прив'язане: його візьме перший).
    pub(crate) pending_select: Option<(Option<u64>, std::ffi::OsString)>,
    /// Каталог вмісту в Opsbox (P-6.1, PT-6.21): відкритий `Dir` зі
    /// стеженням; новий — на кожному переході й з'єднанні.
    pub(crate) watch: Option<PanelDir>,
    /// Перехід, що йде: новий його замінює, а відпущена задача скасовується
    /// разом зі своєю відповіддю й знімає свій typeahead (EN-13.2).
    pub(crate) loading: Option<gpui::Task<()>>,
    /// Перечитування за стеженням, що йде: нове замінює попереднє.
    pub(crate) reloading: Option<gpui::Task<()>>,
}

/// Каталог панелі в Opsbox (PT-6.21): відкритий `Dir`, стеження за ним і
/// задача, що слухає зміни. Перечитування на зміну — `Dir.list`, прихований
/// `cd` — `Shell.hide` з цим `Dir`; Ctrl+U бере його разом із вмістом.
pub(crate) struct PanelDir {
    /// Логічний шлях каталогу (`Listing.path`).
    pub(crate) path: mc_vfs::VfsPath,
    pub(crate) dir: mc_session::Dir,
    pub(crate) _watch: mc_session::DirWatch,
    pub(crate) _task: gpui::Task<()>,
}

impl PanelContent {
    fn new(id: u64) -> Self {
        Self { id, nav: 0, reload: 0, pending_select: None, watch: None, loading: None, reloading: None }
    }

    /// Скидання сесії: задачі, стеження й курсор після завантаження — геть;
    /// каталог і лістинг лишаються (`reset_session_state`).
    pub(crate) fn session_reset(&mut self) {
        self.pending_select = None;
        self.watch = None;
        self.loading = None;
        self.reloading = None;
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
    /// Попередній зразок швидкого пошуку (I-11.8): подвійне Ctrl+S повторює.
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

/// Боки → конфіг: зміна з інтерфейсу (Listing format, Ctrl+U).
pub(crate) fn formats_to(panels: &[PanelSide; 2], config: &mut mc_config::Config) {
    for (formats, panel) in config.panel_formats.iter_mut().zip(panels) {
        *formats = panel.formats.clone();
    }
}

/// Ctrl+U (`swap_panels`, `layout.c:1251`): `whole` — боки цілком (з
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

    /// TS-15: зміна конфігу ззовні — формати на боках; Ctrl+U цілком —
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
}
