Read plain ext2, ext3 and ext4 partitions in Windows Explorer, including partitions on the Windows installation disk.

**Upgrade from beta.1 or earlier.** Previous builds granted Everyone read access on reachable mounts. Beta.2 restricts access to the mounting Windows account and SYSTEM. Linux permissions are still not enforced. Stop existing mounts before replacing the executable, then run `start` with beta.2 to refresh the launcher registration.

**Windows x64** · Extract `winet4-windows-x64.zip` or download `winet4-x64.exe` and `demo.img` separately. The executable is unsigned. Compare its SHA-256 with `SHA256SUMS.txt` and see `windows-tests.txt` for the Windows integration run.

Try the image in regular PowerShell before granting disk access.

```powershell
.\winet4-x64.exe ls .\demo.img /
.\winet4-x64.exe cat .\demo.img /hello.txt
```

For Explorer mounts, install [WinFsp Core](https://winfsp.dev/rel/) and follow the [mount and removal instructions](https://github.com/kriss-spy/winet4/tree/v0.1.0-beta.2#mount-a-partition-on-windows-10-or-11).

- The release workflow now tests a live WinFsp mount on a virtual disk and publishes the results alongside the build.
- The tool requests read-only device access and rejects write operations. Supported dirty journals can supply committed blocks in memory without repairing the disk. Shut Linux down cleanly first.
- LUKS, LVM, `fscrypt`, `inline_data` and `casefold` are unsupported.
