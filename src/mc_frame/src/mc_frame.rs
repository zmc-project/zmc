//! Кадр полотна Run screen (SPEC §37 SH-10.2, SPEC §38 SC-2.5): свої типи
//! без Cap'n Proto — їх приймає `mc_session` і малює `mc_termview`.

/// Колір кадру полотна.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameColor {
    #[default]
    Default,
    Named(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Стиль кадру: кольори й прапорці (біти — у схемі `StyleDef`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStyle {
    pub fg: FrameColor,
    pub bg: FrameColor,
    pub underline: FrameColor,
    pub flags: u16,
}

/// Найбільша довжина відрізка: 14 бітів.
pub const MAX_LEN: u32 = 0x3fff;

/// Вид відрізка рядка кадру.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    /// Знаки по одній клітинці.
    Normal,
    /// Широкі знаки: по дві клітинки.
    Wide,
    /// Одна клітинка, складена з `len` знаків (базовий і комбінувальні).
    Combined,
    /// Широкий знак з комбінувальними: дві клітинки, складені з `len` знаків
    /// (японська кана в NFD, склади з чамо; SH-10.2, R-42).
    WideCombined,
}

/// Відрізок рядка кадру (OP-8.12): стиль, вид і довжина в одному `u32` —
/// стиль:16, вид:2, довжина:14. Кодує й розкодовує лише цей тип.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub style: u16,
    pub kind: RunKind,
    pub len: u32,
}

impl Run {
    pub fn pack(self) -> u32 {
        let kind = match self.kind {
            RunKind::Normal => 0,
            RunKind::Wide => 1,
            RunKind::Combined => 2,
            RunKind::WideCombined => 3,
        };
        (u32::from(self.style) << 16) | (kind << 14) | self.len.min(MAX_LEN)
    }

    pub fn unpack(run: u32) -> Self {
        let kind = match (run >> 14) & 3 {
            1 => RunKind::Wide,
            2 => RunKind::Combined,
            3 => RunKind::WideCombined,
            _ => RunKind::Normal,
        };
        Self { style: (run >> 16) as u16, kind, len: run & MAX_LEN }
    }
}

/// Рядок кадру: текст і відрізки (`Run`, упаковані в `u32`).
#[derive(Clone, Debug, Default)]
pub struct FrameLine {
    pub row: u16,
    pub wrap: bool,
    pub text: String,
    pub runs: Vec<u32>,
    /// Місце в документі: логічний рядок і знак, з якого рядок починається.
    /// Номер наскрізний (TM-3.6, DR-431).
    pub line: u64,
    pub offset: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameCursor {
    pub row: u16,
    pub col: u16,
    /// 0 блок, 1 підкреслення, 2 риска, 3 порожній, 4 схований.
    pub shape: u8,
    pub visible: bool,
    pub blink: bool,
}

/// Кадр полотна Run screen (SH-10.2).
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub full: bool,
    pub styles: Vec<(u16, FrameStyle)>,
    pub lines: Vec<FrameLine>,
    pub cursor: FrameCursor,
    pub modes: u32,
    pub title: String,
    pub bell: bool,
    pub clipboard: Option<String>,
    /// Номер стану terminal, з якого зібрано кадр (NF-2.2); 0 — не відомо.
    pub seq: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn відрізок_туди_й_назад() {
        for kind in [RunKind::Normal, RunKind::Wide, RunKind::Combined, RunKind::WideCombined] {
            let run = Run { style: 0xabcd, kind, len: 77 };
            assert_eq!(Run::unpack(run.pack()), run);
        }
        assert_eq!(Run::unpack(Run { style: 1, kind: RunKind::Normal, len: 1 << 20 }.pack()).len, MAX_LEN);
    }
}
