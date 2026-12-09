# Downloads the unmodified NVIDIA and AMD runtime DLLs the mod ships with into third_party\,
# from the official NVIDIA / AMD GitHub releases, and checks every file against the SHA-256
# pinned in third_party\SHA256SUMS. Files that are already there with the right hash are kept.
# The DLLs are not stored in the git repository; package.ps1 runs this script.
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"   # Invoke-WebRequest is very slow with the progress bar
$tp = Join-Path (Split-Path $PSScriptRoot -Parent) "third_party"

$streamlineZip = "https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip"
$sources = [ordered]@{
    "sl.interposer.dll"                     = "zip:bin/x64/sl.interposer.dll"
    "sl.common.dll"                         = "zip:bin/x64/sl.common.dll"
    "sl.dlss_g.dll"                         = "zip:bin/x64/sl.dlss_g.dll"
    "sl.pcl.dll"                            = "zip:bin/x64/sl.pcl.dll"
    "sl.reflex.dll"                         = "zip:bin/x64/sl.reflex.dll"
    "NvLowLatencyVk.dll"                    = "zip:bin/x64/NvLowLatencyVk.dll"
    "nvngx_dlss.dll"                        = "https://github.com/NVIDIA/DLSS/raw/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlss.dll"
    "nvngx_dlssg.dll"                       = "https://github.com/NVIDIA/DLSS/raw/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlssg.dll"
    "amd_fidelityfx_loader_vk.dll"          = "https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/raw/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_loader_vk.dll"
    "amd_fidelityfx_framegeneration_vk.dll" = "https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/raw/v2.4.0/Kits/FidelityFX/signedbin/amd_fidelityfx_framegeneration_vk.dll"
}

$pinned = @{}
foreach ($line in Get-Content (Join-Path $tp "SHA256SUMS")) {
    if ($line -match '^([0-9a-f]{64})\s+(\S+)$') { $pinned[$Matches[2]] = $Matches[1] }
}
function Test-Pinned([string]$file) {
    $p = Join-Path $tp $file
    (Test-Path $p) -and ((Get-FileHash -Algorithm SHA256 $p).Hash.ToLowerInvariant() -eq $pinned[$file])
}

foreach ($file in $sources.Keys) {
    if (-not $pinned.ContainsKey($file)) { throw "$file has no pinned SHA-256 in third_party\SHA256SUMS" }
}
$missing = @($sources.Keys | Where-Object { -not (Test-Pinned $_) })
if ($missing.Count -eq 0) { Write-Host "third_party: all files present and verified"; return }

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("ens-fg-fetch-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $zipFiles = @($missing | Where-Object { $sources[$_].StartsWith("zip:") })
    if ($zipFiles.Count -gt 0) {
        $zipPath = Join-Path $tmp "streamline.zip"
        Write-Host "Downloading $streamlineZip"
        Invoke-WebRequest -Uri $streamlineZip -OutFile $zipPath -UseBasicParsing
        Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
        $zip = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
        try {
            foreach ($file in $zipFiles) {
                $inner = $sources[$file].Substring(4)
                $entry = $zip.Entries | Where-Object { $_.FullName.Replace('\', '/').EndsWith($inner) } | Select-Object -First 1
                if ($null -eq $entry) { throw "$inner not found in the Streamline SDK zip" }
                [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $tmp $file), $true)
            }
        } finally { $zip.Dispose() }
    }
    foreach ($file in $missing) {
        $out = Join-Path $tmp $file
        if (-not $sources[$file].StartsWith("zip:")) {
            Write-Host "Downloading $($sources[$file])"
            Invoke-WebRequest -Uri $sources[$file] -OutFile $out -UseBasicParsing
        }
        $got = (Get-FileHash -Algorithm SHA256 $out).Hash.ToLowerInvariant()
        if ($got -ne $pinned[$file]) { throw "$file from $($sources[$file]) does not match the pinned SHA-256 (got $got)" }
        Copy-Item $out (Join-Path $tp $file) -Force
        Write-Host "third_party\$file verified"
    }
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
