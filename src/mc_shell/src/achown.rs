//! «Advanced chown» (`achown.c`): права трьома кнопками `[rwx]` з
//! прапорцями `+ - =`, власник і група — кнопками зі списком-вікном.

use crate::operations::Attempt;
use mc_vfs::VfsPath;

use super::*;
use crate::dialog::DialogKey;
use crate::dialog_base::{Escape, Widget, WidgetId};

/// `BX` + `x` кнопок (`advanced_chown_but`), у колонках діалогу.
const PERM_X: [usize; 3] = [8, 16, 24];
const USER_X: usize = 34;
const GROUP_X: usize = 52;
/// Діалог: `cols = 74`, `lines = 12` (+2 для кількох файлів).
pub(crate) const COLS: usize = 74;
const RWX: &[u8; 3] = b"rwx";

/// Список «owner» / «group» (`user_group_button_cb`).
pub(crate) struct OwnerList {
    owner: bool,
    items: Vec<String>,
    selected: usize,
    top: usize,
    initial: usize,
}

const LIST_ROWS: usize = 12;

/// Що зробити, коли діалог закрився (`dlg_run`).
#[derive(Clone, Copy)]
enum Outcome {
    Enter,
    SetAll,
    Skip,
    Cancel,
}

pub(crate) struct AdvChown {
    /// Позначені файли, поточний — перший.
    queue: Vec<VfsPath>,
    /// Користувачі й групи тієї машини, де лежать файли.
    users: Vec<(u32, String)>,
    groups: Vec<(u32, String)>,
    files_on_begin: usize,
    /// Кнопки «Set all» / «Skip» (`panel->marked >= 2`).
    pub(crate) multi: bool,
    /// `ch_cmode`, `sf_stat.st_uid`, `sf_stat.st_gid`.
    mode: u32,
    uid: u32,
    gid: u32,
    /// `ch_flags`: 9 прапорців прав, власник, група.
    flags: [u8; 11],
    flag_pos: usize,
    x_toggle: u32,
    /// `hotpos` кожної з трьох кнопок прав; `None` — ще не мала фокуса.
    hotpos: [Option<usize>; 3],
    /// Віджет у фокусі: 0–2 права, 3 власник, 4 група, далі кнопки.
    focus: usize,
    list: Option<OwnerList>,
    outcome: Outcome,
}

