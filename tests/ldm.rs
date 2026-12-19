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
    assert!(group.volumes[5].target.is_some(), "Volume4 does not");
}

#[test]
fn writes_reach_the_volume_and_nothing_else() {
    let spec = everything();
    let disks = mems(spec.filled(), u32::MAX);
    let group = writable(&disks);
    for (n, v) in group.volumes.iter().enumerate() {
        if v.layout == Layout::Mirrored {
            assert!(v.target.is_none());
            assert_eq!(
                v.read_only.as_deref(),
                Some("mirrored volumes are opened for reading only")
            );
            continue;
        }
        let target = v.target.as_ref().expect("healthy");
        let tag = n as u8 + 100;
        let data: Vec<u8> = (0..spec.volumes[n].size)
            .flat_map(|s| pattern(tag, s))
            .collect();
        target.write_at(0, &data).unwrap();
        assert!(holds(&**v.source.as_ref().unwrap(), tag));
    }
    // Every byte of every disk is what the layout says it should be: the new data, and the
    // mirror, the database, the header and the gaps as they were.
    let mut expected = spec.filled();
    for (n, v) in spec.volumes.iter().enumerate() {
        if v.copies.len() > 1 {
            continue;
        }
        for s in 0..v.size {
            let (disk, at) = v.locate(0, s);
            let at = at as usize * 512;
            expected[disk][at..at + 512].copy_from_slice(&pattern(n as u8 + 100, s));
        }
    }
    for (disk, want) in disks.iter().zip(expected) {
        assert!(*disk.bytes.lock().unwrap() == want);
    }
}

#[test]
fn a_write_cut_short_changes_only_the_volume() {
    let spec = everything();
    // A stripe over three disks, cut after every one of its chunks.
    let n = 3;
    let vol = &spec.volumes[n];
    let data: Vec<u8> = (0..vol.size).flat_map(|s| pattern(9, s)).collect();
    for writes in 0..vol.size / vol.stripe {
        let disks = mems(spec.filled(), writes as u32);
        let target = writable(&disks).volumes.remove(n).target.unwrap();
        assert!(target.write_at(0, &data).is_err());
        let mut expected = spec.filled();
        for s in 0..writes * vol.stripe {
            let (disk, at) = vol.locate(0, s);
            let at = at as usize * 512;
            expected[disk][at..at + 512].copy_from_slice(&pattern(9, s));
        }
        for (disk, want) in disks.iter().zip(expected) {
            assert!(*disk.bytes.lock().unwrap() == want, "cut after {writes}");
        }
    }
}

#[test]
fn raid5_reads_whole_and_with_any_one_disk_gone() {
    let spec = Group::new(
        4,
        vec![
            Vol::raid5("Raid1", &[0, 1, 2], 0, 48, 8),
            Vol::raid5("Raid2", &[2, 0, 3, 1], 100, 40, 8),
        ],
    );
    let images = spec.filled();
    for gone in [None, Some(0), Some(1), Some(2), Some(3)] {
        let disks: Vec<_> = (0..spec.disks)
            .filter(|i| Some(*i) != gone)
            .map(|i| images[i].clone())
            .collect();
        let group = read_only(&mems(disks, 0)).unwrap();
        for (n, v) in group.volumes.iter().enumerate() {
            assert_eq!(v.layout, Layout::Raid5);
            assert_eq!(v.degraded, gone.is_some() && !(n == 0 && gone == Some(3)));
            let source = v.source.as_ref().unwrap();
            assert!(holds(&**source, n as u8 + 1), "{} without {gone:?}", v.name);
            // A read that starts inside a chunk and runs over a row.
            let mut buf = vec![0u8; 30 * 512];
            source.read_at(5 * 512, &mut buf).unwrap();
            assert_eq!(buf[29 * 512..], pattern(n as u8 + 1, 34));
        }
    }
    // Two gone: nothing to work it out from.
    let group = read_only(&mems(images[..2].to_vec(), 0)).unwrap();
    assert!(group.volumes[0].degraded && group.volumes[0].source.is_some());
    assert!(group.volumes[1].source.is_none());
    // A disk left behind by the others is not read, whatever it holds.
    let mut behind = spec.clone();
    behind.committed = 99;
    let mut old = images.clone();
    old[1] = behind.image(1);
    let group = read_only(&mems(old, 0)).unwrap();
    assert_eq!(group.stale, 1);
    for (n, v) in group.volumes.iter().enumerate() {
        assert!(holds(&**v.source.as_ref().unwrap(), n as u8 + 1));
    }
    // Parity of a volume that needs recovery is not trusted.
    let mut unsound = spec.clone();
    unsound.volumes[0].state = "NEEDSYNC";
    let images = unsound.filled();
    let whole = read_only(&mems(images.clone(), 0)).unwrap();
    assert!(holds(&**whole.volumes[0].source.as_ref().unwrap(), 1));
    let group = read_only(&mems(images[..2].to_vec(), 0)).unwrap();
    assert!(group.volumes[0].source.is_none());
    // Never written.
    let group = writable(&mems(spec.filled(), u32::MAX));
    assert!(group.volumes.iter().all(|v| v.target.is_none()));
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

/// What the app asks of a group opened for reading: which volumes could be written.
#[test]
fn a_reading_group_gives_a_reason_only_for_volumes_that_cannot_be_written() {
    let group = Group::new(1, vec![Vol::concat("Volume1", vec![part(0, 0, 40, 0)])]);
    let group = read_only(&mems(group.filled(), 0)).unwrap();
    assert!(group.volumes[0].target.is_none());
    assert_eq!(group.volumes[0].read_only, None);
}
