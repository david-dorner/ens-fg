# Changelog

Each release on GitHub uses the sections below as its release notes: the one of its own
version plus every version committed since the previous release tag
(`.github/workflows/build.yml`). Add a section before tagging a release.

## [1.4.2] - 2026-12-31

### Fixed
- The HUD flickered or smeared with frame generation when the game's resolution is not the screen's and
  the graphics driver cannot stretch the picture, as on Intel Arc. The game then stretches it itself, and
  the mod did not find the picture without the HUD. Neural Rendering was skipped for the same reason.
  Fixed for HDR on and off and for DLSS FG, FSR FG and XeSS FG. Tested in the game on an RTX 5080 that was
  made to behave like the Arc driver; not tested on an Arc yet.

### Confirmed
- The low frame limits with XeSS FG from 1.4.1 work on an Intel Arc 140V: 90 at 3x held for more than
  half an hour.

Thanks to Krizzel87 for the logs from the Intel Arc.

## [1.4.1] - 2026-12-30

### Changed
- "Neural Rendering (DLSS 5)" is shown on every GeForce RTX card NVIDIA's `nvngx_dlssnr.dll` supports.
  That is still only RTX 50 with the file in this version; a newer file from NVIDIA with RTX 40 support
  needs no change of the mod.

### Fixed
- XeSS FG on Intel Arc: a low "XeLL Frame Limit" was not always reached (72 at 3x gave 60, 90 at 3x
  sometimes 73, for example). When the limit means fewer than 50 rendered frames per second, the mod now
  limits the frame rate itself instead of XeLL. Not tested on an Arc yet.
- The FPS overlay was drawn twice, in two sizes, when the game stretches its picture to the screen.

### Known issues
- With OptiScaler installed the game can crash when OptiScaler's own menu is opened (Insert). Everything
  else works. `OverlayMenu=false` in `OptiScaler.ini` switches that menu off.

Thanks to Krizzel87 for measuring the frame limits on Intel Arc and for the pictures, and to Bammerli13
for the OptiScaler log.

## [1.4.0] - 2026-12-30

### Added
- DLSS 5 Neural Rendering: an NVIDIA AI model that reworks light, shading and surfaces of the finished
  picture. New row "Neural Rendering (DLSS 5)" in Settings > Graphics on GeForce RTX 50, off by default,
  with rows for Intensity, Structure, Tone, Auto Mask, Character and Model while it is on. It works
  with every anti-aliasing mode and upscaler, with or without frame generation, and does not touch the
  HUD. It costs about 3 - 4 ms per frame at 2560x1440 on an RTX 5080. Tested in the game with HDR off;
  with HDR on only outside the game so far.
- `ens-fg.log` says why the HUD is not separated with HDR on.

### Fixed
- FSR FG did not start on Intel Arc: Intel's driver refuses the very large descriptor pool AMD's library
  asks for. The mod asks for a smaller one then. Not yet confirmed on an Arc card.

### Changed
- The download is much larger (about 264 MB instead of 79 MB): NVIDIA's file for Neural Rendering,
  `nvngx_dlssnr.dll`, has 266 MB. Deleting it from the mod folder only removes this feature.

Thanks to Krizzel87 for the logs from the Intel Arc.

## [1.3.2] - 2026-12-30

### Fixed
- OptiScaler together with Kiln: the mod was loaded, but did nothing (no menu rows, no new `ens-fg.log`).
  The likely cause is that OptiScaler loads Windows' `vulkan-1.dll` before the mod and the game then uses
  that one. The game gets the mod in that case now. Not yet confirmed with OptiScaler itself: reports are
  welcome.
- XeSS FG on Intel Arc: the frame rate stayed below the "XeLL Frame Limit". Only what the game sends to
  its main graphics queue counts as the start of a frame now, which should fix it. Not yet confirmed on
  an Arc card.
- FSR FG: when the graphics driver refuses one of its shaders, the mod goes on without FSR FG. The game
  could crash.

### Changed
- The "XeSS FG Unlocker" switch is no longer shown on Intel cards. MFG-Unlocker does not support them, so
  5x and 6x, announced for Intel Arc in 1.3.1, do not work there. XeSS FG 2x - 4x work on Intel Arc as
  before, without the unlocker.

