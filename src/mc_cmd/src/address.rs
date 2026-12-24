// Спільний для `mc_cmd` і `zmc-cmd` (той вшиває файл `include!`, бо
// залежностей не має): одне правило «адреса місця» на всіх клієнтів.

/// Чи елемент — адреса місця (`sftp://…`, `ops://…`), а не шлях: схема на
/// самому початку. `://` усередині (URL у тексті рядка `файл:рядок:текст`
/// виводу `grep -n`, R-142) адресою елемент не робить.
pub fn is_address(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once("://") else { return false };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}

#[cfg(test)]
mod tests {
    #[test]
    fn адреса_лише_зі_схемою_на_початку() {
        assert!(super::is_address("sftp://me@h/a"));
        assert!(super::is_address("ops://h/a"));
        assert!(!super::is_address("/src/a.rs:12:see https://x"));
        assert!(!super::is_address("a.rs:3:https://x"));
        assert!(!super::is_address("/plain/path"));
    }
}