impl AdvChown {
    fn buttons(&self) -> &'static [&'static str] {
        if self.multi {
            &["Set &all", "S&kip", "&Set", "&Cancel"]
        } else {
            &["&Set", "&Cancel"]
        }
    }

    fn widget_count(&self) -> usize {
        5 + self.buttons().len()
    }

    /// `set_perm_by_flags`: що показує кнопка прав `f`.
    fn perm_text(&self, f: usize) -> String {
        (0..3)
            .map(|i| match self.flags[f * 3 + i] {
                b'+' => RWX[i] as char,
                b'-' => '-',
                _ if self.mode & (1 << (8 - f * 3 - i)) != 0 => RWX[i] as char,
                _ => '-',
            })
            .collect()
    }

    /// `get_mode`.
    fn get_mode(&self) -> u32 {
        self.mode_from(self.mode)
    }

    /// `get_mode` від режиму іншого файлу (`apply_advanced_chowns`).
    fn mode_from(&self, base: u32) -> u32 {
        let mut m = base & !0o777;
        for bit in 0..9 {
            let mask = 1 << (8 - bit);
            match self.flags[bit] {
                b'+' => m |= mask,
                b'-' => {}
                _ => m |= base & mask,
            }
        }
        m
    }

    /// `MSG_FOCUS` кнопки прав.
    fn focus_widget(&mut self, focus: usize) {
        self.focus = focus;
        if focus < 3 {
            let hot = *self.hotpos[focus].get_or_insert(0);
            self.flag_pos = focus * 3 + hot;
        }
    }

    fn select_next(&mut self) {
        self.focus_widget((self.focus + 1) % self.widget_count());
    }

    fn select_prev(&mut self) {
        let n = self.widget_count();
        self.focus_widget((self.focus + n - 1) % n);
    }

    /// `inc_flag_pos`: `true` — лишаємось на кнопці.
    fn inc_flag_pos(&mut self) -> bool {
        if self.flag_pos == 10 {
            self.flag_pos = 0;
            return false;
        }
        self.flag_pos += 1;
        !self.flag_pos.is_multiple_of(3)
    }

    fn dec_flag_pos(&mut self) -> bool {
        if self.flag_pos == 0 {
            self.flag_pos = 10;
            return false;
        }
        self.flag_pos -= 1;
        !(self.flag_pos + 1).is_multiple_of(3)
    }

    /// Клавіша на кнопці прав (`perm_button_callback`). `true` — оброблено
    /// повністю; інакше її ще бачить діалог.
    fn perm_key(&mut self, key: &str, ch: Option<char>) -> bool {
        let f = self.focus;
        let hot = self.hotpos[f].unwrap_or(0);
        match (key, ch) {
            ("right", _) => {
                let stay = self.inc_flag_pos();
                self.hotpos[f] = Some(self.flag_pos % 3);
                if !stay {
                    self.select_next();
                }
                true
            }
            ("left", _) => {
                let stay = self.dec_flag_pos();
                self.hotpos[f] = Some(self.flag_pos % 3);
                if !stay {
                    self.select_prev();
                }
                true
            }
            (_, Some(c @ ('+' | '-' | '=' | '*'))) => {
                let c = if c == '*' { b'=' } else { c as u8 };
                self.flag_pos = f * 3 + hot;
                self.flags[self.flag_pos] = c;
                // `send_message (w, NULL, MSG_KEY, KEY_RIGHT, NULL)`.
                let stay = self.inc_flag_pos();
                self.hotpos[f] = Some(self.flag_pos % 3);
                if !stay {
                    self.select_next();
                }
                false
            }
            (_, Some(c @ ('r' | 'w' | 'x' | ' '))) => {
                let i = match c {
                    'r' => 0,
                    'w' => 1,
                    'x' => 2,
                    _ => hot,
                };
                self.hotpos[f] = Some(i);
                self.flag_pos = f * 3 + i;
                let shown = self.perm_text(f).as_bytes()[i];
                self.flags[self.flag_pos] = if shown == b'-' { b'+' } else { b'-' };
                c == ' '
            }
            (_, Some(c @ ('1' | '2' | '4'))) => {
                let i = match c {
                    '1' => 0,
                    '2' => 1,
                    _ => 2,
                };
                self.hotpos[f] = Some(i);
                self.flag_pos = f * 3 + i;
                self.flags[self.flag_pos] = b'=';
                false
            }
            _ => false,
        }
    }

    /// `advanced_chown_callback`: Alt / Ctl + r, w, x — стовпчик для всіх
    /// трьох класів.
    fn toggle_column(&mut self, parm: u32, column: usize) {
        let value = if self.x_toggle & (1 << parm) != 0 { b'-' } else { b'+' };
        for class in 0..3 {
            self.flags[class * 3 + column] = value;
        }
        self.x_toggle ^= 1 << parm;
    }

    /// Ім'я власника з таблиці машини файла; нема — номер.
    fn user_name(&self) -> String {
        self.users
            .iter()
            .find(|(id, _)| *id == self.uid)
            .map_or_else(|| self.uid.to_string(), |(_, n)| n.clone())
    }

    fn group_name(&self) -> String {
        self.groups
            .iter()
            .find(|(id, _)| *id == self.gid)
            .map_or_else(|| self.gid.to_string(), |(_, n)| n.clone())
    }

    fn open_list(&mut self, owner: bool) {
        let mut names: Vec<String> = if owner { &self.users } else { &self.groups }
            .iter()
            .map(|(_, n)| n.clone())
            .collect();
        names.sort();
        let mut items = vec!["<Unknown>".to_string()];
        items.extend(names);
        let current = if owner { self.user_name() } else { self.group_name() };
        let selected = items.iter().position(|n| *n == current).unwrap_or(0);
        self.list = Some(OwnerList {
            owner,
            top: selected.saturating_sub(LIST_ROWS - 1),
            selected,
            initial: selected,
            items,
        });
    }

    /// Закриття списку: `enter` — прийняти вибір, `step` — Left/Right.
    fn close_list(&mut self, accept: bool, step: Option<bool>) {
        let Some(list) = self.list.take() else {
            return;
        };
        if accept && list.selected != list.initial {
            let name = &list.items[list.selected];
            let id = if list.owner { &self.users } else { &self.groups }
                .iter()
                .find(|(_, n)| n == name)
                .map(|(id, _)| *id);
            if let Some(id) = id {
                if list.owner {
                    self.uid = id;
                    self.flags[9] = b'+';
                } else {
                    self.gid = id;
                    self.flags[10] = b'+';
                }
            }
        }
        // Вліво з групи — список власника, вправо з власника — список групи.
        match step {
            Some(false) => {
                self.select_prev();
                if !list.owner {
                    self.open_list(true);
                }
            }
            Some(true) => {
                self.select_next();
                if list.owner {
                    self.open_list(false);
                }
            }
            None => {}
        }
    }

    /// Рядок списку власника чи групи мишею: вибрати; подвійний клік —
    /// прийняти, як Enter.
    pub(crate) fn list_click(&mut self, index: usize, double: bool) {
        if let Some(list) = self.list.as_mut()
            && index < list.items.len()
        {
            list.selected = index;
            if double {
                self.close_list(true, None);
            }
        }
    }

    /// Вибраний рядок і довжина відкритого списку — для колеса.
    pub(crate) fn list_place(&self) -> Option<(usize, usize)> {
        self.list.as_ref().map(|list| (list.selected, list.items.len()))
    }

    /// Кнопка прав мишею (`perm_button_mouse_callback`): фокус на ній, а
    /// знак під мишею — той, що перемкне пробіл.
    fn perm_click(&mut self, f: usize, column: usize) {
        self.hotpos[f] = Some(column.saturating_sub(1).min(2));
        self.focus_widget(f);
    }

    fn list_key(&mut self, key: &str) {
        let Some(list) = self.list.as_mut() else {
            return;
        };
        let last = list.items.len().saturating_sub(1);
        match key {
            "up" => list.selected = list.selected.saturating_sub(1),
            "down" => list.selected = (list.selected + 1).min(last),
            "pageup" => list.selected = list.selected.saturating_sub(LIST_ROWS - 1),
            "pagedown" => list.selected = (list.selected + LIST_ROWS - 1).min(last),
            "home" => list.selected = 0,
            "end" => list.selected = last,
            "enter" => return self.close_list(true, None),
            "left" => return self.close_list(true, Some(false)),
            "right" => return self.close_list(true, Some(true)),
            _ => return,
        }
        if list.selected < list.top {
            list.top = list.selected;
        } else if list.selected >= list.top + LIST_ROWS {
            list.top = list.selected + 1 - LIST_ROWS;
        }
    }

    /// `B_*` кнопки у фокусі.
    fn button_outcome(&self, index: usize) -> Outcome {
        match self.buttons()[index] {
            "Set &all" => Outcome::SetAll,
            "S&kip" => Outcome::Skip,
            "&Set" => Outcome::Enter,
            _ => Outcome::Cancel,
        }
    }
}

