//! Операції буфера `text` у протоколі (P-6.3): `text::Operation` ↔ `TextOp`.

use std::sync::Arc;

use capnp::Result;
use clock::{Global, Lamport, ReplicaId};
use text::{EditOperation, FullOffset, Operation, UndoOperation};

use crate::opsbox_capnp::{stamp, text_op};

pub fn write_version(mut out: capnp::struct_list::Builder<'_, stamp::Owned>, version: &Global) {
    for (index, time) in version.iter().enumerate() {
        let mut stamp = out.reborrow().get(index as u32);
        stamp.set_replica(time.replica_id.as_u16());
        stamp.set_value(time.value);
    }
}

/// Скільки елементів у списку версії.
pub fn version_len(version: &Global) -> u32 {
    version.iter().count() as u32
}

pub fn read_version(input: capnp::struct_list::Reader<'_, stamp::Owned>) -> Global {
    let mut version = Global::new();
    for stamp in input.iter() {
        version.observe(Lamport { replica_id: ReplicaId::new(stamp.get_replica()), value: stamp.get_value() });
    }
    version
}

pub fn write_op(mut out: text_op::Builder<'_>, op: &Operation) {
    let (timestamp, version) = match op {
        Operation::Edit(edit) => (edit.timestamp, &edit.version),
        Operation::Undo(undo) => (undo.timestamp, &undo.version),
    };
    out.set_replica(timestamp.replica_id.as_u16());
    out.set_lamport(timestamp.value);
    write_version(out.reborrow().init_version(version_len(version)), version);
    match op {
        Operation::Edit(edit) => {
            let mut group = out.init_edit();
            let mut ranges = group.reborrow().init_ranges(edit.ranges.len() as u32);
            for (index, range) in edit.ranges.iter().enumerate() {
                let mut out = ranges.reborrow().get(index as u32);
                out.set_start(range.start.0 as u64);
                out.set_end(range.end.0 as u64);
            }
            let mut texts = group.init_new_text(edit.new_text.len() as u32);
            for (index, text) in edit.new_text.iter().enumerate() {
                texts.set(index as u32, &**text);
            }
        }
        Operation::Undo(undo) => {
            let mut counts = out.init_undo().init_counts(undo.counts.len() as u32);
            for (index, (time, count)) in undo.counts.iter().enumerate() {
                let mut out = counts.reborrow().get(index as u32);
                out.set_replica(time.replica_id.as_u16());
                out.set_value(time.value);
                out.set_count(*count);
            }
        }
    }
}

pub fn read_op(input: text_op::Reader<'_>) -> Result<Operation> {
    let timestamp = Lamport { replica_id: ReplicaId::new(input.get_replica()), value: input.get_lamport() };
    let version = read_version(input.get_version()?);
    Ok(match input.which()? {
        text_op::Edit(edit) => {
            let ranges = edit
                .get_ranges()?
                .iter()
                .map(|range| FullOffset(range.get_start() as usize)..FullOffset(range.get_end() as usize))
                .collect();
            let mut new_text = Vec::new();
            for text in edit.get_new_text()?.iter() {
                new_text.push(Arc::<str>::from(text?.to_str()?));
            }
            Operation::Edit(EditOperation { timestamp, version, ranges, new_text })
        }
        text_op::Undo(undo) => {
            let counts = undo
                .get_counts()?
                .iter()
                .map(|count| {
                    (Lamport { replica_id: ReplicaId::new(count.get_replica()), value: count.get_value() }, count.get_count())
                })
                .collect();
            Operation::Undo(UndoOperation { timestamp, version, counts })
        }
    })
}

pub fn write_ops(mut out: capnp::struct_list::Builder<'_, text_op::Owned>, ops: &[Operation]) {
    for (index, op) in ops.iter().enumerate() {
        write_op(out.reborrow().get(index as u32), op);
    }
}

pub fn read_ops(input: capnp::struct_list::Reader<'_, text_op::Owned>) -> Result<Vec<Operation>> {
    input.iter().map(read_op).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Правки й скасування однієї копії, пропущені через протокол, дають
    /// другій копії той самий текст.
    #[test]
    fn операції_доходять_без_втрат() {
        let id = text::BufferId::new(7).unwrap();
        let mut a = text::Buffer::new(ReplicaId::new(8), id, "один\nдва\n");
        let mut b = text::Buffer::new(ReplicaId::new(9), id, "один\nдва\n");
        let mut ops = Vec::new();
        ops.push(a.edit([(0..0, "нуль\n")]));
        ops.push(a.edit([(9..17, "ОДИН")]));
        let undo = a.undo().map(|(_, op)| op);
        ops.extend(undo);
        let mut message = capnp::message::Builder::new_default();
        {
            let root = message.init_root::<crate::opsbox_capnp::document_listener::snapshot_params::Builder<'_>>();
            write_ops(root.init_ops(ops.len() as u32), &ops);
        }
        let reader = message.get_root_as_reader::<crate::opsbox_capnp::document_listener::snapshot_params::Reader<'_>>().unwrap();
        b.apply_ops(read_ops(reader.get_ops().unwrap()).unwrap());
        assert_eq!(b.text(), a.text());
        assert_eq!(b.version(), a.version());
    }
}
