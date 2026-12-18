// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.
//! What this crate can do, as data. The README table is generated from it;
//! `tests/capabilities.rs` fails when the two drift apart.

use atlas_fs_core::capability::{Capabilities, Cell, Feature as F, Kind, Level as L};

const LDM_READ: &[Cell] = &[
    Cell::new(F::ReadData, L::Partial)
        .proof("test:volumes_read_back_in_every_layout")
        .note("simple, spanned, striped and mirrored volumes; RAID-5 is listed, not read"),
    Cell::new(F::MultiDevice, L::Partial)
        .proof("test:volumes_read_back_in_every_layout")
        .note("volumes across several disks; a missing one is named and a mirror still reads"),
    Cell::new(F::Check, L::Partial)
        .proof("test:hostile_databases_are_refused")
        .note("header and table-of-contents checksums, record bounds, overlapping partitions"),
];

// Write-through exists (`assemble_writable`) but no outside checker has seen what it writes.
const LDM_WRITE: &[Cell] = &[Cell::new(F::Overwrite, L::NotSupported)];

/// What this crate reads and writes, per feature, and how each is known.
pub const CAPABILITIES: &[Capabilities] = &[Capabilities::new(
    "ldm",
    "Windows Dynamic Disks",
    Kind::Layer,
    LDM_READ,
    LDM_WRITE,
)
.crate_name("atlas-ldm")];
