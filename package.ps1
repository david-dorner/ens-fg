# Builds the release DLL and writes (missing NVIDIA / AMD / MFG-Unlocker DLLs are downloaded first by
# tools\fetch-third-party.ps1):
#   dist\EnshroudedFrameGen-<version>.zip       manual install, laid out like the game folder:
#     vulkan-1.dll                              (next to enshrouded.exe)
#     Mods\EnshroudedFrameGen\                  NVIDIA + AMD DLLs and the verified MFG-Unlocker
#                                               integration copy, licenses\, README.txt,
#                                               native.json + a copy of vulkan-1.dll: Kiln's
#                                               "found in the game folder" list then adds this
#                                               folder as one native mod
#   dist\EnshroudedFrameGen-<version>-kiln.zip  for the Kiln launcher: the contents of
#                                               Mods\EnshroudedFrameGen at the zip root
$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
Push-Location $root
try {
    & (Join-Path $root "tools\fetch-third-party.ps1")
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    $ver = (Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
    $name = "EnshroudedFrameGen-$ver"
    $dist = Join-Path $root "dist"
    $stage = Join-Path $dist $name
    if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
    $mod = Join-Path $stage "Mods\EnshroudedFrameGen"
    New-Item -ItemType Directory -Path (Join-Path $mod "licenses") -Force | Out-Null
    Copy-Item (Join-Path $root "target\release\vulkan_1.dll") (Join-Path $stage "vulkan-1.dll")
    $tp = Join-Path $root "third_party"
    foreach ($line in Get-Content (Join-Path $tp "SHA256SUMS")) {
        if ($line -notmatch '^([0-9a-f]{64})\s+(\S+)$') { continue }
        $want = $Matches[1]; $file = $Matches[2]
        $src = Join-Path $tp $file
        if ($file -eq "MFGUnlocker.dll") {
            # The official DLL is the verified download source. Package the reproducible
            # no-overlay integration copy prepared by tools\fetch-third-party.ps1 instead.
            $src = Join-Path $tp "MFGUnlocker.integration.dll"
            $want = "043c03da539ecbbf6c85935272fce50b7c1b46d0d9de51c625dd6350d5299cdc"
        }
        if (-not (Test-Path $src)) { throw "missing third_party\$file" }
        $got = (Get-FileHash -Algorithm SHA256 $src).Hash.ToLowerInvariant()
        if ($got -ne $want) { throw "$src does not match the pinned SHA-256 ($got)" }
        Copy-Item $src (Join-Path $mod $file)
    }
    Copy-Item (Join-Path $tp "licenses\*") (Join-Path $mod "licenses")
    Copy-Item (Join-Path $root "release\README.txt") (Join-Path $mod "README.txt")
    # Kiln native mod (https://github.com/frostdev-ops/kiln docs/kiln/native-mods.md): native.json
    # may only name DLLs inside its own folder, so the folder carries its own vulkan-1.dll. In a
    # manual install that copy is never loaded (the game loads the one next to enshrouded.exe).
    $native = (Get-Content (Join-Path $root "release\native.json") -Raw).Replace('@VERSION@', $ver)
    [System.IO.File]::WriteAllText((Join-Path $mod "native.json"), $native, (New-Object System.Text.UTF8Encoding($false)))
    Copy-Item (Join-Path $root "target\release\vulkan_1.dll") (Join-Path $mod "vulkan-1.dll")
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    # contents at the zip root (extract straight into the game folder); entry names with "/"
    # (Windows PowerShell's CreateFromDirectory writes "\", which some unzip tools mishandle)
    function Write-Zip([string]$from, [string]$zip) {
        if (Test-Path $zip) { Remove-Item $zip -Force }
        $fs = [System.IO.File]::Open($zip, [System.IO.FileMode]::CreateNew)
        $za = New-Object System.IO.Compression.ZipArchive($fs, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            $base = (Resolve-Path $from).Path.TrimEnd('\') + '\'
            foreach ($f in Get-ChildItem $from -Recurse -File) {
                $entry = $f.FullName.Substring($base.Length).Replace('\', '/')
                [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($za, $f.FullName, $entry, [System.IO.Compression.CompressionLevel]::Optimal) | Out-Null
            }
        } finally { $za.Dispose(); $fs.Dispose() }
        $h = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
        Write-Host "Package: $zip"
        Write-Host "SHA-256: $h"
    }
    # manual install: extract into the game folder
    Write-Zip $stage (Join-Path $dist "$name.zip")
    # Kiln: the mod folder alone, native.json at the root (one native mod, loaded by Kiln before
    # the game loads Vulkan)
    Write-Zip $mod (Join-Path $dist "$name-kiln.zip")
} finally { Pop-Location }