impl McShell {
    /// `advanced_chown_cmd`.
    pub(crate) fn advanced_chown(&mut self, _: &ChangeOwnAdvanced, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.fs_allowed(crate::fsop::FsCommand::Attrs, None, cx) {
            return;
        }
        let queue: Vec<VfsPath> = self.operation_targets(false).into_iter().map(|t| t.path).collect();
        if queue.is_empty() {
            return;
        }
        let files_on_begin = queue.len().max(1);
        self.attrs_begin();
        self.achown_show(queue, files_on_begin, cx);
    }

    fn achown_show(&mut self, queue: Vec<VfsPath>, files_on_begin: usize, cx: &mut Context<Self>) {
        let Some(path) = queue.first().cloned() else {
            self.achown_finish(cx);
            return;
        };
        // Сесії нема — решту черги не оброблено: команда перервана, і
        // позначки лишаються для повтору (SO-5.3, R-272).
        let Some(host) = self.quiet() else {
            self.attrs_abort();
            self.achown_finish(cx);
            return;
        };
        // Списки — користувачі й групи тієї машини, де лежить файл. Вузол і
        // таблиці конвеєром — одне очікування (PT-6.17); заглушка з кінцем
        // на Esc (R-254).
        let mc_session::Found { object, reply } = host.files().node(&path, true);
        let tables = object.owner_tables();
        let read = async move {
            let (meta, tables) = futures::join!(reply, tables);
            (meta.ok(), tables.unwrap_or_else(|err| {
                log::warn!("owner tables: {err}");
                Default::default()
            }))
        };
        self.wait_for(Some(self.link_target()), "Waiting for the host", read,
            |this, cx| {
                this.attrs_abort();
                this.achown_finish(cx);
            },
            move |this, (meta, (users, groups)), cx| {
                // `mc_stat`: не вдалося — кінець, як у MC.
                let Some(meta) = meta else {
                    // Решту черги не оброблено: кінець лишає позначки
                    // (SO-5.3, R-197).
                    this.attrs_error();
                    this.attrs_abort();
                    this.achown_finish(cx);
                    return;
                };
                let mut dialog = AdvChown {
                    multi: queue.len() >= 2,
                    files_on_begin,
                    mode: meta.mode,
                    uid: meta.uid,
                    gid: meta.gid,
                    flags: [b'='; 11],
                    flag_pos: 0,
                    x_toggle: 0o70,
                    hotpos: [None; 3],
                    focus: 0,
                    list: None,
                    queue,
                    users,
                    groups,
                    outcome: Outcome::Cancel,
                };
                dialog.focus_widget(0);
                this.show_dialog(dialog);
                cx.notify();
            },
            cx,
        );
    }

