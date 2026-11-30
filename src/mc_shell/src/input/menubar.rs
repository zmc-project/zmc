//! Менюбар (§8): п'ять меню, випадні панелі, дії пунктів.

use super::*;

/// Відкрите меню: індекс меню і пункту; `dropped` — чи розгорнуте.
struct MenuState {
    menu: usize,
    item: usize,
    dropped: bool,
}

/// Смуга меню вікна (bigjob state-owners SO-2.1): відкрите меню, останнє
/// відкрите (Shift+F9) і клавіші правої колонки. Поля бачить лише цей
/// модуль; решта вікна питає `is_open` чи шар вводу (`input_layer`).
#[derive(Default)]
pub(crate) struct MenuBar {
    state: Option<MenuState>,
    /// Меню, відкрите востаннє (`menubar->selected`) — для Shift+F9.
    last: usize,
    /// Клавіші команд для правої колонки меню (із keymap).
    files: std::collections::HashMap<String, String>,
    /// Те саме для меню редактора — за іменем дії.
    editor: std::collections::HashMap<String, String>,
}

impl MenuBar {
    /// Сирий стан: назовні шару вводу — лише `input_layer` (R-51).
    pub(super) fn is_open(&self) -> bool {
        self.state.is_some()
    }

    /// Закрити; `true` — меню було відкрите.
    pub(crate) fn close(&mut self) -> bool {
        self.state.take().is_some()
    }

    /// Shift+F9: меню, відкрите востаннє, з `count` наявних.
    fn open_last(&mut self, count: usize, dropped: bool) {
        let menu = self.last.min(count.saturating_sub(1));
        self.state = Some(MenuState { menu, item: 0, dropped });
    }

    /// Вибір пункту: меню закривається й запам'ятовується для Shift+F9;
    /// віддає номери меню й пункту.
    fn take_for_run(&mut self) -> Option<(usize, usize)> {
        let state = self.state.take()?;
        self.last = state.menu;
        Some((state.menu, state.item))
    }
}

