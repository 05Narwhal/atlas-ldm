// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Putting the disks of one group together and building each volume.

use std::sync::Arc;

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, BlockTarget};

use crate::label::{Member, SECTOR};
use crate::mapped::{Extent, Mapped, Parity, Plex};
use crate::vmdb::{self, ComponentRec, Db, VolumeRec};

/// Windows allows 32 disks in a striped or spanned volume and 32 mirrors are more than it makes.
const MAX_COLUMNS: u64 = 32;
/// The largest stripe chunk read: 1 MiB in sectors.
const MAX_STRIPE: u64 = 2048;

const STRIPED: u8 = 1;
const CONCATENATED: u8 = 2;
const RAID5: u8 = 3;
/// Component flags: needs recovery, had an I/O failure.
const COMPONENT_UNSOUND: u32 = 0x02 | 0x04;
/// Volume flags: crashed, bad log.
const VOLUME_UNSOUND: u32 = 0x0004 | 0x0100;
/// Disk flags: failing, removed, detached.
const DISK_UNSOUND: u32 = 0x0004 | 0x0100 | 0x0200;

/// How complete a group is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum State {
    /// Every disk of the group is present.
    Complete,
    /// Some are missing; volumes that do not need them still read.
    Degraded,
}

/// How a volume is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Layout {
    /// One run of sectors on one disk.
    Simple,
    /// Several runs, one after the other.
    Spanned,
    /// Chunks going round the disks in turn (RAID 0).
    Striped,
    /// Two or more complete copies.
    Mirrored,
    /// Stripes with parity.
    Raid5,
}

impl Layout {
    /// The name Windows gives it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Spanned => "spanned",
            Self::Striped => "striped",
            Self::Mirrored => "mirrored",
            Self::Raid5 => "RAID-5",
        }
    }
}

/// One dynamic volume.
#[non_exhaustive]
pub struct Volume {
    /// The name in the database, such as `Volume1`.
    pub name: String,
    /// The volume's identifier, as Windows writes it.
    pub guid: String,
    /// Its size in bytes.
    pub len: u64,
    /// Its layout.
    pub layout: Layout,
    /// A copy or a column is missing or out of date: it still reads, with less redundancy.
    pub degraded: bool,
    /// Its bytes, when it can be read.
    pub source: Option<Arc<dyn BlockSource>>,
    /// The same bytes for writing, when the group was assembled writable and nothing forbids it.
    pub target: Option<Arc<dyn BlockTarget>>,
    /// Why it cannot be read, when `source` is `None`.
    pub unavailable: Option<String>,
    /// Why it may not be written. `None` when it may, whether or not this group was opened for
    /// writing (only then is there a `target`).
    pub read_only: Option<String>,
}

/// A disk group put together from the disks at hand.
#[non_exhaustive]
pub struct DiskGroup {
    /// The group's name.
    pub name: String,
    /// The group's identifier.
    pub guid: String,
    /// Complete or degraded.
    pub state: State,
    /// Names of the disks the database lists that are not here.
    pub missing: Vec<String>,
    /// Disks at hand whose database is older than the one used.
    pub stale: u32,
    /// The database was caught in the middle of a change; the last committed state is shown.
    pub pending: bool,
    /// The volumes, in the order of the database.
    pub volumes: Vec<Volume>,
}

struct Disk {
    member: Member,
    source: Arc<dyn BlockSource>,
    target: Option<Arc<dyn BlockTarget>>,
    stale: bool,
}

/// Puts the disks of one group together, for reading.
///
/// # Errors
///
/// No disks, disks of different groups, two disks with one identifier, or no database copy that
/// holds together.
pub fn assemble(members: &[(Member, Arc<dyn BlockSource>)]) -> Result<DiskGroup> {
    build(
        members
            .iter()
            .map(|(member, source)| Disk {
                member: member.clone(),
                source: Arc::clone(source),
                target: None,
                stale: false,
            })
            .collect(),
    )
}

