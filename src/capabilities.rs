// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! What this crate can do, as data. The README table is generated from it;
//! `tests/capabilities.rs` fails when the two drift apart.

use atlas_fs_core::capability::{Capabilities, Cell, Feature as F, Kind, Level as L};

const LDM_READ: &[Cell] = &[
    Cell::new(F::ReadData, L::RealImages)
        .proof("test:every_windows_made_set_reads")
        .note("simple, spanned, striped, mirrored and RAID-5 volumes of Windows Server 2003 R2 and 2008 R2 disks, hashed against ldmtool; 512-byte sectors only"),
    Cell::new(F::MultiDevice, L::RealImages)
        .proof("test:every_windows_made_set_reads")
        .note("volumes across several disks; a mirror and a RAID-5 volume read with one disk missing"),
    Cell::new(F::Check, L::Partial)
        .proof("test:hostile_databases_are_refused")
        .note("header and table-of-contents checksums, record bounds, overlapping partitions"),
];

const LDM_WRITE: &[Cell] = &[Cell::new(F::Overwrite, L::RealImages)
    .proof("test:ntfs_writes_through_every_writable_volume")
    .note("simple, spanned and striped volumes of the same disks: files written by atlas-ntfs, read back through ldmtool's mapping by the Linux and Windows NTFS drivers, nothing changed outside the written volumes; chkdsk finds the same single thing before and after (the old uppercase table of these volumes); never mirrored or RAID-5; the database is never changed")];

/// What this crate reads and writes, per feature, and how each is known.
pub const CAPABILITIES: &[Capabilities] = &[Capabilities::new(
    "ldm",
    "Windows Dynamic Disks",
    Kind::Layer,
    LDM_READ,
    LDM_WRITE,
)
.crate_name("atlas-ldm")];
