//! Дрібні команди панелі з `[panel]` і `[filemanager:xmap]` MC.

use super::*;

impl McShell {
    /// Sht-F5 / Sht-F6 / Sht-F8: лише запис під курсором.
    pub(crate) fn copy_single(&mut self, _: &CopySingle, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_copy_dialog_for(mc_fileops::Mode::Copy, true, cx);
    }

    pub(crate) fn move_single(&mut self, _: &MoveSingle, _w: &mut Window, cx: &mut Context<Self>) {
        // Перейменування розділу нема (MD-5.2).
        if !self.fs_allowed(crate::fsop::FsCommand::MoveSingle, None, cx) {
            return;
        }
        self.open_copy_dialog_for(mc_fileops::Mode::Move, true, cx);
    }

    pub(crate) fn delete_single(&mut self, _: &DeleteSingle, _w: &mut Window, cx: &mut Context<Self>) {
        self.delete_entries(true, false, cx);
    }

    /// Sht-F3 (`view_raw_cmd`): завжди текстом — без Markdown, картинок і
    /// дій `mc.ext.ini` (SPEC I-18.10).
    pub(crate) fn view_raw(&mut self, _: &ViewRaw, window: &mut Window, cx: &mut Context<Self>) {
        // У перегляді — відрендерене ↔ сире того самого файла.
        if self.is_viewing() {
            self.toggle_raw(window, cx);
            return;
        }
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        if entry.is_dir() {
            return;
        }
        // З архіву чи сервера — так само, на самому місці (SPEC §45.6).
        let path = entry.path();
        self.open_file(crate::open::OpenRequest::new(path, crate::open::Open::Raw), window, cx);
    }

    /// Ctl-PgDn (`CK_CdChild`): у каталог під курсором.
    pub(crate) fn cd_child(&mut self, _: &CdChild, _w: &mut Window, cx: &mut Context<Self>) {
        if self
            .list(self.active)
            .selected()
            .is_some_and(|e| !e.is_parent && e.sorts_as_dir())
        {
            self.navigate(self.active, crate::panelload::Nav::Enter, cx);
            cx.notify();
        }
    }

    /// Alt-o (`chdir_other_panel`): сусідня панель — у каталог під курсором,
    /// а для файлу — у батьківський, курсор — на нижчий запис.
    pub(crate) fn panel_other_cd(&mut self, _: &PanelOtherCd, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.list(self.active);
        let Some(entry) = list.selected() else {
            return;
        };
        // `..` — батьківський каталог панелі: шлях запису `..` в архіві не
        // нормалізується (codeReview260929 WGF #79).
        let (dir, select) = if entry.is_parent {
            (list.cwd.parent().unwrap_or(list.cwd.clone()), None)
        } else if entry.sorts_as_dir() {
            (entry.path(), None)
        } else {
            (list.cwd.parent().unwrap_or(list.cwd.clone()), list.cwd.file_name())
        };
        let other = self.active.other();
        self.set_mode(other, PanelMode::Listing);
        self.load_and_select(other, dir, select, cx);
        self.cursor_down(window, cx);
    }

    /// Alt-l (`chdir_to_readlink`): сусідня панель — туди, куди веде
    /// симлінк на каталог.
    pub(crate) fn panel_other_cd_link(&mut self, _: &PanelOtherCdLink, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        if entry.kind != mc_panel::EntryKind::Symlink || !entry.link_is_dir {
            return;
        }
        if !entry.path().is_local() {
            return;
        }
        let link = entry.path();
        self.cursor_down(window, cx);
        // Куди веде симлінк, знає хост (Opsbox).
        // Посилання на каталог, що не розкрилось, — з причиною, а не тиша
        // (CE-3.1): у MC `readlink` тут не падає, бо вид каталогу вже відомий.
        let context = format!("Cannot follow the link\n{}", link.display());
        self.call(self.panel_in_target(self.active), crate::call::Call::action().wait().context(context),
            move |host| async move { host.files().canonicalize(&link).await },
            |this, target, cx| {
                let other = this.active.other();
                this.set_mode(other, PanelMode::Listing);
                this.load_and_select(other, target, None, cx);
            },
            cx,
        );
    }

    fn cursor_down(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let list = self.active_list_mut();
        let next = (list.cursor + 1).min(list.entries().len().saturating_sub(1));
        list.move_to(next);
        cx.notify();
    }

    /// Alt-( і Alt-) (`panel_content_scroll_left` / `_right`), `ScrollHome`,
    /// `ScrollEnd`: зсув довгих імен активної панелі.
    pub(crate) fn scroll_left(&mut self, _: &ScrollLeft, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut().scroll_left();
        cx.notify();
    }

    pub(crate) fn scroll_right(&mut self, _: &ScrollRight, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut().scroll_right();
        cx.notify();
    }

    pub(crate) fn scroll_home(&mut self, _: &ScrollHome, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut().scroll_edge(false);
        cx.notify();
    }

    pub(crate) fn scroll_end(&mut self, _: &ScrollEnd, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut().scroll_edge(true);
        cx.notify();
    }

    /// Alt-i (`panel_sync_other`): сусідня — у той самий каталог, курсор на
    /// те саме ім'я.
    pub(crate) fn panel_other_sync(&mut self, _: &PanelOtherSync, _w: &mut Window, cx: &mut Context<Self>) {
        let list = self.list(self.active);
        let cwd = list.cwd.clone();
        let name = (!list.panelized)
            .then(|| list.selected().map(|e| e.name.clone()))
            .flatten();
        let other = self.active.other();
        self.set_mode(other, PanelMode::Listing);
        self.load_and_select(other, cwd, name, cx);
    }

