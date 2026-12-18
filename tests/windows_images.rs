// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! The reader over disks Windows made. The images are not part of the repository: set
//! `DISK_ATLAS_LDM_IMAGES` to a folder holding the raw images of the libldm project's test
//! data (`test/data/ldm-data.tar.xz`, Windows Server 2003 R2 and 2008 R2) and run
//! `cargo test --test windows_images -- --ignored --nocapture`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use atlas_fs_core::io::block::BlockSource;
use atlas_fs_core::io::file::FileSource;
use atlas_ldm::{DiskGroup, State, assemble, probe};
use sha2::{Digest, Sha256};

/// Name, layout, bytes and SHA-256 of every volume, as `ldmtool` 0.2.5 maps them (run over
/// read-only loop devices of the same images, then `sha256sum` of each mapper device).
type Expected = (&'static str, &'static str, u64, &'static str);

#[rustfmt::skip]
const RELEASES: [(&str, &[Expected]); 2] = [
    ("2003r2", &[
        ("Volume1", "simple", 49_283_072, "6b5398dca1f9671f6e483ceb2491a76a74aa33dc2e3f30147efe2720ffe7bb3a"),
        ("Volume2", "spanned", 98_566_144, "125be910bcd26819400f505323d777d2a7d06d7017237adf61848bafd5c55278"),
        ("Stripe1", "striped", 62_914_560, "4d09261ddb47c1ad0625326032b6a1e86f9a24192cecab10c59dc7c4ee673ddb"),
        ("Raid1", "RAID-5", 98_566_144, "4f9ff1f8e6e7684c6e2f7856ae38c76212f4090eded9c3af8b652be55c718f97"),
        ("Volume3", "mirrored", 49_283_072, "b0aec653c2eb833d937b58bbf1d52fad836465faa771225e7d5be8f8e542763b"),
        ("Volume4", "spanned", 35_651_584, "0610313ce7e5c74dc12685195570231838db1bc72c26f07bef246338ef0e4263"),
    ]),
    ("2008r2", &[
        ("Volume1", "spanned", 66_060_288, "8d6b04d858aefa751855f925ab71de5a8203564691fa70b8bc8b250b83629f43"),
        ("Volume2", "striped", 33_554_432, "8d106036e1d035e227834cbc1008ce0922fbeeb51048b5e172c39591a921d30d"),
        ("Volume3", "mirrored", 16_777_216, "cd3a7a1c5e851b411390a0d7385e256fc987757e6e8ca4f490d1672d75ddfb2f"),
        ("Volume4", "RAID-5", 33_554_432, "0095f2221f15a769887b4dff28e32cb1df79a4406cb36ee54528c2320a5a2dd8"),
        ("Volume5", "spanned", 97_517_568, "1a757c59a8c9e67916d6564295b4e2db8db6badfa889d06302b46f77bd3730c0"),
    ]),
];

/// The images of one release: they are the disks of one group.
fn images(dir: &Path, release: &str) -> Vec<PathBuf> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            name.starts_with(&format!("ldm-{release}-")) && name.ends_with(".img")
        })
        .collect();
    paths.sort();
    paths
}

fn group(paths: &[PathBuf]) -> DiskGroup {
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
    for (release, expected) in RELEASES {
        let paths = images(dir, release);
        let whole = group(&paths);
        assert_eq!(whole.state, State::Complete, "{release}");
        assert!(!whole.pending && whole.stale == 0, "{release}");
        assert_eq!(whole.volumes.len(), expected.len(), "{release}");
        for (v, (name, layout, len, hash)) in whole.volumes.iter().zip(expected) {
            assert_eq!(
                (v.name.as_str(), v.layout.label(), v.len),
                (*name, *layout, *len)
            );
            assert!(!v.degraded, "{release} {name}");
            let source = v
                .source
                .as_ref()
                .unwrap_or_else(|| panic!("{release} {name}"));
            let mut boot = [0u8; 512];
            source.read_at(0, &mut boot).unwrap();
            assert_eq!(&boot[3..11], b"NTFS    ", "{release} {name}");
            assert_eq!(sha256(&**source), *hash, "{release} {name}");
        }
        // With any one disk gone, a mirror and a RAID-5 volume read the same bytes.
        let mut rebuilt = 0;
        for gone in 0..paths.len() {
            let mut rest = paths.clone();
            rest.remove(gone);
            for (v, (name, layout, _, hash)) in group(&rest).volumes.iter().zip(expected) {
                if let Some(source) = v.source.as_ref().filter(|_| v.degraded) {
                    assert_eq!(sha256(&**source), *hash, "{release} {name} without {gone}");
                    assert!(matches!(*layout, "mirrored" | "RAID-5"));
                    rebuilt += 1;
                }
            }
        }
        // Two sides of the mirror and three columns of the RAID-5 volume.
        assert_eq!(rebuilt, 5, "{release}");
    }
}
