// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Finding a dynamic disk's private header (`PRIVHEAD`), the table of contents (`TOCBLOCK`)
//! and the database region behind it.

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::BlockSource;

use crate::bytes::{be16, be32, be64, text};

/// The database counts in sectors of this size.
pub(crate) const SECTOR: u64 = 512;
/// The database is 1 MiB on every disk Windows makes; larger ones are refused past this.
const MAX_CONFIG: u64 = 8 << 20;
/// `5808C8AA-7E8F-42E0-85D2-E1E90434CFB3`, the GPT partition that holds the database.
pub(crate) const GPT_METADATA: [u8; 16] = [
    0xaa, 0xc8, 0x08, 0x58, 0x8f, 0x7e, 0xe0, 0x42, 0x85, 0xd2, 0xe1, 0xe9, 0x04, 0x34, 0xcf, 0xb3,
];
const MAX_GPT_ENTRIES: u64 = 1024;

/// One dynamic disk: who it is, where its data lies and the copy of the database it holds.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Member {
    /// This disk's identifier, as the private header writes it.
    pub disk_guid: String,
    /// The disk group's identifier.
    pub group_guid: String,
    /// The disk group's name, such as `HostDg0`.
    pub group_name: String,
    /// First sector of the data region.
    pub(crate) public_start: u64,
    /// Sectors in the data region.
    pub(crate) public_len: u64,
    /// The database region: the `VMDB` header and the records.
    pub(crate) config: Vec<u8>,
    /// Sectors on the disk.
    pub(crate) sectors: u64,
}

impl std::fmt::Debug for Member {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Member")
            .field("disk_guid", &self.disk_guid)
            .field("group_name", &self.group_name)
            .field("public_start", &self.public_start)
            .field("public_len", &self.public_len)
            .finish_non_exhaustive()
    }
}

struct PrivHead {
    sequence: u64,
    disk_guid: String,
    group_guid: String,
    group_name: String,
    public_start: u64,
    public_len: u64,
    private_start: u64,
    private_len: u64,
    toc: [u64; 2],
}

fn damaged(what: &'static str) -> Error {
    Error::unsupported(what)
}

fn read_sector(source: &dyn BlockSource, sector: u64) -> Result<Option<[u8; 512]>> {
    let Some(at) = sector.checked_mul(SECTOR) else {
        return Ok(None);
    };
    if at.checked_add(SECTOR).is_none_or(|end| end > source.len()) {
        return Ok(None);
    }
    let mut buf = [0u8; 512];
    source.read_at(at, &mut buf)?;
    Ok(Some(buf))
}

/// The byte sum of the sector, without the four checksum bytes at offset 8.
pub(crate) fn checksum(sector: &[u8; 512]) -> u32 {
    sector
        .iter()
        .enumerate()
        .filter(|(i, _)| !(8..12).contains(i))
        .fold(0u32, |sum, (_, b)| sum.wrapping_add(u32::from(*b)))
}

fn checks_out(sector: &[u8; 512], magic: &[u8; 8]) -> bool {
    sector.starts_with(magic) && be32(sector, 8) == Some(checksum(sector))
}

fn parse_privhead(s: &[u8; 512]) -> Option<PrivHead> {
    if !checks_out(s, b"PRIVHEAD") || be16(s, 0x0C)? != 2 {
        return None;
    }
    Some(PrivHead {
        sequence: be64(s, 0x18)?,
        disk_guid: text(s.get(0x30..0x70)?),
        group_guid: text(s.get(0xB0..0xF0)?),
        group_name: text(s.get(0xF0..0x10F)?),
        public_start: be64(s, 0x11B)?,
        public_len: be64(s, 0x123)?,
        private_start: be64(s, 0x12B)?,
        private_len: be64(s, 0x133)?,
        toc: [be64(s, 0x13B)?, be64(s, 0x143)?],
    })
}

/// The config region a table of contents names, as (start, length) sectors relative to the
/// private region.
fn config_region(toc: &[u8; 512]) -> Option<(u64, u64)> {
    (0..2usize).find_map(|i| {
        let at = 0x24usize.checked_add(i.checked_mul(34)?)?;
        let entry = toc.get(at..at.checked_add(34)?)?;
        if !entry.starts_with(b"config\0") {
            return None;
        }
        Some((be64(entry, 0x0A)?, be64(entry, 0x12)?))
    })
}

