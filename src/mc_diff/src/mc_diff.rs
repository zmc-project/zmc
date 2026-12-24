//! Порівняння файлів (§20 специфікації) — модель `ydiff.c` MC.
//!
//! MC зводить вивід `diff` у два паралельні масиви рядків (`DIFFLN`) однакової
//! довжини: рядок `i` лівого масиву стоїть навпроти рядка `i` правого. Кожен
//! рядок має символ стану і номер рядка файлу; номер 0 — заповнювач навпроти
//! рядка, якого на цьому боці нема. Переглядач лише прокручує ці масиви.
//!
//! Рядкове порівняння — `imara-diff` (Myers, як `diff`), рядки порівнюються
//! разом із закінченням. Горизонтальне — порт `hdiff_scan` MC.

use std::path::Path;

use imara_diff::{Algorithm, InternedInput};

/// Лівий і правий бік (`DIFF_LEFT`, `DIFF_RIGHT`).
pub const LEFT: usize = 0;
pub const RIGHT: usize = 1;

/// Символ стану рядка (`EQU_CH`, `ADD_CH`, `DEL_CH`, `CHG_CH`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ch {
    /// Однаковий на обох боках.
    Equ,
    /// Є лише на цьому боці.
    Add,
    /// Заповнювач навпроти рядка, який є лише на іншому боці.
    Del,
    /// Змінений рядок (або заповнювач у довшому боці зміни).
    Chg,
}

impl Ch {
    /// Символ у колонці символів (`ShowSymbols`).
    pub fn symbol(self) -> char {
        match self {
            Ch::Equ => ' ',
            Ch::Add => '+',
            Ch::Del => '-',
            Ch::Chg => '*',
        }
    }
}

/// Рядок зведеного показу (`DIFFLN`).
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub ch: Ch,
    /// Номер рядка у файлі з 1; 0 — заповнювач.
    pub line: usize,
    /// Текст без закінчення рядка.
    pub text: String,
}

/// Відрізки горизонтальної відмінності (`BRACKET`): `(початок, довжина)` у
/// символах для лівого і правого рядка.
pub type Bracket = [(usize, usize); 2];

/// Зведений показ пари файлів.
pub struct Diff {
    /// `a[DIFF_LEFT]`, `a[DIFF_RIGHT]` — однакової довжини.
    pub sides: [Vec<Line>; 2],
    /// Горизонтальні відмінності для кожної позиції; `None` — не змінений
    /// рядок або відмінність не знайшлася.
    pub hdiff: Vec<Option<Vec<Bracket>>>,
    /// Скільки ханків (`ndiff`).
    pub ndiff: usize,
}

/// Вид ханка під верхнім рядком (`get_current_hunk`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunkKind {
    /// Рядки є лише ліворуч (`DIFF_DEL`).
    Del,
    /// Рядки є лише праворуч (`DIFF_ADD`).
    Add,
    /// Змінені рядки (`DIFF_CHG`).
    Chg,
}

/// Межі ханка в номерах рядків обох файлів, з 1 (`start_line1` … `end_line2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HunkRange {
    pub kind: HunkKind,
    pub from: [usize; 2],
    pub to: [usize; 2],
}

/// `HDIFF_MINCTX`, `HDIFF_DEPTH` (`ydiff.c:78`).
const HDIFF_MINCTX: usize = 5;
const HDIFF_DEPTH: usize = 10;

/// Рядок файлу — байти разом із закінченням. Не текст: злиття переписує
/// файл цілком, і файл не в UTF-8 (CP1251, Latin-1) має лишитися байт у
/// байт, як у MC. У текст рядок перетворюється лише для показу.
pub type FileLine = Vec<u8>;

/// Читає файл рядками разом із закінченнями: так збереження після злиття
/// не губить ні `\r`, ні відсутній кінцевий `\n`, ні жодного байта.
pub fn read_lines(path: &Path) -> std::io::Result<Vec<FileLine>> {
    Ok(lines(&std::fs::read(path)?))
}

