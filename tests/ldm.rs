// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

#![cfg(feature = "test-util")]

use std::sync::{Arc, Mutex};

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::io::block::{BlockSource, BlockTarget, check_range};
use atlas_ldm::testing::{Group, Vol, part, pattern};
use atlas_ldm::{DiskGroup, Layout, State, assemble, assemble_writable, probe};

/// A disk in memory. `budget` is the number of writes it accepts, to cut a job short.
struct Mem {
    bytes: Mutex<Vec<u8>>,
    budget: Arc<Mutex<u32>>,
}

impl BlockSource for Mem {
    fn len(&self) -> u64 {
        self.bytes.lock().unwrap().len() as u64
    }
    fn sector_size(&self) -> u32 {
        512
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len())?;
        let at = offset as usize;
        buf.copy_from_slice(&self.bytes.lock().unwrap()[at..at + buf.len()]);
        Ok(())
    }
}

impl BlockTarget for Mem {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len())?;
        let mut budget = self.budget.lock().unwrap();
        if *budget == 0 {
            return Err(Error::unsupported("the power went"));
        }
        *budget -= 1;
        let at = offset as usize;
        self.bytes.lock().unwrap()[at..at + buf.len()].copy_from_slice(buf);
        Ok(())
    }
    fn flush(&self) -> Result<()> {
        Ok(())
    }
}

fn mems(images: Vec<Vec<u8>>, writes: u32) -> Vec<Arc<Mem>> {
    let budget = Arc::new(Mutex::new(writes));
    images
        .into_iter()
        .map(|bytes| {
            Arc::new(Mem {
                bytes: Mutex::new(bytes),
                budget: Arc::clone(&budget),
            })
        })
        .collect()
}

fn read_only(disks: &[Arc<Mem>]) -> Result<DiskGroup> {
    let mut members = Vec::new();
    for d in disks {
        let source: Arc<dyn BlockSource> = d.clone();
        let member = probe(&*source)?.ok_or_else(|| Error::unsupported("a basic disk"))?;
        members.push((member, source));
    }
    assemble(&members)
}

fn writable(disks: &[Arc<Mem>]) -> DiskGroup {
    let members: Vec<_> = disks
        .iter()
        .map(|d| {
            let target: Arc<dyn BlockTarget> = d.clone();
            (probe(&**d).unwrap().unwrap(), target)
        })
        .collect();
    assemble_writable(&members).unwrap()
}

/// Simple, spanned, stripes over two and three disks, a mirror and a volume in two pieces.
fn everything() -> Group {
    Group::new(
        3,
        vec![
            Vol::concat("Volume1", vec![part(0, 0, 40, 0)]),
            Vol::concat(
                "Volume2",
                vec![part(0, 40, 24, 0), part(1, 0, 16, 24), part(2, 0, 8, 40)],
            ),
            Vol::striped("Stripe1", &[0, 1], 100, 64, 16),
            Vol::striped("Stripe2", &[2, 0, 1], 200, 40, 8),
            Vol::mirrored("Volume3", &[part(1, 300, 32, 0), part(2, 300, 32, 0)]),
            Vol::concat("Volume4", vec![part(2, 400, 8, 0), part(2, 500, 8, 8)]),
        ],
    )
}

fn holds(source: &dyn BlockSource, tag: u8) -> bool {
    let mut all = vec![0u8; source.len() as usize];
    source.read_at(0, &mut all).unwrap();
    all.chunks(512)
        .enumerate()
        .all(|(sector, got)| got == pattern(tag, sector as u64))
}

#[test]
fn volumes_read_back_in_every_layout() {
    let spec = everything();
    let disks = mems(spec.filled(), 0);
    let group = read_only(&disks).unwrap();
    assert_eq!(group.state, State::Complete);
    let layouts: Vec<_> = group.volumes.iter().map(|v| v.layout).collect();
    use Layout::{Mirrored, Simple, Spanned, Striped};
    assert_eq!(
        layouts,
        [Simple, Spanned, Striped, Striped, Mirrored, Spanned]
    );
    for (n, v) in group.volumes.iter().enumerate() {
        assert_eq!(v.len, spec.volumes[n].size * 512);
        assert!(v.target.is_none());
        assert!(
            holds(&**v.source.as_ref().unwrap(), n as u8 + 1),
            "{}",
            v.name
        );
    }
    // A read that starts and ends inside chunks.
    let stripe = group.volumes[3].source.as_ref().unwrap();
    let mut buf = vec![0u8; 9 * 512];
    stripe.read_at(7 * 512, &mut buf).unwrap();
    assert_eq!(buf[..512], pattern(4, 7));
    assert_eq!(buf[8 * 512..], pattern(4, 15));

    // Without the third disk: what needs it says which, the mirror still reads.
    let group = read_only(&disks[..2]).unwrap();
    assert_eq!(group.state, State::Degraded);
    assert_eq!(group.missing, ["Disk3"]);
    assert!(group.volumes[3].source.is_none());
    assert_eq!(
        group.volumes[3].unavailable.as_deref(),
        Some("disk Disk3 is missing")
    );
    assert!(holds(&**group.volumes[4].source.as_ref().unwrap(), 5));
}

