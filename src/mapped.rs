// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! A volume as a block source and target: one or more complete copies, each a set of columns of
//! extents on the member disks. A RAID-5 volume is one copy whose columns take turns holding the
//! parity, going left (the layout `ldmtool` maps as `raid5_ls`, left symmetric).
//!
//! Only a volume with one copy and no parity is ever written, and a write touches only the
//! volume's own sectors, never the database.

use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, BlockTarget, check_range};

pub(crate) struct Extent {
    /// Which member.
    pub(crate) disk: usize,
    /// Byte offset within the column.
    pub(crate) start: u64,
    pub(crate) len: u64,
    /// Byte offset on the member.
    pub(crate) from: u64,
}

pub(crate) struct Plex {
    pub(crate) columns: Vec<Vec<Extent>>,
    /// Stripe chunk in bytes, 0 for one concatenated column.
    pub(crate) chunk: u64,
    /// Set for RAID-5.
    pub(crate) parity: Option<Parity>,
}

/// RAID-5: one column of every row holds the XOR of the others.
#[derive(Clone, Copy)]
pub(crate) struct Parity {
    /// The column that is not read: its disk is missing or out of date.
    pub(crate) absent: Option<usize>,
    /// Whether a column may be worked out from the others: the volume is marked healthy.
    pub(crate) rebuild: bool,
}

pub(crate) struct Mapped {
    pub(crate) len: u64,
    pub(crate) plexes: Vec<Plex>,
    pub(crate) sources: Vec<Arc<dyn BlockSource>>,
    /// Empty when the volume may not be written.
    pub(crate) targets: Vec<Arc<dyn BlockTarget>>,
}

fn broken() -> Error {
    Error::unsupported("a dynamic volume whose map does not add up")
}

impl Plex {
    /// Where volume byte `at` lies: the column, the byte within it and how many follow in one run.
    fn locate(&self, at: u64) -> Option<(usize, u64, u64)> {
        if self.chunk == 0 {
            return Some((0, at, u64::MAX));
        }
        let count = u64::try_from(self.columns.len()).ok()?;
        let data = match self.parity {
            Some(_) => count.checked_sub(1)?,
            None => count,
        };
        let chunk = at.checked_div(self.chunk)?;
        let within = at.checked_rem(self.chunk)?;
        let row = chunk.checked_div(data)?;
        let mut column = chunk.checked_rem(data)?;
        if self.parity.is_some() {
            // The parity starts in the last column and moves left; the data follows it round.
            let parity = data.checked_sub(row.checked_rem(count)?)?;
            column = parity
                .checked_add(1)?
                .checked_add(column)?
                .checked_rem(count)?;
        }
        let offset = row.checked_mul(self.chunk)?.checked_add(within)?;
        Some((
            usize::try_from(column).ok()?,
            offset,
            self.chunk.checked_sub(within)?,
        ))
    }

    /// The member, the byte on it and the run length for byte `offset` of `column`.
    fn on_disk(&self, column: usize, offset: u64) -> Option<(usize, u64, u64)> {
        let extents = self.columns.get(column)?;
        let index = extents.partition_point(|e| e.start.saturating_add(e.len) <= offset);
        let extent = extents.get(index)?;
        let inside = offset.checked_sub(extent.start)?;
        Some((
            extent.disk,
            extent.from.checked_add(inside)?,
            extent.len.checked_sub(inside)?,
        ))
    }
}

/// Splits `len` bytes starting at `offset` into the runs `find` gives, each handed to `each` with
/// its place in the buffer.
fn runs<T>(
    offset: u64,
    len: usize,
    find: impl Fn(u64) -> Option<(T, u64)>,
    mut each: impl FnMut(T, std::ops::Range<usize>) -> Result<()>,
) -> Result<()> {
    let mut done = 0usize;
    while done < len {
        let at = u64::try_from(done)
            .ok()
            .and_then(|d| offset.checked_add(d))
            .ok_or_else(broken)?;
        let (place, run) = find(at).ok_or_else(broken)?;
        let left = len.saturating_sub(done);
        let n = usize::try_from(run).map_or(left, |run| run.min(left));
        if n == 0 {
            return Err(broken());
        }
        let end = done.checked_add(n).ok_or_else(broken)?;
        each(place, done..end)?;
        done = end;
    }
    Ok(())
}