/// Рядки вмісту файла, кожен зі своїм `\n`.
pub fn lines(bytes: &[u8]) -> Vec<FileLine> {
    bytes.split_inclusive(|&b| b == b'\n').map(<[u8]>::to_vec).collect()
}

/// Текст рядка без `\n` (`printer`: `if (str[sz - 1] == '\n') sz--`).
fn strip_newline(line: &[u8]) -> String {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    String::from_utf8_lossy(line).into_owned()
}

/// `redo_diff` + `dff_reparse` (`ydiff.c:882`): обидва масиви з ханків.
pub fn compare(left: &[FileLine], right: &[FileLine]) -> Diff {
    let mut input = InternedInput::new(&b""[..], &b""[..]);
    input.update_before(left.iter().map(Vec::as_slice));
    input.update_after(right.iter().map(Vec::as_slice));
    let mut diff = imara_diff::Diff::compute(Algorithm::Myers, &input);
    diff.postprocess_lines(&input);

    let mut sides: [Vec<Line>; 2] = [Vec::new(), Vec::new()];
    let (mut l, mut r) = (0usize, 0usize);
    let equal = |sides: &mut [Vec<Line>; 2], l: usize, r: usize| {
        sides[LEFT].push(Line {
            ch: Ch::Equ,
            line: l + 1,
            text: strip_newline(&left[l]),
        });
        sides[RIGHT].push(Line {
            ch: Ch::Equ,
            line: r + 1,
            text: strip_newline(&right[r]),
        });
    };
    let real = |ch: Ch, lines: &[FileLine], index: usize| Line {
        ch,
        line: index + 1,
        text: strip_newline(&lines[index]),
    };
    let filler = |ch: Ch| Line {
        ch,
        line: 0,
        text: String::new(),
    };
    let mut ndiff = 0;
    for hunk in diff.hunks() {
        let (b, a) = (hunk.before, hunk.after);
        while l < b.start as usize {
            equal(&mut sides, l, r);
            l += 1;
            r += 1;
        }
        ndiff += 1;
        let (deleted, added) = ((b.end - b.start) as usize, (a.end - a.start) as usize);
        match (deleted, added) {
            // `d`: ліворуч рядки «лише тут», праворуч заповнювачі.
            (_, 0) => {
                for i in b.start..b.end {
                    sides[LEFT].push(real(Ch::Add, left, i as usize));
                    sides[RIGHT].push(filler(Ch::Del));
                }
            }
            // `a`: навпаки.
            (0, _) => {
                for i in a.start..a.end {
                    sides[LEFT].push(filler(Ch::Del));
                    sides[RIGHT].push(real(Ch::Add, right, i as usize));
                }
            }
            // `c`: пари змінених рядків, коротший бік доповнюється
            // заповнювачами `CHG_CH`.
            _ => {
                for k in 0..deleted.max(added) {
                    sides[LEFT].push(if k < deleted {
                        real(Ch::Chg, left, b.start as usize + k)
                    } else {
                        filler(Ch::Chg)
                    });
                    sides[RIGHT].push(if k < added {
                        real(Ch::Chg, right, a.start as usize + k)
                    } else {
                        filler(Ch::Chg)
                    });
                }
            }
        }
        l = b.end as usize;
        r = a.end as usize;
    }
    while l < left.len() && r < right.len() {
        equal(&mut sides, l, r);
        l += 1;
        r += 1;
    }

    let hdiff = (0..sides[LEFT].len())
        .map(|i| {
            let (p, q) = (&sides[LEFT][i], &sides[RIGHT][i]);
            (p.line != 0 && q.line != 0 && p.ch == Ch::Chg)
                .then(|| hdiff_scan(&p.text, &q.text))
                .flatten()
        })
        .collect();
    Diff { sides, hdiff, ndiff }
}