/// The same, with a [`Volume::target`] for every volume that may be written: simple, spanned or
/// striped, every disk it uses present and current, the database at rest and the volume and its
/// parts healthy. Mirrored and RAID-5 volumes are only ever read.
///
/// # Errors
///
/// As [`assemble`].
pub fn assemble_writable(members: &[(Member, Arc<dyn BlockTarget>)]) -> Result<DiskGroup> {
    build(
        members
            .iter()
            .map(|(member, target)| Disk {
                member: member.clone(),
                source: Arc::clone(target) as Arc<dyn BlockSource>,
                target: Some(Arc::clone(target)),
                stale: false,
            })
            .collect(),
    )
}

fn broken(what: &'static str) -> Error {
    Error::unsupported(what)
}

fn build(mut disks: Vec<Disk>) -> Result<DiskGroup> {
    let first = disks
        .first()
        .ok_or_else(|| broken("a disk group with no disks"))?;
    let guid = first.member.group_guid.clone();
    let name = first.member.group_name.clone();
    for (i, disk) in disks.iter().enumerate() {
        if !disk.member.group_guid.eq_ignore_ascii_case(&guid) {
            return Err(broken("disks of different disk groups"));
        }
        if disks.iter().skip(i.saturating_add(1)).any(|d| {
            d.member
                .disk_guid
                .eq_ignore_ascii_case(&disk.member.disk_guid)
        }) {
            return Err(broken("two disks with the same identifier"));
        }
    }

    // Each disk holds a copy; the one with the latest committed transaction wins.
    let copies: Vec<Option<Db>> = disks
        .iter()
        .map(|d| vmdb::parse(&d.member.config))
        .collect();
    let newest = copies
        .iter()
        .flatten()
        .map(|db| db.committed)
        .max()
        .ok_or_else(|| broken("no disk holds a database that can be read"))?;
    for (disk, copy) in disks.iter_mut().zip(&copies) {
        disk.stale = copy.as_ref().is_none_or(|db| db.committed < newest);
    }
    let db = copies
        .into_iter()
        .flatten()
        .find(|db| db.committed == newest)
        .ok_or_else(|| broken("no disk holds a database that can be read"))?;

    let present = |guid: &str| {
        disks
            .iter()
            .position(|d| d.member.disk_guid.eq_ignore_ascii_case(guid))
    };
    let missing: Vec<String> = db
        .disks
        .iter()
        .filter(|d| present(&d.guid).is_none())
        .map(|d| d.name.clone())
        .collect();
    check_overlaps(&db)?;

    let volumes = db
        .volumes
        .iter()
        .map(|v| volume(&db, v, &disks))
        .collect::<Vec<_>>();
    Ok(DiskGroup {
        name,
        guid,
        state: if missing.is_empty() {
            State::Complete
        } else {
            State::Degraded
        },
        missing,
        stale: u32::try_from(disks.iter().filter(|d| d.stale).count()).unwrap_or(u32::MAX),
        pending: db.pending,
        volumes,
    })
}

/// Two partitions never share a sector of one disk; a database that says so is not believed.
fn check_overlaps(db: &Db) -> Result<()> {
    let mut runs: Vec<(u64, u64, u64)> = db
        .partitions
        .iter()
        .map(|p| (p.disk, p.start, p.size))
        .collect();
    runs.sort_unstable();
    for pair in runs.windows(2) {
        if let [a, b] = pair
            && a.0 == b.0
            && a.1.checked_add(a.2).is_none_or(|end| end > b.1)
        {
            return Err(broken("a database whose partitions overlap"));
        }
    }
    Ok(())
}

