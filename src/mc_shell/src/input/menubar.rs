//! Менюбар (§8): п'ять меню, випадні панелі, дії пунктів.

use super::*;

/// Відкрите меню: індекс меню і пункту; `dropped` — чи розгорнуте.
struct MenuState {
    menu: usize,
    item: usize,
    dropped: bool,
}

/// Смуга меню вікна (bigjob state-owners SO-2.1): відкрите меню й останнє
/// відкрите (Sht-F9). Поля бачить лише цей модуль; решта вікна питає
/// `is_open` чи шар вводу (`input_layer`). Клавіші правої колонки — з
/// keymap у мить показу (SPEC key-place KP-2.2).
#[derive(Default)]
pub(crate) struct MenuBar {
    state: Option<MenuState>,
    /// Меню, відкрите востаннє (`menubar->selected`) — для Sht-F9.
    last: usize,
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

    /// Sht-F9: меню, відкрите востаннє, з `count` наявних.
    fn open_last(&mut self, count: usize, dropped: bool) {
        let menu = self.last.min(count.saturating_sub(1));
        self.state = Some(MenuState { menu, item: 0, dropped });
    }

    /// Вибір пункту: меню закривається й запам'ятовується для Sht-F9;
    /// віддає номери меню й пункту. Пам'ять — лише меню панелей (`panels`),
    /// як окремий `WMenuBar` файлового менеджера MC: склад меню редактора
    /// інший, і його номер вів би Sht-F9 на панелях не туди (R-149).
    fn take_for_run(&mut self, panels: bool) -> Option<(usize, usize)> {
        let state = self.state.take()?;
        if panels {
            self.last = state.menu;
        }
        Some((state.menu, state.item))
    }
}