### Added
- `xefg_ui=0` in `ens-fg.ini`: XeSS FG also interpolates the HUD (smoother map markers, but menus can
  smear).
- "48 FPS" in the "XeLL Frame Limit" row.
- `ens-fg.log` says more when FSR FG does not start, when the HUD is not separated in SDR, and about the
  XeLL frame limit.

Thanks to Krizzel87 for the tests on Intel Arc and the ideas for the frame limit, `xefg_ui` and 48 FPS.

## [1.3.1] - 2026-12-29

### Changed
- The experimental "XeSS FG Unlocker" switch is now shown on every graphics card, not only on GeForce
  RTX: XeSS FG 3x - 6x on AMD, 5x and 6x on Intel Arc (2x - 4x work there without it). Still off by
  default. It is not tested on AMD and Intel cards: it can fail or make the graphics driver reset.
  Reports with `ens-fg.log` are welcome.

## [1.3.0] - 2026-12-29

### Added
- Intel XeSS Frame Generation as a third choice in Settings > Graphics > Frame Generation. It can be
  switched to and from DLSS FG and FSR FG at any time, without a restart. 2x on NVIDIA and AMD, 2x - 4x
  on Intel Arc. It uses Intel's XeLL for low latency, with a menu row "XeLL Frame Limit" of its own.
  Thanks to Krizzel87, who wrote it.
- Experimental: "XeSS FG Unlocker" switch, only shown with XeSS FG selected on a GeForce RTX card: XeSS
  FG 3x - 6x. Off by default. It uses MFG-Unlocker 1.8.1 by dashdogy, which is included. If a mode does
  not work, XeSS FG goes back to 2x.

### Fixed
- DLSS FG: lists in the settings left traces when scrolling, at every multiplier.
- FSR FG: the game could crash when the window size changed.
- FSR FG: the game could freeze when its window was dragged to another screen.
- FSR FG: the game could freeze while another program with FSR frame generation was running.
- SDR: after a change of the window size, frame generation could be given a wrong picture as the one
  without the UI.
- When the graphics driver stops with an error while the window or the frame generation changes, the
  mod passes the error on to the game. It used to go on, and the game crashed inside the driver.
- `dlssg=0` in `ens-fg.ini` switched off all frame generation and the hotkeys, not only DLSS FG.
- A DLSS version older than the mod's, chosen with DLSS Swapper, was replaced again by the next update
  of this mod. (After this update: choose another version, start the game once, then choose yours again.)
- With `frame_generation=0` or `dlssg=0`, quitting twice within 15 seconds of the start counted as crashes.
- When NVIDIA Streamline refuses to switch DLSS FG on, it is asked once a second instead of every
  frame. After too many errors the F9 / F10 keys and the game's own Reflex setting keep working.

## [1.2.5] - 2026-12-28

### Fixed
- RTX 20 / 30 / 40: the game could crash at start-up, at random, also with the DLSS FG Unlocker switched
  off (since 1.2.3). The mod asked Windows' Vulkan loader about a Vulkan instance the game had already
  destroyed, and the loader then ended the game.

After such a crash the mod switches the DLSS FG Unlocker off. If yours is off and you did not do that,
set it to On again in Settings > Graphics and restart the game.

Thanks to itasli for finding and fixing this.

## [1.2.4] - 2026-12-25

### Fixed
- DLSS FG: the game froze for up to 0.3 seconds when closing the map in your base with The Worst Map
  Mod installed. That mod takes a photo of the base from high above while the map is open, and DLSS FG
  was switched off for it and had to load again. It now keeps running. When it does pause (menus,
  loading), it stays loaded; it is unloaded when you switch it off or to FSR FG.
- DLSS FG and FSR FG: when the camera jumps to another place, the frames before and after the jump are
  no longer blended.
- DLSS FG: Reflex did not stay on after the resolution, VSync, HDR or frame generation type changed.
- DLSS FG Unlocker: going quickly from 3x or higher back to 2x could limit it to 2x until restart. An
  open menu can no longer make its check fail either.