/// Клавіша в записі MC (`C-x q`, `M-c`, `F3`) із запису нашого keymap.
fn mc_key_name(keystroke: &str) -> String {
    keystroke
        .split_whitespace()
        .map(|chord| {
            let mut parts: Vec<&str> = chord.split('-').collect();
            let key = if chord.ends_with("--") {
                parts.truncate(parts.len().saturating_sub(2));
                "-".to_string()
            } else {
                parts.pop().unwrap_or_default().to_string()
            };
            let mut out = String::new();
            let mut shift = false;
            for modifier in parts {
                match modifier {
                    "ctrl" => out.push_str("C-"),
                    "alt" => out.push_str("M-"),
                    "shift" => shift = true,
                    _ => {}
                }
            }
            // `tty_keyname_to_keycode`: короткі імена `key_name_conv_tab`;
            // Shift зі знаком — велика літера, з функціональною — F11–F20,
            // з рештою — `S-` перед іменем.
            let function = key
                .strip_prefix('f')
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|_| key.len() > 1);
            let name = match key.as_str() {
                _ if function.is_some() => {
                    let n = function.unwrap_or_default();
                    let n = if shift && n <= 10 { n + 10 } else { n };
                    return format!("{out}F{n}");
                }
                // Цифровий блок MC показує самим знаком.
                "add" => "+".into(),
                "subtract" => "-".into(),
                "multiply" => "*".into(),
                "divide" => "/".into(),
                "enter" => "Enter".into(),
                "insert" => "Ins".into(),
                "delete" => "Del".into(),
                "home" => "Home".into(),
                "end" => "End".into(),
                // Назви клавіш GPUI — `pageup`, `pagedown`.
                "pgup" | "pageup" => "PgUp".into(),
                "pgdn" | "pagedown" => "PgDn".into(),
                "up" => "Up".into(),
                "down" => "Down".into(),
                "left" => "Left".into(),
                "right" => "Right".into(),
                "escape" => "Esc".into(),
                "backspace" => "Backspace".into(),
                "space" => "Space".into(),
                "tab" => "Tab".into(),
                k if shift && k.chars().count() == 1 => return format!("{out}{}", k.to_uppercase()),
                k => k.to_string(),
            };
            if shift {
                out.push_str("S-");
            }
            out.push_str(&name);
            out
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl McShell {
    /// Меню мишею (`menubar_mouse_callback`): заголовок — розгорнути, пункт
    /// під натиснутою кнопкою — підсвітити, відпущена над пунктом — виконати;
    /// клік поза меню — закрити.
    pub(crate) fn menu_title_down(&mut self, index: usize, cx: &mut Context<Self>) {
        self.menubar.state = Some(MenuState {
            menu: index,
            item: self.first_menu_entry(index),
            dropped: true,
        });
        cx.notify();
    }

    pub(crate) fn menu_title_drag(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.menubar.state.as_ref().is_some_and(|m| m.dropped && m.menu != index) {
            self.menu_title_down(index, cx);
        }
    }

    pub(crate) fn menu_item_hover(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(state) = self.menubar.state.as_mut()
            && state.item != index
        {
            state.item = index;
            cx.notify();
        }
    }

    pub(crate) fn menu_item_up(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.menubar.state.as_mut() {
            state.item = index;
        }
        self.menu_run(&MenuRun, window, cx);
    }

    pub(crate) fn menu_close_by_mouse(&mut self, cx: &mut Context<Self>) {
        self.menubar.state = None;
        cx.notify();
    }
    /// Shift+F9 (`menu_last_selected_cmd`): меню, яке відкривали востаннє.
    pub(crate) fn menu_last_selected(&mut self, _: &MenuLastSelected, _w: &mut Window, cx: &mut Context<Self>) {
        let count = self.menus().len();
        self.menubar.open_last(count, self.conf.config().options.drop_menus);
        cx.notify();
    }

    /// Клавіші для правої колонки меню — з keymap, який розібрав `main`.
    pub fn set_menu_shortcuts(&mut self, map: std::collections::HashMap<String, String>) {
        self.menubar.files = map;
    }

    pub fn set_editor_menu_shortcuts(&mut self, map: std::collections::HashMap<String, String>) {
        self.menubar.editor = map;
    }

    /// Клавіша пункту, як `menu_arrange` бере її з keymap.
    fn shortcut(&self, action: &dyn gpui::Action) -> Option<String> {
        let name = action.name().rsplit("::").next()?;
        let map = if self.active_editor().is_some() {
            &self.menubar.editor
        } else {
            &self.menubar.files
        };
        map.get(name).map(|k| mc_key_name(k))
    }

    /// Меню редактора (`edit_init_menu`, `editmenu.c`): лише пункти, що
    /// мають дію; меню «Format» без жодного — пропущено.
    fn editor_menus(&self) -> Vec<Menu> {
        use mc_editor::zed;
        vec![
            Menu {
                title: "&File",
                items: vec![
                    Item::entry("&New", EditNew),
                    Item::entry("&Close", ScreenClose),
                    Item::entry("&History...", EditorViewerHistory),
                    Item::Separator,
                    Item::entry("&Save", Save),
                    Item::entry("Save &as...", EditorSaveAs),
                    Item::entry("Compare with &disk", EditorCompareDisk),
                    // Нової в MC нема (SPEC §45.5).
                    Item::entry("Bac&kup file", BackupFile),
                    Item::Separator,
                    Item::entry("&Insert file...", EditorInsertFile),
                    Item::entry("Cop&y to file...", EditorBlockSave),
                    Item::Separator,
                    Item::entry("&User menu...", UserMenu),
                    Item::Separator,
                    Item::entry("A&bout...", About),
                    Item::Separator,
                    Item::entry("&Quit", ScreenClose),
                ],
            },
            Menu {
                title: "&Edit",
                items: vec![
                    Item::entry("&Undo", EditUndo),
                    Item::entry("&Redo", EditRedo),
                    Item::Separator,
                    Item::entry("To&ggle mark", BlockMark),
                    Item::entry("Mark &all", BlockMarkAll),
                    Item::entry("Unmar&k", BlockUnmark),
                    Item::Separator,
                    Item::entry("Cop&y", BlockCopy),
                    Item::entry("Mo&ve", BlockMove),
                    Item::entry("&Delete", BlockRemove),
                    Item::Separator,
                    Item::entry("Co&py to clipfile", BlockStore),
                    Item::entry("&Cut to clipfile", BlockCut),
                    // Те саме, що Shift+Insert (codeReview260927 WGF #93).
                    Item::entry("Pa&ste from clipfile", BlockPaste),
                    Item::Separator,
                    Item::entry("&Beginning", zed::MoveToBeginning),
                    Item::entry("&End", zed::MoveToEnd),
                ],
            },
            Menu {
                title: "&Search",
                items: vec![
                    Item::entry("&Search...", EditorSearch),
                    Item::entry("Search &again", EditorSearchContinue),
                    Item::entry("&Replace...", EditorReplace),
                    Item::Separator,
                    Item::entry("&Toggle bookmark", EditorBookmark),
                    Item::entry("&Next bookmark", EditorBookmarkNext),
                    Item::entry("&Prev bookmark", EditorBookmarkPrev),
                    Item::entry("&Flush bookmarks", EditorBookmarkFlush),
                ],
            },
            Menu {
                title: "&Command",
                items: vec![
                    Item::entry("&Go to line...", EditorGoto),
                    Item::entry("&Toggle line state", EditorShowNumbers),
                    Item::entry("Go to matching &bracket", zed::MoveToEnclosingBracket),
                    Item::entry("Toggle s&yntax highlighting", EditorSyntaxOnOff),
                    Item::Separator,
                    Item::entry("Encod&ing...", SelectCodepage),
                    Item::Separator,
                    Item::entry("&Refresh screen", Refresh),
                ],
            },
            Menu {
                title: "For&mat",
                items: vec![
                    Item::entry("Insert &literal...", EditorInsertLiteral),
                    Item::entry("Insert &date/time", EditorDate),
                    Item::Separator,
                    Item::entry("&Format paragraph", EditorParagraphFormat),
                    Item::entry("&Sort...", EditorSort),
                    Item::entry("&Paste output of...", EditorExternalCommand),
                ],
            },
            Menu {
                title: "&Window",
                items: vec![
                    Item::entry("&Next", ScreenNext),
                    Item::entry("&Previous", ScreenPrev),
                    Item::entry("&List...", ScreenList),
                ],
            },
            Menu {
                title: "&Options",
                items: vec![
                    Item::entry("&Editor...", OptionsEditor),
                    // `editmenu.c:240`: діалогу нема — секція [Save mode] editor.conf (DR-055).
                    Item::entry("Save &mode...", OptionsEditor),
                    Item::entry("Language e&xtensions...", LanguageExtensions),
                    Item::entry("Code &index...", CodeIndex),
                    Item::entry("Syntax &highlighting...", EditorSyntaxChoose),
                ],
            },
        ]
    }

    /// Склад меню — з `filemanager.c:176–317`. Пункти функцій, яких у ZMC
    /// немає (дерево каталогів, кодування панелі, FTP/Shell-посилання,
    /// Chattr, Undelete, Learn keys, Virtual FS),
    /// пропущені (SPEC §26.1).
    pub(crate) fn menus(&self) -> Vec<Menu> {
        if self.active_editor().is_some() {
            return self.editor_menus();
        }
        // Пункти меню Left / Right діють на панель свого меню
        // (`MENU_PANEL_IDX`): бік — у самій дії (EN-13.4).
        let panel = |side: Side| {
            let side = Some(side);
            vec![
                Item::entry("File listin&g", PanelListing { side }),
                Item::entry("&Quick view", PanelQuickView { side }),
                Item::entry("&Info", PanelInfo { side }),
                Item::entry("Paneli&ze", Panelize { side }),
                Item::Separator,
                Item::entry("&Listing format...", SetupListingFormat { side }),
                Item::entry("&Sort order...", Sort { side }),
                Item::entry("&Filter...", Filter { side }),
                Item::Separator,
                Item::entry("SFTP li&nk...", ConnectSftp { side }),
                Item::Separator,
                Item::entry("&Rescan", Reread),
            ]
        };
        // `update_menu`: при спліті одна над одною — Above і Below.
        let (first, last) = if self.conf.config().layout.vertical_split {
            ("&Left", "&Right")
        } else {
            ("&Above", "&Below")
        };
        vec![
            Menu {
                title: first,
                items: panel(Side::Left),
            },
            Menu {
                title: "&File",
                items: vec![
                    Item::entry("&View", View),
                    Item::entry("Vie&w file...", ViewFile),
                    Item::entry("&Filtered view", ViewFiltered),
                    Item::entry("&Edit", Edit),
                    Item::entry("&Copy", Copy),
                    // Нової в MC нема (SPEC §45.5).
                    Item::entry("&Backup file", BackupFile),
                    Item::entry("C&hmod", ChangeMode),
                    Item::entry("&Link", Link),
                    Item::entry("&Symlink", LinkSymbolic),
                    Item::entry("Relative symlin&k", LinkSymbolicRelative),
                    Item::entry("Edit s&ymlink", EditSymlink),
                    Item::entry("Ch&own", ChangeOwn),
                    Item::entry("&Advanced chown", ChangeOwnAdvanced),
                    Item::entry("&Rename/Move", Move),
                    Item::entry("&Mkdir", MakeDir),
                    Item::entry("&Delete", Delete),
                    Item::entry("&Quick cd", CdQuick),
                    Item::Separator,
                    Item::entry("Select &group", Select),
                    Item::entry("U&nselect group", Unselect),
                    Item::entry("&Invert selection", SelectInvert),
                    Item::Separator,
                    Item::entry("E&xit", Quit),
                ],
            },
            Menu {
                title: "&Command",
                items: vec![
                    Item::entry("&User menu", UserMenu),
                    Item::entry("&Find file", Find),
                    Item::entry("S&wap panels", Swap),
                    Item::entry("Switch &panels on/off", Shell),
                    Item::entry("&Compare directories", CompareDirs),
                    Item::entry("C&ompare files", CompareFiles),
                    Item::entry("E&xternal panelize", ExternalPanelize),
                    Item::entry("Show directory s&izes", DirSize),
                    Item::Separator,
                    Item::entry("Command &history", CommandHistory),
                    Item::entry("Viewed/edited files hi&story", EditorViewerHistory),
                    Item::entry("Di&rectory hotlist", HotList),
                    Item::entry("Active VFS &list", VfsList),
                    Item::entry("&Valises...", ValiseList),
                    // Без гарячої літери: `u` — у User menu, а вільні в меню
                    // лише k, q, y, z (DR-221).
                    Item::entry("Upload valise", ValiseSave),
                    Item::entry("Move c&amp...", MoveCamp),
                    Item::entry("Sessio&ns...", SessionList),
                    Item::entry("Claude co&de chat", AgentNew),
                    Item::entry("Pro&jects...", ProjectList),
                    Item::entry("&Background jobs", Jobs),
                    Item::entry("Screen lis&t", ScreenList),
                    Item::Separator,
                    Item::entry("Edit &extension file", EditExtensionsFile),
                    Item::entry("Edit &menu file", EditUserMenu),
                    Item::entry("Edit hi&ghlighting group file", EditFileHighlightFile),
                ],
            },
            Menu {
                title: "&Options",
                items: vec![
                    Item::entry("&Configuration...", OptionsConfig),
                    Item::entry("&Layout...", OptionsLayout),
                    Item::entry("&Panel options...", OptionsPanel),
                    Item::entry("C&onfirmation...", OptionsConfirm),
                    Item::entry("&Appearance...", OptionsAppearance),
                    Item::entry("&Editor...", OptionsEditor),
                    Item::entry("Language e&xtensions...", LanguageExtensions),
                    Item::entry("Code &index...", CodeIndex),
                    Item::Separator,
                    Item::entry("A&bout...", About),
                ],
            },
            Menu {
                title: last,
                items: panel(Side::Right),
            },
        ]
    }

    /// `menu_cmd` (`filemanager.c:342`): F9 відкриває меню своєї панелі —
    /// Left для лівої, Right для правої — і не розгортає його, поки не
    /// натиснуто Down чи Enter (`drop_menus = FALSE`).
    pub(crate) fn show_menu(&mut self, _: &ShowMenu, _w: &mut Window, cx: &mut Context<Self>) {
        // У редакторі (`edit_menu_cmd`) — з першого меню.
        let menu = match self.active {
            _ if self.active_editor().is_some() => 0,
            Side::Left => 0,
            Side::Right => self.menus().len() - 1,
        };
        self.menubar.state = Some(MenuState {
            menu,
            item: 0,
            // `drop_menus` — меню одразу розгорнуте.
            dropped: self.conf.config().options.drop_menus,
        });
        cx.notify();
    }

    pub(crate) fn menu_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.menu_fit();
        let menus = self.menus();
        let Some(state) = self.menubar.state.as_mut() else {
            return;
        };
        // Нерозгорнуте меню стрілка вниз розгортає (`menubar_down`).
        if !state.dropped {
            state.dropped = true;
            cx.notify();
            return;
        }
        let count = menus[state.menu].items.len() as isize;
        let mut next = state.item as isize;
        // Роздільники пропускаються.
        for _ in 0..count {
            next = (next + delta).rem_euclid(count);
            if matches!(menus[state.menu].items[next as usize], Item::Entry { .. }) {
                break;
            }
        }
        state.item = next as usize;
        cx.notify();
    }

    pub(crate) fn menu_next(&mut self, _: &MenuNext, _w: &mut Window, cx: &mut Context<Self>) {
        self.menu_move(1, cx);
    }

    pub(crate) fn menu_prev(&mut self, _: &MenuPrev, _w: &mut Window, cx: &mut Context<Self>) {
        self.menu_move(-1, cx);
    }

    /// Home / End (`menu.c`, `CK_Top` / `CK_Bottom`): перший чи останній
    /// пункт; нерозгорнуте меню розгортається.
    pub(crate) fn menu_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        self.menu_fit();
        let menus = self.menus();
        let Some(state) = self.menubar.state.as_mut() else {
            return;
        };
        state.dropped = true;
        let items = &menus[state.menu].items;
        let mut entries = items.iter().enumerate().filter(|(_, item)| matches!(item, Item::Entry { .. })).map(|(index, _)| index);
        if let Some(index) = if last { entries.last() } else { entries.next() } {
            state.item = index;
        }
        cx.notify();
    }

    pub(crate) fn menu_first(&mut self, _: &MenuFirst, _w: &mut Window, cx: &mut Context<Self>) {
        self.menu_edge(false, cx);
    }

    pub(crate) fn menu_last(&mut self, _: &MenuLast, _w: &mut Window, cx: &mut Context<Self>) {
        self.menu_edge(true, cx);
    }

    pub(crate) fn menu_switch(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.menu_fit();
        let count = self.menus().len() as isize;
        if let Some(state) = self.menubar.state.as_mut() {
            state.menu = (state.menu as isize + delta).rem_euclid(count) as usize;
            state.item = 0;
            cx.notify();
        }
    }

    pub(crate) fn menu_right(&mut self, _: &MenuRight, _w: &mut Window, cx: &mut Context<Self>) {
        self.menu_switch(1, cx);
    }

    pub(crate) fn menu_left(&mut self, _: &MenuLeft, _w: &mut Window, cx: &mut Context<Self>) {
        self.menu_switch(-1, cx);
    }

    /// Гаряча літера (`menubar_handle_key`): у розгорнутому меню — пункт
    /// (`menubar_try_exec_menu`), на рядку заголовків — меню, яке одразу
    /// розгортається (`menubar_try_drop_menu`).
    pub(crate) fn menu_hotkey(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.menu_fit();
        let Some(state) = self.menubar.state.as_ref() else {
            return false;
        };
        let (menu_index, dropped) = (state.menu, state.dropped);
        let menus = self.menus();
        let hot = |label: &str| {
            mc_text::split_hotkey(label)
                .1
                .is_some_and(|h| h.to_lowercase() == key)
        };
        if dropped {
            let Some(item) = menus[menu_index]
                .items
                .iter()
                .position(|item| matches!(item, Item::Entry { label, .. } if hot(label)))
            else {
                return false;
            };
            if let Some(state) = self.menubar.state.as_mut() {
                state.item = item;
            }
            self.menu_run(&MenuRun, window, cx);
            return true;
        }
        let Some(menu) = menus.iter().position(|m| hot(m.title)) else {
            return false;
        };
        let first = menus[menu]
            .items
            .iter()
            .position(|item| matches!(item, Item::Entry { .. }))
            .unwrap_or(0);
        self.menubar.state = Some(MenuState {
            menu,
            item: first,
            dropped: true,
        });
        cx.notify();
        true
    }

    pub(crate) fn menu_run(&mut self, _: &MenuRun, window: &mut Window, cx: &mut Context<Self>) {
        self.menu_fit();
        // Enter на нерозгорнутому меню розгортає його.
        if let Some(state) = self.menubar.state.as_mut()
            && !state.dropped
        {
            state.dropped = true;
            cx.notify();
            return;
        }
        let Some((menu, item)) = self.menubar.take_for_run() else { return };
        let menus = self.menus();
        if let Some(Item::Entry { action, .. }) = menus[menu].items.get(item) {
            let action = action.boxed_clone();
            // V-2.1: меню зникає після вибору, дія йде звичайним шляхом.
            window.dispatch_action(action, cx);
        }
        cx.notify();
    }

    /// Перший пункт меню `menu`, що не роздільник.
    pub(crate) fn first_menu_entry(&self, menu: usize) -> usize {
        self.menus()
            .get(menu)
            .and_then(|m| m.items.iter().position(|item| matches!(item, Item::Entry { .. })))
            .unwrap_or(0)
    }

    /// Склад меню залежить від активного екрана: екран закрився, поки меню
    /// відкрите, — номер меню чи пункту може вже не існувати
    /// (codeReview261006 WGF #81). Тоді меню закривається.
    fn menu_fit(&mut self) {
        let menus = self.menus();
        if let Some(state) = &self.menubar.state
            && menus.get(state.menu).is_none_or(|menu| state.item >= menu.items.len())
        {
            self.menubar.state = None;
        }
    }

    /// Смуга меню й випадна панель (`menubar_draw`, `menubar_draw_drop`,
    /// `menu.c:220`).
    pub(crate) fn render_menu(&self, columns: usize) -> AnyElement {
        let Some(state) = self.menubar.state.as_ref() else {
            return div().into_any_element();
        };
        if self.menus().get(state.menu).is_none_or(|menu| state.item >= menu.items.len()) {
            return div().into_any_element();
        }
        let m = &self.metrics;
        let t = &self.theme;
        let menus = self.menus();
        let titles: Vec<&str> = menus.iter().map(|menu| menu.title).collect();
        let positions = menubar_positions(
            &titles
                .iter()
                .map(|t| mc_text::display_width(&mc_text::strip_hotkey(t)))
                .collect::<Vec<_>>(),
            columns,
        );
        // Уся смуга — кольором активного меню, пункти поверх; гаряча літера
        // заголовка — лише поки меню не розгорнуте.
        let mut bar = div()
            .relative()
            .w_full()
            .h(m.line_height)
            .child(mc_widget::screen::record_fill(Some((t.menubar.fg, t.menubar.bg))))
            .child(self.text(" ".repeat(columns), t.menubar, Some(columns)));
        for (index, (title, start)) in titles.iter().zip(&positions).enumerate() {
            let selected = index == state.menu;
            let style = if selected { t.menubar_selected } else { t.menubar };
            let hot = if state.dropped {
                style
            } else if selected {
                t.menu_hot_selected
            } else {
                t.menu_hot
            };
            bar = bar.child(
                div()
                    .absolute()
                    .top_0()
                    .left(m.width_of(*start))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        self.on(move |this, _: &gpui::MouseDownEvent, _, cx| this.menu_title_down(index, cx)),
                    )
                    .on_mouse_move(self.on(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                        if event.pressed_button == Some(gpui::MouseButton::Left) {
                            this.menu_title_drag(index, cx);
                        }
                    }))
                    .child(mc_widget::hotkey_text(" ", title, " ", style, hot, m)),
            );
        }
        // Під меню — підкладка на весь екран: клік не проходить до панелі, а
        // клік поза меню його закриває (`menubar_mouse_callback`).
        let backdrop = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                self.on(|this, _: &gpui::MouseDownEvent, _, cx| this.menu_close_by_mouse(cx)),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                self.on(|this, _: &gpui::MouseDownEvent, _, cx| this.menu_close_by_mouse(cx)),
            );
        // Смуга й розгорнуте меню затуляють підкладку: клік по них — не «поза
        // меню».
        let mut layer = div().absolute().top_0().left_0().w_full().child(bar.occlude());
        if !state.dropped {
            return div().absolute().top_0().left_0().size_full().child(backdrop).child(layer).into_any_element();
        }

        // `menu_arrange`: ширина тексту, клавіші через два пробіли.
        let menu = &menus[state.menu];
        let rows: Vec<Option<(&str, Option<String>)>> = menu
            .items
            .iter()
            .map(|item| match item {
                Item::Entry { label, action } => Some((*label, self.shortcut(action.as_ref()))),
                Item::Separator => None,
            })
            .collect();
        let max_hotkey = rows
            .iter()
            .flatten()
            .map(|(label, _)| mc_text::display_width(&mc_text::strip_hotkey(label)))
            .max()
            .unwrap_or(1)
            .max(1);
        let max_shortcut = rows
            .iter()
            .flatten()
            .filter_map(|(_, key)| key.as_ref().map(|k| mc_text::display_width(k)))
            .max()
            .unwrap_or(0);
        let max_entry = max_hotkey + if max_shortcut > 0 { max_shortcut + 2 } else { 0 };
        // Рамка — з `start_x - 1`, але не за правий край екрана.
        let column = positions[state.menu]
            .saturating_sub(1)
            .min(columns.saturating_sub(max_entry + 4));
        let inner = max_entry + 2;
        let mut lines: Vec<Option<AnyElement>> = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            lines.push(row.as_ref().map(|(label, key)| {
                let selected = index == state.item;
                let style = if selected { t.menubar_selected } else { t.menubar };
                let hot = if selected { t.menu_hot_selected } else { t.menu_hot };
                let label_width = mc_text::display_width(&mc_text::strip_hotkey(label));
                // Пункт: пробіл, текст, клавіша з колонки `max_hotkey + 3`
                // від рамки (`menubar_paint_idx`); виділення — на всю ширину.
                let rest = inner.saturating_sub(1 + label_width);
                let tail = match key {
                    Some(key) => {
                        let gap = (max_hotkey + 2).saturating_sub(label_width);
                        pad_right(&format!("{}{key}", " ".repeat(gap)), rest)
                    }
                    None => " ".repeat(rest),
                };
                div()
                    .flex()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        self.on(move |this, _: &gpui::MouseDownEvent, _, cx| this.menu_item_hover(index, cx)),
                    )
                    .on_mouse_move(self.on(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                        if event.pressed_button == Some(gpui::MouseButton::Left) {
                            this.menu_item_hover(index, cx);
                        }
                    }))
                    .on_mouse_up(
                        gpui::MouseButton::Left,
                        self.on(move |this, _: &gpui::MouseUpEvent, window, cx| this.menu_item_up(index, window, cx)),
                    )
                    .child(mc_widget::hotkey_text(" ", label, "", style, hot, m))
                    .child(self.text(tail, style, Some(rest)))
                    .into_any_element()
            }));
        }
        let dropdown = mc_widget::frame_box(lines, inner, t.menu_frame, t.shadow, m);
        layer = layer.child(
            div()
                .absolute()
                .top(m.line_height)
                .left(m.width_of(column))
                .occlude()
                .child(dropdown),
        );
        div().absolute().top_0().left_0().size_full().child(backdrop).child(layer).into_any_element()
    }
}

