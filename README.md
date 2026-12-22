# winet4

A safe, **read-only native Windows ext2/ext3/ext4 filesystem driver** built on **WinFsp** and Rust (`ext4-view`).

It lets Windows mount Linux `ext4` partitions located on the **same physical disk as your running Windows installation** as normal File Explorer drive letters (`L:`, etc.) — **without WSL2**, **without disabling Secure Boot**, **without Test Signing**, and **with zero risk of BSODs or corrupting your Linux partition**.

## Why Read-Only + WinFsp?
- **Works on stock Windows 10 & 11:** Uses Microsoft-signed WinFsp (`winfsp-x64.sys`), so Secure Boot, Memory Integrity (HVCI), and anti-cheat games stay completely happy.
- **Zero Linux corruption risk:** Opens physical disks/partitions strictly with `GENERIC_READ` and sets WinFsp's `ReadOnlyVolume` flag — it is physically impossible for `winet4` to modify your Linux partition or sibling Windows NTFS partition.
- **Same-disk & 4Kn ready:** Scans GPT and MBR partition tables across all physical disks (including `PhysicalDrive0`), handles both 512e and 4Kn sector alignment, and supports `WinFsp.Launcher` (`LocalSystem`) so mounted drive letters appear in normal (non-elevated) File Explorer.
- **Modern ext4 features:** Supports `extent`, `64bit`, `metadata_csum`, `orphan_file` (default in `mke2fs 1.47+`), `dir_index` (htree), `flex_bg`, symlinks, UTF-8 filenames, case-insensitive Windows lookups, and >4 GiB files.

## Quick Start (Windows)

1. Install **[WinFsp](https://winfsp.dev/rel/)** (Core component; Developer component also needed if building from source).
2. Open **PowerShell as Administrator** (or prefix commands with `sudo`) in the folder containing `winet4-x64.exe`:
   ```powershell
   # 1. Find your Linux ext4 partition (e.g. disk0p1 or disk1p4)
   .\winet4-x64.exe list

   # 2. Mount it read-only as L: (auto-registers WinFsp.Launcher so it shows up in File Explorer)
   .\winet4-x64.exe start disk0p1 L:
   ```
   Check status or unmount when done:
   ```powershell
   .\winet4-x64.exe status
   .\winet4-x64.exe stop
   ```
3. **Quick foreground mount (Ctrl+C to unmount):**
   ```powershell
   .\winet4-x64.exe mount disk0p1 L:
   # Or mount into an empty folder:
   .\winet4-x64.exe mount disk0p1 C:\mnt\linux
   ```

## Building & Testing

### Linux (offline unit & `mke2fs` oracle tests)
```bash
cargo test --workspace
```

### Windows (requires MSVC Build Tools + WinFsp Developer SDK + Rust)
```powershell
cargo build --release --bin winet4
```

### Azure Cloud VM Lifecycle
See [scripts/azure-lab.sh](scripts/azure-lab.sh) for starting, snapshotting, recovering, deallocating, and cleaning up the cloud Windows test VM.

## Current Limitations (Beta)
- **Read-only by design:** Writes, deletes, and renames are intentionally rejected to keep dual-boot Linux partitions safe.
- **Plain ext2/ext3/ext4 only:** No LUKS, LVM, `fscrypt`, `inline_data`, or `casefold` yet; dirty Linux journals are not replayed in memory (volume remains untouched and read-only safe).
- **Manual WinFsp + CLI:** Requires installing WinFsp separately; mounts do not persist across reboots until `start` is run again.
- **Unsigned binary:** `winet4-x64.exe` is currently unsigned and may prompt Windows SmartScreen (*More info → Run anyway*) on first run.

## License
MIT (see [LICENSE](LICENSE)). Uses [WinFsp](https://winfsp.dev/) at runtime.
