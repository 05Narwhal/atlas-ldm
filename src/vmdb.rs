// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The database: the `VMDB` header and the `VBLK` records (volumes, components, partitions and
//! disks), reassembled from their fragments.

use std::collections::BTreeMap;

use crate::bytes::{Cur, be16, be32, be64};

/// Slots before the first record hold the `VMDB` header.
const HEADER_BYTES: usize = 512;
/// A record is fragmented across at most this many slots.
const MAX_FRAGMENTS: u16 = 64;
const SLOT_HEADER: usize = 16;

/// `VMDB` update status of a database at rest.
const CLEAN: u16 = 1;
/// Record update status: active.
const ACTIVE: u16 = 0;
/// Record update status: not active until the pending transaction commits.
const PENDING_ADD: u16 = 2;

#[derive(Debug)]
pub(crate) struct VolumeRec {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) state: String,
    pub(crate) flags: u32,
    /// How many components (copies) the volume says it has.
    pub(crate) components: u64,
    /// Sectors.
    pub(crate) size: u64,
    pub(crate) guid: [u8; 16],
}

#[derive(Debug)]
pub(crate) struct ComponentRec {
    pub(crate) id: u64,
    /// 1 striped, 2 concatenated, 3 RAID-5.
    pub(crate) layout: u8,
    pub(crate) flags: u32,
    pub(crate) volume: u64,
    /// How many partitions the component says it has.
    pub(crate) partitions: u64,
    /// Sectors per stripe chunk, 0 when concatenated.
    pub(crate) stripe: u64,
    pub(crate) columns: u64,
}

#[derive(Debug)]
pub(crate) struct PartitionRec {
    /// First sector, within the disk's data region.
    pub(crate) start: u64,
    /// Where these sectors fall within their column.
    pub(crate) column_offset: u64,
    /// Sectors.
    pub(crate) size: u64,
    pub(crate) component: u64,
    pub(crate) disk: u64,
    pub(crate) column: u64,
}

#[derive(Debug)]
pub(crate) struct DiskRec {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) guid: String,
    pub(crate) flags: u32,
}

#[derive(Debug, Default)]
pub(crate) struct Db {
    pub(crate) committed: u64,
    /// The database or a record is in the middle of a change.
    pub(crate) pending: bool,
    pub(crate) volumes: Vec<VolumeRec>,
    pub(crate) components: Vec<ComponentRec>,
    pub(crate) partitions: Vec<PartitionRec>,
    pub(crate) disks: Vec<DiskRec>,
}