#[test]
fn the_newest_database_wins_and_a_stale_disk_is_not_written() {
    let new = everything();
    let mut old = new.clone();
    old.committed = 99;
    old.volumes.truncate(1);
    let mut images = new.filled();
    images[0] = old.image(0);
    let group = writable(&mems(images, u32::MAX));
    assert_eq!(group.stale, 1);
    assert_eq!(group.volumes.len(), 6);
    assert!(
        group.volumes[0].target.is_none(),
        "it lies on the stale disk"
    );
    assert!(group.volumes[4].target.is_some(), "the mirror does not");
}

#[test]
fn writes_reach_every_copy_and_nothing_else() {
    let spec = everything();
    let disks = mems(spec.filled(), u32::MAX);
    let group = writable(&disks);
    for (n, v) in group.volumes.iter().enumerate() {
        let target = v.target.as_ref().expect("healthy");
        let tag = n as u8 + 100;
        let data: Vec<u8> = (0..spec.volumes[n].size)
            .flat_map(|s| pattern(tag, s))
            .collect();
        target.write_at(0, &data).unwrap();
        assert!(holds(&**v.source.as_ref().unwrap(), tag));
    }
    // Every byte of every disk is what the layout says it should be: all copies of the new
    // data, and the database, the header and the gaps as they were.
    let mut expected: Vec<_> = (0..spec.disks).map(|i| spec.image(i)).collect();
    for (n, v) in spec.volumes.iter().enumerate() {
        for copy in 0..v.copies.len() {
            for s in 0..v.size {
                let (disk, at) = v.locate(copy, s);
                let at = at as usize * 512;
                expected[disk][at..at + 512].copy_from_slice(&pattern(n as u8 + 100, s));
            }
        }
    }
    for (disk, want) in disks.iter().zip(expected) {
        assert!(*disk.bytes.lock().unwrap() == want);
    }
}

#[test]
fn a_mirror_write_cut_between_its_copies_reads_the_first_copy() {
    let spec = everything();
    let disks = mems(spec.filled(), 1);
    let mirror = writable(&disks).volumes.remove(4);
    let data = [0x5A; 512];
    assert!(mirror.target.unwrap().write_at(0, &data).is_err());
    // The copies now differ in that sector; this crate reads the first one, which has it.
    let mut got = [0u8; 512];
    mirror.source.unwrap().read_at(0, &mut got).unwrap();
    assert_eq!(got, data);
    let (disk, at) = spec.volumes[4].locate(1, 0);
    let at = at as usize * 512;
    assert_eq!(
        disks[disk].bytes.lock().unwrap()[at..at + 512],
        pattern(5, 0)
    );
}

#[test]
fn nothing_unsound_is_written() {
    let volume = |spec: &Group, without_last: bool, n: usize| {
        let mut disks = mems(spec.filled(), u32::MAX);
        if without_last {
            disks.pop();
        }
        writable(&disks).volumes.remove(n)
    };
    let mut pending = everything();
    pending.status = 2;
    assert!(volume(&pending, false, 0).target.is_none());
    let mut unsound = everything();
    unsound.volumes[0].state = "SYNC";
    assert!(volume(&unsound, false, 0).target.is_none());
    // A mirror whose second copy has no record must not be written as a simple volume.
    let mut lost = everything();
    lost.lost_copy = true;
    assert!(volume(&lost, false, 4).target.is_none());
    // A mirror with one side gone reads but does not write.
    let mirror = volume(&everything(), true, 4);
    assert!(mirror.source.is_some() && mirror.target.is_none());
}

#[test]
fn hostile_databases_are_refused() {
    // Two volumes on the same sectors.
    let overlap = Group::new(
        1,
        vec![
            Vol::concat("Volume1", vec![part(0, 0, 40, 0)]),
            Vol::concat("Volume2", vec![part(0, 39, 8, 0)]),
        ],
    );
    assert!(read_only(&mems(vec![overlap.image(0)], 0)).is_err());

    // A part past the data region, sizes near the top of u64, a hole inside a column.
    for bad in [
        part(0, 2000, 8, 0),
        part(0, u64::MAX - 2, 8, 0),
        part(0, 0, u64::MAX / 2, 0),
        part(0, 0, 8, 4),
    ] {
        let spec = Group::new(1, vec![Vol::concat("Volume1", vec![bad])]);
        let group = read_only(&mems(vec![spec.image(0)], 0));
        assert!(group.is_err() || group.unwrap().volumes[0].source.is_none());
    }

    // Bytes of the headers, the table of contents and the records, flipped one at a time:
    // any answer will do, a panic will not.
    let spec = Group::new(1, vec![Vol::striped("Stripe1", &[0, 0], 0, 16, 8)]);
    let image = spec.image(0);
    let structures = |i: &usize| {
        let sector = i / 512;
        sector == 0 || sector == 6 || sector == 1088 || (1104..1112).contains(&sector)
    };
    for at in (0..image.len()).filter(structures) {
        if image[at] == 0 && at % 7 != 0 {
            continue;
        }
        let mut bad = image.clone();
        bad[at] ^= 0xFF;
        // Checksummed sectors are sealed again, so the change reaches the parser.
        let sector = at / 512;
        if sector == 6 || sector == 1088 {
            let mut s: [u8; 512] = bad[sector * 512..][..512].try_into().unwrap();
            atlas_ldm::testing::seal(&mut s);
            bad[sector * 512..][..512].copy_from_slice(&s);
        }
        let disks = mems(vec![bad], 0);
        if let Ok(group) = read_only(&disks) {
            for v in group.volumes {
                if let Some(source) = v.source {
                    let mut buf = [0u8; 4096];
                    let _ = source.read_at(0, &mut buf);
                }
            }
        }
    }
}
