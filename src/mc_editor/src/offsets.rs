//! Зміщення в буфері редактора (SPEC §44.3) — єдине місце, де байт тексту
//! буфера стає `MultiBufferOffset` і навпаки. Кожне перетворення йде через
//! `clip_offset` Zed: зміщення, порахане арифметикою (курсор + крок,
//! колонка з іншого рядка), стає на межу знака, і Zed не ріже свій rope
//! посеред нього (codeReview261009 #1).

use std::ops::Range;

use multi_buffer::{MultiBufferOffset, MultiBufferSnapshot};

/// Байт → позиція буфера: межа знака не далі `byte`, за кінцем — кінець.
pub(crate) fn at(snapshot: &MultiBufferSnapshot, byte: usize) -> MultiBufferOffset {
    snapshot.clip_offset(MultiBufferOffset(byte.min(snapshot.len().0)), text::Bias::Left)
}

/// Діапазон байтів → діапазон буфера; переставлені межі — порожній.
pub(crate) fn range(snapshot: &MultiBufferSnapshot, bytes: Range<usize>) -> Range<MultiBufferOffset> {
    let start = at(snapshot, bytes.start);
    start..at(snapshot, bytes.end.max(bytes.start))
}

/// Байт у буфері, якого ще нема: курсори після правки, порахані цілими
/// знаками вставленого й замінного тексту. Звіряти з нинішнім буфером нема
/// з чим, тож тут — без `clip_offset`.
pub(crate) fn after_edit(byte: usize) -> MultiBufferOffset {
    MultiBufferOffset(byte)
}

/// Позиція буфера → байт.
pub(crate) fn byte(offset: MultiBufferOffset) -> usize {
    offset.0
}
