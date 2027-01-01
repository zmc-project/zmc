//! Крок відступу (SPEC I-19.14): скільки пробілів дає Tab і якими кроками
//! ходять fake half tabs. Перший, хто його знає: сам файл, його мова,
//! «Tab spacing» з налаштувань. Мова сама не вирішує: C++ в одному проєкті
//! буває з кроком 2, в іншому — 4 (DR-559).

use std::num::NonZeroU32;

use gpui::{App, BorrowAppContext as _, Entity};
use language::{Buffer, ModelineSettings};
use settings::{AllLanguageSettingsContent, ExtensionsSettingsContent, LanguageSettingsContent, SettingsStore};

/// Скільки байтів від початку файла дивитися.
const HEAD: usize = 256 * 1024;

/// Найбільший крок; більший стрибок — вирівнювання, а не відступ.
const WIDEST: usize = 8;

/// Відступ, яким файл уже написано.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Indent {
    Tabs,
    Spaces(u32),
}

/// Відступ за текстом: найчастіший стрибок углиб між сусідніми рядками.
/// Таби впереміш із пробілами (стиль GNU: крок 2, а кожні 8 — табом) — не
/// вирішувати: крок від пробілів звузив би й самі таби.
fn of_text<'a>(chunks: impl Iterator<Item = &'a str>) -> Option<Indent> {
    let (mut tabs, mut spaces) = (0usize, 0usize);
    let mut jumps = [0usize; WIDEST + 1];
    // `width` — пробіли на початку рядка; `None` — рядок уже враховано.
    let (mut width, mut before) = (Some(0usize), 0usize);
    for byte in chunks.flat_map(str::bytes).take(HEAD) {
        match (byte, width) {
            (b'\n', _) => width = Some(0),
            (_, None) | (b'\r', _) => {}
            (b' ', Some(at)) => width = Some(at + 1),
            (b'\t', Some(0)) => {
                tabs += 1;
                (width, before) = (None, 0);
            }
            (_, Some(at)) => {
                spaces += usize::from(at > 1);
                // Стрибок на один пробіл — ` * ` у коментарі.
                if let Some(count) = at.checked_sub(before).filter(|jump| *jump > 1).and_then(|jump| jumps.get_mut(jump)) {
                    *count += 1;
                }
                (width, before) = (None, at);
            }
        }
    }
    if tabs > spaces {
        return Some(Indent::Tabs);
    }
    if tabs > 0 {
        return None;
    }
    // Порівну — менший: більший з нього складається, а не навпаки.
    let (step, count) = jumps.iter().enumerate().rev().max_by_key(|(_, count)| **count)?;
    (*count > 0).then_some(Indent::Spaces(step as u32))
}

/// Крок файла — буферу. Один раз, на відкритті: крок, що міняється під
/// руками, поки людина пише, — гірший за неточний.
pub(crate) fn take_from_text(buffer: &Entity<Buffer>, cx: &mut App) {
    buffer.update(cx, |buffer, cx| {
        let found = of_text(buffer.as_rope().chunks());
        let settings = found.map(|indent| ModelineSettings {
            tab_size: match indent {
                Indent::Spaces(step) => NonZeroU32::new(step),
                Indent::Tabs => None,
            },
            hard_tabs: Some(indent == Indent::Tabs),
            ..Default::default()
        });
        buffer.set_modeline(settings, cx);
    });
}

/// «Tab spacing» і що вже віддано рушію.
#[derive(Default)]
struct Spacing {
    tab: Option<NonZeroU32>,
    given: Option<AllLanguageSettingsContent>,
}

impl gpui::Global for Spacing {}

/// «Tab spacing» (`editor.conf`, `tab_spacing`): діє одразу, і у відкритих.
pub fn set_tab_spacing(columns: u32, cx: &mut App) {
    cx.default_global::<Spacing>().tab = NonZeroU32::new(columns);
    languages_changed(cx);
}

/// Кроки мов — рушію. Zed робить це в `languages::init`, якого ZMC не кличе
/// (він тягне мовні сервери), тож без цього мова зі своїм кроком (JSON — 2)
/// мала б загальний. Решти з `config.toml` мови не беремо: перенос рядків у
/// ZMC — справа людини, а не мови.
pub(crate) fn languages_changed(cx: &mut App) {
    // Тест без налаштувань Zed.
    if !cx.has_global::<SettingsStore>() {
        return;
    }
    let registry = crate::syntax::registry(cx);
    let mut content = AllLanguageSettingsContent::default();
    for (name, own) in registry.language_settings().languages.0 {
        if own.tab_size.is_some() || own.hard_tabs.is_some() {
            content.languages.0.insert(name, LanguageSettingsContent { tab_size: own.tab_size, hard_tabs: own.hard_tabs, ..Default::default() });
        }
    }
    let spacing = cx.default_global::<Spacing>();
    content.defaults.tab_size = spacing.tab;
    if spacing.given.as_ref() == Some(&content) {
        return;
    }
    spacing.given = Some(content.clone());
    cx.update_global::<SettingsStore, _>(|store, cx| {
        if let Err(error) = store.set_extension_settings(ExtensionsSettingsContent { all_languages: content }, cx) {
            log::error!("крок відступу: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str) -> Option<Indent> {
        of_text([text].into_iter())
    }

    #[test]
    fn крок_за_текстом() {
        assert_eq!(of("struct a {\n  int b;\n  void f() {\n    g();\n    h(1,\n      2);\n  }\n};\n"), Some(Indent::Spaces(2)));
        assert_eq!(of("fn a() {\n    if b {\n        c();\n    }\n}\n"), Some(Indent::Spaces(4)));
        assert_eq!(of("/**\n * a\n */\nint f() {\n    return 1;\n}\n"), Some(Indent::Spaces(4)), "коментар");
        assert_eq!(of("a:\r\n  b:\r\n\r\n    c: 1\r\n"), Some(Indent::Spaces(2)), "CRLF і порожній рядок");
        // Шматки буфера рвуть рядок будь-де.
        assert_eq!(of_text(["a {\n ", "  b\n", "}\n"].into_iter()), Some(Indent::Spaces(3)));
    }

    #[test]
    fn таби_і_невідоме() {
        assert_eq!(of("all:\n\tcc a.c\n\tcc b.c\n"), Some(Indent::Tabs));
        assert_eq!(of("f ()\n{\n  if (a)\n    {\n      b ();\n      if (c)\n\td ();\n    }\n}\n"), None, "стиль GNU");
        assert_eq!(of("one\ntwo\n"), None);
        assert_eq!(of(""), None);
    }
}
