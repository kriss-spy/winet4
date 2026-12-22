$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$env:RUSTUP_HOME = "C:\Rust\rustup"
$env:CARGO_HOME = "C:\Rust\cargo"
$env:PATH = "C:\Rust\cargo\bin;C:\Program Files (x86)\WinFsp\bin;" + $env:PATH

$workDir = "C:\winet4-work"
$srcDir = "$workDir\src"
$testDir = "$workDir\test"

Write-Host "=== 1. Importing MSVC x64 environment & building winet4.exe ==="
$vsDevCmd = "C:\BuildTools\Common7\Tools\VsDevCmd.bat"
if (Test-Path $vsDevCmd) {
    $envLines = cmd /c "`"$vsDevCmd`" -arch=amd64 -host_arch=amd64 -no_logo >nul && set"
    foreach ($line in $envLines) {
        if ($line -match '^([^=]+)=(.*)$') {
            [Environment]::SetEnvironmentVariable($matches[1], $matches[2], 'Process')
        }
    }
}
$env:PATH = "C:\Rust\cargo\bin;C:\Program Files (x86)\WinFsp\bin;" + $env:PATH

Push-Location $srcDir
try {
    Write-Host "Running cargo test -p winet4-core --lib..."
    & cargo test -p winet4-core --lib
    if ($LASTEXITCODE -ne 0) { throw "winet4-core unit tests failed" }

    Write-Host "Building release winet4.exe..."
    & cargo build --release --bin winet4
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
} finally {
    Pop-Location
}

$exe = "$srcDir\target\release\winet4.exe"
if (!(Test-Path $exe)) { throw "Missing built binary: $exe" }
$exeInfo = Get-Item $exe
Write-Host "Built: $($exeInfo.FullName) ($($exeInfo.Length) bytes)"

Write-Host "=== 2. Creating shared GPT virtual disk (NTFS + ext4 on SAME physical disk) ==="
New-Item -ItemType Directory -Force -Path $testDir | Out-Null
$vhdx = "$testDir\samedisk.vhdx"
$ext4Img = "$testDir\fixture_ext4.img"
$manifestPath = "$testDir\fixture_manifest.json"
if (!(Test-Path $ext4Img)) { throw "Missing ext4 fixture: $ext4Img" }

# Clean up any prior attached VHDX
if (Test-Path $vhdx) {
    $dpDetach = @"
select vdisk file="$vhdx"
detach vdisk
"@
    $dpDetach | diskpart | Out-Null
    Remove-Item -Force $vhdx -ErrorAction SilentlyContinue
}

# Create a 64 MiB fixed VHDX, attach it, initialize GPT with:
#   Partition 1: 16 MiB NTFS mounted at N: (simulating Windows OS partition on same disk)
#   Partition 2: 32 MiB Linux Filesystem GUID (0FC63DAF-8483-4772-8E79-3D69D8477DE4)
$dpCreate = @"
create vdisk file="$vhdx" maximum=64 type=fixed
attach vdisk
convert gpt
create partition primary size=16
format fs=ntfs quick label="WIN_NTFS"
assign letter=N
create partition primary size=32
set id=0fc63daf-8483-4772-8e79-3d69d8477de4 override
"@
$dpOut = $dpCreate | diskpart
Write-Host ($dpOut -join "`n")

try {
    # Find the Disk Number of our attached VHDX via drive N:
    $ntfsPart = Get-Partition -DriveLetter N
    $diskNum = $ntfsPart.DiskNumber
    Write-Host "Attached shared GPT disk number: Disk $diskNum"

    # Write sentinel file to the sibling NTFS partition N: on the SAME disk
    $ntfsSentinel = "NTFS_SIBLING_INTACT_2026"
    Set-Content -Path "N:\windows_sentinel.txt" -Value $ntfsSentinel -NoNewline -Encoding ASCII

    # Locate Partition 2 on Disk $diskNum and write fixture_ext4.img into it
    $parts = Get-Partition -DiskNumber $diskNum | Sort-Object PartitionNumber
    $parts | Format-Table PartitionNumber, DriveLetter, Offset, Size, GptType -AutoSize | Out-String | Write-Host
    $linuxPart = $parts | Where-Object { $_.GptType -match '0fc63daf-8483-4772-8e79-3d69d8477de4' } | Select-Object -First 1
    if (!$linuxPart) { throw "Could not locate Linux GPT partition on Disk $diskNum" }
    $pNum = $linuxPart.PartitionNumber
    $pOff = [int64]$linuxPart.Offset
    Write-Host "Writing fixture_ext4.img ($((Get-Item $ext4Img).Length) bytes) into Disk $diskNum Partition $pNum (offset $pOff)..."

    # Write raw ext4 bytes directly to \\.\PhysicalDrive$diskNum at Partition $pNum offset
    # (Windows permits raw writes to unmounted partitions on a disk even when Partition 1 is mounted NTFS!)
    Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class RawPartitionWriter {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern SafeFileHandle CreateFile(
        string lpFileName, uint dwDesiredAccess, uint dwShareMode,
        IntPtr lpSecurityAttributes, uint dwCreationDisposition,
        uint dwFlagsAndAttributes, IntPtr hTemplateFile);

    public static void WriteImageToDiskOffset(string diskPath, long offset, string imagePath) {
        const uint GENERIC_READ = 0x80000000;
        const uint GENERIC_WRITE = 0x40000000;
        const uint FILE_SHARE_READ = 1;
        const uint FILE_SHARE_WRITE = 2;
        const uint OPEN_EXISTING = 3;
        using (var h = CreateFile(diskPath, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero)) {
            if (h.IsInvalid) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), "CreateFile failed on " + diskPath);
            using (var fs = new FileStream(h, FileAccess.ReadWrite, 65536, false)) {
                fs.Seek(offset, SeekOrigin.Begin);
                byte[] data = File.ReadAllBytes(imagePath);
                fs.Write(data, 0, data.Length);
                fs.Flush();
            }
        }
    }
}
"@
    [RawPartitionWriter]::WriteImageToDiskOffset("\\.\PhysicalDrive$diskNum", $pOff, $ext4Img)
    Write-Host "Successfully populated Linux ext4 partition on Disk $diskNum Partition $pNum."

    Write-Host "=== 3. Testing winet4 list & info on live physical disks ==="
    & $exe list
    if ($LASTEXITCODE -ne 0) { throw "winet4 list failed" }

    $shortId = "disk${diskNum}p${pNum}"
    & $exe info $shortId
    if ($LASTEXITCODE -ne 0) { throw "winet4 info $shortId failed" }

    Write-Host "=== 4. Registering WinFsp.Launcher service & mounting $shortId at L: (LocalSystem) ==="
    & $exe install-service
    if ($LASTEXITCODE -ne 0) { throw "winet4 install-service failed" }

    $launchctl = "C:\Program Files (x86)\WinFsp\bin\launchctl-x64.exe"
    if (!(Test-Path $launchctl)) { throw "Missing launchctl: $launchctl" }

    # Ensure WinFsp.Launcher service is running
    $svc = Get-Service WinFsp.Launcher
    if ($svc.Status -ne 'Running') { Start-Service WinFsp.Launcher }

    & $launchctl start winet4 samedisktest $shortId L:
    if ($LASTEXITCODE -ne 0) { throw "launchctl start winet4 failed" }

    # Wait up to 10s for L:\ to appear
    $ready = $false
    for ($i = 0; $i -lt 20; $i++) {
        if (Test-Path "L:\hello.txt") { $ready = $true; break }
        Start-Sleep -Milliseconds 500
    }
    if (!$ready) { throw "Mounted drive L:\ did not become ready in time!" }

    try {
        Write-Host "=== 5. Verifying Windows volume metadata, SHA-256 reads, case-insensitivity & RO enforcement ==="
        Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class WinVolCheck {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool GetVolumeInformation(
        string lpRootPathName,
        StringBuilder lpVolumeNameBuffer, int nVolumeNameSize,
        out uint lpVolumeSerialNumber,
        out uint lpMaximumComponentLength,
        out uint lpFileSystemFlags,
        StringBuilder lpFileSystemNameBuffer, int nFileSystemNameSize);
}
"@
        $volName = New-Object System.Text.StringBuilder 261
        $fsName = New-Object System.Text.StringBuilder 261
        [uint32]$serial = 0; [uint32]$maxComp = 0; [uint32]$fsFlags = 0
        $okVol = [WinVolCheck]::GetVolumeInformation("L:\", $volName, 261, [ref]$serial, [ref]$maxComp, [ref]$fsFlags, $fsName, 261)
        if (!$okVol) { throw "GetVolumeInformation(L:\) failed: $([Runtime.InteropServices.Marshal]::GetLastWin32Error())" }
        $drv = [System.IO.DriveInfo]::new('L')
        Write-Host ("  VolumeLabel='{0}' FileSystem='{1}' Serial=0x{2:X8} Flags=0x{3:X8} Total={4} Free={5}" -f $volName.ToString(), $fsName.ToString(), $serial, $fsFlags, $drv.TotalSize, $drv.AvailableFreeSpace)
        if ($fsName.ToString() -ne "ext4") { throw "Expected FileSystem 'ext4', got '$($fsName.ToString())'" }
        if ($volName.ToString() -ne "WINET4_TEST") { throw "Expected VolumeLabel 'WINET4_TEST', got '$($volName.ToString())'" }
        if (($fsFlags -band 0x00080000) -eq 0) { throw "Expected FILE_READ_ONLY_VOLUME flag (0x80000) to be set" }
        Write-Host "  [OK] Win32 GetVolumeInformation confirmed ext4 + WINET4_TEST + FILE_READ_ONLY_VOLUME"

        # Verify every file in the Linux oracle manifest matches SHA-256 on L:\
        $manifest = Get-Content $manifestPath -Raw | ConvertFrom-Json
        foreach ($entry in $manifest) {
            $winPath = "L:" + ($entry.path -replace '/', '\')
            if (!(Test-Path $winPath)) { throw "Missing mounted file: $winPath" }
            $actualHash = (Get-FileHash -Path $winPath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actualHash -ne $entry.sha256) {
                throw "SHA-256 mismatch on $winPath : got $actualHash expected $($entry.sha256)"
            }
            Write-Host "  [OK] $winPath ($($entry.size) bytes, sha256=$($actualHash.Substring(0,12))...)"
        }

        # Verify case-insensitive Windows lookup (both Win32/IO and PowerShell)
        $ciWin32 = [System.IO.File]::ReadAllText("L:\projects\deepdir\readme.md")
        if ($ciWin32 -ne "Mixed case content 12345") {
            throw "Win32 case-insensitive read mismatch: $ciWin32"
        }
        $ciContent = Get-Content -LiteralPath "L:\projects\deepdir\readme.md" -Raw
        if ($ciContent -ne "Mixed case content 12345") {
            throw "PowerShell case-insensitive read mismatch: $ciContent"
        }
        Write-Host "  [OK] Case-insensitive lookup (L:\projects\deepdir\readme.md)"

        # Verify htree directory enumeration count (250 files)
        $manyCount = (Get-ChildItem -Path "L:\many_files" -File).Count
        if ($manyCount -ne 250) { throw "Expected 250 files in L:\many_files, got $manyCount" }
        Write-Host "  [OK] htree directory enumeration ($manyCount files)"

        # Verify symlink transparent read
        $linkContent = Get-Content -Path "L:\link_to_hello.txt" -Raw
        if ($linkContent -notmatch "Hello from Linux ext4") {
            throw "Symlink read failed: $linkContent"
        }
        Write-Host "  [OK] Symlink transparent read (L:\link_to_hello.txt)"

        # Verify strictly READ-ONLY enforcement (write & delete MUST fail!)
        $writeBlocked = $false
        try {
            Set-Content -Path "L:\should_fail.txt" -Value "nope" -ErrorAction Stop
        } catch {
            $writeBlocked = $true
            Write-Host "  [OK] Create/write rejected: $($_.Exception.Message)"
        }
        if (!$writeBlocked) { throw "SECURITY FAILURE: Write to read-only ext4 volume succeeded!" }

        $deleteBlocked = $false
        try {
            Remove-Item -Path "L:\hello.txt" -Force -ErrorAction Stop
        } catch {
            $deleteBlocked = $true
            Write-Host "  [OK] Delete rejected: $($_.Exception.Message)"
        }
        if (!$deleteBlocked) { throw "SECURITY FAILURE: Delete on read-only ext4 volume succeeded!" }

        # Verify sibling NTFS partition N: on the SAME physical disk is 100% untouched!
        $gotSentinel = Get-Content -Path "N:\windows_sentinel.txt" -Raw
        if ($gotSentinel -ne $ntfsSentinel) {
            throw "Sibling NTFS partition on same disk was altered!"
        }
        Write-Host "  [OK] Sibling NTFS partition N: on Disk $diskNum is 100% intact"
    } finally {
        Write-Host "=== 6. Clean unmount & service unregister ==="
        & $launchctl stop winet4 samedisktest | Out-Null
        Start-Sleep -Seconds 1
        if (Test-Path "L:\") { throw "Drive L:\ still present after unmount!" }
        Write-Host "  [OK] Unmounted L:\ cleanly"
        & $exe uninstall-service | Out-Null
    }

    Write-Host "=== ALL WINDOWS SAME-DISK TESTS PASSED ==="
} finally {
    # Always detach and remove test VHDX
    $dpCleanup = @"
select vdisk file="$vhdx"
detach vdisk
"@
    $dpCleanup | diskpart | Out-Null
    Remove-Item -Force $vhdx -ErrorAction SilentlyContinue
}
