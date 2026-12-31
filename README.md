# ens-fg: Frame Generation for Enshrouded

**EnshroudedFrameGen** adds frame generation, DLSS 5 Neural Rendering and a DLSS preset selector to Enshrouded's own
graphics menu:

- **Frame Generation**: Off / **DLSS FG** (NVIDIA, 2x–6x) / **FSR FG** (AMD FidelityFX, 2x)
  / **XeSS FG** (Intel, 2x; 2x–4x on Arc)
- **Neural Rendering (DLSS 5)**: an NVIDIA AI model reworks light, shading and surfaces of the picture
  (RTX 50), with settings for its strength
- **DLSS Preset**: Auto / M / L / K / J, applied instantly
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
| DLSS FG 2x | GeForce RTX 40 series or newer; RTX 20 / 30 series with the experimental unlocker |
| DLSS FG 3x–6x | GeForce RTX 50 series; RTX 20 / 30 / 40 series with the experimental unlocker |
| FSR FG 2x | a graphics card with a Vulkan driver (AMD untested) |
| XeSS FG 2x | a graphics card with Direct3D 12 |
| XeSS FG 3x–4x | Intel Arc; other cards with the experimental XeSS FG unlocker (untested on AMD) |
| XeSS FG 5x–6x | the experimental XeSS FG unlocker (not on Intel cards; untested on AMD) |
| Neural Rendering | GeForce RTX 50 series, recent NVIDIA driver |
| DLSS Preset | any GeForce RTX card with DLSS or DLAA selected in the game |

The unlockers are switches in the graphics menu, off by default, and work without a restart:
*DLSS FG Unlocker (Experimental)* is only shown on RTX 20 / 30 / 40, *XeSS FG Unlocker
(Experimental)* on NVIDIA and AMD cards while XeSS FG is selected.

Developed and tested on a GeForce RTX 5080, with all three frame generations. The DLSS FG Unlocker
was tested on an RTX 3060 Ti at 2x - 6x; RTX 20 and RTX 40 are untested. XeSS FG was developed by
Krizzel87 on an Intel Arc 140V. AMD cards are untested. Supports Enshrouded Steam builds 27234833 and
25988036. If something the mod needs fails to start, it turns itself off and the game runs as
without it. On other game builds, any hook whose code signature is no longer found disables
only its own feature.

OptiScaler: the mod starts and works with it installed, but the game can crash when OptiScaler's own menu is
opened (Insert). OptiScaler draws it on the game's graphics queue, from the thread that presents, and with
frame generation that is a thread of Streamline. `OverlayMenu=false` in `OptiScaler.ini` switches that menu off.

## How it works

The game loads `vulkan-1.dll` from its own folder and takes only `vkGetInstanceProcAddr`
from it. The proxy loads the real loader from System32 by absolute path and loads NVIDIA
Streamline (`sl.interposer.dll`) from the mod folder. It then hands the game Streamline's entry
point, so DLSS Frame Generation can hook the swap chain. Streamline's own Vulkan calls are
recognised by their return address and go straight to the real loader. The FidelityFX DLLs
import the proxy's forwarded exports, which also lead to the real loader.

On RTX 20 / 30 / 40 (unless `mfg_unlocker=0`) the proxy also loads `MFGUnlocker.dll` between the interposer and `slInit`,
so its Streamline and NGX hooks are in place from the start. `src/gpu.rs` asks NVAPI for the card
generation first; with an RTX 50 (or newer) in the PC, or without an RTX 20 / 30 / 40, the DLL is
not loaded at start-up. The XeSS FG Unlocker loads it later, on any card. Details: [docs/MFG-UNLOCKER.md](docs/MFG-UNLOCKER.md).

On top of that, a handful of `E8 call` sites in `enshrouded.exe` are redirected (never function
prologues) to get the frame inputs (depth, motion vectors, camera), to add the menu rows and to
pass DLSS preset hints. FSR FG uses FidelityFX's frame-interpolation swap chain; the mod
converts the game's motion vectors for it with a small compute shader.

XeSS FG only exists for Direct3D 12. `ensxefg_bridge.dll` (C++, `xefg-bridge/`, by Krizzel87) gives the
game Vulkan images that Direct3D 12 can open as well, and shows them through Intel's swap chain in a
child window of its own. Switching between the three asks the game to re-create its swap chain, and
the new one is made by whoever is selected.

