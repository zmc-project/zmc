//! Перехід на рядок (SO-4.8): один розбір введення для всіх видів екрана;
//! кожен вид бере ті види переходу, що й MC.

/// Куди перейти.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Goto {
    /// Номер рядка з одиниці.
    Line(u64),
    /// Рядок від кінця: −1 — останній (`lines + l + 2`, `editcmd.c:1736`).
    FromEnd(u64),
    /// Відсоток файла (переглядач).
    Percent(u64),
    /// Зміщення в байтах (переглядач).
    Offset(u64),
}

/// `strtol (f, &error, 0)` з вимогою, що число — увесь рядок
/// (`edit_goto_cmd`, `editcmd.c:1729`): десяткове, `0x`/`0X` — шістнадцяткове,
/// з провідним `0` — вісімкове; знак попереду.
fn strtol0(text: &str) -> Option<i64> {
    let (negative, digits) = match (text.strip_prefix('-'), text.strip_prefix('+')) {
        (Some(rest), _) => (true, rest),
        (None, Some(rest)) => (false, rest),
        (None, None) => (false, text),
    };
    let (radix, digits) = if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        (16, hex)
    } else if let Some(octal) = digits.strip_prefix('0').filter(|rest| !rest.is_empty()) {
        (8, octal)
    } else {
        (10, digits)
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let value = i64::from_str_radix(digits, radix).ok()?;
    Some(if negative { -value } else { value })
}

/// Редактор і сирці: число за `strtol` MC, від'ємне — від кінця.
pub(crate) fn editor(text: &str) -> Option<Goto> {
    let line = strtol0(text.trim())?;
    Some(if line < 0 { Goto::FromEnd(line.unsigned_abs()) } else { Goto::Line(line as u64) })
}

/// Простий переглядач: рядок, `N%` чи зміщення `0x`/`0X`.
pub(crate) fn viewer(text: &str) -> Option<Goto> {
    let text = text.trim();
    if let Some(percent) = text.strip_suffix('%') {
        return percent.trim().parse().ok().map(Goto::Percent);
    }
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok().map(Goto::Offset);
    }
    text.parse().ok().map(Goto::Line)
}

impl Goto {
    /// Номер рядка з одиниці в тексті з `newlines` переносами
    /// (`buffer.lines + l + 2`, `editcmd.c:1737`).
    pub(crate) fn line_in(self, newlines: u64) -> Option<u64> {
        match self {
            Goto::Line(line) => Some(line.max(1)),
            Goto::FromEnd(back) => Some((newlines + 2).saturating_sub(back).max(1)),
            Goto::Percent(_) | Goto::Offset(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SO-4.8: редактор — як `strtol (…, 0)` MC.
    #[test]
    fn редактор_як_mc() {
        assert_eq!(editor("12"), Some(Goto::Line(12)));
        assert_eq!(editor("010"), Some(Goto::Line(8)));
        assert_eq!(editor("0x1f"), Some(Goto::Line(31)));
        assert_eq!(editor("0X1F"), Some(Goto::Line(31)));
        assert_eq!(editor("-1"), Some(Goto::FromEnd(1)));
        // Сто рядків із переносом у кінці: `-1` — порожній рядок за
        // останнім переносом, `-2` — останній рядок тексту, як у MC.
        let text: String = (1..=100).map(|i| format!("{i}\n")).collect();
        let newlines = text.matches('\n').count() as u64;
        assert_eq!(editor("-1").and_then(|goto| goto.line_in(newlines)), Some(101));
        assert_eq!(editor("-2").and_then(|goto| goto.line_in(newlines)), Some(100));
        assert_eq!(editor("09"), None, "вісімкове без 8 і 9");
        assert_eq!(editor("12a"), None);
        assert_eq!(editor(""), None);
        assert_eq!(editor("0"), Some(Goto::Line(0)));
        assert_eq!(editor("0").and_then(|goto| goto.line_in(5)), Some(1));
    }

    #[test]
    fn переглядач() {
        assert_eq!(viewer("40"), Some(Goto::Line(40)));
        assert_eq!(viewer("50%"), Some(Goto::Percent(50)));
        assert_eq!(viewer("0x1f"), Some(Goto::Offset(31)));
        assert_eq!(viewer("0X1f"), Some(Goto::Offset(31)), "і великою X");
        assert_eq!(viewer("abc"), None);
    }
}