/// A GUID in the usual text form, from 16 bytes in the order of its text.
pub(crate) fn guid_text(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn volume(rec: &mut Cur<'_>, flags: u8) -> Option<VolumeRec> {
    let id = rec.uint()?;
    let name = rec.string()?;
    let _kind = rec.string()?;
    let _no_letter = rec.prefixed()?;
    let state = crate::bytes::text(rec.take(14)?);
    let _read_policy = rec.u8()?;
    let _number = rec.uint()?;
    let volume_flags = rec.u32()?;
    let components = rec.uint()?;
    let _commit = rec.u64()?;
    let _unknown = rec.u64()?;
    let size = rec.uint()?;
    let _zeros = rec.u32()?;
    let _partition_type = rec.u8()?;
    let guid = rec.take(16)?.try_into().ok()?;
    let _ = flags;
    Some(VolumeRec {
        id,
        name,
        state,
        flags: volume_flags,
        components,
        size,
        guid,
    })
}

fn component(rec: &mut Cur<'_>, flags: u8) -> Option<ComponentRec> {
    let id = rec.uint()?;
    let _name = rec.string()?;
    let _state = rec.string()?;
    let layout = rec.u8()?;
    let component_flags = rec.u32()?;
    let partitions = rec.uint()?;
    let _commit = rec.u64()?;
    let _zeros = rec.u64()?;
    let volume = rec.uint()?;
    let _log = rec.uint()?;
    let (stripe, columns) = if flags & 0x10 == 0 {
        (0, 1)
    } else {
        (rec.uint()?, rec.uint()?)
    };
    Some(ComponentRec {
        id,
        layout,
        flags: component_flags,
        volume,
        partitions,
        stripe,
        columns,
    })
}

fn partition(rec: &mut Cur<'_>, flags: u8) -> Option<PartitionRec> {
    let _id = rec.uint()?;
    let _name = rec.string()?;
    let _partition_flags = rec.u32()?;
    let _commit = rec.u64()?;
    let start = rec.u64()?;
    let column_offset = rec.u64()?;
    let size = rec.uint()?;
    let component = rec.uint()?;
    let disk = rec.uint()?;
    let column = if flags & 0x08 == 0 { 0 } else { rec.uint()? };
    Some(PartitionRec {
        start,
        column_offset,
        size,
        component,
        disk,
        column,
    })
}

fn disk(rec: &mut Cur<'_>, revision: u8) -> Option<DiskRec> {
    let id = rec.uint()?;
    let name = rec.string()?;
    let guid = match revision {
        3 => rec.string()?,
        4 => {
            let guid = guid_text(rec.take(16)?);
            let _set = rec.take(16)?;
            guid
        }
        _ => return None,
    };
    let _last_device = rec.string()?;
    let flags = rec.u32()?;
    Some(DiskRec {
        id,
        name,
        guid,
        flags,
    })
}

/// The records of one database copy. `None` when it does not hold together.
pub(crate) fn parse(config: &[u8]) -> Option<Db> {
    if !config.starts_with(b"VMDB") {
        return None;
    }
    let slot = usize::try_from(be32(config, 0x08)?).ok()?;
    if !(64..=4096).contains(&slot) || !slot.is_power_of_two() {
        return None;
    }
    if (be16(config, 0x12)?, be16(config, 0x14)?) != (4, 10) {
        return None;
    }
    let mut db = Db {
        committed: be64(config, 0x75)?,
        pending: be16(config, 0x10)? != CLEAN,
        ..Db::default()
    };

    // Group number -> fragments by index.
    let mut groups: BTreeMap<u32, Vec<Option<&[u8]>>> = BTreeMap::new();
    for chunk in config.chunks_exact(slot).skip(HEADER_BYTES.div_ceil(slot)) {
        if !chunk.starts_with(b"VBLK") {
            continue;
        }
        let group = be32(chunk, 0x08)?;
        if group == 0 {
            continue;
        }
        let index = be16(chunk, 0x0C)?;
        let count = be16(chunk, 0x0E)?;
        if count == 0 || count > MAX_FRAGMENTS || index >= count {
            return None;
        }
        let parts = groups
            .entry(group)
            .or_insert_with(|| vec![None; usize::from(count)]);
        if parts.len() != usize::from(count) {
            return None;
        }
        let part = parts.get_mut(usize::from(index))?;
        if part.replace(chunk.get(SLOT_HEADER..)?).is_some() {
            return None;
        }
    }

    for parts in groups.values() {
        let mut data = Vec::new();
        for part in parts {
            data.extend_from_slice((*part)?);
        }
        let status = be16(&data, 0)?;
        let flags = *data.get(2)?;
        let kind = *data.get(3)?;
        let len = usize::try_from(be32(&data, 4)?).ok()?;
        let mut rec = Cur(data.get(8..8usize.checked_add(len)?)?);
        if status != ACTIVE {
            db.pending = true;
        }
        if status == PENDING_ADD {
            continue;
        }
        let (kind, revision) = (kind & 0x0F, kind >> 4);
        match kind {
            1 => db.volumes.push(volume(&mut rec, flags)?),
            2 => db.components.push(component(&mut rec, flags)?),
            3 => db.partitions.push(partition(&mut rec, flags)?),
            4 => db.disks.push(disk(&mut rec, revision)?),
            // The disk group itself: its name and identifier come from the private header.
            5 => {}
            _ => return None,
        }
    }
    Some(db)
}