    /// Alt-g / Alt-r / Alt-j: курсор на перший, середній, останній видимий
    /// запис (`move_*_on_screen`).
    fn cursor_on_screen(&mut self, which: usize, window: &mut Window, cx: &mut Context<Self>) {
        let lines = self.panel_lines(self.active, window).max(1);
        let list = self.active_list_mut();
        let count = list.entries().len();
        if count == 0 {
            return;
        }
        let visible = lines.min(count - list.top);
        let row = match which {
            0 => 0,
            1 => visible.saturating_sub(1) / 2,
            _ => visible.saturating_sub(1),
        };
        let target = list.top + row;
        list.move_to(target);
        cx.notify();
    }

    pub(crate) fn top_on_screen(&mut self, _: &TopOnScreen, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor_on_screen(0, window, cx);
    }

    pub(crate) fn middle_on_screen(&mut self, _: &MiddleOnScreen, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor_on_screen(1, window, cx);
    }

    pub(crate) fn bottom_on_screen(&mut self, _: &BottomOnScreen, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor_on_screen(2, window, cx);
    }

    /// Ctl-x Ctl-t (`CK_PutOtherTagged`): позначені сусідньої панелі.
    pub(crate) fn put_other_tagged(&mut self, _: &PutOtherTagged, _w: &mut Window, cx: &mut Context<Self>) {
        for name in self.tagged_names(self.active.other()) {
            self.put_into_prompt(&name, true, cx);
        }
    }

    /// Ctl-x r / Ctl-x Ctl-r (`put_link`): ціль симлінка під курсором.
    fn put_link(&mut self, side: Side, cx: &mut Context<Self>) {
        let target = self
            .list(side)
            .selected()
            .filter(|e| e.kind == mc_panel::EntryKind::Symlink)
            .and_then(|e| e.link_target.clone());
        if let Some(target) = target {
            self.put_into_prompt(target.as_os_str(), true, cx);
        }
    }

    pub(crate) fn put_current_link(&mut self, _: &PutCurrentLink, _w: &mut Window, cx: &mut Context<Self>) {
        self.put_link(self.active, cx);
    }

    pub(crate) fn put_other_link(&mut self, _: &PutOtherLink, _w: &mut Window, cx: &mut Context<Self>) {
        self.put_link(self.active.other(), cx);
    }

    /// Sht-F10 (`quit_cmd_internal (1)`): без запитання про вихід.
    pub(crate) fn quit_quiet(&mut self, _: &QuitQuiet, window: &mut Window, cx: &mut Context<Self>) {
        if self.program_running_on_screen() {
            cx.propagate();
            return;
        }
        self.quit_cmd(true, window, cx);
    }

}

/// Поле формату, за яким можна сортувати (`panel_get_sortable_field_by_format`).
fn sortable(cell: &crate::panelview::Cell) -> Option<mc_panel::SortField> {
    use crate::panelview::{Cell, Field};
    use mc_panel::SortField as S;
    let Cell::Field(field, _, _) = cell else {
        return None;
    };
    Some(match field {
        Field::Unsorted => S::Unsorted,
        Field::Name => S::Name,
        Field::Version => S::Version,
        Field::Extension => S::Extension,
        Field::Size => S::Size,
        Field::Mtime => S::MTime,
        Field::Atime => S::ATime,
        Field::Ctime => S::CTime,
        Field::Inode => S::Inode,
        _ => return None,
    })
}

impl McShell {
    /// `panel_toggle_sort_order_next` / `_prev`: сусіднє поле формату, за
    /// яким можна сортувати; поточного у форматі нема — з краю.
    fn sort_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let side = self.active;
        let cells: Vec<crate::panelview::Cell> =
            self.parsed_format(side, false).cells.into_iter().map(|(c, _, _)| c).collect();
        let current = self.list(side).sort.field;
        let index = cells.iter().position(|c| sortable(c) == Some(current));
        let found = if forward {
            index
                .and_then(|i| cells[i + 1..].iter().find_map(sortable))
                .or_else(|| cells.iter().find_map(sortable))
        } else {
            index
                .and_then(|i| cells[..i].iter().rev().find_map(sortable))
                .or_else(|| cells.iter().rev().find_map(sortable))
        };
        if let Some(field) = found {
            let list = self.list_mut(side);
            list.sort.field = field;
            list.resort();
            cx.notify();
        }
    }

    pub(crate) fn sort_next(&mut self, _: &SortNext, _w: &mut Window, cx: &mut Context<Self>) {
        self.sort_step(true, cx);
    }

    pub(crate) fn sort_prev(&mut self, _: &SortPrev, _w: &mut Window, cx: &mut Context<Self>) {
        self.sort_step(false, cx);
    }

    pub(crate) fn sort_reverse(&mut self, _: &SortReverse, _w: &mut Window, cx: &mut Context<Self>) {
        let list = self.active_list_mut();
        list.sort.reverse = !list.sort.reverse;
        list.resort();
        cx.notify();
    }

    pub(crate) fn sort_by_version(&mut self, _: &SortByVersion, _w: &mut Window, cx: &mut Context<Self>) {
        self.active_list_mut().set_sort_field_key(mc_panel::SortField::Version);
        cx.notify();
    }
}
