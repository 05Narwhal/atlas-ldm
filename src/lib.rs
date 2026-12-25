// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Windows Dynamic Disks (the Logical Disk Manager): reading the database a dynamic disk
//! carries and building its simple, spanned, striped, mirrored and RAID-5 volumes on any
//! [`BlockSource`](atlas_fs_core::io::block::BlockSource).
//!
//! The format has no official description. The layouts follow the reverse-engineered LDM
//! documentation of the Linux-NTFS project; no kernel or other implementation's source was read.
//!
//! - [`probe`] says whether a whole disk is dynamic. A dynamic disk must never be written or
//!   mounted as if its partition table described it.
//! - [`assemble`] puts the disks of one group together and builds each volume;
//!   [`assemble_writable`] also gives the healthy simple, spanned and striped ones a target that
//!   writes through to the member disks. The database itself is never changed.
#![doc = include_str!("../docs/guide.md")]
// On-disk values are hostile: no unchecked arithmetic, casts or indexing. CI denies warnings, so
// each lint is also the clippy gate. Unit tests are exempt.
#![warn(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used
)]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::unwrap_used
    )
)]

mod bytes;
mod capabilities;
mod group;
mod label;
mod mapped;
mod vmdb;

/// Hand-built dynamic disks, for tests here and in callers.
#[cfg(any(test, feature = "test-util"))]
pub mod testing;

pub use capabilities::CAPABILITIES;
pub use group::{DiskGroup, Layout, State, Volume, assemble, assemble_writable};
pub use label::{Member, probe};
