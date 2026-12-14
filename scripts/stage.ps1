$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot
$Target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root 'target' }
$Src = Join-Path $Target 'release\UsageWatch.exe'
$DistDir = Join-Path $Root 'dist'
$Dest = Join-Path $DistDir 'UsageWatch.exe'

if (-not (Test-Path -LiteralPath $Src)) {
    Write-Error "Built executable not found at $Src. Run 'cargo build --release' first."
    exit 1
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
$Version = (Get-Content (Join-Path $Root 'Cargo.toml') | Select-String '^version = "([^"]+)"').Matches[0].Groups[1].Value
if ((Get-Item $Src).VersionInfo.ProductVersion -ne $Version) {
    throw "Windows resource version does not match Cargo version $Version"
}
Copy-Item -LiteralPath $Src -Destination $Dest -Force
$Hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Dest).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$Dest.sha256" -Encoding ascii -Value "$Hash  UsageWatch.exe"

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
