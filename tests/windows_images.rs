// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The reader over disks Windows made. The images are not part of the repository: set
//! `DISK_ATLAS_LDM_IMAGES` to a folder holding the raw images of the libldm project's test
//! data (`test/data/ldm-data.tar.xz`, Windows Server 2003 R2 and 2008 R2) and run
//! `cargo test --test windows_images -- --ignored --nocapture`.

#![allow(clippy::print_stdout)]

use std::path::Path;
use std::sync::Arc;

use atlas_fs_core::io::block::BlockSource;
use atlas_fs_core::io::file::FileSource;
use atlas_ldm::{DiskGroup, assemble, probe};
use sha2::{Digest, Sha256};

/// Every image of one release: they are the disks of one group.
fn group(dir: &Path, release: &str) -> DiskGroup {
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            name.starts_with(&format!("ldm-{release}-")) && name.ends_with(".img")
        })
        .collect();
    paths.sort();
    let members: Vec<_> = paths
        .iter()
        .map(|path| {
            let source: Arc<dyn BlockSource> = Arc::new(FileSource::open(path).unwrap());
            let member = probe(&*source)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
                .unwrap_or_else(|| panic!("{}: not dynamic", path.display()));
            (member, source)
        })
        .collect();
    assemble(&members).unwrap()
}

fn sha256(source: &dyn BlockSource) -> String {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0;
    while at < source.len() {
        let n = (source.len() - at).min(buf.len() as u64) as usize;
        source.read_at(at, &mut buf[..n]).unwrap();
        hash.update(&buf[..n]);
        at += n as u64;
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
#[ignore = "needs the Windows-made images"]
fn every_windows_made_set_reads() {
    let dir = std::env::var_os("DISK_ATLAS_LDM_IMAGES").expect("DISK_ATLAS_LDM_IMAGES");
    let dir = Path::new(&dir);
    for release in ["2003r2", "2008r2"] {
        let g = group(dir, release);
        println!(
            "{release}: {:?} missing={:?} stale={} pending={}",
            g.state, g.missing, g.stale, g.pending
        );
        for v in &g.volumes {
            let what = match &v.source {
                Some(s) => {
                    let mut boot = [0u8; 512];
                    s.read_at(0, &mut boot).unwrap();
                    format!(
                        "oem={:?} sha256={}",
                        String::from_utf8_lossy(&boot[3..11]),
                        sha256(&**s)
                    )
                }
                None => v.unavailable.clone().unwrap_or_default(),
            };
            println!("  {} {} len={} {what}", v.name, v.layout.label(), v.len);
        }
    }
}
