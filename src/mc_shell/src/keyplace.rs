//! `KeyPlace` — keymap, якого питають про місце (SPEC key-place KP-1, DR-493).
//!
//! Два питання до keymap, обидва про місце: що зробить ця клавіша тут і якою
//! клавішею тут викликається ця команда. Місце — стек контекстів keymap, той
//! самий, з якого `render` будує кадр (`McShell::key_place`). Відповідь
//! рахується з поточного keymap застосунку в мить питання: мапи, складеної на
//! старті, нема ні в кого, тож перечитаний keymap доходить до всіх одразу.
//!
//! Keymap ставить лише `bind`: прив'язки GPUI, рядки робочого keymap за
//! іменами й таблиця дій бінарника міняються разом і не розходяться.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Action, KeyContext, Keymap, Keystroke};

/// Дія команди keymap у розділі — таблиці бінарника (`context_action`).
pub type CommandAction = fn(&str, &str) -> Option<Box<dyn Action>>;

/// Місце keymap: стек контекстів GPUI від `zmc` до найглибшого вузла (KP-1.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Place(Vec<KeyContext>);

impl Place {
    /// Стек з вузлів кадру: шар (`code`, `shell` чи жодного) і вузли від
    /// режиму до найглибшого; вузол — ім'я контексту GPUI чи кілька через
    /// пробіл (`dialog query`).
    pub(crate) fn new(layer: Option<&str>, chain: &[String]) -> Self {
        let mut stack = vec![KeyContext::parse("zmc").expect("контекст zmc")];
        stack.extend(layer.and_then(|layer| KeyContext::parse(layer).ok()));
        stack.extend(chain.iter().filter_map(|node| KeyContext::parse(node).ok()));
        Self(stack)
    }

    /// Місце розділу keymap без вікна (KP-1.1): режими Code layer — під
    /// `code`, Shell layer — під `shell`, Prompt — над панелями.
    pub fn section(name: &str) -> Self {
        let chain: Vec<String> = match name {
            "prompt" => vec!["filemanager".into(), "prompt".into()],
            name => vec![crate::gpui_context(name).to_string()],
        };
        let layer = match name {
            "terminal" | "runs" | "shellterm" => "shell",
            _ => "code",
        };
        Self::new(Some(layer), &chain)
    }
}

/// Поточний keymap: keymap застосунку, рядки робочого keymap за іменами й
/// таблиця дій бінарника (KP-1.5).
struct KeyPlace {
    keymap: Rc<RefCell<Keymap>>,
    rows: Vec<mc_keymap::Binding>,
    action: CommandAction,
}

thread_local! {
    static KEY_PLACE: RefCell<Option<KeyPlace>> = const { RefCell::new(None) };
}

/// Робочий keymap (KP-1.5): старі прив'язки геть, нові — в GPUI, рядки за
/// іменами й таблиця дій — сюди. Іншого місця, що ставить keymap, нема.
pub fn bind(cx: &mut gpui::App, rows: Vec<mc_keymap::Binding>, bindings: Vec<gpui::KeyBinding>, action: CommandAction) {
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    let keymap = cx.key_bindings();
    KEY_PLACE.with(|place| *place.borrow_mut() = Some(KeyPlace { keymap, rows, action }));
    // Пояснення у файлах налаштувань (I-6.7a, KP-2.5).
    mc_config::conf::set_key_lookup(section_key);
}

fn with<R>(f: impl FnOnce(&KeyPlace) -> Option<R>) -> Option<R> {
    KEY_PLACE.with(|place| place.borrow().as_ref().and_then(f))
}

/// Що зробить клавіша в місці (KP-1.2): дія першої прив'язки GPUI —
/// глибший контекст, у рівних пізніший рядок; `None` знімає клавішу.
pub(crate) fn command(keystroke: &Keystroke, place: &Place) -> Option<Box<dyn Action>> {
    with(|kp| command_in(&kp.keymap.borrow(), keystroke, place))
}

fn command_in(keymap: &Keymap, keystroke: &Keystroke, place: &Place) -> Option<Box<dyn Action>> {
    let (bindings, _) = keymap.bindings_for_input(std::slice::from_ref(keystroke), &place.0);
    bindings.first().map(|binding| binding.action().boxed_clone())
}