- DLSS Preset "Auto" picked the RTX 20 / 30 preset on RTX 40 / 50 cards when DLSS FG was not available
  (for example with Windows' GPU scheduling off).
- HDR: no extra work on the graphics card any more while frame generation is Off.
- FSR FG: no repeated stutter when video memory is full.
- `ens-fg.ini` saved in another text encoding was ignored and could lose its settings.
- A DLSS version chosen with DLSS Swapper is tried again at the next start if copying it failed.
- `slDLSSGSetOptions` "off" is not sent every frame any more when Streamline refuses it.

### Changed
- `ens-fg.log` explains more by itself: why frame generation paused and what coming back cost, camera
  jumps, long frames, the game version, other DLLs in the game with their versions, and a summary.
- Your Windows user name is no longer written to `ens-fg.log`. A log over 2 MB is moved to
  `ens-fg.old.log` when the game starts.
- Long lists that only matter for development are written with `verbose=1` only.

## [1.2.3] - 2026-12-23

### Added
- Experimental: "DLSS FG Unlocker" switch in Settings > Graphics, only shown on GeForce RTX 20, 30
  and 40 cards. It is off by default and works at once, without a restart.
  - RTX 20 / 30: DLSS Frame Generation, 2x - 6x.
  - RTX 40: 3x - 6x (2x works without it, as before).
  - Tested on an RTX 3060 Ti at 2x - 6x. RTX 20 and RTX 40 are not tested yet.
- It uses MFG-Unlocker 1.8.1 by dashdogy, which is included. There is nothing to install. On RTX 20,
  30 and 40 it is loaded when the game starts, but unlocks nothing until you switch it on.
  `mfg_unlocker=0` in `ens-fg.ini` prevents loading it at all.
- Nothing changes on RTX 50, AMD, Intel and GTX cards: it is never loaded there.
- The mod checks that generated frames really appear. If a mode above 2x does not work, it goes
  back to 2x. If RTX 20 / 30 show none at all, DLSS FG is switched off.
- If the game crashes at start-up or while DLSS FG switches on with the unlocker, it is not loaded
  again until you switch it on in the menu.

Thanks to Miuzarte for the integration and the RTX 30 testing.

## [1.2.2] - 2026-12-17

### Fixed
- With HDR off (SDR), the HUD and text of generated frames flickered or smeared, with both
  DLSS FG and FSR FG. In SDR the game draws its UI straight onto the swap-chain image, so
  frame generation got no frame without the HUD and moved the HUD with the scene. The mod
  now copies the finished scene before the game's first UI pass each frame and hands it to
  DLSS FG and FSR FG as the HUD-less frame, as it already did with HDR on.
- Switching HDR on or off in the game's settings now switches the HUD separation along with
  it (HDR: composite replay, SDR: copy before the UI). FSR FG re-creates its swap chain with
  the matching HUD-less format. If the copy cannot be made (unusual swap-chain sizes, another
  tool changing the passes) that frame has no HUD-less image and ens-fg.log says why; the
  game keeps running.

## [1.2.1] - 2026-12-15

Works together with other mods that hook the same game code or Vulkan, and with game update
2026-12-15 (build 27410447).

### Fixed
- Frame generation was on but did not generate frames when another mod hooks the same game
  call (reported with The Worst Map Mod, which hooks the game's upscaler call too). The mod
  refused to hook a call another mod had already redirected, so it got no frame data. It now
  follows the other mod's jump to its code and calls through it, so both mods work. This
  applies to every game call the mod hooks (camera, frame data, the settings menu rows and the
  DLSS preset calls). The other mod's DLL is kept loaded so the code the mod calls cannot go
  away. Only jumps to code inside a loaded DLL are followed; anything else stays untouched
  (that feature stays off and ens-fg.log says why).
- On game build 27410447 the DLSS preset feature stayed off ("crosses a cache line;
  refusing"): the update moved one call so it can no longer be changed in one step. The mod
  now changes it before the game can run that code (before the game creates its Vulkan
  device); everywhere else it keeps the one-step change.
- The HUD of generated frames could flicker when the game's HUD image was missed for a single
  frame: the mod then switched the HUD images off for that frame and on again. A single missed
  frame now keeps the HUD images; they are switched off only after 3 frames in a row.
- HUD separation (HDR) is safer next to other mods and overlays that record their own compute
  work: the mod keeps track of the game's composite pass per command buffer, forgets a pass
  another tool changes with a descriptor copy or template, and only repeats the pass when its
  descriptor layout is exactly the game's (else that frame keeps the HUD in the image and
  ens-fg.log says why). Creating the hud-less image is retried a few times (for example when
  video memory is short while loading) instead of switching HUD separation off for the
  session at once.
- Other mods and overlays that create their own Vulkan swap chain, window or device are left
  alone: frame generation, the swap-chain fixes and the clean-up at device destruction only
  act on the game's own window and device. A second device used to reset the mod's device
  state.
- Kiln and other tools that hook this mod's Vulkan exports: only calls coming from the tool that
  did the hooking count as the game's own calls (before, any other DLL did). A tool that hooks
  the exports after the game started is noted in ens-fg.log.
- DLSS Preset: when another tool (such as Kiln's own DLSS preset setting) keeps overriding the
  preset, the mod stops re-creating DLSS after one try instead of re-creating it again and
  again. With Kiln's DLSS preset setting on, the row says that Kiln's setting is in charge.
- The game's VSync setting is only read and changed when its memory is really there.
- Hotkeys (F10, F9) no longer fire while Shift, Ctrl or Alt is held, so other tools' shortcuts
  with the same key do not switch frame generation or the overlay.
- DLSS Swapper and similar tools: a DLSS DLL swapped in the game folder (also to an older
  version) is now used, recorded in ngx-sync.txt; before, only a newer one was taken.
- Crash guard: one session that ended early (a crash, also of another mod, or the game closed by
  force) no longer turns the mod off for the next start; two in a row do (for one start).
- A Vulkan function that another layer hands back and that is one of this mod's own is never
  wrapped a second time (that could loop).

### Added
- Hook watch: every 2 seconds the mod checks that its game hooks are still in place. If a mod
  loaded later hooks the same call and no longer calls through to this mod, or another mod
  removes its hook by restoring the game's call, the mod hooks that call again in front of it
  (at most 3 times per call). Taking a call back is only done where it cannot loop between two
  mods: if the other mod does call back into this mod, that inner call goes straight to the
  game. Calls are only taken back while the game is rendering, so a menu or loading screen
  never counts as "bypassed". Everything is logged with "HOOK WATCH:".
- ens-fg.log names other DLLs that resolve Vulkan through this mod's vulkan-1.dll (other mods,
  overlays), once each.
- fg_hud_tags=0 in ens-fg.ini gives frame generation no separate HUD image (for a mod whose
  on-screen UI flickers with frame generation on).

## [1.2.0] - 2026-12-14

Kiln support.

### Added
- Works next to Kiln (the mod framework and launcher for Enshrouded) with Kiln's in-game
  overlay on: Kiln's menu and Kiln HUD mods are drawn, and frame generation works as without
  Kiln. Before, Kiln's overlay hooked this mod's Vulkan entry points and frame generation (and
  its menu rows) silently stayed off. When the mod finds its entry points hooked by another
  tool, it now gives NVIDIA Streamline, NGX and AMD FidelityFX separate entry points that lead
  straight to Windows' Vulkan loader, and keeps the hooked ones for the game, so the tool
  sits in front of frame generation. If that cannot be set up, the mod stays off for the
  session and ens-fg.log says why. This also works when Kiln has already hooked the game's
  GetProcAddress import itself (Kiln's assets service does): the mod passes every lookup that
  is not one of its own exports on to Kiln's hook.
- A second release zip, EnshroudedFrameGen-<version>-kiln.zip, for the Kiln launcher (drop it
  onto the launcher). It carries a native.json, so Kiln loads the mod itself, lists it as one
  mod and can switch it per profile. The mod finds its files next to its own DLL, so it also
  runs from Kiln's library.
- A manual install can be taken into Kiln: Mods\EnshroudedFrameGen now carries a native.json
  and its own copy of vulkan-1.dll (never loaded by the game), so "Add" in Kiln's list of mods
  found in the game folder takes it in as one mod instead of one mod per DLL.
- If two copies of the mod are loaded into the game at once, only the one the game uses runs;
  the other stays a pass-through.

### Changed
- The release has two zips: the usual one for the game folder and the Kiln one.
- The "DLSS Model" row is now called "DLSS Preset": J / K / L / M are NVIDIA's DLSS presets,
  which pick the model. The setting dlss_model_menu is now dlss_preset_menu; an existing
  dlss_model_menu=0 is carried over.

## [1.1.5] - 2026-12-14

DLSS FG fixes (from a review against NVIDIA's Streamline DLSS-G programming guide and
checklists).

### Fixed
- DLSS FG is now switched off as soon as the driver reports that the swap-chain no longer fits
  the window (resize, minimise, fullscreen change), before the game re-creates it, as NVIDIA's
  guide asks. Before, it was only switched off during the re-creation itself.
- DLSS FG is switched off (for about 10 seconds, then tried again) when Streamline reports an
  error state or the window is below DLSS-G's minimum size. Before, the state was only logged.
- Frame-generation inputs could fall one frame behind for good after a single frame with two
  upscaler calls (previous frame's camera with this frame's depth and motion vectors: smearing).
  Each present now uses its own frame's input.
- The HUD-less and UI images are set to "none" for frames where they were not prepared,
  so Streamline never reads an older UI image. Menu detection is switched on and off with them.
- The UI image is left out for a frame if its size does not match the window (frames around a
  resize), instead of letting Streamline read past its edge.
- A thread waiting for the frame lock while the game shut Streamline down could still call into
  Streamline afterwards.
- Switching from FSR FG to DLSS FG turned DLSS-G on for one frame while the FidelityFX
  swap-chain was still in use (Streamline warned about a repeated options call). DLSS-G now
  waits for its own swap-chain.

## [1.1.4] - 2026-12-14

FSR FG fixes (from a review against the FidelityFX SDK 2.4.0 sources).

### Fixed
- If FidelityFX failed partway through creating its swap-chain, its real swap-chain was
  destroyed before the fallback swap-chain was created, which could leave the window blocked
  (frozen picture). It is now kept and handed over to the fallback.
- Frame-generation inputs (depth, motion vectors) queued for a later frame are dropped when the
  game destroys those images, for example on a render scale or quality change. Before, a
  leftover could hand FidelityFX or Streamline an image that no longer existed.
- FidelityFX's "surface lost" from acquire is passed to the game as "out of date", which the
  game handles by re-creating its swap-chain.
- The game's per-swap-chain present results are now filled in with FSR FG (FidelityFX leaves
  them untouched).

### Added
- The log shows once which present extensions the game passes and FidelityFX does not take,
  and how often frame generation switched on and off (each switch makes FidelityFX wait for
  the GPU).

## [1.1.3] - 2026-12-14

Swap-chain safety (from a full review of how the mod creates, replaces and destroys
swap-chains, compared with the Vulkan rules).

### Fixed
- A swap-chain could be destroyed twice after Streamline hid a failed create: the handle the
  game passed in was not cleared first, so a leftover value could be taken for a new swap-chain.
  The output is now cleared before every create, and a swap-chain whose real swap-chain is
  already gone is never destroyed again.
- Drivers reuse swap-chain handle values. A new swap-chain with the value of one the mod had
  destroyed earlier could have its later destroy ignored, which kept the window blocked. The
  mod now forgets old entries when a handle value comes back, and checks FidelityFX swap-chains
  first.
- The game could use a swap-chain the mod had already destroyed for it (acquire, present, image
  list, or as oldSwapchain of the next create). Such calls now return "out of date" (the game
  re-creates its swap-chain) instead of reaching the driver.
- A retry of a failed swap-chain create named the old swap-chain a second time, which Vulkan
  forbids (the failed create had already retired it).
- On a re-create while FSR FG was on, the mod waited for the GPU while FidelityFX's own threads
  were still presenting. FidelityFX is now stopped first.
- A held-back swap-chain is only handed over to a new swap-chain of the same window.
- Swap-chain bookkeeping is cleared when the game destroys its device, and a missing destroy
  function can no longer be called.

## [1.1.2] - 2026-12-14

### Fixed
- DLSS FG and FSR FG generated no frames when the game's Render Scale was below 100 %
  (issue #1). The mod now recognises the game's main view by its aspect ratio instead of
  requiring it to be exactly the window size.
- Switching from DLSS FG to FSR FG could freeze the game in HDR. FidelityFX refused the game's
  swap-chain when the game listed its present modes before its Reflex settings, and the fallback
  then left the window blocked. FidelityFX now gets the swap-chain without the game's extensions,
  and a failed switch falls back without blocking the window.
- Switching between fullscreen and windowed (or any other swap-chain re-creation) while FSR FG
  was on could make the game lag and glitch until restart: the old FidelityFX swap-chain was
  destroyed before the new one was created, and the window stayed blocked. The new swap-chain
  now takes the window over from the old one, as with DLSS FG.
- With FSR FG, fullscreen at a resolution below the screen's showed the picture small in the
  top-left corner instead of scaled to the screen. The game's scaling request now reaches the
  driver again.
- A crash when the game re-created its swap-chain with DLSS FG on and the driver refused it:
  Streamline still reported success, and the game crashed on the unusable swap-chain (inside
  the Steam overlay). Such a swap-chain is now discarded and created again, or the failure is
  reported to the game, which handles it.
- A freeze (or the crash above) when the fullscreen resolution went from a lower resolution back
  to the screen's own one with FG on: the driver refused the new swap-chain because the old one
  used present scaling and the new one did not. The new swap-chain now keeps the old scaling
  setting, which changes nothing on screen at the screen's own size.

### Added
- The log now says when an upscaler call is ignored as not the main view, and shows the
  main view's output size and render scale.
- Swap-chain diagnostics: a full state snapshot (`SWAPCHAIN STATE`) at every switch between
  DLSS FG and FSR FG and whenever a swap-chain is refused, error names for failed creates, and
  repeated failures are summarised instead of flooding the log.

## [1.1.1] - 2026-12-11

### Changed
- While frame generation is on, the game's NVIDIA Reflex setting only offers On and On + Boost,
  because Reflex is always on then. If you had it Off, it goes back to Off when you turn
  frame generation off.

## [1.1.0] - 2026-12-11

Support for the December 2026 Enshrouded update (Steam build 27234833). The previous game
version (build 25988036) keeps working.

### Fixed
- The game did not start with the mod after the update: it hung while switching to HDR,
  because it now deletes its swap-chain before creating the new one.
- Frame generation, the menu rows and the DLSS Model row were off after the update.
- FSR FG could not start on the new game version (the game's new Reflex support got in the
  way).
- Switching from DLSS FG to FSR FG could still freeze the picture (about one switch in seven;
  the sound kept playing).
- The game crashed every time you quit it, after it had already shut down. This also happened
  in earlier versions of the mod.
- The FPS overlay used up a little more graphics memory every frame while it was shown. This
  also happened in earlier versions of the mod.

### Changed
- The game now has its own NVIDIA Reflex setting. The mod leaves it alone, except while frame
  generation is on: Reflex is then always on, even if the setting says Off. Your Boost choice
  and the game's FPS limit still apply.
- When DLSS FG is switched off again, VSync goes back to exactly the option you had (the
  update added a third one).

## [1.0.1] - 2026-12-09

### Fixed
- Switching between DLSS FG and FSR FG could freeze the game (picture frozen, sound still
  running): the new swap-chain was refused because the window was still in use. The mod now
  keeps track of the swap-chains Streamline and FidelityFX create, and before a switch it
  destroys any that would still hold the window. If that happens, ens-fg.log says what it
  destroyed.

## [1.0.0] - 2026-12-09

First release.

- Frame Generation row in Settings > Graphics: Off / DLSS FG (2xâ€“6x) / FSR FG (AMD
  FidelityFX, 2x).
- DLSS Model row: Auto / M / L / K / J, applied instantly.
- FPS overlay (F9), frame generation hotkey (F10).
- HUD stays sharp in generated frames with HDR on.