/// Sectors where a private header may lie, or `None` when the disk is not dynamic.
fn candidates(source: &dyn BlockSource) -> Result<Option<Vec<u64>>> {
    let Some(mbr) = read_sector(source, 0)? else {
        return Ok(None);
    };
    if mbr.get(510..512) != Some(&[0x55, 0xAA]) {
        return Ok(None);
    }
    let kind = |i: usize| {
        i.checked_mul(16)
            .and_then(|at| at.checked_add(450))
            .and_then(|at| mbr.get(at))
            .copied()
    };
    let last = (source.len() / SECTOR).checked_sub(1);
    if (0..4).any(|i| kind(i) == Some(0x42)) {
        let mut out = vec![6];
        out.extend(last);
        return Ok(Some(out));
    }
    if !(0..4).any(|i| kind(i) == Some(0xEE)) {
        return Ok(None);
    }
    let Some(header) = read_sector(source, 1)? else {
        return Ok(None);
    };
    if !header.starts_with(b"EFI PART") {
        return Ok(None);
    }
    let le64 = |b: &[u8], at: usize| {
        let bytes = b.get(at..at.checked_add(8)?)?;
        Some(u64::from_le_bytes(bytes.try_into().ok()?))
    };
    let le32 = |at: usize| {
        let bytes = header.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    };
    let (Some(table), Some(count), Some(size)) = (le64(&header, 72), le32(80), le32(84)) else {
        return Ok(None);
    };
    let size = u64::from(size);
    if !(128..=512).contains(&size) || !size.is_power_of_two() {
        return Ok(None);
    }
    let Some(bytes) = u64::from(count).min(MAX_GPT_ENTRIES).checked_mul(size) else {
        return Ok(None);
    };
    let Some(from) = table.checked_mul(SECTOR) else {
        return Ok(None);
    };
    if from.checked_add(bytes).is_none_or(|end| end > source.len()) {
        return Ok(None);
    }
    let too_large = || damaged("a GPT too large");
    let mut entries = vec![0u8; usize::try_from(bytes).map_err(|_| too_large())?];
    source.read_at(from, &mut entries)?;
    let entry_size = usize::try_from(size).map_err(|_| too_large())?;
    Ok(entries
        .chunks_exact(entry_size)
        .find(|entry| entry.starts_with(&GPT_METADATA))
        .map(|entry| {
            // The metadata partition's last and first sectors, then the disk's last.
            let mut out = Vec::new();
            out.extend(le64(entry, 40));
            out.extend(le64(entry, 32));
            out.extend(last);
            out
        }))
}

/// Says whether `source` (a whole disk) is a dynamic disk, and reads its copy of the database.
///
/// `Ok(None)` for a basic disk. A disk that says it is dynamic but whose header, table of
/// contents or database cannot be read is an error: it must not be opened as anything else.
///
/// # Errors
///
/// The source cannot be read, or the disk's database does not check out.
pub fn probe(source: &dyn BlockSource) -> Result<Option<Member>> {
    let Some(places) = candidates(source)? else {
        return Ok(None);
    };
    if source.sector_size() != 512 {
        return Err(damaged("a dynamic disk with sectors other than 512 bytes"));
    }
    // The newest header that checks out; three copies exist.
    let mut best: Option<PrivHead> = None;
    for place in places {
        let Some(sector) = read_sector(source, place)? else {
            continue;
        };
        if let Some(head) = parse_privhead(&sector)
            && best.as_ref().is_none_or(|b| head.sequence > b.sequence)
        {
            best = Some(head);
        }
    }
    let head = best.ok_or_else(|| damaged("a dynamic disk with no readable private header"))?;
    let sectors = source.len() / SECTOR;
    let inside = |start: u64, len: u64| start.checked_add(len).is_some_and(|end| end <= sectors);
    if !inside(head.public_start, head.public_len) || !inside(head.private_start, head.private_len)
    {
        return Err(damaged("a dynamic disk whose regions lie past its end"));
    }

    // The newest table of contents: two places, each with its neighbour.
    let relative = |at: u64| {
        (at < head.private_len)
            .then(|| head.private_start.checked_add(at))
            .flatten()
    };
    let mut toc: Option<(u64, (u64, u64))> = None;
    let places = head
        .toc
        .iter()
        .flat_map(|&at| [Some(at), at.checked_add(1)])
        .flatten();
    for place in places {
        let Some(at) = relative(place) else {
            continue;
        };
        let Some(sector) = read_sector(source, at)? else {
            continue;
        };
        if checks_out(&sector, b"TOCBLOCK")
            && let (Some(sequence), Some(region)) = (be64(&sector, 0x0C), config_region(&sector))
            && toc.is_none_or(|(best, _)| sequence > best)
        {
            toc = Some((sequence, region));
        }
    }
    let (_, (start, len)) =
        toc.ok_or_else(|| damaged("a dynamic disk with no readable table of contents"))?;
    let fits = start
        .checked_add(len)
        .is_some_and(|end| end <= head.private_len);
    let bytes = len
        .checked_mul(SECTOR)
        .filter(|b| (SECTOR..=MAX_CONFIG).contains(b));
    let from = relative(start).and_then(|s| s.checked_mul(SECTOR));
    let (true, Some(bytes), Some(from)) = (fits, bytes, from) else {
        return Err(damaged("a dynamic disk database outside its region"));
    };
    let too_large = |_| damaged("a database too large");
    let mut config = vec![0u8; usize::try_from(bytes).map_err(too_large)?];
    source.read_at(from, &mut config)?;

    Ok(Some(Member {
        disk_guid: head.disk_guid,
        group_guid: head.group_guid,
        group_name: head.group_name,
        public_start: head.public_start,
        public_len: head.public_len,
        config,
        sectors,
    }))
}
