//! Маски джерела і призначення (F-3.4, F-3.5).
//!
//! Граматика shell-патернів — як у MC (`glob.c`): `*`, `?` і `{a,b}` у масці
//! джерела стають групами, `[…]` — клас знаків; у масці призначення
//! `\1`..`\9` підставляють групи, `\0` — усе ім'я.

/// Розбирає ім'я за маскою джерела — тим самим перекладачем шаблону shell,
/// що Find і виділення груп (`mc_vfs::glob_to_regex`, `glob.c` MC; R-30).
/// Повертає групи (`*`, `?`, `{…}`) або `None`, якщо не збігся.
pub fn capture(pattern: &str, name: &str) -> Option<Vec<String>> {
    let regex = mc_vfs::glob_regex(pattern, true)?;
    let captures = regex.captures(name)?;
    Some(captures.iter().skip(1).map(|group| group.map(|m| m.as_str().to_string()).unwrap_or_default()).collect())
}

/// Ім'я як маска призначення, що дає саме це ім'я: `\`, `*` і `?` —
/// з оберненою скісною (`str_glob_escape` MC, `filegui.c:1340`). Готове
/// ім'я в масці (Sht-F5, Backup file) інакше читалось би як групи.
pub fn escape(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if matches!(ch, '\\' | '*' | '?') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Зворотне до `escape`: маска без шаблонів — ім'я, яке вона дає.
pub fn unescape(mask: &str) -> String {
    let mut out = String::with_capacity(mask.len());
    let mut chars = mask.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push(chars.next().unwrap_or('\\')),
            other => out.push(other),
        }
    }
    out
}

/// Маска призначення — шаблон, а не ім'я (`is_wildcarded` MC,
/// `filegui.c:699`): неекрановані `*` чи `?` або `\0`…`\9`.
// `'\\'` з умовою в guard сховав би, що наступний знак споживається завжди.
#[allow(clippy::collapsible_match)]
pub fn is_wildcarded(mask: &str) -> bool {
    let mut chars = mask.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '*' | '?' => return true,
            '\\' => {
                if chars.next().is_some_and(|next| next.is_ascii_digit()) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Будує нове ім'я за маскою призначення.
/// `\0` — усе початкове ім'я, `\1`..`\9` — групи маски джерела.
pub fn substitute(target_mask: &str, name: &str, groups: &[String]) -> String {
    let mut out = String::new();
    let mut chars = target_mask.chars().peekable();
    let mut group_index = 0usize;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('0') => out.push_str(name),
                Some(digit) if digit.is_ascii_digit() => {
                    let index = digit.to_digit(10).unwrap() as usize;
                    if index >= 1 && let Some(group) = groups.get(index - 1) {
                        out.push_str(group);
                    }
                }
                Some(other) => out.push(other),
                None => out.push('\\'),
            },
            // `*` і `?` у призначенні беруть групи по порядку спільним
            // лічильником, як у MC (`lib/search/glob.c:145`,
            // codeReview261006 #29).
            '*' | '?' => {
                if let Some(group) = groups.get(group_index) {
                    out.push_str(group);
                }
                group_index += 1;
            }
            other => out.push(other),
        }
    }
    out
}

/// Застосовує пару масок до імені. `None` — ім'я не підпадає під джерело.
pub fn rename(source_mask: &str, target_mask: &str, name: &str) -> Option<String> {
    let groups = capture(source_mask, name)?;
    Some(substitute(target_mask, name, &groups))
}

/// Маска джерела розбирається (`mc_search_new`, `filegui.c:1461`, I-12.9):
/// регулярний вираз, коли шаблони shell вимкнено, і вираз, у який
/// перекладено шаблон shell, — інакше: `[` без пари чи `{a,b` без `}` дали б
/// операцію, що тихо не копіює нічого.
pub fn valid_source(source_mask: &str, shell_patterns: bool) -> bool {
    // Порожня маска — «Invalid source pattern», як MC (`search.c:150`,
    // R-284): інакше операція нічого не робить чи копіює все.
    if source_mask.is_empty() {
        return false;
    }
    if shell_patterns {
        mc_vfs::glob_regex(source_mask, true).is_some()
    } else {
        user_regex(source_mask).is_some()
    }
}

/// Те саме, але маска джерела — регулярний вираз, а не shell-патерн: так MC
/// поводиться зі знятим прапорцем «Using shell patterns». Групи регулярки
/// підставляються тими самими `\1`..`\9`.
pub fn rename_by_regex(source_mask: &str, target_mask: &str, name: &str) -> Option<String> {
    let regex = user_regex(source_mask)?;
    let captures = regex.captures(name)?;
    let groups: Vec<String> = captures
        .iter()
        .skip(1)
        .map(|group| group.map(|m| m.as_str().to_string()).unwrap_or_default())
        .collect();
    Some(substitute(target_mask, name, &groups))
}