impl Mapped {
    fn read_column(
        &self,
        plex: &Plex,
        column: usize,
        offset: u64,
        buf: &mut [u8],
        bulk: bool,
    ) -> Result<()> {
        runs(
            offset,
            buf.len(),
            |at| {
                plex.on_disk(column, at)
                    .map(|(disk, from, run)| ((disk, from), run))
            },
            |(disk, from), range| {
                let source = self.sources.get(disk).ok_or_else(broken)?;
                let part = buf.get_mut(range).ok_or_else(broken)?;
                if bulk {
                    source.read_bulk(from, part)
                } else {
                    source.read_at(from, part)
                }
            },
        )
    }

    /// `column`'s bytes as the XOR of every other column's.
    #[allow(clippy::too_many_arguments)]
    fn rebuild(
        &self,
        plex: &Plex,
        parity: Parity,
        column: usize,
        offset: u64,
        buf: &mut [u8],
        scratch: &mut Vec<u8>,
        bulk: bool,
    ) -> Result<()> {
        buf.fill(0);
        scratch.resize(buf.len(), 0);
        for other in (0..plex.columns.len()).filter(|&c| c != column) {
            if parity.absent == Some(other) {
                return Err(broken());
            }
            self.read_column(plex, other, offset, scratch, bulk)?;
            for (byte, with) in buf.iter_mut().zip(scratch.iter()) {
                *byte ^= with;
            }
        }
        Ok(())
    }

    fn read_plex(&self, plex: &Plex, offset: u64, buf: &mut [u8], bulk: bool) -> Result<()> {
        let mut scratch = Vec::new();
        runs(
            offset,
            buf.len(),
            |at| {
                plex.locate(at)
                    .map(|(column, offset, run)| ((column, offset), run))
            },
            |(column, at), range| {
                let part = buf.get_mut(range).ok_or_else(broken)?;
                let Some(parity) = plex.parity else {
                    return self.read_column(plex, column, at, part, bulk);
                };
                if parity.absent != Some(column) {
                    match self.read_column(plex, column, at, part, bulk) {
                        // A sector that will not read is worked out from the other columns.
                        Err(_) if parity.rebuild => {}
                        result => return result,
                    }
                }
                self.rebuild(plex, parity, column, at, part, &mut scratch, bulk)
            },
        )
    }

    fn read(&self, offset: u64, buf: &mut [u8], bulk: bool) -> Result<()> {
        check_range(offset, buf.len(), self.len)?;
        let mut last = broken();
        // The first copy that reads the whole range wins.
        for plex in &self.plexes {
            match self.read_plex(plex, offset, buf, bulk) {
                Ok(()) => return Ok(()),
                Err(error) => last = error,
            }
        }
        Err(last)
    }
}

impl BlockSource for Mapped {
    fn len(&self) -> u64 {
        self.len
    }

    fn sector_size(&self) -> u32 {
        512
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.read(offset, buf, false)
    }

    fn read_bulk(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.read(offset, buf, true)
    }
}

impl BlockTarget for Mapped {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len)?;
        let plex = match self.plexes.as_slice() {
            [plex] if plex.parity.is_none() && !self.targets.is_empty() => plex,
            _ => return Err(Error::unsupported("writing this dynamic volume")),
        };
        runs(
            offset,
            buf.len(),
            |at| {
                let (column, offset, run) = plex.locate(at)?;
                let (disk, from, left) = plex.on_disk(column, offset)?;
                Some(((disk, from), run.min(left)))
            },
            |(disk, from), range| {
                let target = self.targets.get(disk).ok_or_else(broken)?;
                target.write_at(from, buf.get(range).ok_or_else(broken)?)
            },
        )
    }

    fn flush(&self) -> Result<()> {
        self.targets.iter().try_for_each(|t| t.flush())
    }
}
