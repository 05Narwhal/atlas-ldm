// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Write-through on the disks Windows made: `atlas-ntfs` writes files onto every volume that
//! has a write target (simple, spanned and striped), on **copies** of the images.
//!
//! Set `DISK_ATLAS_LDM_IMAGES` as for `windows_images.rs` and `DISK_ATLAS_LDM_WRITE_OUT` to an
//! empty folder, then run `cargo test --test windows_write -- --ignored --nocapture`. It leaves
//! in that folder, for the outside checkers:
//!
//! - `<release>/*.img`: the written member disks,
//! - `<release>/volumes.txt`: the written volumes,
//! - `queue/w2-<release>-<volume>.expect.json`: what each volume must now hold.
//!
//! The outside check: `ldmtool` maps the written disks (read-only loop devices), each mapped
//! volume is dumped and wrapped in a basic VHD, and Windows runs `chkdsk` on it and compares
//! every file against the list. Every changed byte of every disk must lie inside the extents
//! `ldmtool` gives for the written volumes.
//!
//! The crash cuts need only the images: each operation kind runs with the member disks losing
//! power after a number of writes. What is left must be the volume's writes up to some byte of
//! one of them, as on a single disk, and NTFS must hold it safe.

// The ignored checks say what they did: they are run by hand.
#![allow(clippy::print_stdout)]

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use atlas_fs_core::error::{Error, Result};
use atlas_fs_core::fs::{
    DirBatch, DirProgress, FileSystem, FileSystemWrite, NewTimes, NodeId, NodeKind, Stream,
};
use atlas_fs_core::io::block::{BlockSource, BlockTarget, MemTarget, check_range};
use atlas_fs_core::io::file::{FileSource, FileTarget};
use atlas_ldm::{Layout, assemble, assemble_writable, probe};
use atlas_ntfs::write::{NtfsWrite, WriteOptions, mount_writable};
use sha2::{Digest, Sha256};

/// Path to size and SHA-256.
type Files = BTreeMap<String, (u64, String)>;

const RELEASES: [&str; 2] = ["2003r2", "2008r2"];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn content(len: u64, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 ^ seed)
        .collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Every file under `dir`, but for the format's own and Windows' folder.
fn walk(fs: &dyn FileSystem, dir: NodeId, prefix: &str, out: &mut Files) {
    let mut stream = fs.read_dir(dir).unwrap();
    let mut batch = DirBatch::new();
    while stream.next_batch(&mut batch, 256).unwrap() == DirProgress::More {}
    for entry in batch.iter() {
        if entry.name.starts_with('$') || entry.name == "System Volume Information" {
            continue;
        }
        let path = format!("{prefix}{}", entry.name);
        match entry.kind {
            NodeKind::Directory => walk(fs, entry.node, &format!("{path}/"), out),
            NodeKind::File => {
                let data = fs.open(entry.node, Stream::Data).unwrap();
                let mut bytes = vec![0u8; usize::try_from(data.len()).unwrap()];
                data.read_at(0, &mut bytes).unwrap();
                out.insert(path, (data.len(), sha256(&bytes)));
            }
            _ => {}
        }
    }
}

fn create(fs: &NtfsWrite, dir: NodeId, name: &str, bytes: &[u8]) -> NodeId {
    fs.create_file(
        dir,
        name,
        &mut &bytes[..],
        bytes.len() as u64,
        &NewTimes::default(),
        &mut |_| ControlFlow::Continue(()),
    )
    .unwrap_or_else(|e| panic!("create {name}: {e}"))
}

fn note(files: &mut Files, path: &str, bytes: &[u8]) {
    files.insert(path.to_owned(), (bytes.len() as u64, sha256(bytes)));
}

