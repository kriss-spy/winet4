# winet4

Read files from a Linux ext4 partition in Windows File Explorer, even when both systems share one SSD. Mount it as a **read-only drive letter** or inspect an image from the command line.

[Download beta.2 for Windows x64](https://github.com/kriss-spy/winet4/releases/download/v0.1.0-beta.2/winet4-windows-x64.zip) · [Release notes](https://github.com/kriss-spy/winet4/releases/tag/v0.1.0-beta.2) · [Test results](docs/testing.md) · [Build from source](#build-from-source)

Microsoft's [`wsl --mount` documentation](https://learn.microsoft.com/en-us/windows/wsl/wsl2-mount-disk) explains why the Windows installation disk can't be attached to WSL. winet4 reads the partition directly and uses [WinFsp](https://winfsp.dev/) to present it to Windows applications.

![File Explorer showing the WINET4_DEMO ext4 volume mounted at L: on Windows Server 2022](docs/explorer.png)

## Try it with a sample image

Extract the ZIP above or download [winet4-x64.exe](https://github.com/kriss-spy/winet4/releases/download/v0.1.0-beta.2/winet4-x64.exe) and [demo.img](https://github.com/kriss-spy/winet4/releases/download/v0.1.0-beta.2/demo.img) (512 KiB) into one folder. In a regular PowerShell window, run the following commands from that folder. They read the image without mounting it or opening a physical disk.

```powershell
.\winet4-x64.exe ls .\demo.img /
.\winet4-x64.exe cat .\demo.img /hello.txt
# Hello from ext4!
```

The binary is unsigned. Compare `Get-FileHash .\winet4-x64.exe` with the [beta.2 checksums](https://github.com/kriss-spy/winet4/releases/download/v0.1.0-beta.2/SHA256SUMS.txt). A matching checksum verifies the download against that release. It does not authenticate the publisher. You can also build from source.

> **Upgrading from beta.1 or earlier?**
>
> Earlier builds grant Everyone read access to mounted files. Stop any running mounts before replacing the executable. Run `start` with beta.2 to refresh the launcher registration and apply the new access rules.

## Mount a partition on Windows 10 or 11

1. Shut Linux down cleanly. Use a trusted, backed-up **plain ext2, ext3 or ext4** volume. Keep it offline in other systems while reading it.
2. Install [WinFsp Core](https://winfsp.dev/rel/). Put the executable in an administrator-controlled directory, such as `C:\Program Files\winet4`, before registering a background mount.
3. Open PowerShell **as Administrator** in that directory. Identify your partition by size, label and UUID. Replace `disk0p4` with your ID and choose an unused drive letter.

```powershell
.\winet4-x64.exe list
.\winet4-x64.exe info disk0p4
.\winet4-x64.exe start disk0p4 L:
```

Open `L:\` in File Explorer and copy the files you need. The following commands check the mount, stop it and remove the launcher registration.

```powershell
.\winet4-x64.exe status
.\winet4-x64.exe stop
.\winet4-x64.exe uninstall-service
```

`start` registers the executable with WinFsp.Launcher, which runs it as LocalSystem. The registration survives a reboot. The mount ends at shutdown. To avoid registration, use `.\winet4-x64.exe mount disk0p4 L:` and press Ctrl+C to unmount. An elevated foreground drive may only appear in the elevated session.

### Who can read the files?

In beta.2, the Windows access rules grant the mounting account and SYSTEM read and execute access to the entire volume. Each process running under those accounts can read files regardless of Linux ownership, mode bits or ACLs. Hidden dotfiles are still readable. If you elevate with a different account, that administrator gets access.

### What read-only covers

- winet4 opens raw devices with `GENERIC_READ`, requests a read-only WinFsp volume and rejects writes, renames and deletes. The ext filesystem parser runs in user space. WinFsp includes a kernel driver. No changes to Secure Boot or test signing are part of setup.
- For supported internal journals marked as needing recovery, [ext4-view](https://docs.rs/ext4-view/1.0.0/ext4_view/) can use committed journal blocks in memory. This does not repair the disk. Unsupported or damaged journals may cause an error or an incomplete view. If `info` reports a dirty journal, recover the volume in Linux before relying on copied files.
- LUKS, LVM, `fscrypt`, `inline_data` and `casefold` are unsupported. Names that are invalid UTF-8 can be omitted. Names differing only by case can be ambiguous in Windows. Foreground mounts accept `--case-sensitive`.

## Alternatives

| Project | When to consider it |
| --- | --- |
| winet4 | You want a CLI with image inspection, on-demand Explorer mounts and no write mode. |
| [Janus](https://github.com/SuperCoolPencil/Janus) | You prefer a desktop partition picker, installer or automatic mounting at sign-in. It also supports read-only WinFsp mounts. |
| [Pengwin](https://github.com/althk/pengwin) | You want a Rust and WinFsp implementation that also offers an optional read-write mode. |

## Build from source

On Windows x64, install Rust with the MSVC toolchain, Visual Studio C++ Build Tools with a Windows SDK, and the WinFsp Developer component.

```powershell
cargo build --release --locked --bin winet4
Copy-Item .\target\release\winet4.exe .\winet4-x64.exe
```

On Linux, run `cargo run --locked -- cat demo/demo.img /hello.txt` to try the reader. See [testing](docs/testing.md) for the Linux and Windows suites.

[MIT license](LICENSE)
