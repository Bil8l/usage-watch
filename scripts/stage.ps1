$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot
$Src = Join-Path $Root 'target\release\UsageWatch.exe'
$DistDir = Join-Path $Root 'dist'
$Dest = Join-Path $DistDir 'UsageWatch.exe'

if (-not (Test-Path -LiteralPath $Src)) {
    Write-Error "Built executable not found at $Src. Run 'cargo build --release' first."
    exit 1
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
Copy-Item -LiteralPath $Src -Destination $Dest -Force

try {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class ShellRefresh {
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    public static extern void SHChangeNotify(uint wEventId, uint uFlags, string dwItem1, string dwItem2);
}
"@
    [ShellRefresh]::SHChangeNotify(0x00002000, 0x0005, $Dest, $null)
    [ShellRefresh]::SHChangeNotify(0x00001000, 0x0005, $DistDir, $null)
    [ShellRefresh]::SHChangeNotify(0x08000000, 0x0000, $null, $null)
} catch {}

$bytes = (Get-Item -LiteralPath $Dest).Length
Write-Host ("Staged dist/UsageWatch.exe ({0:N0} bytes | {1:N1} KB | {2:N2} MB)" -f $bytes, ($bytes / 1KB), ($bytes / 1MB))
