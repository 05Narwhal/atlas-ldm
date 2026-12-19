# Changelog

## Unreleased (26.2.0-a)

- First version: private header, table of contents and database, simple, spanned, striped and
  mirrored and RAID-5 volumes read (MBR and GPT dynamic disks), a mirror and a RAID-5 volume with
  one disk missing.
- Write-through for simple, spanned and striped volumes, checked on Windows-made images with
  `ldmtool`, the Linux and Windows NTFS drivers and crash cuts (`tests/windows_write.rs`).