/// Колонки, з яких починаються пункти меню (`menubar_arrange`, `menu.c:1023`):
/// перший із колонки 1, пункт займає назву + 2, проміжок — рівна частка
/// вільного місця, але не більше трьох.
pub(crate) fn menubar_positions(titles: &[usize], columns: usize) -> Vec<usize> {
    let widths: Vec<usize> = titles.iter().map(|w| w + 2).collect();
    let mut gap = columns as isize - 2 - widths.iter().sum::<usize>() as isize;
    gap = if widths.len() <= 1 {
        1
    } else {
        gap / (widths.len() as isize - 1)
    };
    let gap = gap.clamp(1, 3) as usize;
    let mut x = 1;
    widths
        .iter()
        .map(|w| {
            let start = x;
            x += w + gap;
            start
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn клавіші_в_записі_mc() {
        assert_eq!(mc_key_name("ctrl-x q"), "C-x q");
        assert_eq!(mc_key_name("alt-c"), "M-c");
        assert_eq!(mc_key_name("f3"), "F3");
        assert_eq!(mc_key_name("add"), "+");
        assert_eq!(mc_key_name("ctrl-\\"), "C-\\");
        assert_eq!(
            mc_key_name(&mc_keymap::translate("ctrl-backslash").unwrap()),
            "C-\\"
        );
    }

    /// SO-2.5: Shift+F9 відкриває меню, з якого востаннє вибирали; Esc
    /// закриває.
    #[test]
    fn останнє_меню_для_shift_f9() {
        let mut bar = MenuBar::default();
        bar.open_last(5, false);
        assert!(bar.is_open());
        bar.state.as_mut().unwrap().menu = 3;
        assert_eq!(bar.take_for_run(), Some((3, 0)));
        assert!(!bar.is_open());
        bar.open_last(5, true);
        assert_eq!(bar.state.as_ref().map(|state| (state.menu, state.dropped)), Some((3, true)));
        // Меню стало менше (редактор закрито) — останнє з наявних.
        assert!(bar.close());
        bar.open_last(2, false);
        assert_eq!(bar.state.as_ref().map(|state| state.menu), Some(1));
        assert!(bar.close());
        assert!(!bar.close());
    }

    #[test]
    fn меню_розкладається_як_у_mc() {
        // «  Left     File     Command     Options     Right» на 80 колонок.
        let widths = [4, 4, 7, 7, 5];
        assert_eq!(menubar_positions(&widths, 80), vec![1, 10, 19, 31, 43]);
    }
}
