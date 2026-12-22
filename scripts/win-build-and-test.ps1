#Requires -RunAsAdministrator
# Run on a disposable Windows test machine with WinFsp installed.
param([string]$Executable, [string]$Screenshot)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (!$Executable) {
    Push-Location $root
    try {
        cargo test --workspace --lib --bins --locked
        if ($LASTEXITCODE) { throw "Unit tests failed" }
        cargo build --release --bin winet4 --locked
        if ($LASTEXITCODE) { throw "Build failed" }
    } finally { Pop-Location }
    $Executable = Join-Path $root 'target\release\winet4.exe'
}
$exe = (Resolve-Path $Executable).Path
$image = (Resolve-Path "$root\demo\demo.img").Path
$bytes = [IO.File]::ReadAllBytes($image)
$expected = (Get-FileHash $image).Hash
if (Test-Path 'HKLM:\SOFTWARE\WOW6432Node\WinFsp\Services\winet4') {
    throw 'Existing winet4 registration. Use a clean test VM.'
}
if ([IO.DriveInfo]::GetDrives().Name -contains 'L:\') { throw 'L: already in use' }
if ((Get-Service WinFsp.Launcher).Status -ne 'Running') { Start-Service WinFsp.Launcher }

function Invoke-Winet4 {
    $result = & $exe @args
    if ($LASTEXITCODE) { throw "winet4 $args failed ($LASTEXITCODE)" }
    $result
}

function Assert-Blocked([string]$operation, [scriptblock]$action) {
    try { & $action }
    catch {
        $code = $_.Exception.GetBaseException().HResult -band 0xffff
        if ($code -notin 5, 19) { throw }
        Write-Host "PASS $operation rejected (Win32 $code)"
        return
    }
    throw "$operation unexpectedly succeeded"
}

function Assert-Readers([string]$path) {
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $allowed = @($user, 'S-1-5-18') | Sort-Object -Unique
    $acl = Get-Acl -LiteralPath $path
    $readers = foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow') { $rule.IdentityReference.Value }
    }
    if (!$readers -or (Compare-Object @($allowed) @($readers | Sort-Object -Unique))) {
        throw "Unexpected readers on $path ($readers)"
    }
    Write-Host "PASS $path ACL allows only the caller and SYSTEM"
}

function Get-PartitionHash {
    $file = [IO.File]::OpenRead($vhd)
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $file.Position = $offset
        $buffer = [byte[]]::new($bytes.Length)
        if ($file.Read($buffer, 0, $buffer.Length) -ne $buffer.Length) { throw 'Short VHD read' }
        [BitConverter]::ToString($sha.ComputeHash($buffer)).Replace('-', '')
    } finally { $file.Dispose(); $sha.Dispose() }
}

Write-Host "Windows $([Environment]::OSVersion.Version), WinFsp $((Get-Item "${env:ProgramFiles(x86)}\WinFsp\bin\winfsp-x64.dll").VersionInfo.FileVersion)"
Write-Host "Executable SHA256 $((Get-FileHash $exe).Hash)"
if (!(Invoke-Winet4 ls $image / | Select-String '  hello\.txt$')) { throw 'Demo listing failed' }
if ((Invoke-Winet4 cat $image /hello.txt) -cne 'Hello from ext4!') { throw 'Demo read failed' }
Write-Host 'PASS demo image ls and cat'