impl McShell {
    /// Меню мишею (`menubar_mouse_callback`): клік по заголовку — розгорнути,
    /// клік по пункту — виконати, клік поза меню — закрити. Протягування
    /// по меню — виділення, як усюди (I-4.17e, DR-455).
    pub(crate) fn menu_title_down(&mut self, index: usize, cx: &mut Context<Self>) {
        self.menubar.state = Some(MenuState {
            menu: index,
            item: self.first_menu_entry(index),
            dropped: true,
        });
        cx.notify();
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
    /// Sht-F9 (`menu_last_selected_cmd`): меню, яке відкривали востаннє.
    pub(crate) fn menu_last_selected(&mut self, _: &MenuLastSelected, _w: &mut Window, cx: &mut Context<Self>) {
        let count = self.menus().len();
        self.menubar.open_last(count, self.conf.config().options.drop_menus);
        cx.notify();
    }

    /// Клавіша команди за іменем там, куди піде команда пункту меню (I-6.7a,
    /// SPEC key-place KP-2.3), записана за PRD §7.4.
    pub(crate) fn command_key(&self, command: &str) -> Option<String> {
        let action = crate::keyplace::action("filemanager", command)?;
        crate::keyplace::key(action.as_ref(), &self.screen_place())
    }

    /// Назва з клавішею команди в дужках — для повідомлень (I-6.7a):
    /// `Projects (Alt-F8)`; команда без прив'язки — сама назва.
    pub(crate) fn with_key(&self, title: &str, command: &str) -> String {
        match self.command_key(command) {
            Some(key) => format!("{title} ({key})"),
            None => title.to_string(),
        }
    }

    /// Клавіша пункту — клавіша самої дії там, куди піде команда (KP-2.2).
    /// «Save» редактора, коли `Save` тут не прив'язаний, — клавіша
    /// `SaveModified`: F2 зберігає змінений файл (§35.2).
    fn shortcut(&self, action: &dyn gpui::Action) -> Option<String> {
        let place = self.screen_place();
        crate::keyplace::key(action, &place).or_else(|| {
            gpui::Action::partial_eq(&Save, action).then(|| crate::keyplace::key(&crate::SaveModified, &place)).flatten()
        })
    }

    /// Меню редактора (`edit_init_menu`, `editmenu.c`): лише пункти, що
    /// мають дію; меню «Format» без жодного — пропущено. Дії пунктів — ті
    /// самі, що в keymap: клас першого етапу й клавіша беруться з одного
    /// місця (AS-2.3).
    pub(crate) fn editor_menus() -> Vec<Menu> {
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
                    Item::entry("&Toggle ins/overw", EditorInsertOverwrite),
                    Item::Separator,
                    Item::entry("To&ggle mark", BlockMark),
                    Item::entry("&Mark columns", BlockMarkColumn),
                    Item::entry("Mark &all", BlockMarkAll),
                    Item::entry("Unmar&k", BlockUnmark),
                    Item::Separator,
                    Item::entry("Cop&y", BlockCopy),
                    Item::entry("Mo&ve", BlockMove),
                    Item::entry("&Delete", BlockRemove),
                    Item::Separator,
                    Item::entry("Co&py to clipfile", ClipboardCopy),
                    Item::entry("&Cut to clipfile", ClipboardCut),
                    // Те саме, що Sht-Ins (codeReview260927 WGF #93).
                    Item::entry("Pa&ste from clipfile", ClipboardPaste),
                    Item::Separator,
                    // `CK_Top`, `CK_Bottom` (`editmenu.c:119-120`) — Ctl-Home і
                    // Ctl-End, з краями файла на першому етапі (FS-4.2, R-96).
                    Item::entry("&Beginning", EditorMove { motion: mc_editor::Motion::Top }),
                    Item::entry("&End", EditorMove { motion: mc_editor::Motion::Bottom }),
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
                    // Оголошення — мовним сервером lscode (`editmenu.c:159`).
                    Item::entry("&Find declaration", LspDefinition),
                    Item::entry("Back to &previous place", JumpBack),
                    Item::entry("For&ward to next place", JumpForward),
                    Item::Separator,
                    Item::entry("Encod&ing...", SelectCodepage),
                    Item::Separator,
                    // Згадка файла в chat: у редакторі Ctl-x — WordRight,
                    // тож лише пунктом меню (CS-11.2, R-182).
                    Item::entry("Mention in &Claude chat", ClaudeMention),
                    Item::Separator,
                    Item::entry("&Refresh screen", Refresh),
                    Item::Separator,
                    Item::entry("&All commands", CommandPalette),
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
                    Item::entry("Save &mode...", OptionsSaveMode),
                    Item::entry("Language e&xtensions...", LanguageExtensions),
                    Item::entry("Code &index...", CodeIndex),
                    // LC-4.1: Reindex з меню (R-246).
                    Item::entry("&Reindex", Reindex),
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
            return Self::editor_menus();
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
                    // Нової в MC нема: Edit symlink і дія Edit з mc.ext.ini (DR-520).
                    Item::entry("Al&ternative edit", EditAlternative),
                    Item::entry("&Copy", Copy),
                    // Нової в MC нема (SPEC §45.5).
                    Item::entry("&Backup file", BackupFile),
                    Item::entry("C&hmod", ChangeMode),
                    Item::entry("&Link", Link),
                    Item::entry("&Symlink", LinkSymbolic),
                    Item::entry("Relative symlin&k", LinkSymbolicRelative),
                    Item::entry("Ch&own", ChangeOwn),
                    Item::entry("&Advanced chown", ChangeOwnAdvanced),
                    Item::entry("&Rename/Move", Move),
                    Item::entry("&Mkdir", MakeDir),
                    Item::entry("&Delete", Delete),
                    // Нової в MC нема: F8 — у кошик, це — повз нього (DR-521).
                    Item::entry("Delete &permanently", DeletePermanent),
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
                    Item::entry("&Valises and projects...", ValiseList),
                    // Без гарячої літери: `u` — у User menu, а вільні в меню
                    // лише k, q, y, z (DR-221).
                    Item::entry("Upload valise", ValiseSave),
                    Item::entry("Move c&amp...", MoveCamp),
                    Item::entry("Sessio&ns...", SessionList),
                    Item::entry("Claude co&de chat", AgentNew),
                    Item::entry("&Background jobs", Jobs),
                    Item::entry("Screen lis&t", ScreenList),
                    Item::Separator,
                    Item::entry("Edit &extension file", EditExtensionsFile),
                    Item::entry("Edit &menu file", EditUserMenu),
                    Item::entry("Edit hi&ghlighting group file", EditFileHighlightFile),
                    Item::Separator,
                    // Палітра команд (B-215): вільних літер у меню нема (DR-221).
                    Item::entry("All commands", CommandPalette),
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
                    // LC-4.1: Reindex з меню (R-246).
                    Item::entry("&Reindex", Reindex),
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
        if let Some(index) = if last { entries.next_back() } else { entries.next() } {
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
        let panels = self.active_editor().is_none();
        let Some((menu, item)) = self.menubar.take_for_run(panels) else { return };
        let menus = self.menus();
        if let Some(Item::Entry { action, .. }) = menus[menu].items.get(item) {
            let action = action.boxed_clone();
            crate::moves::command("menu", action.name());
            // V-2.1: меню зникає після вибору, дія йде звичайним шляхом — через
            // перший етап F4, як команда протоколу (AS-2.2).
            self.dispatch_screen_action(action, window, cx);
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

    /// Права колонка меню пише клавішу за PRD §7.4, а не записом MC (K-13).
    #[test]
    fn клавіші_в_меню() {
        assert_eq!(mc_keymap::display("ctrl-x q"), "Ctl-x q");
        assert_eq!(mc_keymap::display("alt-c"), "Alt-c");
        assert_eq!(mc_keymap::display("shift-f3"), "Sht-F3");
        assert_eq!(mc_keymap::display("alt-shift-v"), "Alt-V");
        assert_eq!(mc_keymap::display("ctrl-\\"), "Ctl-\\");
    }

    /// SO-2.5: Sht-F9 відкриває меню, з якого востаннє вибирали; Esc
    /// закриває.
    #[test]
    fn останнє_меню_для_shift_f9() {
        let mut bar = MenuBar::default();
        bar.open_last(5, false);
        assert!(bar.is_open());
        bar.state.as_mut().unwrap().menu = 3;
        assert_eq!(bar.take_for_run(true), Some((3, 0)));
        assert!(!bar.is_open());
        bar.open_last(5, true);
        assert_eq!(bar.state.as_ref().map(|state| (state.menu, state.dropped)), Some((3, true)));
        // Вибір у меню редактора пам'яті панелей не міняє (R-149).
        bar.state.as_mut().unwrap().menu = 6;
        assert_eq!(bar.take_for_run(false), Some((6, 0)));
        bar.open_last(5, false);
        assert_eq!(bar.state.as_ref().map(|state| state.menu), Some(3));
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