    pub(crate) fn achown_finish(&mut self, cx: &mut Context<Self>) {
        self.file_attrs_finish(cx);
    }

    /// Права й власник файла (`try_advanced_chown`, `achown.c:807`) — одним
    /// `setAttributes` (bigjob opsbox-protocol PT-6.17): власник перед
    /// правами (I-12.23), щоб `chown` не зняв щойно поставлений setuid.
    fn achown_attributes(mode: u32, owner: (Option<u32>, Option<u32>)) -> mc_vfs::Attributes {
        mc_vfs::Attributes { uid: owner.0, gid: owner.1, mode: Some(mc_vfs::ModeMasks::exact(mode)), times: None }
    }

    /// Помилка — запит із повтором. `false` — Abort.
    async fn achown_try(
        host: &mc_session::Session,
        this: &crate::operations::WorldShell,
        cx: &mut gpui::AsyncApp,
        path: &VfsPath,
        mode: u32,
        owner: (Option<u32>, Option<u32>),
    ) -> bool {
        let attributes = Self::achown_attributes(mode, owner);
        Self::try_fs_titled(this, cx, path, || {
            let set = host.files().set_attributes(path, &attributes);
            async move { Self::attrs_outcome(&attributes, set.await) }
        })
        .await
            != Attempt::Abort
    }

