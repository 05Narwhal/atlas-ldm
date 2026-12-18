// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Fuzzes `probe`, `assemble` and `assemble_writable` over a valid disk group with hostile bytes
//! put into it. Errors are fine; a panic, a hang or a write outside a volume is the bug.
//!
//! The input is a list of 6-byte patches: `[disk, kind, a, b, c, value]`. `kind` bit 0 picks a
//! sector of the header, table of contents or database (index `a`), otherwise sector `a b` of the
//! whole disk; bit 1 is bit 8 of the byte offset `c`; bit 2 re-seals the header and table of
//! contents afterwards, so the patch gets past the checksum and reaches the record parsers.

#![no_main]

use std::sync::{Arc, OnceLock};

use atlas_fs_core::io::block::{BlockSource, BlockTarget, MemTarget};
use atlas_ldm::testing::{DISK_SECTORS, Group, Vol, part, seal};
use atlas_ldm::{assemble, assemble_writable, probe};
use libfuzzer_sys::fuzz_target;

/// Where the metadata sits in every image of [`Group`] (see `testing.rs`).
const PRIVATE_START: u64 = 63 + 1024;
const INTERESTING: &[u64] = &[
    0,
    1,
    2,
    6,
    DISK_SECTORS - 1,
    PRIVATE_START + 1,
    PRIVATE_START + 2048 - 3,
];

fn base() -> &'static Vec<Vec<u8>> {
    static BASE: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    BASE.get_or_init(|| {
        Group::new(
            4,
            vec![
                Vol::concat("Volume1", vec![part(0, 0, 40, 0)]),
                Vol::concat("Volume2", vec![part(0, 40, 24, 0), part(1, 0, 16, 24)]),
                Vol::striped("Stripe1", &[0, 1], 100, 64, 16),
                Vol::mirrored("Volume3", &[part(1, 300, 32, 0), part(2, 300, 32, 0)]),
                Vol::raid5("Raid1", &[1, 2, 3], 400, 48, 8),
            ],
        )
        .filled()
    })
}

fn sector_of(kind: u8, a: u8, b: u8) -> u64 {
    if kind & 1 == 0 {
        return u64::from(u16::from_le_bytes([a, b])) % DISK_SECTORS;
    }
    // The first 7 entries are the places above, then the 64 sectors of the database.
    let n = u64::from(a) % (INTERESTING.len() as u64 + 64);
    match INTERESTING.get(n as usize) {
        Some(s) => *s,
        None => PRIVATE_START + 17 + (n - INTERESTING.len() as u64),
    }
}

fn reseal(disk: &mut [u8]) {
    for sector in [
        6,
        DISK_SECTORS - 1,
        PRIVATE_START + 1,
        PRIVATE_START + 2048 - 3,
    ] {
        let at = (sector * 512) as usize;
        if let Some(bytes) = disk.get_mut(at..at + 512) {
            if let Ok(array) = <&mut [u8; 512]>::try_from(bytes) {
                seal(array);
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let mut disks = base().clone();
    let mut seal_after = false;
    for patch in data.chunks_exact(6).take(256) {
        let (disk, kind, a, b, c, value) =
            (patch[0], patch[1], patch[2], patch[3], patch[4], patch[5]);
        let n = usize::from(disk) % disks.len();
        let sector = sector_of(kind, a, b);
        let byte = usize::from(c) | (usize::from(kind >> 1 & 1) << 8);
        let at = (sector * 512) as usize + byte;
        if let Some(slot) = disks[n].get_mut(at) {
            *slot = value;
        }
        seal_after |= kind & 4 != 0;
    }
    if seal_after {
        for d in &mut disks {
            reseal(d);
        }
    }

    let targets: Vec<Arc<MemTarget>> = disks
        .into_iter()
        .map(|d| Arc::new(MemTarget::new(d)))
        .collect();
    let mut read = Vec::new();
    let mut write = Vec::new();
    for t in &targets {
        let Ok(Some(member)) = probe(&**t) else {
            continue;
        };
        let source: Arc<dyn BlockSource> = t.clone();
        let target: Arc<dyn BlockTarget> = t.clone();
        read.push((member.clone(), source));
        write.push((member, target));
    }
    if read.is_empty() {
        return;
    }
    let before: Vec<Vec<u8>> = targets.iter().map(|t| t.snapshot()).collect();
    if let Ok(group) = assemble(&read) {
        for v in &group.volumes {
            if let Some(s) = &v.source {
                let mut buf = [0u8; 1024];
                let len = s.len();
                let _ = s.read_at(0, &mut buf);
                let _ = s.read_at(len.saturating_sub(512), &mut buf[..512]);
                let _ = s.read_at(len / 2, &mut buf);
            }
        }
    }
    if let Ok(group) = assemble_writable(&write) {
        for v in &group.volumes {
            if let Some(t) = &v.target {
                let len = t.len();
                let _ = t.write_at(0, &[0xEE; 512]);
                let _ = t.write_at(len.saturating_sub(512), &[0xEE; 512]);
                let _ = t.write_at(len / 2, &[0xEE; 1024]);
            }
        }
    }
    // A write through a volume must never touch the database.
    for (t, old) in targets.iter().zip(&before) {
        let now = t.snapshot();
        let meta = (PRIVATE_START * 512) as usize..now.len();
        assert_eq!(
            now.get(meta.clone()),
            old.get(meta),
            "a write reached the metadata"
        );
        assert_eq!(
            now.get(..512),
            old.get(..512),
            "a write reached the first sector"
        );
    }
});