/// Each kind of operation once, and a file so large that it has to lie across the parts of a
/// spanned volume and many stripe chunks. Returns the paths that must be gone.
fn exercise(target: Arc<dyn BlockTarget>, files: &mut Files) -> Vec<String> {
    let len = target.len();
    let fs = mount_writable(target, WriteOptions::default()).expect("mounts for writing");
    let root = fs.root();
    let folder = fs
        .create_dir(root, "w2 folder", &NewTimes::default())
        .unwrap();
    for (name, size, seed) in [("empty.bin", 0, 1u8), ("small.txt", 100, 2)] {
        let bytes = content(size, seed);
        create(&fs, folder, name, &bytes);
        note(files, &format!("w2 folder/{name}"), &bytes);
    }
    let big = content(len * 6 / 10, 3);
    create(&fs, root, "w2-big.bin", &big);
    note(files, "w2-big.bin", &big);
    // Overwrite, rename and remove.
    let node = create(&fs, folder, "over.bin", &content(30_000, 4));
    let bytes = content(52_000, 5);
    fs.overwrite(
        node,
        &mut &bytes[..],
        bytes.len() as u64,
        &NewTimes::default(),
        &mut |_| ControlFlow::Continue(()),
    )
    .unwrap();
    note(files, "w2 folder/over.bin", &bytes);
    let bytes = content(9_000, 6);
    let node = create(&fs, folder, "before.bin", &bytes);
    fs.rename(node, root, "w2 moved and renamed.bin").unwrap();
    note(files, "w2 moved and renamed.bin", &bytes);
    let node = create(&fs, folder, "gone.bin", &content(70_000, 7));
    fs.remove(node).unwrap();
    fs.close().unwrap();
    vec![
        "w2 folder/gone.bin".to_owned(),
        "w2 folder/before.bin".to_owned(),
    ]
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn expect_json(name: &str, files: &Files, absent: &[String]) -> String {
    let files: Vec<String> = files
        .iter()
        .map(|(path, (size, hash))| {
            format!(
                "    {{ \"path\": {}, \"size\": {size}, \"sha256\": \"{hash}\" }}",
                quoted(path)
            )
        })
        .collect();
    let absent: Vec<String> = absent.iter().map(|p| quoted(p)).collect();
    format!(
        "{{\n  \"name\": {},\n  \"format\": \"ntfs\",\n  \"files\": [\n{}\n  ],\n  \"absent\": [{}]\n}}\n",
        quoted(name),
        files.join(",\n"),
        absent.join(", ")
    )
}

fn copies(from: &Path, to: &Path, release: &str) -> Vec<PathBuf> {
    std::fs::create_dir_all(to).unwrap();
    let mut out = Vec::new();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&format!("ldm-{release}-")) && name.ends_with(".img") {
            std::fs::copy(entry.path(), to.join(&name)).unwrap();
            out.push(to.join(name));
        }
    }
    out.sort();
    out
}

#[test]
#[ignore = "needs the Windows-made images and writes copies of them"]
fn ntfs_writes_through_every_writable_volume() {
    let var = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
    let (images, out) = (
        var("DISK_ATLAS_LDM_IMAGES"),
        var("DISK_ATLAS_LDM_WRITE_OUT"),
    );
    std::fs::create_dir_all(out.join("queue")).unwrap();
    for release in RELEASES {
        let paths = copies(&images, &out.join(release), release);
        let mut expected = Vec::new();
        {
            let members: Vec<_> = paths
                .iter()
                .map(|path| {
                    let target: Arc<dyn BlockTarget> = Arc::new(FileTarget::open(path).unwrap());
                    (probe(&*target).unwrap().unwrap(), target)
                })
                .collect();
            let group = assemble_writable(&members).unwrap();
            for v in &group.volumes {
                let Some(target) = &v.target else {
                    assert!(matches!(v.layout, Layout::Mirrored | Layout::Raid5));
                    continue;
                };
                let mut files = Files::new();
                let before = atlas_ntfs::mount(Arc::clone(v.source.as_ref().unwrap())).unwrap();
                walk(&before, before.root(), "", &mut files);
                drop(before);
                let absent = exercise(Arc::clone(target), &mut files);
                println!("{release} {} {}: written", v.name, v.layout.label());
                expected.push((v.name.clone(), files, absent));
            }
        }
        assert!(!expected.is_empty());

        // Read back from a fresh read-only assembly of the files on disk.
        let members: Vec<_> = paths
            .iter()
            .map(|path| {
                let source: Arc<dyn BlockSource> = Arc::new(FileSource::open(path).unwrap());
                (probe(&*source).unwrap().unwrap(), source)
            })
            .collect();
        let group = assemble(&members).unwrap();
        for (name, files, absent) in &expected {
            let v = group.volumes.iter().find(|v| &v.name == name).unwrap();
            let source = Arc::clone(v.source.as_ref().unwrap());
            let report = atlas_ntfs::check::check(Arc::clone(&source));
            assert!(report.is_clean(), "{release} {name}: {:?}", report.problems);
            let fs = atlas_ntfs::mount(source).unwrap();
            let mut found = Files::new();
            walk(&fs, fs.root(), "", &mut found);
            assert_eq!(&found, files, "{release} {name}");
            let base = format!("w2-{release}-{name}");
            std::fs::write(
                out.join("queue").join(format!("{base}.expect.json")),
                expect_json(&base, files, absent),
            )
            .unwrap();
        }
        let names: Vec<_> = expected.iter().map(|(n, ..)| n.clone()).collect();
        std::fs::write(
            out.join(release).join("volumes.txt"),
            names.join("\n") + "\n",
        )
        .unwrap();
    }
}

/// A member disk in memory over a shared image, losing power when the shared budget runs out.
struct Cow {
    base: Arc<Vec<u8>>,
    changed: Mutex<BTreeMap<u64, [u8; 512]>>,
    budget: Arc<AtomicU64>,
    writes: Arc<AtomicU64>,
}