    fn achown_close(&mut self, outcome: Outcome, mut dialog: AdvChown, cx: &mut Context<Self>) {
        let mut queue = std::mem::take(&mut dialog.queue);
        let files_on_begin = dialog.files_on_begin;
        let uid = if dialog.flags[9] == b'+' { dialog.uid } else { u32::MAX };
        let gid = if dialog.flags[10] == b'+' { dialog.gid } else { u32::MAX };
        if queue.is_empty() {
            return;
        }
        let current = queue.remove(0);
        let mode = dialog.get_mode();
        let owner = Self::owner_ids(uid, gid);
        match outcome {
            Outcome::Cancel => {
                self.attrs_abort();
                self.achown_show(Vec::new(), files_on_begin, cx);
            }
            Outcome::Skip => self.achown_show(queue, files_on_begin, cx),
            Outcome::Enter => self.run_fs_task(cx, move |host, this, mut cx| async move {
                // Єдиний чи останній файл — просте повідомлення; з кількох —
                // запит із повтором, Abort зупиняє решту (`advanced_chown_cmd`).
                let go_on = if queue.is_empty() {
                    // «Ignore all» діє й на останньому файлі (SO-5.6).
                    let ignore = this.update(&mut cx, |this, _| this.attrs_ignore_all()).unwrap_or(false);
                    let attributes = Self::achown_attributes(mode, owner);
                    let set = host.files().set_attributes(&current, &attributes).await;
                    if let Err((what, err)) = Self::attrs_outcome(&attributes, set) {
                        Self::file_error_message(&this, &mut cx, &what, &current, err, ignore);
                    }
                    true
                } else {
                    Self::achown_try(&host, &this, &mut cx, &current, mode, owner).await
                };
                this.update(&mut cx, |this, cx| this.achown_show(if go_on { queue } else { Vec::new() }, files_on_begin, cx));
            }),
            // `apply_advanced_chowns`: права кожного файлу — від його власного
            // режиму, власник і група — вибрані.
            Outcome::SetAll => self.run_fs_task(cx, move |host, this, mut cx| async move {
                if Self::achown_try(&host, &this, &mut cx, &current, mode, owner).await {
                    for path in queue {
                        if this.cancelled() {
                            break;
                        }
                        // Файл зник — наступний, як у MC.
                        let Ok(meta) = host.files().metadata(&path, true).await else {
                            continue;
                        };
                        if !Self::achown_try(&host, &this, &mut cx, &path, dialog.mode_from(meta.mode), owner).await {
                            break;
                        }
                    }
                }
                this.update(&mut cx, |this, cx| this.achown_show(Vec::new(), files_on_begin, cx));
            }),
        }
    }
}

impl AdvChown {
    /// Фокус бази — і кнопці прав: `MSG_FOCUS` ставить `flag_pos` на її
    /// `hotpos`. Фокус пішов зі списку власника — список закривається.
    fn sync_focus(&mut self, cx: &crate::dialog::DialogCx) {
        if let Some(focus) = cx.focus()
            && focus != self.focus
        {
            if self.list.is_some() {
                self.close_list(false, None);
            }
            self.focus_widget(focus);
        }
    }
}

/// Віджети: три кнопки прав, кнопки власника й групи (власні — клавіші
/// їхні), далі кнопки внизу з `A_BUTTON`.
const A_OWNER: WidgetId = 3;
const A_GROUP: WidgetId = 4;
const A_BUTTON: WidgetId = 5;

