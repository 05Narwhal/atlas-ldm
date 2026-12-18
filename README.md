# atlas-ldm

Windows Dynamic Disks (the Logical Disk Manager), in safe Rust, on any
[`atlas-fs-core`](https://github.com/05Narwhal/atlas-fs-core) block source.

- `probe` says whether a whole disk is dynamic and reads its copy of the LDM database (private
  header, table of contents and record region; checksums checked). A dynamic disk must never be
  treated as the basic disk its partition table pretends it is.
- `assemble` puts the disks of one group together from the newest database copy, names the
  missing ones and builds each volume as a block source: simple, spanned, striped and mirrored
  (a mirror reads with a disk missing). RAID-5 is listed, not read.
- `assemble_writable` (**not yet verified against Windows: do not use it on a disk that matters**)
  also gives healthy volumes a block target that writes through to the
  member disks. **The database is never changed.** Writes are refused when a disk is missing or
  older than the others, the database was caught mid-change, or a volume, component or disk is
  not marked healthy. A write cut off between the two copies of a mirror leaves them different
  in the sectors being written; Windows is not told to resynchronise them.

Disks with 512-byte sectors only. The format has no official description: the layouts follow
the reverse-engineered LDM documentation of the Linux-NTFS project. No kernel, libldm or other
implementation's source was read.

## Capabilities

<!-- capabilities:ldm -->
**Windows Dynamic Disks** (layer)

| Feature | Read | Write |
|---|---|---|
| Read data | partial (`test:volumes_read_back_in_every_layout`): simple, spanned, striped and mirrored volumes; RAID-5 is listed, not read | - |
| Multi-device | partial (`test:volumes_read_back_in_every_layout`): volumes across several disks; a missing one is named and a mirror still reads | - |
| Check | partial (`test:hostile_databases_are_refused`): header and table-of-contents checksums, record bounds, overlapping partitions | - |
| Overwrite | - | not supported |
<!-- /capabilities:ldm -->

## Licence

MIT OR Apache-2.0, at your option.
