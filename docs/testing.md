# What has been tested

## Windows integration, 22 December 2026

The updated source passed the [Windows test script](https://github.com/kriss-spy/winet4/blob/main/scripts/win-build-and-test.ps1) on a temporary Windows Server 2022 x64 VM (build 20348) with WinFsp 2.2.26323. The test used the MSVC release build and a 512 KiB ext4 image in a GPT virtual disk.

| Check | Observed result |
| --- | --- |
| Discovery and mount | Found the Linux partition alongside NTFS and opened `WINET4_DEMO` at `L:` in [Explorer](explorer.png). |
| Windows security descriptors | The root and `hello.txt` allowed the requesting Windows account and SYSTEM. A second local user received access denied reading `hello.txt`. |
| Reads | File and symlink contents, case-insensitive lookup and the 250-entry directory matched the fixture. |
| Mutations | Windows reported a read-only volume. Create, overwrite, rename and delete each returned Win32 error 5 (access denied). |
| After unmount | The ext4 image matched its original SHA-256. The NTFS sentinel also matched during the mount. |

The [Windows test output excerpt](windows-run.txt) includes the executable and image hashes. This was a local build before the beta.2 version bump. For the published binary, see the release asset [windows-tests.txt](https://github.com/kriss-spy/winet4/releases/download/v0.1.0-beta.2/windows-tests.txt). For the additional second-account check, the tester used a temporary local user token to open the mounted file. The standard CI script checks the access rules without creating a local account.

## Hardware observations, 22 December 2026

A Windows laptop running the alpha.2 build mounted a 700 GiB ext4 partition as `L:`. The Rust and C sources were unchanged between [alpha.2 and beta.1](https://github.com/kriss-spy/winet4/compare/v0.1.0-alpha.2...v0.1.0-beta.1).

- Windows reported ext4 and `FILE_READ_ONLY_VOLUME`. The .NET and Win32 write probes returned access denied.
- Repeated file and symlink reads matched, including mixed-case lookup. A 12-thread run completed 120 operations without reported errors.
- After rebooting into Linux, the SHA-256 of one 44 MB file matched its Windows read. The Linux filesystem reported a clean state.

These observations cover that machine and those files. They do not establish that the entire partition stayed byte-identical or validate the subsequent Windows permission changes.

## Reproduce the Windows integration test

Use a disposable Windows x64 VM with an unused `L:`, WinFsp Core and no existing winet4 registration. Run from the checkout in elevated PowerShell. Pass a compiled executable, or omit the parameter to build with the [development prerequisites](../README.md#build-from-source).

```powershell
.\scripts\win-build-and-test.ps1 -Executable .\target\release\winet4.exe
```

The script creates a temporary fixed VHD, formats a sibling NTFS partition and copies the demo into a Linux partition in the detached VHD. It checks disk discovery, background mounting, the Windows access rules, file reads, denied mutations, an NTFS sentinel, unmounting and the SHA-256 of the embedded ext4 image. The Windows OS runs on a separate disk. The test does not simulate every boot disk configuration or a physical 4Kn device.

To capture the demo window, add `-Screenshot .\explorer.png` in a fresh interactive desktop session. Review the Explorer sidebar for private details before sharing the image.

[Release workflow](https://github.com/kriss-spy/winet4/actions/workflows/release.yml) runs use the built executable. The job summary and `windows-tests.txt` record the run for each new release.

## Linux tests

Install stable Rust, `e2fsprogs` and `gdisk`. These commands use files and require no mounts or root access.

```bash
cargo test --workspace --locked
bash scripts/test-demo.sh
```

The suite checks ext2/3/4 reads, a synthetic GPT disk with enforced 4096-byte I/O alignment, a corrupt image, symlinks and concurrent requests. The GPT test hashes the whole file before opening it and after dropping the volume.

The journal test uses `debugfs` to stage two replacements for one data block. The original bytes remain in the home block. The reader returns the committed replacement and ignores the later uncommitted transaction. The image hash stays unchanged. This covers an internal journal with 64-bit block numbers and v3 checksums. Other journal features and damaged transaction sequences may behave differently.

The demo smoke test checks the CLI output and original image hash. To rebuild the tracked sample, run `bash scripts/generate-demo.sh` with e2fsprogs 1.47.2. Other versions can produce different image bytes.