impl crate::dialog::Dialog for AdvChown {
    fn context(&self) -> &'static str {
        "achown"
    }

    fn widgets(&self) -> Vec<Widget> {
        let mut widgets: Vec<Widget> = (0..A_BUTTON).map(Widget::own).collect();
        widgets.extend(self.buttons().iter().enumerate().map(|(i, label)| {
            let button = Widget::button(A_BUTTON + i, *label);
            match *label {
                "&Set" => button.default(),
                "&Cancel" => button.cancel(),
                _ => button,
            }
        }));
        widgets
    }

    /// Відкритий список власника — вкладений рівень (окремий діалог MC):
    /// Esc закриває лише його.
    fn escape(&mut self) -> Escape {
        if self.list.take().is_some() { Escape::Back(None) } else { Escape::Close }
    }

    fn pressed(&mut self, id: WidgetId, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.outcome = self.button_outcome(id - A_BUTTON);
        DialogKey::Pass
    }

    /// Клавіші кнопок прав і списку власника (`perm_button_callback`,
    /// `advanced_chown_callback`); решту — Tab, кнопки, гарячі літери —
    /// веде база.
    fn key(&mut self, keystroke: &gpui::Keystroke, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        self.sync_focus(cx);
        let key = keystroke.key.as_str();
        let m = &keystroke.modifiers;
        if self.list.is_some() {
            self.list_key(key);
            cx.set_focus(self.focus);
            return DialogKey::Taken;
        }
        if m.alt || m.control {
            let column = match key {
                "r" => 0,
                "w" => 1,
                "x" => 2,
                _ => return DialogKey::Pass,
            };
            let parm = if m.alt { column as u32 + 3 } else { column as u32 };
            self.toggle_column(parm, column);
            return DialogKey::Taken;
        }
        let ch = keystroke.key_char.as_deref().and_then(|c| c.chars().next());
        if self.focus < 3 {
            let own = matches!(key, "left" | "right") || matches!(ch, Some('+' | '-' | '=' | '*' | 'r' | 'w' | 'x' | '1' | '2' | '4'));
            if own {
                self.perm_key(key, ch);
                cx.set_focus(self.focus);
                return DialogKey::Taken;
            }
        }
        DialogKey::Pass
    }

    /// Enter і пробіл: на кнопці власника — список, у списку — вибір, на
    /// кнопці прав пробіл перемикає знак під `hotpos`; Enter на кнопці прав —
    /// типова «Set» (база).
    fn action(&mut self, action: &dyn gpui::Action, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        self.sync_focus(cx);
        let any = action.as_any();
        // Відкритий список — вкладений рівень: Tab і Sht-Tab фокуса з нього
        // не забирають, як у MC список закривається раніше (R-258).
        if self.list.is_some() && (any.is::<crate::DialogNext>() || any.is::<crate::DialogPrev>()) {
            return DialogKey::Taken;
        }
        let (ok, toggle) = (any.is::<DialogOk>(), any.is::<DialogToggle>());
        if !ok && !toggle {
            return DialogKey::Pass;
        }
        if self.list.is_some() {
            if ok {
                self.close_list(true, None);
            }
            return DialogKey::Taken;
        }
        match self.focus {
            A_OWNER | A_GROUP => {
                self.open_list(self.focus == A_OWNER);
                DialogKey::Taken
            }
            f if f < 3 && toggle => {
                self.perm_key("space", Some(' '));
                DialogKey::Taken
            }
            _ => DialogKey::Pass,
        }
    }

    /// Кнопка прав мишею: фокус на ній, знак під мишею — той, що перемкне
    /// пробіл (`perm_button_mouse_callback`).
    /// Кнопка прав — фокус і знак під мишею; кнопка власника чи групи —
    /// фокус і список, як пробіл.
    fn click_at(&mut self, part: usize, column: usize, cx: &mut crate::dialog::DialogCx) -> DialogKey {
        // Клік поза відкритим списком спершу закриває його без вибору (R-258).
        if self.list.is_some() {
            self.close_list(false, None);
        }
        if part == A_OWNER || part == A_GROUP {
            self.focus_widget(part);
            self.open_list(part == A_OWNER);
        } else {
            self.perm_click(part, column);
            self.perm_key("space", Some(' '));
        }
        cx.set_focus(part);
        DialogKey::Taken
    }

    fn click_row(&mut self, index: usize, clicks: usize, _: &mut crate::dialog::DialogCx) -> DialogKey {
        self.list_click(index, clicks >= 2);
        DialogKey::Taken
    }

    fn wheel(&mut self, _: usize, up: bool, _: &mut crate::dialog::DialogCx) -> DialogKey {
        if let Some((current, len)) = self.list_place()
            && (if up { current > 0 } else { current + 1 < len })
        {
            self.list_key(if up { "up" } else { "down" });
        }
        DialogKey::Taken
    }

    /// Вміст діалогу (`advanced_chown_dlg_create` + `advanced_chown_refresh`).
    fn render(&self, rcx: &crate::dialog::RenderCx) -> crate::dialog::DialogView {
        let theme = rcx.theme(false);
        let m = rcx.metrics();
        let width = (COLS - 6).min(rcx.columns.saturating_sub(6)).max(20);
        // Колонки вмісту: діалог мінус три знакомісця зліва.
        let at = |x: usize| x - 3;
        let blank = |n: usize| rcx.text(" ".repeat(n), theme.dialog, Some(n));
        // Рядок із шматків, поставлених на свої колонки.
        let place = |parts: Vec<(usize, AnyElement, usize)>| {
            let mut row = div().flex().flex_none();
            let mut col = 0;
            for (x, element, w) in parts {
                if x > col {
                    row = row.child(blank(x - col));
                    col = x;
                }
                row = row.child(element);
                col += w;
            }
            if col < width {
                row = row.child(blank(width - col));
            }
            row.into_any_element()
        };
        let file = self.queue.first().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()).unwrap_or_default();
        let index = if self.files_on_begin == 1 { 1 } else { self.files_on_begin - self.queue.len() + 1 };
        let label = format!("{} ({index}/{})", pad_right(&mc_text::truncate_middle(&file, COLS - 20), COLS - 20), self.files_on_begin);
        let header = |x: usize, s: &str| (at(x), rcx.text(s.into(), theme.dialog, Some(s.len())), s.len());
        let headers = place(vec![header(PERM_X[0], "owner"), header(PERM_X[1], "group"), header(PERM_X[2], "other"), header(USER_X, "owner"), header(GROUP_X, "group")]);
        // Кнопки прав: `[rwx]`, знак під `hotpos` — гарячим кольором.
        let perm = |f: usize| {
            let focused = rcx.focused(f);
            let style = if focused { theme.dialog_focus } else { theme.dialog };
            let hot = if focused { theme.dialog_hotkey_focus } else { theme.dialog_hotkey };
            let text = self.perm_text(f);
            let mut row = div().flex().flex_none().child(rcx.text("[".into(), style, Some(1)));
            for (i, c) in text.chars().enumerate() {
                let s = if self.hotpos[f] == Some(i) { hot } else { style };
                row = row.child(rcx.text(c.to_string(), s, Some(1)));
            }
            let button = row.child(rcx.text("]".into(), style, Some(1)));
            (at(PERM_X[f]), rcx.at(button, f), 5)
        };
        let owner_button = |x: usize, name: String, focus: usize| {
            let style = if rcx.focused(focus) { theme.dialog_focus } else { theme.dialog };
            let s = format!("[{name}]");
            let w = mc_text::display_width(&s);
            (at(x), rcx.at(rcx.text(s, style, Some(w)), focus), w)
        };
        let buttons_row = place(vec![perm(0), perm(1), perm(2), owner_button(USER_X, self.user_name(), 3), owner_button(GROUP_X, self.group_name(), 4)]);
        let flag_text = |s: String| {
            let w = s.len();
            rcx.text(s, theme.dialog, Some(w))
        };
        let perm_flags = |f: usize| {
            let s: String = self.flags[f * 3..f * 3 + 3].iter().map(|&b| b as char).collect();
            (at(PERM_X[f] + 1), flag_text(s), 3)
        };
        let flags_row = place(vec![
            (0, flag_text("Flag".into()), 4),
            perm_flags(0),
            perm_flags(1),
            perm_flags(2),
            (at(USER_X + 1), flag_text((self.flags[9] as char).to_string().repeat(15)), 15),
            (at(GROUP_X + 1), flag_text((self.flags[10] as char).to_string().repeat(15)), 15),
        ]);
        let mode = format!("Permissions (octal): {:o}", self.get_mode());
        let mut body = div()
            .relative()
            .flex()
            .flex_col()
            .child(rcx.text(pad_right(&label, width), theme.dialog, Some(width)))
            .child(mc_widget::separator(width, theme.dialog, m))
            .child(headers)
            .child(buttons_row)
            .child(flags_row)
            .child(rcx.text(pad_right(&mode, width), theme.dialog, Some(width)));
        // Ряди кнопок по два: лівий кінчається на середині, правий — з
        // середини + 1.
        let labels = self.buttons();
        for pair in 0..labels.len() / 2 {
            let (a, b) = (labels[pair * 2], labels[pair * 2 + 1]);
            let default_a = a == "&Set";
            let wa = mc_widget::button_width(a, default_a);
            let xa = at(COLS / 2 - wa);
            let xb = at(COLS / 2 + 1);
            body = body.child(mc_widget::separator(width, theme.dialog, m)).child(place(vec![
                (xa, rcx.button(A_BUTTON + pair * 2, &theme), wa),
                (xb, rcx.button(A_BUTTON + pair * 2 + 1, &theme), mc_widget::button_width(b, false)),
            ]));
        }
        let popup = self.render_list(rcx, &theme);
        let mut view = crate::dialog::DialogView::new("Chown advanced command", width, body.into_any_element()).at(crate::dialog::Place::Center).keyed(self.multi);
        view.popup = popup;
        view
    }

    fn finish(self: Box<Self>, end: crate::dialog::DialogEnd, shell: &mut McShell, _: &mut Window, cx: &mut Context<McShell>) {
        // Знято зміною сесії: черги не вести, панелі не перечитувати (TS-2.2).
        if end == crate::dialog::DialogEnd::Dismissed {
            return;
        }
        let outcome = if end == crate::dialog::DialogEnd::Done { self.outcome } else { Outcome::Cancel };
        shell.achown_close(outcome, *self, cx);
    }

    crate::dialog::dialog_any!();
}

