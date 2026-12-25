## Opening a disk group

Windows Dynamic Disks keep a database on every disk of a group. It says how the
volumes are spread over the disks. Opening them takes two steps.

[`probe`] reads one whole disk. It returns `None` for a basic disk, and a
[`Member`] for a dynamic one, with the disk group it belongs to and its copy of
the database. [`assemble`] then takes the members of one group and builds the
volumes.

```rust,no_run
use std::collections::BTreeMap;
use std::sync::Arc;

use atlas_fs_core::io::block::BlockSource;

fn volumes(disks: Vec<Arc<dyn BlockSource>>) -> atlas_fs_core::error::Result<()> {
    let mut groups = BTreeMap::new();
    for disk in disks {
        if let Some(member) = atlas_ldm::probe(disk.as_ref())? {
            groups
                .entry(member.group_guid.clone())
                .or_insert_with(Vec::new)
                .push((member, disk));
        }
    }
    for members in groups.values() {
        let group = atlas_ldm::assemble(members)?;
        println!("{}, missing disks: {:?}", group.name, group.missing);
        for volume in &group.volumes {
            let layout = volume.layout.label();
            println!("  {}: {layout}, {} bytes", volume.name, volume.len);
        }
    }
    Ok(())
}
```

Each volume's `source` is a
[`BlockSource`](atlas_fs_core::io::block::BlockSource) over its bytes. It holds a
filesystem directly, so pass it to a filesystem reader.

A dynamic disk still has a partition table. Do not mount or write it as if that
table described ordinary partitions. `probe` returns an error, not `None`, for a
disk that says it is dynamic but whose database cannot be read.

### The database

Each disk holds a copy. The copy with the latest committed change is used.
[`DiskGroup`] reports what it found:

- `missing`: disks the database lists that you did not pass in.
- `stale`: how many of your disks hold an older copy.
- `pending`: the database was caught in the middle of a change. The last
  committed state is shown.

`assemble` fails when you pass no disks, disks of different groups, or the same
disk twice, when no copy can be read, and when the database describes
partitions that overlap.

## Volume layouts

| [`Layout`] | Read | Write | With a disk missing |
|---|---|---|---|
| Simple | yes | yes | unavailable |
| Spanned | yes | yes | unavailable |
| Striped | yes | yes | unavailable |
| Mirrored | yes | no | reads from another copy |
| RAID-5 | yes | no | rebuilds from parity if marked healthy |

A volume that cannot be read has no `source`, and `unavailable` says why. A
volume that reads with less redundancy than it should has `degraded` set. The
group's [`State`] is `Degraded` when any disk is missing.

A RAID-5 volume with a missing or out-of-date disk is only rebuilt from parity
when the volume is marked healthy. Otherwise its parity may not match the data.

A read error on one copy of a mirror moves on to the next copy. On a healthy
RAID-5 volume, a sector that does not read is worked out from the other disks.

## Writing

[`assemble_writable`] takes
[`BlockTarget`](atlas_fs_core::io::block::BlockTarget)s. Volumes that may be
written then have a `target` as well as a `source`.

```rust,no_run
use std::sync::Arc;

use atlas_fs_core::io::block::BlockTarget;
use atlas_ldm::Member;

fn writable(members: &[(Member, Arc<dyn BlockTarget>)]) -> atlas_fs_core::error::Result<()> {
    let group = atlas_ldm::assemble_writable(members)?;
    for volume in &group.volumes {
        match (&volume.target, &volume.read_only) {
            (Some(_), _) => println!("{}: writable", volume.name),
            (None, Some(why)) => println!("{}: read only, {why}", volume.name),
            (None, None) => {}
        }
    }
    Ok(())
}
```

A write goes straight to the sectors of the volume on the member disks. The
database is never changed.

`read_only` is set, and there is no target, when:

- the volume is mirrored or RAID-5,
- a part of the volume is missing or unreadable,
- the database was caught in the middle of a change,
- a disk of the volume holds an older database,
- the volume, one of its parts or one of its disks is not marked healthy.

The crate has no way to create, resize, delete or repair volumes. Use Windows
for that.

## Testing and limits

### What has been checked

The reader is compared with what `ldmtool` maps, using disks made by Windows
Server 2003 R2 and 2008 R2, for all five layouts. Writes were checked on copies
of those images: files written by `atlas-ntfs` were read back by the Linux and
Windows NTFS drivers. Writing has not been tried on a physical disk, and disks
from newer versions of Windows have not been checked.

### Limits

- Disks with 512-byte sectors only. A dynamic disk with another sector size is
  refused.
- The database is at most 8 MiB.
- A striped or RAID-5 volume has at most 32 columns and a stripe of at most
  1 MiB.
- The format has no official description. The layouts follow the
  reverse-engineered LDM documentation of the Linux-NTFS project.

On-disk values are treated as hostile: lengths, offsets and counts are checked
before use.

The `test-util` feature adds the `testing` module, which builds small dynamic
disks in memory for tests.
