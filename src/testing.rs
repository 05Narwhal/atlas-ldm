// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Hand-built MBR dynamic disks, for tests here and in callers. The bytes follow the same
//! documentation the reader does, so they test its handling, not the format: that is what the
//! ignored test over Windows-made images is for.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::manual_checked_ops,
    missing_docs
)]

/// The disk group's identifier.
pub const GROUP_GUID: &str = "11111111-2222-3333-4444-555555555555";
/// First sector of the data region.
pub const PUBLIC_START: u64 = 63;
/// Sectors in the data region.
pub const PUBLIC_LEN: u64 = 1024;
const PRIVATE_START: u64 = PUBLIC_START + PUBLIC_LEN;
const PRIVATE_LEN: u64 = 2048;
/// Sectors of each disk.
pub const DISK_SECTORS: u64 = PRIVATE_START + PRIVATE_LEN;
/// Relative to the private region.
const CONFIG_START: u64 = 17;
const CONFIG_LEN: u64 = 64;
const SLOT: usize = 128;

/// The identifier of disk `i`.
#[must_use]
pub fn disk_guid(i: usize) -> String {
    format!("00000000-0000-0000-0000-{:012}", i + 1)
}

/// The sector a test expects at sector `sector` of volume `tag`.
#[must_use]
pub fn pattern(tag: u8, sector: u64) -> [u8; 512] {
    let mut out = [0u8; 512];
    for (k, word) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let value = (u64::from(tag) << 56) | (sector << 8) | k as u64;
        *word = value.to_le_bytes();
    }
    out
}

/// One run of sectors of a volume on one disk.
#[derive(Clone, Copy)]
pub struct Part {
    pub disk: usize,
    /// Within the data region.
    pub start: u64,
    pub size: u64,
    pub column: u64,
    pub column_offset: u64,
}

/// A part of a concatenated (simple or spanned) volume.
#[must_use]
pub fn part(disk: usize, start: u64, size: u64, column_offset: u64) -> Part {
    Part {
        disk,
        start,
        size,
        column: 0,
        column_offset,
    }
}

#[derive(Clone)]
pub struct Vol {
    pub name: &'static str,
    /// Sectors per chunk; 0 for concatenated.
    pub stripe: u64,
    pub size: u64,
    /// One list of parts per copy; more than one is a mirror.
    pub copies: Vec<Vec<Part>>,
    pub state: &'static str,
    /// The one copy's columns take turns holding the parity.
    pub parity: bool,
}

impl Vol {
    #[must_use]
    pub fn concat(name: &'static str, parts: Vec<Part>) -> Self {
        Self {
            name,
            stripe: 0,
            size: parts.iter().map(|p| p.size).sum(),
            copies: vec![parts],
            state: "ACTIVE",
            parity: false,
        }
    }

    /// Stripes over `disks`, `each` sectors on every one, from `start` of its data region.
    #[must_use]
    pub fn striped(
        name: &'static str,
        disks: &[usize],
        start: u64,
        each: u64,
        stripe: u64,
    ) -> Self {
        let parts = disks
            .iter()
            .enumerate()
            .map(|(column, &disk)| Part {
                disk,
                start,
                size: each,
                column: column as u64,
                column_offset: 0,
            })
            .collect();
        Self {
            name,
            stripe,
            size: each * disks.len() as u64,
            copies: vec![parts],
            state: "ACTIVE",
            parity: false,
        }
    }

    /// RAID-5 over `disks`, `each` sectors on every one, from `start` of its data region.
    #[must_use]
    pub fn raid5(name: &'static str, disks: &[usize], start: u64, each: u64, stripe: u64) -> Self {
        Self {
            size: each * (disks.len() as u64 - 1),
            parity: true,
            ..Self::striped(name, disks, start, each, stripe)
        }
    }

    #[must_use]
    pub fn mirrored(name: &'static str, copies: &[Part]) -> Self {
        Self {
            name,
            stripe: 0,
            size: copies[0].size,
            copies: copies.iter().map(|p| vec![*p]).collect(),
            state: "ACTIVE",
            parity: false,
        }
    }

    /// The disk and disk sector of volume sector `sector` in copy `copy`.
    #[must_use]
    pub fn locate(&self, copy: usize, sector: u64) -> (usize, u64) {
        let parts = &self.copies[copy];
        let columns = parts.iter().map(|p| p.column).max().unwrap_or(0) + 1;
        let (column, at) = if self.stripe == 0 {
            (0, sector)
        } else if self.parity {
            let chunk = sector / self.stripe;
            let data = columns - 1;
            let row = chunk / data;
            (
                (data - row % columns + 1 + chunk % data) % columns,
                row * self.stripe + sector % self.stripe,
            )
        } else {
            let chunk = sector / self.stripe;
            (
                chunk % columns,
                chunk / columns * self.stripe + sector % self.stripe,
            )
        };
        let p = parts
            .iter()
            .find(|p| p.column == column && at >= p.column_offset && at < p.column_offset + p.size)
            .expect("a sector no part holds");
        (p.disk, PUBLIC_START + p.start + (at - p.column_offset))
    }
}