/// One complete copy of a volume, or why it cannot be read. `healthy`: a RAID-5 column may be
/// worked out from the others.
fn plex(
    db: &Db,
    component: &ComponentRec,
    size: u64,
    disks: &[Disk],
    healthy: bool,
) -> std::result::Result<Plex, String> {
    let bad = || "a volume whose records do not add up".to_string();
    let (columns, stripe) = match component.layout {
        CONCATENATED => (1, 0),
        STRIPED | RAID5 => (component.columns, component.stripe),
        _ => return Err("a layout this crate does not know".to_string()),
    };
    let raid5 = component.layout == RAID5;
    if columns == 0 || columns > MAX_COLUMNS || (component.layout == CONCATENATED) != (stripe == 0)
    {
        return Err(bad());
    }
    if raid5 && columns < 3 {
        return Err(bad());
    }
    if stripe > MAX_STRIPE {
        return Err(bad());
    }
    let listed = db.partitions.iter().filter(|p| p.component == component.id);
    if u64::try_from(listed.count()).ok() != Some(component.partitions) {
        return Err(bad());
    }
    let mut out = Vec::new();
    let mut absent = None;
    for column in 0..columns {
        let mut parts: Vec<_> = db
            .partitions
            .iter()
            .filter(|p| p.component == component.id && p.column == column)
            .collect();
        parts.sort_by_key(|p| p.column_offset);
        let mut extents = Vec::new();
        let mut at = 0u64;
        // Why this column cannot be read from its own disks.
        let mut gone = None;
        for part in parts {
            if part.column_offset != at || part.size == 0 {
                return Err(bad());
            }
            let record = db
                .disks
                .iter()
                .find(|d| d.id == part.disk)
                .ok_or_else(bad)?;
            let found = disks
                .iter()
                .position(|d| d.member.disk_guid.eq_ignore_ascii_case(&record.guid));
            let Some(index) = found else {
                gone = Some(format!("disk {} is missing", record.name));
                at = at.checked_add(part.size).ok_or_else(bad)?;
                continue;
            };
            let disk = disks.get(index).ok_or_else(bad)?;
            // Parity written without this disk does not describe what is on it.
            if raid5 && disk.stale {
                gone = Some(format!("disk {} holds an older database", record.name));
            }
            let end = part.start.checked_add(part.size).ok_or_else(bad)?;
            if end > disk.member.public_len {
                return Err("a volume that runs past the end of its disk".to_string());
            }
            let from = disk
                .member
                .public_start
                .checked_add(part.start)
                .filter(|from| {
                    from.checked_add(part.size)
                        .is_some_and(|end| end <= disk.member.sectors)
                })
                .and_then(|s| s.checked_mul(SECTOR))
                .ok_or_else(bad)?;
            extents.push(Extent {
                disk: index,
                start: at.checked_mul(SECTOR).ok_or_else(bad)?,
                len: part.size.checked_mul(SECTOR).ok_or_else(bad)?,
                from,
            });
            at = at.checked_add(part.size).ok_or_else(bad)?;
        }
        // Every column must reach as far as the volume needs of it.
        let needed = if stripe == 0 {
            size
        } else if raid5 {
            let row = stripe
                .checked_mul(columns.saturating_sub(1))
                .ok_or_else(bad)?;
            size.checked_add(row.saturating_sub(1))
                .and_then(|n| n.checked_div(row))
                .and_then(|rows| rows.checked_mul(stripe))
                .ok_or_else(bad)?
        } else {
            let row = stripe.checked_mul(columns).ok_or_else(bad)?;
            let full = size.checked_div(row).ok_or_else(bad)?;
            let rest = size.checked_rem(row).ok_or_else(bad)?;
            let before = column.checked_mul(stripe).ok_or_else(bad)?;
            full.checked_mul(stripe)
                .and_then(|n| n.checked_add(rest.saturating_sub(before).min(stripe)))
                .ok_or_else(bad)?
        };
        if at < needed {
            return Err(bad());
        }
        let Some(why) = gone else {
            out.push(extents);
            continue;
        };
        if !raid5 {
            return Err(why);
        }
        if absent.replace(out.len()).is_some() {
            return Err("two disks of this RAID-5 volume are missing or out of date".to_string());
        }
        if !healthy {
            return Err(format!(
                "{why}, and the volume is not marked healthy: its parity may not match"
            ));
        }
        out.push(Vec::new());
    }
    Ok(Plex {
        columns: out,
        chunk: stripe.checked_mul(SECTOR).ok_or_else(bad)?,
        parity: raid5.then_some(Parity {
            absent,
            rebuild: healthy,
        }),
    })
}

