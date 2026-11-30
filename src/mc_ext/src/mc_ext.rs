//! Дії за типом файлу (`mc.ext.ini`, §17) і макроси MC для них.

pub mod ext_ini;
pub mod macros;
pub mod open;

pub use ext_ini::{Action, ExtCommand, ExtIni, FILE_NAME, ViewFlags};

/// Одинарні лапки з екрануванням самих лапок: єдиний спосіб, який не має
/// дірок у POSIX shell (I-15.10).
pub fn escape(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Слово shell без екранування: `\x` — `x`, `'…'` — дослівно, `"…"` — з
/// `\"`, `\\`, `\$`, `` \` `` усередині. MC знімає лише зворотні скісні
/// (`str_shell_unescape` у `cd`); лапки — щоб і набране `cd 'My Docs'` вело
/// куди треба.
pub fn shell_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '\'' => {
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    out.push(c);
                }
            }
            '"' => {
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some(next @ ('"' | '\\' | '$' | '`')) => out.push(next),
                            Some(next) => {
                                out.push('\\');
                                out.push(next);
                            }
                            None => out.push('\\'),
                        },
                        c => out.push(c),
                    }
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn зняття_екранування_як_у_shell() {
        assert_eq!(shell_unescape("My\\ Docs"), "My Docs");
        assert_eq!(shell_unescape("'My Docs'"), "My Docs");
        assert_eq!(shell_unescape(r#""a \"b\" c""#), r#"a "b" c"#);
        assert_eq!(shell_unescape("~/dir"), "~/dir");
        assert_eq!(shell_unescape(&macros::name_quote("файл (1) $x")), "файл (1) $x");
    }

    #[test]
    fn одинарна_лапка_в_імені_не_ламає_екранування() {
        let escaped = escape("файл'з лапкою");
        assert_eq!(escaped, "'файл'\\''з лапкою'");
    }
}
