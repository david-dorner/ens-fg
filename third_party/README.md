# Third-party runtime files

The release zip ships these unmodified, signed NVIDIA and AMD DLLs in `Mods\EnshroudedFrameGen`.
They are not stored in git: `tools/fetch-third-party.ps1` downloads them from the official
sources below and checks each one against `SHA256SUMS`. `package.ps1` runs that script first
and refuses to package a file that does not match.

| Files | Source |
|---|---|
| `sl.interposer.dll`, `sl.common.dll`, `sl.dlss_g.dll`, `sl.pcl.dll`, `sl.reflex.dll`, `NvLowLatencyVk.dll` | NVIDIA Streamline SDK v2.14.16, `bin/x64` of https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip |
| `nvngx_dlss.dll`, `nvngx_dlssg.dll` | NVIDIA DLSS SDK v310.9.16, https://github.com/NVIDIA/DLSS/tree/v310.9.16/lib/Windows_x86_64/rel |
| `amd_fidelityfx_loader_vk.dll`, `amd_fidelityfx_framegeneration_vk.dll` | AMD FidelityFX SDK v2.4.0, https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits/FidelityFX/signedbin |

Licenses (shipped in the zip under `licenses\`):
- `licenses/NVIDIA_DLSS_LICENSE.txt`: `LICENSE.txt` of NVIDIA/DLSS v310.9.16 (NVIDIA RTX SDKs license)
- `licenses/NVIDIA_Streamline_LICENSE.txt`: `license.txt` of NVIDIA-RTX/Streamline v2.14.16
- `licenses/AMD_FidelityFX_LICENSE.txt`: `license.md` of FidelityFX-SDK v2.4.0