fn volume(db: &Db, record: &VolumeRec, disks: &[Disk]) -> Volume {
    let components: Vec<&ComponentRec> = db
        .components
        .iter()
        .filter(|c| c.volume == record.id)
        .collect();
    let layout = match components.as_slice() {
        [c] if c.layout == STRIPED => Layout::Striped,
        [c] if c.layout == RAID5 => Layout::Raid5,
        [c] if db.partitions.iter().filter(|p| p.component == c.id).count() > 1 => Layout::Spanned,
        [_] | [] => Layout::Simple,
        _ => Layout::Mirrored,
    };
    let mut out = Volume {
        name: record.name.clone(),
        guid: vmdb::guid_text(&record.guid),
        len: record.size.saturating_mul(SECTOR),
        layout,
        degraded: false,
        source: None,
        target: None,
        unavailable: None,
        read_only: None,
    };

    let mut plexes = Vec::new();
    let mut why = "a volume with no parts".to_string();
    // A copy whose record is gone would be skipped by a write: no writing then.
    let mut lost = u64::try_from(components.len()).ok() != Some(record.components);
    let sound = record.state == "ACTIVE" && record.flags & VOLUME_UNSOUND == 0;
    for component in &components {
        let healthy = sound && component.flags & COMPONENT_UNSOUND == 0;
        match plex(db, component, record.size, disks, healthy) {
            Ok(p) => plexes.push(p),
            Err(error) => {
                why = error;
                lost = true;
            }
        }
    }
    let Some(len) = record
        .size
        .checked_mul(SECTOR)
        .filter(|_| !plexes.is_empty())
    else {
        out.unavailable = Some(why);
        out.read_only = out.unavailable.clone();
        return out;
    };
    // Copies on current disks are read first.
    let stale = |p: &Plex| {
        p.columns
            .iter()
            .flatten()
            .any(|e| disks.get(e.disk).is_none_or(|d| d.stale))
    };
    plexes.sort_by_key(|p| stale(p));

    out.degraded = lost
        || plexes.iter().any(stale)
        || plexes
            .iter()
            .any(|p| p.parity.is_some_and(|x| x.absent.is_some()));
    let used: Vec<usize> = plexes
        .iter()
        .flat_map(|p| p.columns.iter().flatten().map(|e| e.disk))
        .collect();
    let refusal = if layout == Layout::Mirrored {
        Some("mirrored volumes are opened for reading only")
    } else if layout == Layout::Raid5 {
        Some("RAID-5 volumes are opened for reading only")
    } else if lost {
        Some("a copy of this volume is missing or unreadable")
    } else if db.pending {
        Some("the disk group was caught in the middle of a change")
    } else if plexes.iter().any(stale) {
        Some("a disk of this volume holds an older database")
    } else if !sound {
        Some("the volume is not marked healthy")
    } else if components.iter().any(|c| c.flags & COMPONENT_UNSOUND != 0) {
        Some("a part of the volume needs recovery")
    } else if db.disks.iter().any(|d| {
        d.flags & DISK_UNSOUND != 0
            && used.iter().any(|&i| {
                disks
                    .get(i)
                    .is_some_and(|disk| disk.member.disk_guid.eq_ignore_ascii_case(&d.guid))
            })
    }) {
        Some("a disk of this volume is marked failing or removed")
    } else {
        None
    };

    let targets: Option<Vec<_>> = disks.iter().map(|d| d.target.clone()).collect();
    let mapped = Arc::new(Mapped {
        len,
        plexes,
        sources: disks.iter().map(|d| Arc::clone(&d.source)).collect(),
        targets: match (&refusal, targets) {
            (None, Some(targets)) => targets,
            _ => Vec::new(),
        },
    });
    // A group opened for reading has no targets; a volume it could write gives no reason, so a
    // caller can tell it apart from one that must never be written.
    out.read_only = refusal.map(str::to_string);
    if !mapped.targets.is_empty() {
        out.target = Some(Arc::clone(&mapped) as Arc<dyn BlockTarget>);
    }
    out.source = Some(mapped);
    out
}
