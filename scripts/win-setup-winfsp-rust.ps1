$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

Write-Host "=== Installing WinFsp (Core + Developer) ==="
$winfspHeader = "C:\Program Files (x86)\WinFsp\inc\winfsp\winfsp.h"
if (!(Test-Path $winfspHeader)) {
    # Fetch latest WinFsp 2.x MSI from GitHub releases
    $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/winfsp/winfsp/releases/latest" -Headers @{"User-Agent"="winet4-setup"}
    $asset = $rel.assets | Where-Object { $_.name -like "winfsp-*.msi" } | Select-Object -First 1
    if (!$asset) { throw "Could not find WinFsp MSI asset in latest release" }
    $msiPath = "C:\Windows\Temp\$($asset.name)"
    Write-Host "Downloading $($asset.browser_download_url)..."
    curl.exe -fsSL --retry 3 $asset.browser_download_url -o $msiPath
    if ($LASTEXITCODE -ne 0) { throw "Failed to download WinFsp MSI" }

    $sig = Get-AuthenticodeSignature $msiPath
    Write-Host "WinFsp MSI signature status: $($sig.Status) ($($sig.SignerCertificate.Subject))"
    if ($sig.Status -ne 'Valid') { throw "WinFsp MSI signature invalid!" }

    $msiLog = "C:\Windows\Temp\winfsp-install.log"
    $p = Start-Process msiexec.exe -ArgumentList "/i `"$msiPath`" /qn /norestart INSTALLLEVEL=1000 /l*v `"$msiLog`"" -Wait -PassThru
    Write-Host "msiexec exit code: $($p.ExitCode)"
    if ($p.ExitCode -notin 0, 3010) {
        if (Test-Path $msiLog) {
            Get-Content $msiLog | Select-String -Pattern "Error|error|Return value 3|Feature" | Select-Object -Last 30 | Out-String | Write-Host
        }
        throw "WinFsp installation failed with exit code $($p.ExitCode)"
    }
}
if (!(Test-Path $winfspHeader)) { throw "WinFsp header still missing: $winfspHeader" }
Write-Host "WinFsp SDK verified at C:\Program Files (x86)\WinFsp"

Write-Host "=== Installing Rust (stable-x86_64-pc-windows-msvc) ==="
$env:RUSTUP_HOME = "C:\Rust\rustup"
$env:CARGO_HOME = "C:\Rust\cargo"
[Environment]::SetEnvironmentVariable("RUSTUP_HOME", $env:RUSTUP_HOME, "Machine")
[Environment]::SetEnvironmentVariable("CARGO_HOME", $env:CARGO_HOME, "Machine")
$cargoExe = "C:\Rust\cargo\bin\cargo.exe"
if (!(Test-Path $cargoExe)) {
    New-Item -ItemType Directory -Force -Path "C:\Rust" | Out-Null
    $rustupInit = "C:\Windows\Temp\rustup-init.exe"
    curl.exe -fsSL --retry 3 "https://win.rustup.rs/x86_64" -o $rustupInit
    if ($LASTEXITCODE -ne 0) { throw "Failed to download rustup-init.exe" }
    $p = Start-Process $rustupInit -ArgumentList "-y --profile minimal --default-toolchain stable-x86_64-pc-windows-msvc --no-modify-path" -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "rustup-init failed with exit code $($p.ExitCode)" }
}

$env:PATH = "C:\Rust\cargo\bin;" + $env:PATH
& "C:\Rust\cargo\bin\rustc.exe" --version
& "C:\Rust\cargo\bin\cargo.exe" --version
Get-Service WinFsp.Launcher | Select-Object Name, Status, StartType
Write-Host "SETUP_COMPLETE"