impl AdvChown {
    /// Список власника чи групи: `dlg_create (y - 1, x + 1, lines + 2, 17)`
    /// від кнопки — поверх усього діалогу, вище й нижче його рамки.
    /// Координати — від лівого верхнього кута діалогу.
    fn render_list(&self, rcx: &crate::dialog::RenderCx, theme: &Theme) -> Option<AnyElement> {
        let m = rcx.metrics();
        let list = self.list.as_ref()?;
        let x = if list.owner { USER_X } else { GROUP_X } + 1;
        let lines = if self.multi { 14 } else { 12 };
        let rows = lines + 2;
        let inner = rows - 2;
        let listbox = mc_widget::listbox_rows(&list.items, list.top, list.selected, inner, 15, theme.dialog, theme.listbox_focus, m);
        let marks = mc_widget::listbox_scroll_marks(list.items.len(), list.top, list.selected, inner);
        let title = if list.owner { "owner" } else { "group" };
        Some(
            div()
                .absolute()
                .top(-m.line_height)
                .left(m.width_of(x))
                .child(rcx.wheel(mc_widget::compact_dialog(title, 17, rows, theme.dialog, theme.dialog_title, theme.shadow, m, listbox, &marks), 0))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialog::Dialog as _;

    /// DB-3.1: Esc з відкритим списком власника закриває лише список,
    /// наступний — діалог.
    #[test]
    fn esc_закриває_спершу_список() {
        let mut dialog = AdvChown {
            queue: Vec::new(),
            users: vec![(0, "root".into())],
            groups: vec![(0, "root".into())],
            files_on_begin: 1,
            multi: false,
            mode: 0o644,
            uid: 0,
            gid: 0,
            flags: [b'='; 11],
            flag_pos: 0,
            x_toggle: 0o70,
            hotpos: [None; 3],
            focus: 0,
            list: None,
            outcome: Outcome::Cancel,
        };
        dialog.open_list(true);
        assert_eq!(dialog.escape(), Escape::Back(None));
        assert!(dialog.list.is_none());
        assert_eq!(dialog.escape(), Escape::Close);
    }
}