impl Diff {
    pub fn len(&self) -> usize {
        self.sides[LEFT].len()
    }

    pub fn is_empty(&self) -> bool {
        self.sides[LEFT].is_empty()
    }

    fn ch(&self, pos: usize) -> Ch {
        self.sides[LEFT][pos].ch
    }

    /// `find_next_hunk` (`ydiff.c:1881`): кінець поточного ханка, потім
    /// однакові рядки.
    pub fn find_next_hunk(&self, mut pos: usize) -> usize {
        while pos < self.len() && self.ch(pos) != Ch::Equ {
            pos += 1;
        }
        while pos < self.len() && self.ch(pos) == Ch::Equ {
            pos += 1;
        }
        pos
    }

    /// `find_prev_hunk` (`ydiff.c:1857`).
    pub fn find_prev_hunk(&self, pos: usize) -> usize {
        let mut pos = pos.min(self.len().saturating_sub(1));
        while pos > 0 && self.ch(pos) != Ch::Equ {
            pos -= 1;
        }
        while pos > 0 && self.ch(pos) == Ch::Equ {
            pos -= 1;
        }
        while pos > 0 && self.ch(pos) != Ch::Equ {
            pos -= 1;
        }
        if pos > 0 && pos < self.len() {
            pos += 1;
        }
        pos
    }

    /// `get_line_numbers` (`ydiff.c:1807`): номер останнього справжнього
    /// рядка на позиції `pos` і скільки заповнювачів після нього.
    pub fn line_numbers(&self, side: usize, pos: usize) -> (usize, usize) {
        let a = &self.sides[side];
        if a.is_empty() {
            return (0, 0);
        }
        let pos = pos.min(a.len() - 1);
        if a[pos].line != 0 {
            return (a[pos].line, 0);
        }
        let mut n = pos;
        while n > 0 {
            n -= 1;
            if a[n].line != 0 {
                return (a[n].line, pos - n);
            }
        }
        // Дійшли до початку: `lineofs = pos - 0 + 1`, номер — з нульового.
        (a[0].line, pos + 1)
    }

    /// `calc_nwidth` (`ydiff.c:1842`): цифр у найбільшому номері рядка.
    pub fn nwidth(&self) -> usize {
        let last = self.len().saturating_sub(1);
        let max = self.line_numbers(LEFT, last).0.max(self.line_numbers(RIGHT, last).0);
        max.max(1).to_string().len()
    }

    /// `get_current_hunk` (`ydiff.c:1903`): ханк під позицією `pos`.
    pub fn current_hunk(&self, pos: usize) -> Option<HunkRange> {
        if self.is_empty() || pos >= self.len() {
            return None;
        }
        let kind = match self.ch(pos) {
            Ch::Equ => return None,
            Ch::Add => HunkKind::Del,
            Ch::Del => HunkKind::Add,
            Ch::Chg => HunkKind::Chg,
        };
        let (a0, a1) = (&self.sides[LEFT], &self.sides[RIGHT]);
        let mut from = [1, 1];
        let mut p = pos;
        while p > 0 && a0[p].ch != Ch::Equ {
            p -= 1;
        }
        // MC тут пише `if (pos > 0)` і не бачить рівного рядка на самому
        // початку: ханк, що йде після першого рядка, зливався б з першого —
        // рядок губився або дублювався. Межа — рівний рядок, де б він не був.
        if a0[p].ch == Ch::Equ {
            from = [a0[p].line + 1, a1[p].line + 1];
            p += 1;
        }
        // Кінець — від першого рядка ханка, а не від `pos`: позиція на
        // заповнювачі коротшого боку (прокрутка всередину ханка) інакше не
        // бачить жодного справжнього рядка цього боку, і кінець лишається
        // меншим за початок (R-21; у MC та сама вада, `ydiff.c:1947`).
        let mut to = [1, 1];
        while p < a0.len() && a0[p].ch != Ch::Equ {
            if a0[p].line > 0 {
                to[LEFT] = from[LEFT].max(a0[p].line);
            }
            if a1[p].line > 0 {
                to[RIGHT] = from[RIGHT].max(a1[p].line);
            }
            p += 1;
        }
        Some(HunkRange { kind, from, to })
    }
}

