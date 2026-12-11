# ens-fg: Frame Generation for Enshrouded

**EnshroudedFrameGen** adds frame generation and a DLSS model selector to Enshrouded's own
graphics menu:

- **Frame Generation**: Off / **DLSS FG** (NVIDIA, 2x–6x) / **FSR FG** (AMD FidelityFX, 2x)
- **DLSS Model**: Auto / M / L / K / J, applied instantly
- **FPS overlay** (F9): game fps / shown fps

It is a proxy `vulkan-1.dll` written in Rust. No game file is modified, and deleting the
mod folder uninstalls it.

**Download:** [Releases](../../releases/latest) (`EnshroudedFrameGen-<version>.zip`).
The user guide is [`release/README.txt`](release/README.txt); it is also inside the zip.

## Install

1. Close the game and open the folder that contains `enshrouded.exe`
   (Steam: right-click Enshrouded → Manage → Browse local files).
2. Extract the whole zip into it. You should end up with:
   ```
   enshrouded.exe
   vulkan-1.dll                 ← from the zip
   Mods\EnshroudedFrameGen\     ← from the zip
   ```
3. Start the game: *Settings → Graphics → Frame Generation*.

To uninstall, delete `Mods\EnshroudedFrameGen` and `vulkan-1.dll`.

## Requirements

| Feature | Needs |
|---|---|
| DLSS FG 2x | GeForce RTX 40 series or newer |
| DLSS FG 3x–6x | GeForce RTX 50 series |
| FSR FG 2x | a graphics card with a Vulkan driver (AMD / Intel untested) |
| DLSS Model | any GeForce RTX card with DLSS or DLAA selected in the game |

Developed and tested on a GeForce RTX 5080. Supports Enshrouded Steam builds 27234833 and
25988036. If something the mod needs fails to start, it turns itself off and the game runs as
without it. On other game builds, any hook whose code signature is no longer found disables
only its own feature.

## How it works

The game loads `vulkan-1.dll` from its own folder and takes only `vkGetInstanceProcAddr`
from it. The proxy loads the real loader from System32 by absolute path and loads NVIDIA
Streamline (`sl.interposer.dll`) from the mod folder. It then hands the game Streamline's entry
point, so DLSS Frame Generation can hook the swap chain. Streamline's own Vulkan calls are
recognised by their return address and go straight to the real loader. The FidelityFX DLLs
import the proxy's forwarded exports, which also lead to the real loader.

On top of that, a handful of `E8 call` sites in `enshrouded.exe` are redirected (never function
prologues) to get the frame inputs (depth, motion vectors, camera), to add the menu rows and to
pass DLSS preset hints. FSR FG uses FidelityFX's frame-interpolation swap chain; the mod
converts the game's motion vectors for it with a small compute shader.

With HDR on, the mod reconstructs a HUD-less frame by replaying the game's final composite
with an empty UI. Both backends get this frame plus the UI, so the HUD stays sharp in
generated frames.

All entry points catch panics. On any failure the mod falls back to plain pass-through, and
the game keeps running.

## Source layout

| Path | What |
|---|---|
| `src/lib.rs` | entry point: loader proxying, caller routing, settings (`ens-fg.ini`), Streamline start-up, crash guard, `ens_fg_selftest` export |
| `src/exports.rs` | forwarders for the other 263 exports of System32's `vulkan-1.dll` (generated from its export table) |
| `src/fg.rs` | frame generation core: present / acquire / swap-chain wrappers, Reflex + PCL markers, DLSS FG tags and constants, backend switching, VSync policy |
| `src/fg/fsr.rs` | FSR FG: FidelityFX loader, extra queues at device creation, FidelityFX swap chain + frame generation context, per-frame dispatch |
| `src/fg/gpu.rs` | small Vulkan helper layer (images, pipelines, descriptors, command ring) |
| `src/fg/hud.rs` | HDR: HUD-less colour + UI inputs by replaying the game's composite pass |
| `src/fg/realsc.rs` | book-keeping of the real swap-chains Streamline and FidelityFX create |
| `src/fg/reflex.rs` | hands NVIDIA Reflex between the game and Streamline |
| `src/fg/overlay.rs` | FPS overlay |
| `src/game.rs` | exe hooks: camera, upscaler inputs, Frame Generation menu rows, VSync lock |
| `src/dlss.rs` | DLSS Model row, NGX preset hints, instant re-create, NGX search path for the mod folder |
| `src/patch.rs` | call-site redirection, game build detection, signature search |
| `src/layout.rs` | per game build: code addresses, byte signatures and offsets |
| `shaders/` | `mv_convert.comp`, `overlay_blend.comp` and their compiled `.spv` (embedded at build time) |
| `third_party/` | `SHA256SUMS`, NVIDIA/AMD license texts, source list; the DLLs themselves are downloaded, not committed |
| `release/README.txt` | user guide shipped in the zip |
| `tools/fetch-third-party.ps1` | downloads the NVIDIA / AMD DLLs from their official GitHub releases and verifies them |
| `tools/selftest.ps1` | loads the built DLL outside the game and runs its self-test (needs a Vulkan driver) |
| `package.ps1` | fetch, build, verify, and write `dist/EnshroudedFrameGen-<version>.zip` |

## Build

Requirements: Windows, Rust with the `x86_64-pc-windows-gnu` toolchain
(`rustup toolchain install stable-x86_64-pc-windows-gnu`), PowerShell.

```powershell
cargo build --release                     # target\release\vulkan_1.dll
powershell -File package.ps1              # downloads third_party DLLs if missing, builds the zip
powershell -File tools\selftest.ps1       # optional, local only
```

The shaders only need recompiling if you change them
(`glslc --target-env=vulkan1.1 -O shaders/x.comp -o shaders/x.spv`, from the Vulkan SDK).

To release: bump `version` in `Cargo.toml`, add a `## [x.y.z]` section to
[`CHANGELOG.md`](CHANGELOG.md), commit, then push a tag `vx.y.z`. GitHub Actions builds the zip
and publishes a GitHub Release whose notes are that changelog section (the build fails without one).

## Third-party components

The release zip contains unmodified, signed redistributables, each checked against
[`third_party/SHA256SUMS`](third_party/SHA256SUMS):

- NVIDIA Streamline SDK 2.14.16 (`sl.interposer`, `sl.common`, `sl.dlss_g`, `sl.pcl`, `sl.reflex`,
  `NvLowLatencyVk`)
- NVIDIA DLSS SDK 310.9.16 (`nvngx_dlss`, `nvngx_dlssg`)
- AMD FidelityFX SDK 2.4.0 (`amd_fidelityfx_loader_vk`, `amd_fidelityfx_framegeneration_vk`)

Their licenses are in [`third_party/licenses`](third_party/licenses) and ship in the zip.

## License

The mod's own source code is under the [MIT License](LICENSE). The NVIDIA and AMD files are
under their own licenses (above).

Not affiliated with, sponsored or endorsed by Keen Games, NVIDIA or AMD. NVIDIA, GeForce RTX,
DLSS, Reflex and Streamline are trademarks of NVIDIA Corporation; AMD, FidelityFX and FSR are
trademarks of Advanced Micro Devices, Inc.