impl Vol {
    /// Every row's parity column: the XOR of the sectors the other columns hold.
    fn fill_parity(&self, disks: &mut [Vec<u8>]) {
        let parts = &self.copies[0];
        let columns = parts.len() as u64;
        for row in 0..self.size / self.stripe / (columns - 1) {
            let parity = columns - 1 - row % columns;
            for s in 0..self.stripe {
                let at = row * self.stripe + s;
                let mut sum = [0u8; 512];
                for p in parts.iter().filter(|p| p.column != parity) {
                    let from = ((PUBLIC_START + p.start + at) * 512) as usize;
                    for (byte, with) in sum.iter_mut().zip(&disks[p.disk][from..from + 512]) {
                        *byte ^= with;
                    }
                }
                let p = parts
                    .iter()
                    .find(|p| p.column == parity)
                    .expect("a parity column");
                put(&mut disks[p.disk], PUBLIC_START + p.start + at, &sum);
            }
        }
    }
}

/// A disk group to build.
#[derive(Clone)]
pub struct Group {
    pub disks: usize,
    pub volumes: Vec<Vol>,
    /// The database's committed transaction.
    pub committed: u64,
    /// `VMDB` update status: 1 is clean.
    pub status: u16,
    /// Leave out the records of every mirror's second copy.
    pub lost_copy: bool,
}

fn uint(out: &mut Vec<u8>, n: u64) {
    let bytes = n.to_be_bytes();
    let skip = bytes.iter().take_while(|&&b| b == 0).count().min(7);
    out.push((8 - skip) as u8);
    out.extend_from_slice(&bytes[skip..]);
}

fn string(out: &mut Vec<u8>, s: &str) {
    out.push(s.len() as u8);
    out.extend_from_slice(s.as_bytes());
}

fn record(kind: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, flags, kind];
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(body);
    out
}

impl Group {
    #[must_use]
    pub fn new(disks: usize, volumes: Vec<Vol>) -> Self {
        Self {
            disks,
            volumes,
            committed: 100,
            status: 1,
            lost_copy: false,
        }
    }