/// Напрям злиття (`action_direction_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// `Merge` (F5, `FROM_LEFT_TO_RIGHT`). Попри назву, MC переписує **лівий**
    /// файл: ханк правого боку стає на місце лівого (`do_merge_hunk`).
    FromLeftToRight,
    /// `MergeOther` (F15): правий файл дістає ханк лівого.
    FromRightToLeft,
}

/// `do_merge_hunk` (`ydiff.c:2104`): новий вміст файлу, який змінює злиття,
/// і його бік. `None` — під позицією нема ханка.
pub fn merge_hunk(
    diff: &Diff,
    pos: usize,
    direction: Direction,
    files: [&[FileLine]; 2],
) -> Option<(usize, Vec<FileLine>)> {
    let hunk = diff.current_hunk(pos)?;
    // `get_current_hunk (dview, &from2, &to2, &from1, &to1)` для зворотного
    // напряму: «1» — файл, що змінюється, «2» — джерело.
    let (target, source) = match direction {
        Direction::FromLeftToRight => (LEFT, RIGHT),
        Direction::FromRightToLeft => (RIGHT, LEFT),
    };
    let (from1, to1) = (hunk.from[target], hunk.to[target]);
    let (from2, to2) = (hunk.from[source], hunk.to[source]);
    let (f0, f1) = (files[target], files[source]);
    // Рядки файлу-джерела `from2..=to2` (з 1).
    let source_lines = || f1.iter().take(to2).skip(from2.saturating_sub(1)).cloned();
    let kind = match (hunk.kind, direction) {
        // Лише ліворуч: F5 прибирає їх зліва, F15 додає справа.
        (HunkKind::Del, Direction::FromLeftToRight) | (HunkKind::Add, Direction::FromRightToLeft) => {
            HunkKind::Del
        }
        (HunkKind::Del, Direction::FromRightToLeft) | (HunkKind::Add, Direction::FromLeftToRight) => {
            HunkKind::Add
        }
        (HunkKind::Chg, _) => HunkKind::Chg,
    };
    let result: Vec<FileLine> = match kind {
        // `dview_remove_hunk`: рядки до `from1`, потім з `to1` (з 1)
        // включно — так у MC, `if (line >= to1)` після `line++`.
        HunkKind::Del => f0
            .iter()
            .take(from1.saturating_sub(1))
            .chain(f0.iter().skip(from1.saturating_sub(1)).skip(to1 + 1 - from1))
            .cloned()
            .collect(),
        // `dview_add_hunk`: рядки до `from1`, вставка, решта.
        HunkKind::Add => f0
            .iter()
            .take(from1.saturating_sub(1))
            .cloned()
            .chain(source_lines())
            .chain(f0.iter().skip(from1.saturating_sub(1)).cloned())
            .collect(),
        // `dview_replace_hunk`: до `from1`, рядки джерела, після `to1`.
        HunkKind::Chg => f0
            .iter()
            .take(from1.saturating_sub(1))
            .cloned()
            .chain(source_lines())
            .chain(f0.iter().skip(to1).cloned())
            .collect(),
    };
    Some((target, result))
}

/// Межа роботи горизонтальної відмінності: добуток довжин змінених
/// серединок двох рядків.
const HDIFF_MAX_CELLS: usize = 4_000_000;

