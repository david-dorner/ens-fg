# Third-party runtime files

The release zip ships the unmodified, signed NVIDIA, AMD and Intel DLLs and a prepared MFG-Unlocker
companion in `Mods\EnshroudedFrameGen`. Nothing here is stored in git:
`tools/fetch-third-party.ps1` downloads the files from the official sources below, checks
each against `SHA256SUMS`, then runs `tools/prepare-mfg-unlocker.ps1`. `package.ps1` refuses
to package a file that does not match its pinned hash.

The NVIDIA, AMD and Intel files are Authenticode-signed. MFG-Unlocker is not Authenticode-signed.
Its official release zip and DLL are pinned; the packaged `MFGUnlocker.dll` is the prepared
integration copy with its optional graphics overlay disabled. See
[MFG-Unlocker-PATCH.md](MFG-Unlocker-PATCH.md) for the exact three-byte change, hashes and
reason.

| Files | Source |
|---|---|
| `sl.interposer.dll`, `sl.common.dll`, `sl.dlss_g.dll`, `sl.pcl.dll`, `sl.reflex.dll`, `NvLowLatencyVk.dll` | NVIDIA Streamline SDK v2.14.16, `bin/x64` of https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip |
| `nvngx_dlss.dll`, `nvngx_dlssg.dll` | NVIDIA DLSS SDK v310.9.16, https://github.com/NVIDIA/DLSS/tree/v310.9.16/lib/Windows_x86_64/rel |
| `nvngx_dlssnr.dll` (DLSS 5 Neural Rendering, 266 MB) | NVIDIA RTX Remix 1.6.1, in https://github.com/NVIDIAGameWorks/rtx-remix/releases/download/remix-1.6.1/rtx-remix-for-x64-games-release-remix-1.6.1.zip (NVIDIA RTX SDKs license, in that zip as part of `ThirdPartyLicenses-dxvk.txt`) |
| `amd_fidelityfx_loader_vk.dll`, `amd_fidelityfx_framegeneration_vk.dll` | AMD FidelityFX SDK v2.4.0, https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits/FidelityFX/signedbin |
| `libxess_fg.dll`, `libxell.dll` | Intel XeSS SDK, commit `de0fb9c1`, https://github.com/intel/xess/tree/de0fb9c1c510661c571164e1418ceca8101dab69/bin |
| `MFGUnlocker.dll` (packaged; official input plus pinned patch) | MFG-Unlocker v1.8.1, https://github.com/dashdogy/MFG-Unlocker/releases/download/v1.8.1/MFGUnlocker-v1.8.1.zip |

Licenses (shipped in the zip under `licenses\`):
- `licenses/NVIDIA_DLSS_LICENSE.txt`: `LICENSE.txt` of NVIDIA/DLSS v310.9.16 (NVIDIA RTX SDKs license)
- `licenses/NVIDIA_Streamline_LICENSE.txt`: `license.txt` of NVIDIA-RTX/Streamline v2.14.16
- `licenses/AMD_FidelityFX_LICENSE.txt`: `license.md` of FidelityFX-SDK v2.4.0
- `licenses/Intel_XeSS_LICENSE.txt`, `licenses/Intel_XeSS_third-party-programs.txt`: `LICENSE.txt` and `third-party-programs.txt` of intel/xess at that commit
- `licenses/MFG-Unlocker-LICENSE.txt`: `LICENSE` of MFG-Unlocker v1.8.1 (MIT)
- `licenses/MFG-Unlocker-NOTICE.txt`: `NOTICE.md` of MFG-Unlocker v1.8.1 (Intel-derived XeSS program data and other components)