/// Якою клавішею команда в місці (KP-1.3, DR-494): перша в порядку keymap
/// прив'язка дії, якої тут ніхто не затулив, — записана за PRD §7.4.
pub(crate) fn key(action: &dyn Action, place: &Place) -> Option<String> {
    with(|kp| key_in(&kp.keymap.borrow(), action, place))
}

/// Усі клавіші команди в місці в порядку keymap — тим самим правилом, що й
/// `key`; дія, від якої місце зараз відмовляється (`passes`), клавіші не
/// затуляє: натискання йде далі.
pub(crate) fn keys(action: &dyn Action, place: &Place, passes: impl Fn(&dyn Action) -> bool) -> Vec<String> {
    with(|kp| Some(keys_in(&kp.keymap.borrow(), action, place, &passes).collect())).unwrap_or_default()
}

/// `key` над будь-яким keymap GPUI — для тестів бінарника на keymap пакета.
pub fn key_in(keymap: &Keymap, action: &dyn Action, place: &Place) -> Option<String> {
    keys_in(keymap, action, place, &|_| false).next()
}

fn keys_in<'a>(keymap: &'a Keymap, action: &'a dyn Action, place: &'a Place, passes: &'a dyn Fn(&dyn Action) -> bool) -> impl Iterator<Item = String> + 'a {
    keymap.bindings_for_action(action).filter_map(move |binding| {
        let (found, _) = keymap.bindings_for_input(binding.keystrokes(), &place.0);
        let first = found.iter().find(|binding| !passes(binding.action()))?;
        first.action().partial_eq(action).then(|| {
            let keys: Vec<String> = binding.keystrokes().iter().map(|k| k.inner().unparse()).collect();
            mc_keymap::display(&keys.join(" "))
        })
    })
}

/// `command` над будь-яким keymap GPUI — для тестів бінарника.
pub fn command_name_in(keymap: &Keymap, keystroke: &Keystroke, place: &Place) -> Option<String> {
    command_in(keymap, keystroke, place).map(|action| action.name().rsplit("::").next().unwrap_or_default().to_string())
}

/// Дія команди розділу keymap — таблиця бінарника.
pub(crate) fn action(section: &str, command: &str) -> Option<Box<dyn Action>> {
    with(|kp| (kp.action)(section, command))
}

/// Клавіша команди розділу за іменем (KP-1.3): дія з таблиці бінарника й
/// `key` у місці розділу. Для пояснень у файлах налаштувань і самоопису.
pub fn section_key(section: &str, command: &str) -> Option<String> {
    with(|kp| section_key_in(&kp.keymap.borrow(), kp.action, section, command))
}

fn section_key_in(keymap: &Keymap, action: CommandAction, section: &str, command: &str) -> Option<String> {
    let action = action(section, command)?;
    key_in(keymap, action.as_ref(), &Place::section(section))
}

/// Перша клавіша команди поля `[input]` (KP-1.4).
pub(crate) fn input_key(command: mc_widget::InputCommand) -> Option<String> {
    mc_widget::input_key(command).map(|key| mc_keymap::display(&key.unparse()))
}

/// Команди екранів для `zmc-cmd` (CX-2.1, KP-2.4) з поточного keymap.
pub(crate) fn screen_commands() -> Vec<crate::ScreenCommand> {
    with(|kp| Some(screen_commands_in(&kp.keymap.borrow(), &kp.rows, kp.action))).unwrap_or_default()
}

/// Кожна команда розділів `[editor]`, `[viewer]` і `[diffviewer]` рядків
/// keymap, що має дію, з клавішею, як у меню.
pub fn screen_commands_in(keymap: &Keymap, rows: &[mc_keymap::Binding], action: CommandAction) -> Vec<crate::ScreenCommand> {
    let mut commands: Vec<crate::ScreenCommand> = Vec::new();
    for row in rows {
        let Some(context) = ["editor", "viewer", "diffviewer"].into_iter().find(|c| *c == row.context) else { continue };
        if row.command == "None" || action(context, &row.command).is_none() || commands.iter().any(|c| c.context == context && c.name == row.command) {
            continue;
        }
        let key = section_key_in(keymap, action, context, &row.command);
        commands.push(crate::ScreenCommand { context, name: row.command.clone(), key });
    }
    commands
}
