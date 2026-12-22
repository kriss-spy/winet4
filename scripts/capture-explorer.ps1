# Capture only the Explorer window opened on the disposable demo drive.
param([Parameter(Mandatory)][string]$OutputPath)
$ErrorActionPreference = 'Stop'
if ([IO.DriveInfo]::new('L').VolumeLabel -ne 'WINET4_DEMO') { throw 'Expected demo drive' }
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class DemoWindow {
    [DllImport("user32.dll")]
    public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
    [DllImport("user32.dll")]
    public static extern bool MoveWindow(IntPtr window, int x, int y, int w, int h, bool repaint);
}
"@
$shell = New-Object -ComObject Shell.Application
$shell.Explore('L:\')
$window = $null
for ($i=0; $i -lt 40; $i++) {
    Start-Sleep -Milliseconds 250
    $window = $shell.Windows() | Where-Object { $_.Document.Folder.Self.Path -eq 'L:\' } | Select-Object -First 1
    if ($window) { break }
}
if (!$window) { throw 'Open an interactive Windows session to capture Explorer' }
try {
    $handle = [IntPtr]$window.HWND
    if (![DemoWindow]::MoveWindow($handle, 0, 0, 960, 490, $true)) { throw 'Cannot position Explorer' }
    $window.Document.CurrentViewMode = 4
    Start-Sleep -Seconds 2
    $bitmap = [Drawing.Bitmap]::new(960,490)
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    try {
        $dc = $graphics.GetHdc()
        try {
            if (![DemoWindow]::PrintWindow($handle,$dc,2)) { throw 'Cannot capture Explorer' }
        } finally { $graphics.ReleaseHdc($dc) }
        $bitmap.Save($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath),[Drawing.Imaging.ImageFormat]::Png)
    } finally { $graphics.Dispose(); $bitmap.Dispose() }
} finally { $window.Quit() }