/// Регулярний вираз маски джерела: `.` бере й перевід рядка, як шаблон
/// shell (R-283).
fn user_regex(source_mask: &str) -> Option<regex::Regex> {
    regex::RegexBuilder::new(source_mask).dot_matches_new_line(true).build().ok()
}

/// Перейменування за парою масок із урахуванням режиму маски джерела.
pub fn rename_with(
    source_mask: &str,
    target_mask: &str,
    name: &str,
    shell_patterns: bool,
) -> Option<String> {
    if shell_patterns {
        rename(source_mask, target_mask, name)
    } else {
        rename_by_regex(source_mask, target_mask, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// codeReview261027 R-30: `[…]` і `{a,b}`, як `glob.c` MC; група `{…}`
    /// підставляється маскою призначення.
    #[test]
    fn класи_й_альтернативи() {
        assert_eq!(rename("*.[ch]", "\\1.bak", "main.c").as_deref(), Some("main.bak"));
        assert_eq!(rename("*.[ch]", "\\1", "main.rs"), None);
        assert_eq!(rename("*.{jpg,png}", "\\1.\\2", "фото.png").as_deref(), Some("фото.png"));
        assert_eq!(rename("*.{jpg,png}", "*", "фото.gif"), None);
        assert_eq!(rename("a+b.(1)", "x", "a+b.(1)").as_deref(), Some("x"), "метазнаки регулярки — буквально");
    }

    /// R-131, R-184: готове ім'я з `?`, `*` і `\` — маска, що дає саме його.
    #[test]
    fn екрановане_імʼя_лишається_іменем() {
        for name in ["Who?.mp3", "page.php?id=3~", "a*b\\c"] {
            let mask = escape(name);
            assert!(!is_wildcarded(&mask), "{mask}");
            assert_eq!(rename("*", &mask, "інше").as_deref(), Some(name));
            assert_eq!(unescape(&mask), name);
        }
        assert!(is_wildcarded("*.bak") && is_wildcarded("\\1.bak") && !is_wildcarded("a\\?b"));
        assert_eq!(rename("*", "*", "рядок\nдругий").as_deref(), Some("рядок\nдругий"), "R-283");
        assert!(!valid_source("", true) && !valid_source("", false), "R-284");
    }

    /// R-35: хибний шаблон shell не проходить перевірку, як і хибна регулярка.
    #[test]
    fn хибна_маска_джерела() {
        assert!(valid_source("*.[ch]", true));
        assert!(valid_source("*.{jpg,png}", true));
        assert!(!valid_source("*.[ch", true));
        assert!(!valid_source("*.{jpg,png", true));
        assert!(valid_source("^(.*)$", false));
        assert!(!valid_source("(", false));
    }

    #[test]
    fn регулярка_замість_shell_патерна() {
        // Знятий «Using shell patterns»: маска читається як регулярний вираз.
        assert_eq!(
            rename_with("^(.*)\\.txt$", "\\1.bak", "нотатки.txt", false).as_deref(),
            Some("нотатки.bak")
        );
        // Той самий вираз як shell-патерн не збігається.
        assert_eq!(rename_with("^(.*)\\.txt$", "\\1.bak", "нотатки.txt", true), None);
        // Зіпсована регулярка — не паніка, а «не збіглося».
        assert_eq!(rename_with("(", "\\1", "файл", false), None);
    }

    #[test]
    fn знак_питання_в_призначенні_бере_групу() {
        assert_eq!(rename("img_?.jpg", "photo_?.jpg", "img_7.jpg").as_deref(), Some("photo_7.jpg"));
        assert_eq!(rename("*_?.jpg", "?-*.jpg", "img_7.jpg").as_deref(), Some("img-7.jpg"));
    }

    #[test]
    fn зірочка_стає_групою() {
        assert_eq!(rename("*.txt", "\\1.bak", "нотатки.txt").as_deref(), Some("нотатки.bak"));
    }

    #[test]
    fn кілька_груп_по_порядку() {
        assert_eq!(rename("*_*", "\\2_\\1", "перше_друге").as_deref(), Some("друге_перше"));
    }

    #[test]
    fn нуль_це_все_імʼя() {
        assert_eq!(rename("*", "копія_\\0", "файл").as_deref(), Some("копія_файл"));
    }

    #[test]
    fn питання_це_один_символ() {
        assert_eq!(rename("a?c", "[\\1]", "abc").as_deref(), Some("[b]"));
        assert_eq!(rename("a?c", "[\\1]", "ac"), None);
    }

    #[test]
    fn не_збіг_дає_none() {
        assert_eq!(rename("*.txt", "\\1.bak", "картинка.png"), None);
    }

    #[test]
    fn зірочка_в_призначенні_бере_групи_по_черзі() {
        assert_eq!(rename("*-*", "*+*", "ліво-право").as_deref(), Some("ліво+право"));
    }
}
