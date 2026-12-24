//! Меню користувача (`user-menu-commands.md`): список команд із гарячими
//! літерами, три рівні файлів, злиті в одне меню.

/// Рядок файлу меню.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuLine {
    /// `None` — пункт без літери (`-`).
    pub key: Option<char>,
    pub command: String,
}

/// Рядок: гаряча літера (або `-`) і ім'я команди. `#` — коментар. Та сама
/// літера двічі — за першим пунктом, наступний без літери, попередження.
pub fn parse(text: &str) -> (Vec<MenuLine>, Vec<String>) {
    let mut lines: Vec<MenuLine> = Vec::new();
    let mut warnings = Vec::new();
    for (number, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let (Some(key), Some(command), None) = (words.next(), words.next(), words.next()) else {
            warnings.push(format!("line {}: expected \"<key> <command>\"", number + 1));
            continue;
        };
        let mut chars = key.chars();
        let (Some(first), None) = (chars.next(), chars.next()) else {
            warnings.push(format!("line {}: the key must be one character", number + 1));
            continue;
        };
        let mut key = (first != '-').then_some(first);
        if let Some(k) = key
            && lines.iter().any(|l| l.key == Some(k))
        {
            warnings.push(format!("line {}: key '{k}' is already used", number + 1));
            key = None;
        }
        lines.push(MenuLine {
            key,
            command: command.to_string(),
        });
    }
    (lines, warnings)
}

/// Пункт злитого меню.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub key: Option<char>,
    pub command: String,
    /// Рівень: 0 — найконкретніший.
    pub level: usize,
}

/// Зливає рівні, від найконкретнішого до найзагальнішого. Та сама команда —
/// лише запис найконкретнішого рівня; та сама літера — за найконкретнішим,
/// пункт загальнішого без літери. Порядок — рівень за рівнем.
pub fn merge(levels: &[Vec<MenuLine>]) -> Vec<MenuItem> {
    merge_visible(levels, |_| true)
}

/// `merge` лише над пунктами, які `visible` лишає (команда є й підходить
/// екрану): прихований пункт не забирає літери у видимого (R-288).
pub fn merge_visible(levels: &[Vec<MenuLine>], visible: impl Fn(&str) -> bool) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = Vec::new();
    for (level, lines) in levels.iter().enumerate() {
        for line in lines {
            if items.iter().any(|i| i.command == line.command) || !visible(&line.command) {
                continue;
            }
            let key = line.key.filter(|k| !items.iter().any(|i| i.key == Some(*k)));
            items.push(MenuItem {
                key,
                command: line.command.clone(),
                level,
            });
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn розбір() {
        let (lines, warnings) = parse("# меню\np  pack-tagged\n-  cleanup\np  other\nbad line here\n");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].key, Some('p'));
        assert_eq!(lines[1].key, None);
        assert_eq!(lines[2].key, None, "повтор літери");
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn злиття() {
        let local = parse("g git-modified\n").0;
        let user = parse("p pack\ng gzip\n").0;
        let system = parse("p pack\nx extract\n").0;
        let items = merge(&[local, user, system]);
        let view: Vec<(Option<char>, &str, usize)> =
            items.iter().map(|i| (i.key, i.command.as_str(), i.level)).collect();
        assert_eq!(
            view,
            [
                (Some('g'), "git-modified", 0),
                (Some('p'), "pack", 1),
                (None, "gzip", 1),
                (Some('x'), "extract", 2),
            ]
        );
    }
}
