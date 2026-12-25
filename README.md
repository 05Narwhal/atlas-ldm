# atlas-ldm

Windows Dynamic Disks (the Logical Disk Manager), in safe Rust, on any
[`atlas-fs-core`](https://github.com/05Narwhal/atlas-fs-core) block source.

- `probe` says whether a whole disk is dynamic and reads its copy of the LDM database (private
  header, table of contents and record region; checksums checked). A dynamic disk must never be
  treated as the basic disk its partition table pretends it is.
- `assemble` puts the disks of one group together from the newest database copy, names the
  missing ones and builds each volume as a block source: simple, spanned, striped, mirrored and
  RAID-5. A mirror and a RAID-5 volume read with one disk missing or out of date; a RAID-5 volume
  that is not marked healthy is not worked out from its parity.
- `assemble_writable` also gives healthy simple, spanned and striped volumes a block target that
  writes through to the member disks (checked on copies of Windows Server 2003 R2 and 2008 R2
  images, never on a real disk). Mirrored and RAID-5 volumes are only ever read. **The database is never
  changed.** Writes are refused when a disk of the volume is missing or older than the others, the
  database was caught mid-change, or a volume, component or disk is not marked healthy.

Disks with 512-byte sectors only. The format has no official description: the layouts follow
the reverse-engineered LDM documentation of the Linux-NTFS project. No kernel, libldm or other
implementation's source was read. The volume bytes are checked against what `ldmtool` maps
from the same Windows-made images (the RAID-5 rotation was read from its device table).

## Quick start

Give it every disk you have, as `atlas-fs-core` block sources.

```rust,no_run
use std::collections::BTreeMap;
use std::sync::Arc;

use atlas_fs_core::io::block::BlockSource;

fn disk_groups(disks: Vec<Arc<dyn BlockSource>>) -> atlas_fs_core::error::Result<()> {
    let mut groups = BTreeMap::new();
    for disk in disks {
        if let Some(member) = atlas_ldm::probe(disk.as_ref())? {
            groups.entry(member.group_guid.clone()).or_insert_with(Vec::new).push((member, disk));
        }
    }
    for members in groups.values() {
        let group = atlas_ldm::assemble(members)?;
        for volume in &group.volumes {
            println!("{}/{}: {} bytes", group.name, volume.name, volume.len);
        }
    }
    Ok(())
}
```

## Capabilities

<!-- capabilities:ldm -->
**Windows Dynamic Disks** (layer)

| Feature | Read | Write |
|---|---|---|
| Read data | real images (`test:every_windows_made_set_reads`): simple, spanned, striped, mirrored and RAID-5 volumes of Windows Server 2003 R2 and 2008 R2 disks, hashed against ldmtool; 512-byte sectors only | - |
| Multi-device | real images (`test:every_windows_made_set_reads`): volumes across several disks; a mirror and a RAID-5 volume read with one disk missing | - |
| Check | partial (`test:hostile_databases_are_refused`): header and table-of-contents checksums, record bounds, overlapping partitions | - |
| Overwrite | - | real images (`test:ntfs_writes_through_every_writable_volume`): simple, spanned and striped volumes of the same disks: files written by atlas-ntfs, read back through ldmtool's mapping by the Linux and Windows NTFS drivers, nothing changed outside the written volumes; chkdsk finds the same single thing before and after (the old uppercase table of these volumes); never mirrored or RAID-5; the database is never changed |
<!-- /capabilities:ldm -->

## Licence

MIT OR Apache-2.0, at your option.