/// `hdiff_scan` (`ydiff.c:1166`): спільні початок і кінець відкидаються,
/// середина розбивається спільними підрядками не коротшими за `HDIFF_MINCTX`.
fn hdiff_scan(s: &str, t: &str) -> Option<Vec<Bracket>> {
    let s: Vec<char> = s.chars().collect();
    let t: Vec<char> = t.chars().collect();
    let (mut m, mut n) = (s.len(), t.len());
    let mut i = 0;
    while i < m && i < n && s[i] == t[i] {
        i += 1;
    }
    while m > i && n > i && s[m - 1] == t[n - 1] {
        m -= 1;
        n -= 1;
    }
    // Дуже довгі змінені рядки: квадратичний пошук не скінчився б —
    // середина позначається цілим шматком (codeReview261006 WGF #85).
    if (m - i).saturating_mul(n - i) > HDIFF_MAX_CELLS {
        return Some(vec![[(i, m - i), (i, n - i)]]);
    }
    let mut hdiff = Vec::new();
    hdiff_multi(&s, &t, [(i, m - i), (i, n - i)], &mut hdiff, HDIFF_DEPTH);
    Some(hdiff)
}

/// `hdiff_multi` (`ydiff.c:1088`).
fn hdiff_multi(s: &[char], t: &[char], bracket: Bracket, hdiff: &mut Vec<Bracket>, depth: usize) {
    if depth != 0 {
        let [(s_off, s_len), (t_off, t_len)] = bracket;
        let (len, pairs) = lcsubstr(&s[s_off..s_off + s_len], &t[t_off..t_off + t_len], HDIFF_MINCTX);
        if let Some(&(first0, first1)) = pairs.first() {
            hdiff_multi(s, t, [(s_off, first0), (t_off, first1)], hdiff, depth - 1);
            for pair in pairs.windows(2) {
                let ((a0, a1), (b0, b1)) = (pair[0], pair[1]);
                hdiff_multi(
                    s,
                    t,
                    [(s_off + a0 + len, b0 - a0 - len), (t_off + a1 + len, b1 - a1 - len)],
                    hdiff,
                    depth - 1,
                );
            }
            let (last0, last1) = *pairs.last().unwrap();
            hdiff_multi(
                s,
                t,
                [
                    (s_off + last0 + len, s_len - last0 - len),
                    (t_off + last1 + len, t_len - last1 - len),
                ],
                hdiff,
                depth - 1,
            );
            return;
        }
    }
    hdiff.push(bracket);
}

/// `lcsubstr` (`ydiff.c:991`): довжина найдовшого спільного підрядка і
/// зсуви його входжень, що не перетинаються.
fn lcsubstr(s: &[char], t: &[char], min: usize) -> (usize, Vec<(usize, usize)>) {
    let (m, n) = (s.len(), t.len());
    let mut ret: Vec<(usize, usize)> = Vec::new();
    if m < min || n < min {
        return (0, ret);
    }
    let mut prev = vec![0usize; n + 1];
    let mut curr = vec![0usize; n + 1];
    let mut z = 0;
    for (i, si) in s.iter().enumerate() {
        std::mem::swap(&mut prev, &mut curr);
        for (j, tj) in t.iter().enumerate() {
            curr[j + 1] = 0;
            if si == tj {
                let v = prev[j] + 1;
                curr[j + 1] = v;
                if z < v {
                    z = v;
                    ret.clear();
                }
                if z == v && z >= min {
                    let (off0, off1) = (i + 1 - z, j + 1 - z);
                    // Нова пара не перекриває попередню з жодного боку: тоді
                    // пари йдуть по зростанню обох зсувів, і проміжки між ними
                    // в `hdiff_multi` не від'ємні.
                    if ret.last().is_none_or(|&(p0, p1)| off0 >= p0 + z && off1 >= p1 + z) {
                        ret.push((off0, off1));
                    }
                }
            }
        }
    }
    (z, ret)
}