# Populate a new FIXED .vhd offline. Its data begins at byte zero. Never open
# a physical device for writing, or infer disk identity from a drive letter.
$vhd = Join-Path $env:TEMP "winet4-$([guid]::NewGuid()).vhd"
$instance = "test-$([guid]::NewGuid())"
$sentinel = [guid]::NewGuid().ToString()
$linuxType = '{0fc63daf-8483-4772-8e79-3d69d8477de4}'
try {
    "create vdisk file=`"$vhd`" maximum=128 type=fixed" | diskpart.exe
    if ($LASTEXITCODE -or !(Test-Path $vhd)) { throw 'VHD creation failed' }
    $disk = Mount-DiskImage -ImagePath $vhd -PassThru | Get-Disk
    if ($disk.IsBoot -or $disk.IsSystem -or $disk.PartitionStyle -ne 'RAW' -or $disk.Size -ne 128MB) {
        throw 'Unexpected virtual disk'
    }
    Initialize-Disk -Number $disk.Number -PartitionStyle GPT
    $ntfs = New-Partition -DiskNumber $disk.Number -Size 32MB -AssignDriveLetter
    $ntfs | Format-Volume -FileSystem NTFS -NewFileSystemLabel WIN_TEST -Confirm:$false | Out-Null
    [IO.File]::WriteAllText("$($ntfs.DriveLetter):\sentinel.txt", $sentinel)
    $ext = New-Partition -DiskNumber $disk.Number -Size 16MB -GptType $linuxType
    $offset = $ext.Offset
    Dismount-DiskImage -ImagePath $vhd | Out-Null
    if ($bytes.Length -gt $ext.Size -or $offset -lt 1MB -or (Get-Item $vhd).Length -ne (128MB + 512)) {
        throw 'Unexpected fixed VHD layout'
    }
    $file = [IO.File]::OpenWrite($vhd)
    try {
        $file.Position = $offset
        $file.Write($bytes, 0, $bytes.Length)
    } finally { $file.Dispose() }
    if ((Get-PartitionHash) -ne $expected) { throw 'Failed to populate ext4 partition' }

    $disk = Mount-DiskImage -ImagePath $vhd -PassThru | Get-Disk
    $id = "disk$($disk.Number)p$($ext.PartitionNumber)"
    if (!(Invoke-Winet4 list | Select-String "^$id\s+ext4\s+.*WINET4_DEMO")) { throw "Missing $id" }
    if (!(Invoke-Winet4 info $id | Select-String 'WINET4_DEMO')) { throw 'Bad partition label' }
    Write-Host 'PASS GPT discovery with sibling NTFS'
    try {
        Invoke-Winet4 start $id L: --name $instance
        $drive = [IO.DriveInfo]::new('L')
        if ($drive.DriveFormat -ne 'ext4' -or $drive.VolumeLabel -ne 'WINET4_DEMO') {
            throw 'Unexpected L: volume'
        }
        Add-Type -TypeDefinition @"
using System.Runtime.InteropServices;
public static class VolumeCheck {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode)]
    public static extern bool GetVolumeInformation(string path, System.IntPtr name, int length,
        out uint serial, out uint max, out uint flags, System.IntPtr type, int typeLength);
}
"@
        [uint32]$serial = 0; [uint32]$max = 0; [uint32]$flags = 0
        $zero = [IntPtr]::Zero
        if (![VolumeCheck]::GetVolumeInformation('L:\', $zero, 0, [ref]$serial, [ref]$max, [ref]$flags, $zero, 0) -or
            !($flags -band 0x80000)) { throw 'Missing FILE_READ_ONLY_VOLUME' }
        Write-Host 'PASS ext4 volume label and FILE_READ_ONLY_VOLUME'
        Assert-Readers 'L:\'
        Assert-Readers 'L:\hello.txt'
        if ([IO.File]::ReadAllText('L:\hello.txt') -cne "Hello from ext4!`n" -or
            [IO.File]::ReadAllText('L:\link_to_hello.txt') -cne "Hello from ext4!`n" -or
            [IO.File]::ReadAllText('L:\projects\deepdir\readme.md') -cne 'Mixed case content 12345' -or
            (Get-ChildItem 'L:\many_files' -File).Count -ne 250) { throw 'Mounted content mismatch' }
        Write-Host 'PASS file reads, symlink, mixed case and 250 directory entries'
        Assert-Blocked 'create' { [IO.File]::WriteAllText('L:\new.txt', 'test') }
        Assert-Blocked 'overwrite' { [IO.File]::WriteAllText('L:\hello.txt', 'test') }
        Assert-Blocked 'rename' { [IO.File]::Move('L:\hello.txt', 'L:\moved.txt') }
        Assert-Blocked 'delete' { [IO.File]::Delete('L:\hello.txt') }
        $letter = (Get-Partition -DiskNumber $disk.Number -PartitionNumber $ntfs.PartitionNumber).DriveLetter
        if ([IO.File]::ReadAllText("${letter}:\sentinel.txt") -cne $sentinel) { throw 'NTFS sentinel changed' }
        Write-Host 'PASS sibling NTFS sentinel'
        if ($Screenshot) { & "$PSScriptRoot\capture-explorer.ps1" -OutputPath $Screenshot }
    } finally {
        try {
            Invoke-Winet4 stop $instance
            for ($i = 0; $i -lt 50 -and [IO.Directory]::Exists('L:\'); $i++) { Start-Sleep -Milliseconds 100 }
            if ([IO.Directory]::Exists('L:\')) { throw 'L: still mounted' }
        } finally { Invoke-Winet4 uninstall-service }
    }
    Dismount-DiskImage -ImagePath $vhd | Out-Null
    if ((Get-PartitionHash) -ne $expected) { throw 'ext4 image changed' }
    Write-Host "PASS unmount and unchanged ext4 SHA256 $expected"
} finally {
    if (Test-Path $vhd) {
        if ((Get-DiskImage -ImagePath $vhd).Attached) { Dismount-DiskImage -ImagePath $vhd | Out-Null }
        Remove-Item -LiteralPath $vhd
    }
}
