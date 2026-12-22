# Loads the built DLL outside the game and runs its exported self-test (ens_fg_selftest): loader
# forwarding, the vkCreateDevice name fix, Streamline start-up, and the internal checks of the
# fg / overlay / fsr / dlss / patch modules. Needs a Vulkan driver (System32\vulkan-1.dll), so it
# is meant for a local machine, not CI. The DLL is staged in a temporary game-like folder
# (vulkan-1.dll + Mods\EnshroudedFrameGen with the third_party DLLs and the integration
# MFG-Unlocker copy) and loaded in a child PowerShell. Exit code 0 = passed.
param([string]$Dll = (Join-Path (Split-Path $PSScriptRoot -Parent) "target\release\vulkan_1.dll"))
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
if (-not (Test-Path $Dll)) { throw "$Dll not found (run cargo build --release first)" }
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("ens-fg-selftest-" + [guid]::NewGuid().ToString("N"))
$mod = Join-Path $tmp "Mods\EnshroudedFrameGen"
New-Item -ItemType Directory -Path $mod -Force | Out-Null
try {
    $host_dll = Join-Path $tmp "vulkan-1.dll"
    Copy-Item $Dll $host_dll
    Get-ChildItem (Join-Path $root "third_party") -Filter *.dll |
        Where-Object { $_.Name -notin @("MFGUnlocker.dll", "MFGUnlocker.integration.dll") } |
        Copy-Item -Destination $mod
    $mfg = Join-Path $root "third_party\MFGUnlocker.integration.dll"
    if (-not (Test-Path -LiteralPath $mfg)) { throw "$mfg not found (run tools\fetch-third-party.ps1 first)" }
    Copy-Item -LiteralPath $mfg -Destination (Join-Path $mod "MFGUnlocker.dll")
    $child = Join-Path $tmp "run.ps1"
    Set-Content -Path $child -Encoding ASCII -Value @'
param([string]$Path)
Add-Type -TypeDefinition ('using System.Runtime.InteropServices; public static class T { [DllImport(@"' + $Path + '")] public static extern int ens_fg_selftest(); }')
exit [T]::ens_fg_selftest()
'@
    powershell -NoProfile -NonInteractive -File $child -Path $host_dll
    $rc = $LASTEXITCODE
    $log = Join-Path $mod "ens-fg.log"
    if (Test-Path $log) { Get-Content $log | Select-String -CaseSensitive "SELFTEST" | ForEach-Object { $_.Line } }
    if ($rc -eq 0) { Write-Host "selftest passed" } else { Write-Host "selftest FAILED ($rc)" }
    exit $rc
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