The HUD stays sharp in generated frames with HDR on and off. With HDR on, the mod rebuilds a
HUD-less frame by replaying the game's final composite with an empty UI, and hands the
selected frame generation that frame plus the UI. With HDR off, the game draws its UI straight onto the
swap-chain image. The mod copies that image before the first render pass that draws onto it
each frame, so the copy holds the finished scene without the HUD. Switching HDR in the game
re-creates the swap chain, and the mod picks the matching path from its colour space.
When the game's resolution is not the screen's and the driver cannot scale (Intel Arc, for example),
the game stretches its picture onto the swap-chain image itself. The mod then stretches its HUD-less
copy the same way.

DLSS 5 Neural Rendering is NGX feature 18 (`nvngx_dlssnr.dll`), used through the NGX core of the
NVIDIA driver. It gets the finished scene without the HUD plus the depth and motion vectors the game
makes for its upscaler, at the same two places: with HDR off the swap-chain image right before the
first UI pass, with HDR on the scene image the game's final composite reads. The network expects an
ordinary 0..1 picture, so in HDR two small compute shaders convert the scene and put the network's
change back onto the original.

All entry points catch panics. On any failure the mod falls back to plain pass-through, and
the game keeps running.

## Source layout

| Path | What |
|---|---|
| `src/lib.rs` | entry point: loader proxying, caller routing, settings (`ens-fg.ini`), Streamline start-up, crash guard, `ens_fg_selftest` export |
| `src/exports.rs` | forwarders for the other 263 exports of System32's `vulkan-1.dll` (generated from its export table) |
| `src/fg.rs` | frame generation core: what happens each frame, shared by all three |
| `src/fg/swapchain.rs` | present / acquire / swap-chain wrappers, switching between the three |
| `src/fg/selection.rs` | what is selected in the menu, hotkeys, VSync policy |
| `src/fg/dlssg.rs` | DLSS FG: options, tags and constants for Streamline, Reflex + PCL markers |
| `src/fg/fsr.rs` | FSR FG: FidelityFX loader, extra queues at device creation, FidelityFX swap chain + frame generation context, per-frame dispatch |
| `src/fg/xefg.rs` | XeSS FG: loads the bridge, hands it each frame's inputs |
| `src/fg/gpu.rs` | small Vulkan helper layer (images, pipelines, descriptors, command ring) |
| `src/fg/hud.rs` | HDR: HUD-less colour + UI inputs by replaying the game's composite pass |
| `src/fg/nr.rs` | DLSS 5 Neural Rendering: settings, NGX feature, SDR and HDR paths |
| `src/fg/realsc.rs` | book-keeping of the real swap-chains Streamline and FidelityFX create |
| `src/fg/reflex.rs` | hands NVIDIA Reflex between the game and Streamline |
| `src/fg/uikeep.rs` | DLSS FG: where a panel or list changes, generated frames get the UI of the real frame |
| `src/fg/overlay.rs` | FPS overlay |
| `src/game.rs` | exe hooks: camera, upscaler inputs, Frame Generation and Neural Rendering menu rows, VSync lock |
| `src/dlss.rs` | DLSS Preset row, NGX preset hints, instant re-create, NGX search path for the mod folder |
| `src/gpu.rs` | GeForce generation of the installed cards and of the one the game uses |
| `src/mfg.rs` | MFG-Unlocker companion for RTX 20 / 30 / 40: checks, loading, multiplier limits, runtime check |
| `src/xess_unlock.rs` | MFG-Unlocker for XeSS FG 3x–6x: loading in the background, checks, menu switch |
| `xefg-bridge/` | XeSS FG output in C++: shared images, Direct3D 12 swap chain, Intel's XeSS FG and XeLL. `test/` holds the programs that run it without the game |
| `src/patch.rs` | call-site redirection, game build detection, signature search |
| `src/layout.rs` | per game build: code addresses, byte signatures and offsets |
| `shaders/` | `mv_convert.comp`, `overlay_blend.comp`, `ui_mark.comp`, `ui_put.comp`, `nr_encode.comp`, `nr_decode.comp` and their compiled `.spv` (embedded at build time) |
| `third_party/` | `SHA256SUMS`, licenses, upstream source list and [MFG-Unlocker patch note](third_party/MFG-Unlocker-PATCH.md); DLLs are downloaded, not committed |
| `release/README.txt` | user guide shipped in the zip |
| `docs/MFG-UNLOCKER.md` | how MFG-Unlocker is integrated, log lines, failure handling |
| `docs/nexus/` | description and changelog of the Nexus Mods page, uploaded by `.github/workflows/nexus*.yml` |
| `tools/fetch-third-party.ps1` | downloads and verifies NVIDIA / AMD / Intel / MFG-Unlocker, then prepares the pinned integration companion |
| `tools/prepare-mfg-unlocker.ps1` | applies the pinned three-byte overlay disable to the official MFG-Unlocker DLL and verifies the derivative |
| `tools/build-bridge.ps1` | builds `ensxefg_bridge.dll` into `target\xefg-bridge` |
| `tools/offscreen-test.ps1` | runs the whole mod with all three frame generations in windows off the screen, without the game (needs a GeForce RTX card) |
| `tools/selftest.ps1` | loads the built DLL outside the game and runs its self-test (needs a Vulkan driver) |
| `package.ps1` | fetch, build, verify, and write `dist/EnshroudedFrameGen-<version>.zip` |