    fn records(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut next = 1000u64;
        for d in 0..self.disks {
            let mut b = Vec::new();
            uint(&mut b, 10 + d as u64);
            string(&mut b, &format!("Disk{}", d + 1));
            string(&mut b, &disk_guid(d));
            string(&mut b, "");
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&0u64.to_be_bytes());
            out.push(record(0x34, 0, &b));
        }
        for v in &self.volumes {
            let volume = next;
            next += 1;
            let mut b = Vec::new();
            uint(&mut b, volume);
            string(&mut b, v.name);
            string(&mut b, "gen");
            string(&mut b, "");
            let mut state = [0u8; 14];
            state[..v.state.len()].copy_from_slice(v.state.as_bytes());
            b.extend_from_slice(&state);
            b.push(1);
            uint(&mut b, 5);
            b.extend_from_slice(&0x10u32.to_be_bytes());
            uint(&mut b, v.copies.len() as u64);
            b.extend_from_slice(&[0; 16]);
            uint(&mut b, v.size);
            b.extend_from_slice(&[0; 4]);
            b.push(7);
            b.extend_from_slice(&[volume as u8; 16]);
            out.push(record(0x51, 0, &b));
            for (copy, parts) in v.copies.iter().enumerate() {
                if self.lost_copy && copy > 0 {
                    continue;
                }
                let component = next;
                next += 1;
                let columns = parts.iter().map(|p| p.column).max().unwrap_or(0) + 1;
                let mut b = Vec::new();
                uint(&mut b, component);
                string(&mut b, v.name);
                string(&mut b, "ACTIVE");
                b.push(match (v.parity, v.stripe) {
                    (true, _) => 3,
                    (false, 0) => 2,
                    _ => 1,
                });
                b.extend_from_slice(&0u32.to_be_bytes());
                uint(&mut b, parts.len() as u64);
                b.extend_from_slice(&[0; 16]);
                uint(&mut b, volume);
                uint(&mut b, 0);
                if v.stripe != 0 {
                    uint(&mut b, v.stripe);
                    uint(&mut b, columns);
                }
                let flags = if v.stripe == 0 { 0 } else { 0x10 };
                out.push(record(0x32, flags, &b));
                for p in parts {
                    let mut b = Vec::new();
                    uint(&mut b, next);
                    next += 1;
                    string(&mut b, v.name);
                    b.extend_from_slice(&0u32.to_be_bytes());
                    b.extend_from_slice(&0u64.to_be_bytes());
                    b.extend_from_slice(&p.start.to_be_bytes());
                    b.extend_from_slice(&p.column_offset.to_be_bytes());
                    uint(&mut b, p.size);
                    uint(&mut b, component);
                    uint(&mut b, 10 + p.disk as u64);
                    uint(&mut b, p.column);
                    out.push(record(0x33, 0x08, &b));
                }
            }
        }
        out
    }

    fn config(&self) -> Vec<u8> {
        let mut out = vec![0u8; (CONFIG_LEN * 512) as usize];
        out[..4].copy_from_slice(b"VMDB");
        out[8..12].copy_from_slice(&(SLOT as u32).to_be_bytes());
        out[12..16].copy_from_slice(&512u32.to_be_bytes());
        out[16..18].copy_from_slice(&self.status.to_be_bytes());
        out[18..20].copy_from_slice(&4u16.to_be_bytes());
        out[20..22].copy_from_slice(&10u16.to_be_bytes());
        out[0x75..0x7D].copy_from_slice(&self.committed.to_be_bytes());
        let mut slot = 4usize;
        for (group, data) in self.records().iter().enumerate() {
            let parts: Vec<&[u8]> = data.chunks(SLOT - 16).collect();
            for (index, part) in parts.iter().enumerate() {
                let s = &mut out[slot * SLOT..(slot + 1) * SLOT];
                s[..4].copy_from_slice(b"VBLK");
                s[4..8].copy_from_slice(&(slot as u32).to_be_bytes());
                s[8..12].copy_from_slice(&(group as u32 + 1).to_be_bytes());
                s[12..14].copy_from_slice(&(index as u16).to_be_bytes());
                s[14..16].copy_from_slice(&(parts.len() as u16).to_be_bytes());
                s[16..16 + part.len()].copy_from_slice(part);
                slot += 1;
            }
        }
        out
    }

    /// The bytes of disk `i`, its data region empty.
    #[must_use]
    pub fn image(&self, i: usize) -> Vec<u8> {
        let mut out = vec![0u8; (DISK_SECTORS * 512) as usize];
        out[450] = 0x42;
        out[510] = 0x55;
        out[511] = 0xAA;

        let mut head = [0u8; 512];
        head[..8].copy_from_slice(b"PRIVHEAD");
        head[0x0C..0x0E].copy_from_slice(&2u16.to_be_bytes());
        head[0x0E..0x10].copy_from_slice(&12u16.to_be_bytes());
        head[0x18..0x20].copy_from_slice(&self.committed.to_be_bytes());
        let mut text = |at: usize, s: &str| head[at..at + s.len()].copy_from_slice(s.as_bytes());
        text(0x30, &disk_guid(i));
        text(0xB0, GROUP_GUID);
        text(0xF0, "TestDg0");
        for (at, value) in [
            (0x11B, PUBLIC_START),
            (0x123, PUBLIC_LEN),
            (0x12B, PRIVATE_START),
            (0x133, PRIVATE_LEN),
            (0x13B, 1),
            (0x143, PRIVATE_LEN - 3),
        ] {
            head[at..at + 8].copy_from_slice(&value.to_be_bytes());
        }
        seal(&mut head);
        put(&mut out, 6, &head);
        put(&mut out, DISK_SECTORS - 1, &head);

        let mut toc = [0u8; 512];
        toc[..8].copy_from_slice(b"TOCBLOCK");
        toc[0x0C..0x14].copy_from_slice(&self.committed.to_be_bytes());
        toc[0x24..0x2A].copy_from_slice(b"config");
        toc[0x2E..0x36].copy_from_slice(&CONFIG_START.to_be_bytes());
        toc[0x36..0x3E].copy_from_slice(&CONFIG_LEN.to_be_bytes());
        seal(&mut toc);
        put(&mut out, PRIVATE_START + 1, &toc);
        put(&mut out, PRIVATE_START + PRIVATE_LEN - 3, &toc);
        put(&mut out, PRIVATE_START + CONFIG_START, &self.config());
        out
    }

    /// Every disk, each volume `n` filled with [`pattern`] `n + 1` in every copy.
    #[must_use]
    pub fn filled(&self) -> Vec<Vec<u8>> {
        let mut disks: Vec<_> = (0..self.disks).map(|i| self.image(i)).collect();
        for (n, v) in self.volumes.iter().enumerate() {
            for copy in 0..v.copies.len() {
                for sector in 0..v.size {
                    let (disk, at) = v.locate(copy, sector);
                    put(&mut disks[disk], at, &pattern(n as u8 + 1, sector));
                }
            }
            if v.parity {
                v.fill_parity(&mut disks);
            }
        }
        disks
    }
}

/// Writes the checksum of a `PRIVHEAD` or `TOCBLOCK` sector.
pub fn seal(sector: &mut [u8; 512]) {
    let sum = crate::label::checksum(sector);
    sector[8..12].copy_from_slice(&sum.to_be_bytes());
}

fn put(disk: &mut [u8], sector: u64, bytes: &[u8]) {
    let at = (sector * 512) as usize;
    disk[at..at + bytes.len()].copy_from_slice(bytes);
}