impl BlockSource for Cow {
    fn len(&self) -> u64 {
        self.base.len() as u64
    }
    fn sector_size(&self) -> u32 {
        512
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len())?;
        let at = offset as usize;
        buf.copy_from_slice(&self.base[at..at + buf.len()]);
        let changed = self.changed.lock().unwrap();
        let end = offset + buf.len() as u64;
        for (&sector, data) in changed.range(offset / 512..end.div_ceil(512)) {
            let start = sector * 512;
            let (from, to) = (start.max(offset), (start + 512).min(end));
            buf[(from - offset) as usize..(to - offset) as usize]
                .copy_from_slice(&data[(from - start) as usize..(to - start) as usize]);
        }
        Ok(())
    }
}

impl BlockTarget for Cow {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        check_range(offset, buf.len(), self.len())?;
        if self.budget.load(Ordering::SeqCst) == 0 {
            return Err(Error::unsupported("the power went"));
        }
        self.budget.fetch_sub(1, Ordering::SeqCst);
        self.writes.fetch_add(1, Ordering::SeqCst);
        let mut changed = self.changed.lock().unwrap();
        for (i, byte) in buf.iter().enumerate() {
            let at = offset + i as u64;
            let sector = changed.entry(at / 512).or_insert_with(|| {
                let start = (at / 512 * 512) as usize;
                self.base[start..start + 512].try_into().unwrap()
            });
            sector[(at % 512) as usize] = *byte;
        }
        Ok(())
    }
    fn flush(&self) -> Result<()> {
        Ok(())
    }
}

/// The volume's target, keeping every write asked of it.
struct Log {
    inner: Arc<dyn BlockTarget>,
    writes: Mutex<Vec<(u64, Vec<u8>)>>,
}

impl BlockSource for Log {
    fn len(&self) -> u64 {
        self.inner.len()
    }
    fn sector_size(&self) -> u32 {
        self.inner.sector_size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.inner.read_at(offset, buf)
    }
}

impl BlockTarget for Log {
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<()> {
        self.writes.lock().unwrap().push((offset, buf.to_vec()));
        self.inner.write_at(offset, buf)
    }
    fn flush(&self) -> Result<()> {
        self.inner.flush()
    }
}

struct Disks {
    members: Vec<Arc<Cow>>,
    budget: Arc<AtomicU64>,
    writes: Arc<AtomicU64>,
}

impl Disks {
    /// The images as they are, with `changed` already written on each.
    fn new(bases: &[Arc<Vec<u8>>], changed: &[BTreeMap<u64, [u8; 512]>]) -> Self {
        let budget = Arc::new(AtomicU64::new(u64::MAX));
        let writes = Arc::new(AtomicU64::new(0));
        let members = bases
            .iter()
            .zip(changed)
            .map(|(base, changed)| {
                Arc::new(Cow {
                    base: Arc::clone(base),
                    changed: Mutex::new(changed.clone()),
                    budget: Arc::clone(&budget),
                    writes: Arc::clone(&writes),
                })
            })
            .collect();
        Self {
            members,
            budget,
            writes,
        }
    }

    fn volume(&self, name: &str) -> (Arc<dyn BlockSource>, Arc<Log>) {
        let members: Vec<_> = self
            .members
            .iter()
            .map(|d| {
                let target: Arc<dyn BlockTarget> = d.clone();
                (probe(&*target).unwrap().unwrap(), target)
            })
            .collect();
        let group = assemble_writable(&members).unwrap();
        let v = group.volumes.into_iter().find(|v| v.name == name).unwrap();
        let log = Log {
            inner: v.target.unwrap(),
            writes: Mutex::new(Vec::new()),
        };
        (v.source.unwrap(), Arc::new(log))
    }
}

fn whole(source: &dyn BlockSource) -> Vec<u8> {
    let mut all = vec![0u8; usize::try_from(source.len()).unwrap()];
    source.read_at(0, &mut all).unwrap();
    all
}

/// Whether `after` is `before` with the first so many bytes of `writes` applied, in order.
fn is_prefix(mut state: Vec<u8>, writes: &[(u64, Vec<u8>)], after: &[u8]) -> bool {
    let mut differ = state.iter().zip(after).filter(|(a, b)| a != b).count();
    for (at, bytes) in writes {
        for (i, &byte) in bytes.iter().enumerate() {
            if differ == 0 {
                return true;
            }
            let p = *at as usize + i;
            differ -= usize::from(state[p] != after[p]);
            state[p] = byte;
            differ += usize::from(state[p] != after[p]);
        }
    }
    differ == 0
}

type Op = fn(&NtfsWrite) -> bool;

