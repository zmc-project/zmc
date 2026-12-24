//! Пошук у тексті документа (MR-7.5): абзац у файлі буває перенесений посеред
//! фрази, а людина шукає її так, як бачить.

use mc_textfile::search::SearchOptions;

/// Пропуск між словами у файлі: пробіли або перенос рядка з відступом і
/// продовженням цитати.
const GAP: &str = r"(?:[ \t]+|[ \t]*\r?\n[ \t>]*)";

/// Звичайний шаблон, пропуски якого збігаються і з переносом рядка; решта
/// видів — як написано.
pub(crate) fn across_lines(pattern: &str, options: SearchOptions) -> (String, SearchOptions) {
    if options.kind != 0 || pattern.trim().is_empty() || !pattern.contains([' ', '\t']) {
        return (pattern.to_string(), options);
    }
    let mut out = String::new();
    let mut word = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if !matches!(c, ' ' | '\t') {
            word.push(c);
            continue;
        }
        while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
        out.push_str(&regex::escape(&word));
        out.push_str(GAP);
        word.clear();
    }
    out.push_str(&regex::escape(&word));
    (out, SearchOptions { kind: 1, ..options })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str, pattern: &str, kind: usize) -> Option<String> {
        let (pattern, options) = across_lines(pattern, SearchOptions { kind, ..Default::default() });
        let re = mc_textfile::search::build(&pattern, &options).unwrap();
        re.find(text.as_bytes()).map(|found| String::from_utf8_lossy(found.as_bytes()).into_owned())
    }

    #[test]
    fn фраза_через_перенос_рядка() {
        assert_eq!(found("a one two b", "one two", 0).as_deref(), Some("one two"));
        assert_eq!(found("> one\n> two", "one  two", 0).as_deref(), Some("one\n> two"));
        assert_eq!(found("- one\r\n  two.", "ONE two.", 0).as_deref(), Some("one\r\n  two."));
        // Порожній рядок — інший абзац.
        assert_eq!(found("one\n\ntwo", "one two", 0), None);
        // Знаки шаблону — самі знаки; решта видів — як написано.
        assert_eq!(found("f(x) (y)", "(x) (y)", 0).as_deref(), Some("(x) (y)"));
        assert_eq!(found("one\ntwo", "one two", 1), None);
    }
}
