//! Рамкові (U+2500–257F) і блокові (U+2580–259F) знаки малюються геометрією,
//! як у VTE, а не гліфами шрифту: гліф не заповнює комірку до краю, і між
//! знакомісцями видно шви. Усе рахується в цілих пікселях пристрою, щоб
//! сусідні комірки стикувались без зазорів.

use gpui::{Bounds, Hsla, Window, fill, point, px, size};

/// Товщина гілки: нема, тонка, товста, подвійна.
#[derive(Clone, Copy, PartialEq)]
enum Arm {
    None,
    Light,
    Heavy,
    Double,
}

use Arm::{Double as D, Heavy as H, Light as L, None as N};

/// Гілки рамкового знака: вгору, вправо, вниз, вліво. Штрихові лінії
/// — окремо (`dashes`), діагоналі лишаються шрифту.
fn arms(c: char) -> Option<[Arm; 4]> {
    Some(match c {
        '─' => [N, L, N, L],
        '━' => [N, H, N, H],
        '│' => [L, N, L, N],
        '┃' => [H, N, H, N],
        '┌' => [N, L, L, N],
        '┍' => [N, H, L, N],
        '┎' => [N, L, H, N],
        '┏' => [N, H, H, N],
        '┐' => [N, N, L, L],
        '┑' => [N, N, L, H],
        '┒' => [N, N, H, L],
        '┓' => [N, N, H, H],
        '└' => [L, L, N, N],
        '┕' => [L, H, N, N],
        '┖' => [H, L, N, N],
        '┗' => [H, H, N, N],
        '┘' => [L, N, N, L],
        '┙' => [L, N, N, H],
        '┚' => [H, N, N, L],
        '┛' => [H, N, N, H],
        '├' => [L, L, L, N],
        '┝' => [L, H, L, N],
        '┞' => [H, L, L, N],
        '┟' => [L, L, H, N],
        '┠' => [H, L, H, N],
        '┡' => [H, H, L, N],
        '┢' => [L, H, H, N],
        '┣' => [H, H, H, N],
        '┤' => [L, N, L, L],
        '┥' => [L, N, L, H],
        '┦' => [H, N, L, L],
        '┧' => [L, N, H, L],
        '┨' => [H, N, H, L],
        '┩' => [H, N, L, H],
        '┪' => [L, N, H, H],
        '┫' => [H, N, H, H],
        '┬' => [N, L, L, L],
        '┭' => [N, L, L, H],
        '┮' => [N, H, L, L],
        '┯' => [N, H, L, H],
        '┰' => [N, L, H, L],
        '┱' => [N, L, H, H],
        '┲' => [N, H, H, L],
        '┳' => [N, H, H, H],
        '┴' => [L, L, N, L],
        '┵' => [L, L, N, H],
        '┶' => [L, H, N, L],
        '┷' => [L, H, N, H],
        '┸' => [H, L, N, L],
        '┹' => [H, L, N, H],
        '┺' => [H, H, N, L],
        '┻' => [H, H, N, H],
        '┼' => [L, L, L, L],
        '┽' => [L, L, L, H],
        '┾' => [L, H, L, L],
        '┿' => [L, H, L, H],
        '╀' => [H, L, L, L],
        '╁' => [L, L, H, L],
        '╂' => [H, L, H, L],
        '╃' => [H, L, L, H],
        '╄' => [H, H, L, L],
        '╅' => [L, L, H, H],
        '╆' => [L, H, H, L],
        '╇' => [H, H, L, H],
        '╈' => [L, H, H, H],
        '╉' => [H, L, H, H],
        '╊' => [H, H, H, L],
        '╋' => [H, H, H, H],
        '═' => [N, D, N, D],
        '║' => [D, N, D, N],
        '╒' => [N, D, L, N],
        '╓' => [N, L, D, N],
        '╔' => [N, D, D, N],
        '╕' => [N, N, L, D],
        '╖' => [N, N, D, L],
        '╗' => [N, N, D, D],
        '╘' => [L, D, N, N],
        '╙' => [D, L, N, N],
        '╚' => [D, D, N, N],
        '╛' => [L, N, N, D],
        '╜' => [D, N, N, L],
        '╝' => [D, N, N, D],
        '╞' => [L, D, L, N],
        '╟' => [D, L, D, N],
        '╠' => [D, D, D, N],
        '╡' => [L, N, L, D],
        '╢' => [D, N, D, L],
        '╣' => [D, N, D, D],
        '╤' => [N, D, L, D],
        '╥' => [N, L, D, L],
        '╦' => [N, D, D, D],
        '╧' => [L, D, N, D],
        '╨' => [D, L, N, L],
        '╩' => [D, D, N, D],
        '╪' => [L, D, L, D],
        '╫' => [D, L, D, L],
        '╬' => [D, D, D, D],
        // Дуги — кутами: заокруглення на кількох пікселях не видно.
        '╭' => [N, L, L, N],
        '╮' => [N, N, L, L],
        '╯' => [L, N, N, L],
        '╰' => [L, L, N, N],
        '╴' => [N, N, N, L],
        '╵' => [L, N, N, N],
        '╶' => [N, L, N, N],
        '╷' => [N, N, L, N],
        '╸' => [N, N, N, H],
        '╹' => [H, N, N, N],
        '╺' => [N, H, N, N],
        '╻' => [N, N, H, N],
        '╼' => [N, H, N, L],
        '╽' => [L, N, H, N],
        '╾' => [N, L, N, H],
        '╿' => [H, N, L, N],
        _ => return None,
    })
}

