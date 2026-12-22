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
2. Open an **Administrator** PowerShell and list Linux partitions (including those on `Disk 0`):
   ```powershell
   .\winet4.exe list
   ```
3. **Recommended (visible in normal File Explorer):** Register once with `WinFsp.Launcher` and mount:
   ```powershell
   .\winet4.exe install-service
   & "C:\Program Files (x86)\WinFsp\bin\launchctl-x64.exe" start winet4 linux disk0p4 L:
   ```
   To unmount:
   ```powershell
   & "C:\Program Files (x86)\WinFsp\bin\launchctl-x64.exe" stop winet4 linux
   ```
4. **Quick one-off mount (foreground, Ctrl+C to unmount):**
   ```powershell
   .\winet4.exe mount disk0p4 L:
   # Or mount into an empty folder (visible in Explorer even without the service):
   .\winet4.exe mount disk0p4 C:\mnt\linux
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

## License
MIT (see [LICENSE](LICENSE)). Uses [WinFsp](https://winfsp.dev/) at runtime.