fn found(fs: &NtfsWrite, name: &str) -> NodeId {
    let folder = fs.lookup(fs.root(), "cut").unwrap().unwrap();
    fs.lookup(folder, name).unwrap().unwrap()
}

fn put(fs: &NtfsWrite, dir: NodeId, name: &str, len: u64) -> bool {
    let bytes = content(len, 9);
    fs.create_file(
        dir,
        name,
        &mut &bytes[..],
        len,
        &NewTimes::default(),
        &mut |_| ControlFlow::Continue(()),
    )
    .is_ok()
}

fn options() -> WriteOptions {
    WriteOptions {
        fixed_now: Some(133_000_000_000_000_000),
        ..WriteOptions::default()
    }
}

const OPS: [(&str, Op); 5] = [
    ("create-file", |fs| put(fs, fs.root(), "made.bin", 300_000)),
    ("create-folder", |fs| {
        fs.create_dir(fs.root(), "a new folder", &NewTimes::default())
            .is_ok_and(|dir| put(fs, dir, "inside.txt", 900))
    }),
    ("overwrite", |fs| {
        let bytes = content(200_000, 11);
        fs.overwrite(
            found(fs, "old.bin"),
            &mut &bytes[..],
            200_000,
            &NewTimes::default(),
            &mut |_| ControlFlow::Continue(()),
        )
        .is_ok()
    }),
    ("rename-move", |fs| {
        fs.rename(found(fs, "small.txt"), fs.root(), "moved and renamed.txt")
            .is_ok()
    }),
    ("remove", |fs| fs.remove(found(fs, "gone.bin")).is_ok()),
];

#[test]
#[ignore = "needs the Windows-made images"]
fn every_operation_cut_leaves_a_prefix_of_the_volumes_writes() {
    let images =
        PathBuf::from(std::env::var_os("DISK_ATLAS_LDM_IMAGES").expect("DISK_ATLAS_LDM_IMAGES"));
    for (release, names) in [
        ("2003r2", ["Volume2", "Stripe1"]),
        ("2008r2", ["Volume1", "Volume2"]),
    ] {
        let mut paths: Vec<_> = std::fs::read_dir(&images)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy();
                name.starts_with(&format!("ldm-{release}-")) && name.ends_with(".img")
            })
            .collect();
        paths.sort();
        let bases: Vec<_> = paths
            .iter()
            .map(|p| Arc::new(std::fs::read(p).unwrap()))
            .collect();
        let none = vec![BTreeMap::new(); bases.len()];
        for name in names {
            // What the operations need, written and closed once.
            let disks = Disks::new(&bases, &none);
            let fs = mount_writable(disks.volume(name).1, options()).unwrap();
            let dir = fs
                .create_dir(fs.root(), "cut", &NewTimes::default())
                .unwrap();
            assert!(put(&fs, dir, "old.bin", 150_000));
            assert!(put(&fs, dir, "small.txt", 200));
            assert!(put(&fs, dir, "gone.bin", 90_000));
            fs.close().unwrap();
            drop(fs);
            let prepared: Vec<_> = disks
                .members
                .iter()
                .map(|d| d.changed.lock().unwrap().clone())
                .collect();
            let before = whole(&*Disks::new(&bases, &prepared).volume(name).0);
            for (kind, op) in OPS {
                let run = |cut: u64| {
                    let disks = Disks::new(&bases, &prepared);
                    let (source, log) = disks.volume(name);
                    let fs = mount_writable(log.clone(), options()).unwrap();
                    disks.writes.store(0, Ordering::SeqCst);
                    log.writes.lock().unwrap().clear();
                    disks.budget.store(cut, Ordering::SeqCst);
                    let ok = op(&fs);
                    let writes = disks.writes.load(Ordering::SeqCst);
                    // Not closed: the power is gone.
                    drop(fs);
                    let asked = std::mem::take(&mut *log.writes.lock().unwrap());
                    (ok, writes, asked, whole(&*source))
                };
                let (ok, total, ..) = run(u64::MAX);
                assert!(ok, "{release} {name} {kind}: the uncut run");
                let step = (total / 24).max(1) as usize;
                let cuts = (0..total).step_by(step).chain([total - 1]);
                for cut in cuts {
                    let (ok, _, asked, after) = run(cut);
                    let at = format!("{release} {name} {kind}: cut {cut} of {total}");
                    assert!(!ok, "{at}: the operation succeeded");
                    assert!(is_prefix(before.clone(), &asked, &after), "{at}: no prefix");
                    let image: Arc<dyn BlockSource> = Arc::new(MemTarget::new(after));
                    let report = atlas_ntfs::check::check(image);
                    assert!(report.is_crash_safe(), "{at}: {:?}", report.problems);
                }
                println!("{release} {name} {kind}: {total} member writes, cuts clean");
            }
        }
    }
}