/// Штрихові лінії: (горизонтальна, товста, кількість штрихів).
fn dashes(c: char) -> Option<(bool, bool, u32)> {
    Some(match c {
        '┄' => (true, false, 3),
        '┅' => (true, true, 3),
        '┆' => (false, false, 3),
        '┇' => (false, true, 3),
        '┈' => (true, false, 4),
        '┉' => (true, true, 4),
        '┊' => (false, false, 4),
        '┋' => (false, true, 4),
        '╌' => (true, false, 2),
        '╍' => (true, true, 2),
        '╎' => (false, false, 2),
        '╏' => (false, true, 2),
        _ => return None,
    })
}

/// Комірка в пікселях пристрою: лівий, верхній, правий, нижній край.
#[derive(Clone, Copy)]
pub struct CellBox {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl CellBox {
    /// Краї округлюються окремо, тож сусідні комірки ділять край без зазору.
    pub fn new(x: f32, y: f32, width: f32, height: f32, scale: f32) -> Self {
        Self {
            left: (x * scale).round() as i32,
            top: (y * scale).round() as i32,
            right: ((x + width) * scale).round() as i32,
            bottom: ((y + height) * scale).round() as i32,
        }
    }
}

/// Чи малюється знак геометрією.
pub fn is_special(c: char) -> bool {
    matches!(c as u32, 0x2500..=0x2570 | 0x2574..=0x259F)
}

/// Малює знак геометрією. `thin` — товщина тонкої лінії в пікселях пристрою.
pub fn paint(c: char, cell: CellBox, thin: i32, color: Hsla, bg: Hsla, scale: f32, window: &mut Window) {
    let mut painter = Painter {
        scale,
        color,
        window,
    };
    if let Some(arms) = arms(c) {
        painter.lines(cell, arms, thin);
    } else if let Some((horizontal, heavy, count)) = dashes(c) {
        painter.dashes(cell, horizontal, if heavy { thin * 2 } else { thin }, count);
    } else {
        painter.block(c, cell, bg);
    }
}

struct Painter<'a> {
    scale: f32,
    color: Hsla,
    window: &'a mut Window,
}