/// `is_inside` (`ydiff.c:1201`): чи символ `k` рядка `side` у відмінності.
pub fn is_inside(k: usize, hdiff: &[Bracket], side: usize) -> bool {
    hdiff.iter().any(|b| {
        let (start, len) = b[side];
        k >= start && k < start + len
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 261006 WGF #85: довгі змінені рядки — одна дужка, без квадратичного
    /// пошуку.
    #[test]
    fn довгі_рядки_одним_шматком() {
        let s = format!("x{}y", "ab".repeat(3000));
        let t = format!("x{}y", "ba".repeat(3000));
        assert_eq!(hdiff_scan(&s, &t), Some(vec![[(1, 6000), (1, 6000)]]));
    }

    fn lines(text: &str) -> Vec<FileLine> {
        text.split_inclusive('\n').map(|l| l.as_bytes().to_vec()).collect()
    }

    fn chars(diff: &Diff, side: usize) -> String {
        diff.sides[side].iter().map(|l| l.ch.symbol()).collect()
    }

    #[test]
    fn однакові_файли_не_дають_ханків() {
        let diff = compare(&lines("a\nb\nc\n"), &lines("a\nb\nc\n"));
        assert_eq!(diff.ndiff, 0);
        assert_eq!(chars(&diff, LEFT), "   ");
    }

    /// Той самий приклад, що й у знімку MC: `2c2`, `4d3`, `6a6`.
    #[test]
    fn розкладка_як_у_mc() {
        let a = lines("one\ntwo\nthree\nfour\nfive\nsix\nseven\n");
        let b = lines("one\nTWO\nthree\nfive\nsix\nextra\nseven\n");
        let diff = compare(&a, &b);
        assert_eq!(diff.ndiff, 3);
        assert_eq!(chars(&diff, LEFT), " * +  - ");
        assert_eq!(chars(&diff, RIGHT), " * -  + ");
        let right: Vec<usize> = diff.sides[RIGHT].iter().map(|l| l.line).collect();
        assert_eq!(right, [1, 2, 3, 0, 4, 5, 6, 7]);
        assert_eq!(diff.line_numbers(RIGHT, 3), (3, 1));
    }

    #[test]
    fn навігація_по_ханках_як_у_mc() {
        let a = lines("one\ntwo\nthree\nfour\nfive\nsix\nseven\n");
        let b = lines("one\nTWO\nthree\nfive\nsix\nextra\nseven\n");
        let diff = compare(&a, &b);
        assert_eq!(diff.find_next_hunk(0), 1);
        assert_eq!(diff.find_next_hunk(1), 3);
        assert_eq!(diff.find_next_hunk(3), 6);
        assert_eq!(diff.find_prev_hunk(6), 3);
        // Особливість MC: перший ханк на рядку 1, і третій цикл доходить до 0,
        // а `pos++` робиться лише для `pos > 0`.
        assert_eq!(diff.find_prev_hunk(3), 0);
    }

    /// F5 у MC переписує лівий файл правим ханком — перевірено на MC 4.8.29.
    #[test]
    fn злиття_f5_змінює_лівий_файл() {
        let a = lines("one\ntwo\nthree\nfour\nfive\nsix\nseven\n");
        let b = lines("one\nTWO\nthree\nfive\nsix\nextra\nseven\n");
        let diff = compare(&a, &b);
        let (side, merged) =
            merge_hunk(&diff, 1, Direction::FromLeftToRight, [&a, &b]).unwrap();
        assert_eq!(side, LEFT);
        assert_eq!(merged, lines("one\nTWO\nthree\nfour\nfive\nsix\nseven\n"));
        // F15 на тому ж ханку — правий дістає лівий рядок.
        let (side, merged) =
            merge_hunk(&diff, 1, Direction::FromRightToLeft, [&a, &b]).unwrap();
        assert_eq!(side, RIGHT);
        assert_eq!(merged, lines("one\ntwo\nthree\nfive\nsix\nextra\nseven\n"));
    }

    #[test]
    fn злиття_вилученого_і_доданого() {
        let a = lines("one\ntwo\nthree\nfour\nfive\nsix\nseven\n");
        let b = lines("one\nTWO\nthree\nfive\nsix\nextra\nseven\n");
        let diff = compare(&a, &b);
        // `four` лише ліворуч: F5 прибирає його зліва.
        let (_, merged) = merge_hunk(&diff, 3, Direction::FromLeftToRight, [&a, &b]).unwrap();
        assert_eq!(merged, lines("one\ntwo\nthree\nfive\nsix\nseven\n"));
        // F15 додає його справа.
        let (_, merged) = merge_hunk(&diff, 3, Direction::FromRightToLeft, [&a, &b]).unwrap();
        assert_eq!(merged, lines("one\nTWO\nthree\nfour\nfive\nsix\nextra\nseven\n"));
        // `extra` лише праворуч: F5 додає зліва.
        let (_, merged) = merge_hunk(&diff, 6, Direction::FromLeftToRight, [&a, &b]).unwrap();
        assert_eq!(merged, lines("one\ntwo\nthree\nfour\nfive\nsix\nextra\nseven\n"));
    }

    #[test]
    fn ханк_після_першого_рядка_не_чіпає_першого() {
        // Лише ліворуч `x` після рівного першого рядка: F5 прибирає тільки його.
        let a = lines("a\nx\nb\n");
        let b = lines("a\nb\n");
        let diff = compare(&a, &b);
        let (_, merged) = merge_hunk(&diff, 1, Direction::FromLeftToRight, [&a, &b]).unwrap();
        assert_eq!(merged, lines("a\nb\n"));
        // Лише праворуч `x`: F5 вставляє його зліва після `a`, не дублюючи `a`.
        let diff = compare(&b, &a);
        let (_, merged) = merge_hunk(&diff, 1, Direction::FromLeftToRight, [&b, &a]).unwrap();
        assert_eq!(merged, lines("a\nx\nb\n"));
    }

    /// R-21: верхній рядок на заповнювачі коротшого боку — межі ханка ті
    /// самі, що з його першого рядка.
    #[test]
    fn злиття_з_позиції_на_заповнювачі() {
        let a = lines("a\nX\nb\n");
        let b = lines("a\nY1\nY2\nY3\nb\n");
        let diff = compare(&a, &b);
        // Позиція 3 — третій рядок ханка: ліворуч там заповнювач.
        assert_eq!(diff.sides[LEFT][3].line, 0);
        let (_, merged) = merge_hunk(&diff, 3, Direction::FromLeftToRight, [&a, &b]).unwrap();
        assert_eq!(merged, b);
        let (_, merged) = merge_hunk(&diff, 3, Direction::FromRightToLeft, [&a, &b]).unwrap();
        assert_eq!(merged, a);
    }

    #[test]
    fn злиття_не_псує_байтів_не_в_utf8() {
        // CP1251: «Привіт» і «Світ».
        let a = vec![b"\xcf\xf0\xe8\n".to_vec(), b"old\n".to_vec()];
        let b = vec![b"\xcf\xf0\xe8\n".to_vec(), b"\xd1\xe2\xb3\xf2\n".to_vec()];
        let diff = compare(&a, &b);
        let (_, merged) = merge_hunk(&diff, 1, Direction::FromLeftToRight, [&a, &b]).unwrap();
        assert_eq!(merged, b);
    }

    #[test]
    fn горизонтальна_відмінність_у_середині_рядка() {
        let diff = compare(
            &lines("let value = compute(alpha, beta);\n"),
            &lines("let value = compute(gamma, beta);\n"),
        );
        let h = diff.hdiff[0].as_ref().unwrap();
        assert!(is_inside(20, h, LEFT), "alpha змінене");
        assert!(!is_inside(4, h, LEFT), "початок спільний");
    }

    #[test]
    fn повторювані_проміжки_не_валять_порівняння() {
        // Входження спільного шматка, що перекриваються, — codeReview261018 R-03.
        let diff = compare(&lines("a = 1          # c\n"), &lines("b     =     2\n"));
        assert!(diff.hdiff[0].is_some());
    }
}

/// Зведення трьома сторонами по рядках (bigjob claude-code-acp DR-125): зміни
/// `theirs` відносно `base` — правками для `ours`. Правка — байтовий діапазон
/// в `ours` і новий текст, у порядку зростання. `None` — зміни перетинаються
/// (конфлікт): тоді нічого не зводиться.
pub fn merge3(base: &str, ours: &str, theirs: &str) -> Option<Vec<(std::ops::Range<usize>, String)>> {
    let split = |text: &str| -> Vec<String> { text.split_inclusive('\n').map(str::to_string).collect() };
    let (base_lines, ours_lines, theirs_lines) = (split(base), split(ours), split(theirs));
    let hunks = |after: &[String]| -> Vec<imara_diff::Hunk> {
        let mut input = InternedInput::new(&b""[..], &b""[..]);
        input.update_before(base_lines.iter().map(|l| l.as_bytes()));
        input.update_after(after.iter().map(|l| l.as_bytes()));
        let mut diff = imara_diff::Diff::compute(Algorithm::Myers, &input);
        diff.postprocess_lines(&input);
        diff.hunks().collect()
    };
    let ours_hunks = hunks(&ours_lines);
    let theirs_hunks = hunks(&theirs_lines);
    let clash = |a: &std::ops::Range<u32>, b: &std::ops::Range<u32>| {
        a.start.max(b.start) < a.end.min(b.end)
            || a.start == b.start
            || (a.is_empty() && b.start < a.start && a.start < b.end)
            || (b.is_empty() && a.start < b.start && b.start < a.end)
    };
    // Рядок основи поза змінами «своїх» → рядок у `ours`.
    let map = |line: u32| -> usize {
        let mut shift: i64 = 0;
        for hunk in &ours_hunks {
            if hunk.before.end <= line && !(hunk.before.is_empty() && hunk.before.start == line) {
                shift += hunk.after.len() as i64 - hunk.before.len() as i64;
            }
        }
        (line as i64 + shift) as usize
    };
    let mut offsets = Vec::with_capacity(ours_lines.len() + 1);
    offsets.push(0usize);
    for line in &ours_lines {
        offsets.push(offsets.last().unwrap() + line.len());
    }
    let mut edits = Vec::new();
    for hunk in &theirs_hunks {
        if ours_hunks.iter().any(|own| clash(&hunk.before, &own.before)) {
            return None;
        }
        let (start, end) = (map(hunk.before.start), map(hunk.before.end));
        let text: String = theirs_lines[hunk.after.start as usize..hunk.after.end as usize].concat();
        edits.push((offsets[start.min(ours_lines.len())]..offsets[end.min(ours_lines.len())], text));
    }
    Some(edits)
}

#[cfg(test)]
mod merge3_tests {
    use super::merge3;

    fn apply(ours: &str, edits: Vec<(std::ops::Range<usize>, String)>) -> String {
        let mut out = ours.to_string();
        for (range, text) in edits.into_iter().rev() {
            out.replace_range(range, &text);
        }
        out
    }

    #[test]
    fn зміни_в_різних_місцях_зводяться() {
        let base = "a\nb\nc\nd\ne\n";
        let ours = "a\nB\nc\nd\ne\n";
        let theirs = "a\nb\nc\nd\nE\nf\n";
        assert_eq!(apply(ours, merge3(base, ours, theirs).unwrap()), "a\nB\nc\nd\nE\nf\n");
    }

    #[test]
    fn вставка_перед_своєю_правкою() {
        let base = "a\nb\nc\n";
        let ours = "a\nb\nC\nX\n";
        let theirs = "new\na\nb\nc\n";
        assert_eq!(apply(ours, merge3(base, ours, theirs).unwrap()), "new\na\nb\nC\nX\n");
    }

    #[test]
    fn перетин_це_конфлікт() {
        assert!(merge3("a\nb\n", "a\nB\n", "a\nbb\n").is_none());
    }
}