## Build

Requirements: Windows, Rust with the `x86_64-pc-windows-gnu` toolchain
(`rustup toolchain install stable-x86_64-pc-windows-gnu`), PowerShell; for
XeSS FG also Visual Studio 2022 (or its Build Tools) with *Desktop development with C++*.

```powershell
cargo build --release                     # target\release\vulkan_1.dll
powershell -File package.ps1              # downloads third_party DLLs if missing, builds the zip
powershell -File tools\selftest.ps1       # optional, local only
```

The shaders only need recompiling if you change them
(`glslc --target-env=vulkan1.1 -O shaders/x.comp -o shaders/x.spv`, from the Vulkan SDK).

To release: bump `version` in `Cargo.toml`, add a `## [x.y.z]` section to
[`CHANGELOG.md`](CHANGELOG.md) and a `## x.y.z` section to
[`docs/nexus/changelog.txt`](docs/nexus/changelog.txt), commit, then push a tag `vx.y.z`. GitHub Actions
builds the zips, publishes a GitHub Release (its notes are the changelog sections since the previous
tag) and uploads the zip to Nexus Mods. The build fails when one of the sections is missing. The
Changelogs tab on Nexus may keep showing the old list ([a bug there](https://github.com/Nexus-Mods/upload-action/issues/37)):
on the mod's edit page, add a changelog with one new line for that version. Saving it refreshes the list.
Do not paste the uploaded text again, it would be there twice.

## Credits

- [Krizzel87](https://github.com/Krizzel87): XeSS Frame Generation (`xefg-bridge/`)
- [Miuzarte](https://github.com/Miuzarte): MFG-Unlocker integration and RTX 30 testing
- [itasli](https://github.com/itasli): fix of the random start-up crash on RTX 20 / 30 / 40 (1.2.5)
- [dashdogy](https://github.com/dashdogy/MFG-Unlocker): MFG-Unlocker

## Third-party components

The release zip contains NVIDIA/AMD/Intel redistributables checked against
[`third_party/SHA256SUMS`](third_party/SHA256SUMS):

- NVIDIA Streamline SDK 2.14.16 (`sl.interposer`, `sl.common`, `sl.dlss_g`, `sl.pcl`, `sl.reflex`,
  `NvLowLatencyVk`)
- NVIDIA DLSS SDK 310.9.16 (`nvngx_dlss`, `nvngx_dlssg`)
- NVIDIA DLSS 5 Neural Rendering 310.9.16 (`nvngx_dlssnr`), from NVIDIA RTX Remix 1.6.1
- AMD FidelityFX SDK 2.4.0 (`amd_fidelityfx_loader_vk`, `amd_fidelityfx_framegeneration_vk`)
- Intel XeSS SDK (`libxess_fg` 1.3.1, `libxell` 1.3.2)
- MFG-Unlocker v1.8.1: official DLL SHA-256 `9e2173a1...1e8fa7`; packaged integration
  derivative `MFGUnlocker.dll` SHA-256 `043c03da...99cdc`. The derivative only makes
  `OverlayAllowed()` return false; see [the patch note](third_party/MFG-Unlocker-PATCH.md).

The NVIDIA, AMD and Intel files are Authenticode-signed. MFG-Unlocker and its integration copy are
not Authenticode-signed; the release zip, official DLL and integration copy hashes are
pinned. The companion loads only from the mod folder. Its MIT licence and third-party notice
(including Intel-derived XeSS program data and Dear ImGui, MinHook and Ultimate ASI Loader
terms) are in
[`third_party/licenses`](third_party/licenses) and ship in the zip.

## License

The mod's own source code is under the [MIT License](LICENSE). The NVIDIA, AMD and Intel files are
under their own licenses (above).

Not affiliated with, sponsored or endorsed by Keen Games, NVIDIA, AMD or Intel. NVIDIA, GeForce RTX,
DLSS, Reflex and Streamline are trademarks of NVIDIA Corporation; AMD, FidelityFX and FSR are
trademarks of Advanced Micro Devices, Inc.; Intel, Arc and XeSS are trademarks of Intel
Corporation.