impl Painter<'_> {
    /// Прямокутник [x0, x1) × [y0, y1) у пікселях пристрою.
    fn rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        self.rect_colored(x0, y0, x1, y1, self.color);
    }

    fn rect_colored(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Hsla) {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let s = self.scale;
        self.window.paint_quad(fill(
            Bounds::new(
                point(px(x0 as f32 / s), px(y0 as f32 / s)),
                size(px((x1 - x0) as f32 / s), px((y1 - y0) as f32 / s)),
            ),
            color,
        ));
    }

    /// Лінії з центру комірки до країв. Подвійні лінії на стиках розходяться
    /// так, щоб внутрішня й зовнішня замикались, як у VTE.
    fn lines(&mut self, cell: CellBox, [up, right, down, left]: [Arm; 4], t: i32) {
        let heavy = t * 2;
        // Початок тонкої лінії: центр комірки мінус половина товщини.
        let cx = cell.left + (cell.right - cell.left - t) / 2;
        let cy = cell.top + (cell.bottom - cell.top - t) / 2;
        // Межі одинарної лінії заданої товщини навколо центру `c`.
        let span = |arm: Arm, c: i32| match arm {
            Arm::Heavy => (c - (heavy - t) / 2, c - (heavy - t) / 2 + heavy),
            _ => (c, c + t),
        };
        let vertical = if up != N { up } else { down };
        let horizontal = if left != N { left } else { right };
        let v_double = up == D || down == D;
        let h_double = left == D || right == D;
        // Крайні межі вертикалі й горизонталі в центрі (для стику одинарних).
        let (v_lo, v_hi) = if v_double {
            (cx - t, cx + 2 * t)
        } else if vertical != N {
            span(if up == H || down == H { H } else { L }, cx)
        } else {
            span(if left == H || right == H { H } else { L }, cx)
        };
        let (h_lo, h_hi) = if h_double {
            (cy - t, cy + 2 * t)
        } else if horizontal != N {
            span(if left == H || right == H { H } else { L }, cy)
        } else {
            span(if up == H || down == H { H } else { L }, cy)
        };

        // Горизонтальні гілки.
        for (arm, is_left) in [(left, true), (right, false)] {
            match arm {
                N => {}
                D => {
                    // Верхня лінія (A) і нижня (B).
                    for (y0, near, far) in [(cy - t, up, down), (cy + t, down, up)] {
                        let (end, start) = if near == D {
                            (cx, cx + t)
                        } else if far == D {
                            (cx + 2 * t, cx - t)
                        } else if vertical != N {
                            (v_hi, v_lo)
                        } else {
                            (cx + t, cx)
                        };
                        if is_left {
                            self.rect(cell.left, y0, end, y0 + t);
                        } else {
                            self.rect(start, y0, cell.right, y0 + t);
                        }
                    }
                }
                _ => {
                    let (y0, y1) = span(arm, cy);
                    if is_left {
                        self.rect(cell.left, y0, v_hi, y1);
                    } else {
                        self.rect(v_lo, y0, cell.right, y1);
                    }
                }
            }
        }

        // Вертикальні гілки.
        for (arm, is_up) in [(up, true), (down, false)] {
            match arm {
                N => {}
                D => {
                    // Ліва лінія (A) і права (B).
                    for (x0, near, far) in [(cx - t, left, right), (cx + t, right, left)] {
                        let (end, start) = if near == D {
                            (cy, cy + t)
                        } else if far == D {
                            (cy + 2 * t, cy - t)
                        } else if horizontal != N {
                            (h_hi, h_lo)
                        } else {
                            (cy + t, cy)
                        };
                        if is_up {
                            self.rect(x0, cell.top, x0 + t, end);
                        } else {
                            self.rect(x0, start, x0 + t, cell.bottom);
                        }
                    }
                }
                _ => {
                    let (x0, x1) = span(arm, cx);
                    if is_up {
                        self.rect(x0, cell.top, x1, h_hi);
                    } else {
                        self.rect(x0, h_lo, x1, cell.bottom);
                    }
                }
            }
        }
    }

    fn dashes(&mut self, cell: CellBox, horizontal: bool, t: i32, count: u32) {
        let count = count as i32;
        if horizontal {
            let y0 = cell.top + (cell.bottom - cell.top - t) / 2;
            let width = cell.right - cell.left;
            // Проміжок — піксель: інакше на дрібному кеглі штрихи стають крапками.
            for i in 0..count {
                let x0 = cell.left + width * i / count;
                let x1 = cell.left + width * (i + 1) / count - 1;
                self.rect(x0, y0, x1.max(x0 + 1), y0 + t);
            }
        } else {
            let x0 = cell.left + (cell.right - cell.left - t) / 2;
            let height = cell.bottom - cell.top;
            for i in 0..count {
                let y0 = cell.top + height * i / count;
                let y1 = cell.top + height * (i + 1) / count - 1;
                self.rect(x0, y0, x0 + t, y1.max(y0 + 1));
            }
        }
    }

    /// Блокові знаки: частки комірки у восьмих, чверті й тіні.
    fn block(&mut self, c: char, cell: CellBox, bg: Hsla) {
        let (l, t, r, b) = (cell.left, cell.top, cell.right, cell.bottom);
        let (w, h) = (r - l, b - t);
        let (mx, my) = (l + w / 2, t + h / 2);
        let eighth_x = |n: i32| l + w * n / 8;
        let eighth_y = |n: i32| t + h * n / 8;
        match c {
            '▀' => self.rect(l, t, r, my),
            '▁'..='▇' => {
                let n = c as i32 - '▀' as i32;
                self.rect(l, eighth_y(8 - n), r, b);
            }
            '█' => self.rect(l, t, r, b),
            '▉'..='▏' => {
                let n = '█' as i32 + 8 - c as i32;
                self.rect(l, t, eighth_x(n), b);
            }
            '▐' => self.rect(mx, t, r, b),
            '░' | '▒' | '▓' => {
                // Тінь — суцільна суміш тексту з тлом.
                let share = match c {
                    '░' => 0.25,
                    '▒' => 0.5,
                    _ => 0.75,
                };
                let color = mix(bg, self.color, share);
                self.rect_colored(l, t, r, b, color);
            }
            '▔' => self.rect(l, t, r, eighth_y(1)),
            '▕' => self.rect(eighth_x(7), t, r, b),
            _ => {
                // Квадранти: верхній лівий, верхній правий, нижній лівий, нижній правий.
                let quadrants: [bool; 4] = match c {
                    '▖' => [false, false, true, false],
                    '▗' => [false, false, false, true],
                    '▘' => [true, false, false, false],
                    '▙' => [true, false, true, true],
                    '▚' => [true, false, false, true],
                    '▛' => [true, true, true, false],
                    '▜' => [true, true, false, true],
                    '▝' => [false, true, false, false],
                    '▞' => [false, true, true, false],
                    '▟' => [false, true, true, true],
                    _ => return,
                };
                let boxes = [(l, t, mx, my), (mx, t, r, my), (l, my, mx, b), (mx, my, r, b)];
                for (on, (x0, y0, x1, y1)) in quadrants.into_iter().zip(boxes) {
                    if on {
                        self.rect(x0, y0, x1, y1);
                    }
                }
            }
        }
    }
}

/// Лінійна суміш двох кольорів у RGB: `share` — частка `b`.
fn mix(a: Hsla, b: Hsla, share: f32) -> Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    gpui::Rgba {
        r: a.r + (b.r - a.r) * share,
        g: a.g + (b.g - a.g) * share,
        b: a.b + (b.b - a.b) * share,
        a: 1.,
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn усі_рамкові_крім_діагоналей_малюються() {
        for code in 0x2500..=0x2570u32 {
            let c = char::from_u32(code).unwrap();
            assert!(arms(c).is_some() || dashes(c).is_some(), "{c} U+{code:04X}");
        }
        for code in 0x2574..=0x257Fu32 {
            assert!(arms(char::from_u32(code).unwrap()).is_some());
        }
        assert!(!is_special('╱'));
    }
}
