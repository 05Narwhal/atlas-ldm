// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! A volume as a block source and target: one or more complete copies, each a set of columns of
//! extents on the member disks.
//!
//! A write goes to every copy, first copy first, and touches only the volume's own sectors,
//! never the database. A write cut off between two copies of a mirrored volume leaves them
//! different in the sectors being written; this crate reads the first copy, Windows may read
//! either until it resynchronises.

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
    /// Where volume byte `at` lies: the member, the byte on it and how many follow in one run.
    fn locate(&self, at: u64) -> Option<(usize, u64, u64)> {
        let (column, offset, run) = if self.chunk == 0 {
            (0, at, u64::MAX)
        } else {
            let count = u64::try_from(self.columns.len()).ok()?;
            let chunk = at.checked_div(self.chunk)?;
            let within = at.checked_rem(self.chunk)?;
            let column = chunk.checked_rem(count)?;
            let row = chunk.checked_div(count)?;
            let offset = row.checked_mul(self.chunk)?.checked_add(within)?;
            (column, offset, self.chunk.checked_sub(within)?)
        };
        let extents = self.columns.get(usize::try_from(column).ok()?)?;
        let index = extents.partition_point(|e| e.start.saturating_add(e.len) <= offset);
        let extent = extents.get(index)?;
        let inside = offset.checked_sub(extent.start)?;
        let left = extent.len.checked_sub(inside)?;
        Some((extent.disk, extent.from.checked_add(inside)?, run.min(left)))
    }

    /// The pieces of `len` bytes at `offset`, each given to `each` with its place in the buffer.
    fn pieces(
        &self,
        offset: u64,
        len: usize,
        mut each: impl FnMut(usize, u64, std::ops::Range<usize>) -> Result<()>,
    ) -> Result<()> {
        let mut done = 0usize;
        while done < len {
            let at = u64::try_from(done)
                .ok()
                .and_then(|d| offset.checked_add(d))
                .ok_or_else(broken)?;
            let (disk, from, run) = self.locate(at).ok_or_else(broken)?;
            let left = len.saturating_sub(done);
            let n = usize::try_from(run).map_or(left, |run| run.min(left));
            if n == 0 {
                return Err(broken());
            }
            let end = done.checked_add(n).ok_or_else(broken)?;
            each(disk, from, done..end)?;
            done = end;
        }
        Ok(())
    }
}

impl Mapped {
    fn read(&self, offset: u64, buf: &mut [u8], bulk: bool) -> Result<()> {
        check_range(offset, buf.len(), self.len)?;
        let mut last = broken();
        // The first copy that reads the whole range wins.
        for plex in &self.plexes {
            let result = plex.pieces(offset, buf.len(), |disk, from, range| {
                let source = self.sources.get(disk).ok_or_else(broken)?;
                let part = buf.get_mut(range).ok_or_else(broken)?;
                if bulk {
                    source.read_bulk(from, part)
                } else {
                    source.read_at(from, part)
                }
            });
            match result {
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
        if self.targets.is_empty() {
            return Err(Error::unsupported("writing this dynamic volume"));
        }
        for plex in &self.plexes {
            plex.pieces(offset, buf.len(), |disk, from, range| {
                let target = self.targets.get(disk).ok_or_else(broken)?;
                target.write_at(from, buf.get(range).ok_or_else(broken)?)
            })?;
        }
        Ok(())
    }

    fn flush(&self) -> Result<()> {
        self.targets.iter().try_for_each(|t| t.flush())
    }
}
