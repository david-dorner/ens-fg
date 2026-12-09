# Builds the release DLL and writes dist\EnshroudedFrameGen-<version>.zip, laid out like the
# game folder (missing NVIDIA / AMD DLLs are downloaded first by tools\fetch-third-party.ps1):
#   vulkan-1.dll                       (next to enshrouded.exe)
#   Mods\EnshroudedFrameGen\           NVIDIA + AMD DLLs (verified against third_party\SHA256SUMS),
#                                      licenses\, README.txt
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
        if (-not (Test-Path $src)) { throw "missing third_party\$file" }
        $got = (Get-FileHash -Algorithm SHA256 $src).Hash.ToLowerInvariant()
        if ($got -ne $want) { throw "third_party\$file does not match the pinned SHA-256 ($got)" }
        Copy-Item $src (Join-Path $mod $file)
    }
    Copy-Item (Join-Path $tp "licenses\*") (Join-Path $mod "licenses")
    Copy-Item (Join-Path $root "release\README.txt") (Join-Path $mod "README.txt")
    $zip = Join-Path $dist "$name.zip"
    if (Test-Path $zip) { Remove-Item $zip -Force }
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    # contents at the zip root (extract straight into the game folder); entry names with "/"
    # (Windows PowerShell's CreateFromDirectory writes "\", which some unzip tools mishandle)
    $fs = [System.IO.File]::Open($zip, [System.IO.FileMode]::CreateNew)
    $za = New-Object System.IO.Compression.ZipArchive($fs, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        $base = (Resolve-Path $stage).Path.TrimEnd('\') + '\'
        foreach ($f in Get-ChildItem $stage -Recurse -File) {
            $entry = $f.FullName.Substring($base.Length).Replace('\', '/')
            [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($za, $f.FullName, $entry, [System.IO.Compression.CompressionLevel]::Optimal) | Out-Null
        }
    } finally { $za.Dispose(); $fs.Dispose() }
    $h = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
    Write-Host "Package: $zip"
    Write-Host "SHA-256: $h"
} finally { Pop-Location }
