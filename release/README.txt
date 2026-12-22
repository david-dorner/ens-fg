EnshroudedFrameGen 1.2.3
========================
https://github.com/david-dorner/ens-fg

Adds to Enshrouded:
  * Frame Generation: Off / DLSS FG (NVIDIA, 2x - 6x) / FSR FG (AMD FidelityFX, 2x)
  * DLSS Preset selection: Auto / M / L / K / J, applied instantly
  * FPS overlay (top left): "game fps / shown fps", updated every second

Frame generation works with whatever anti-aliasing / upscaler you pick in the game.
Made for Enshrouded Steam builds 27234833 and 25988036 (see "Game updates" below).


Requirements
------------
  * Windows 10 / 11.
  * DLSS FG: an NVIDIA GeForce RTX card and a recent NVIDIA driver.
      RTX 50 series: 2x - 6x
      RTX 40 series: 2x; 3x - 6x with the experimental unlocker (see below)
      RTX 20 / 30 series: 2x - 6x with the experimental unlocker (see below)
  * FSR FG: a graphics card with a Vulkan driver (it runs on the GPU like any shader).
  * DLSS Preset: an NVIDIA RTX card with DLSS or DLAA selected in the game.

Tested on: GeForce RTX 5080; an earlier version of the unlocker on an RTX 3060 Ti at 2x. RTX 20
and RTX 40 are untested. AMD and Intel graphics cards are untested; on them the mod either
offers FSR FG or, if anything it needs does not start, turns itself off and the game runs
normally.


Install
-------
1. Close Enshrouded.
2. Open the game folder, the folder that contains enshrouded.exe.
   Steam: right-click Enshrouded > Manage > Browse local files.
3. Extract the whole zip into that folder. Afterwards it must look like this:
     enshrouded.exe
     vulkan-1.dll                     <- from the zip, next to enshrouded.exe
     Mods\EnshroudedFrameGen\         <- from the zip: NVIDIA / AMD / MFG-Unlocker DLLs,
                                         licenses, this README; settings and logs appear here
4. Start the game.

No game file is changed. DLSS (version 310.9.16) is loaded from the mod folder; if the
game itself ever ships a newer DLSS, the newer one is used.

Mods\EnshroudedFrameGen also holds native.json and a second vulkan-1.dll. They are only
for the Kiln launcher (below); the game never loads that copy.

Install with Kiln
-----------------
If you manage your mods with the Kiln launcher, use EnshroudedFrameGen-<version>-kiln.zip
(from the same release) instead of the steps above: drop it onto the Kiln launcher. Kiln
then loads the mod for you and can switch it on and off per profile; nothing goes into the
game folder. Settings and logs are in the mod's folder inside Kiln's library.

Already installed by hand? The manual install keeps working with Kiln as it is. Kiln also
lists it among the mods it found in the game folder: "Add" there takes it into Kiln as one
mod. From then on Kiln's copy runs (with its own settings file) and the files in the game
folder are no longer used: delete vulkan-1.dll and Mods\EnshroudedFrameGen there.

Kiln's in-game menu (Insert) and Kiln HUD mods keep working next to frame generation, in
both cases. Kiln's own "DLSS preset" setting overrides this mod's DLSS Preset row: leave one
of the two at its default.


Use
---
Settings > Graphics:
  * "Frame Generation" (directly above Anti-Aliasing): Off / DLSS FG / FSR FG.
    Only what your graphics card supports is listed. Switching takes a moment (the screen
    may go black or flash once).
  * "Frame Generation Mode" (shown below it while DLSS FG is selected): 2x ... 6x, only
    the multipliers your card supports.
  * VSync: DLSS FG on Vulkan does not support VSync, so while DLSS FG is selected the
    mod switches VSync off and greys it out. It is switched back on when you leave
    DLSS FG. FSR FG keeps your VSync setting.
  * "DLSS Preset" (below the DLSS quality row; with DLAA below Anti-Aliasing):
      Auto - recommended: picks the preset for your card
               RTX 40 series and newer: M (L at Ultra Performance)
               RTX 20 / 30 series:      K
      M    - 2nd-gen transformer model, costs a little performance
      L    - 2nd-gen transformer model, made for Ultra Performance
      K    - 1st-gen transformer model, faster; best choice on RTX 20 / 30
      J    - like K, a little less ghosting, a little more flicker
    M and L are much slower on RTX 20 / 30 (these cards lack FP8 support).
    Changes apply immediately.

Hotkeys (only while the game window is in front):
  F10  frame generation on / off (back to the last DLSS FG / FSR FG choice)
  F9   FPS overlay on / off ("60/240" = 60 frames rendered, 240 shown per second)
Change them in Mods\EnshroudedFrameGen\ens-fg.ini (fg_hotkey, overlay_hotkey; hex
virtual-key codes, e.g. 79 = F10). With Shift, Ctrl or Alt held they do nothing.

Latency: while frame generation is on, NVIDIA Reflex is always on, so the game's Reflex
setting only offers On and On + Boost then; the game's FPS limit still applies. With frame
generation off, the setting works as usual. On game versions without that setting the mod
switches Reflex on by itself.
fg_reflex=0 in ens-fg.ini keeps the mod away from Reflex.

HUD: the HUD stays sharp in generated frames (DLSS FG and FSR FG), with HDR on and with
HDR off. You can switch HDR in the game's settings at any time. If another mod's on-screen
UI flickers with frame generation on, try fg_hud_tags=0 in ens-fg.ini.

RTX 20 / 30 / 40: DLSS FG Unlocker (experimental)
-------------------------------------------------
On these cards Settings > Graphics has one more row: "DLSS FG Unlocker (Experimental)". It is
off by default. Set it to On and more options appear, without a restart:
  RTX 20 / 30: "DLSS FG" appears under Frame Generation, 2x - 6x
  RTX 40:      3x - 6x appear under Frame Generation Mode (2x works without the unlocker)
Higher modes cost more on older cards; start with 2x.

It uses MFG-Unlocker 1.8.1 (by dashdogy), which is in the mod folder. On RTX 20 / 30 / 40 it is
loaded when the game starts, but unlocks nothing while the row is Off. On other cards, or in a
PC that also has an RTX 50, it is never loaded. To never load it on your card either, set
mfg_unlocker=0 in ens-fg.ini; the row is gone then.

  * The mod checks that generated frames really appear. If a mode above 2x shows none within 10
    seconds of play, it goes back to 2x. If RTX 20 / 30 show none at 2x either, DLSS FG is
    switched off (FSR FG stays available).
  * If the game crashes at start-up or while DLSS FG switches on, the row is Off and the
    unlocker is not loaded at the next start. To try again, set the row to On and restart.
  * Do not also install MFG-Unlocker yourself (as winmm.dll, version.dll, ...), and do not
    replace the MFGUnlocker.dll in the mod folder: only the copy from this zip is accepted. It
    is the official file with its own on-screen menu switched off.
  * MFGUnlocker.dll is not digitally signed, so an antivirus program may report it. Without
    the file the row is gone and the rest of the mod works as usual.


Settings file
-------------
Mods\EnshroudedFrameGen\ens-fg.ini is created on the first start; every setting has a
comment above it. The menu and hotkeys write to it. Useful ones:
  enabled=0           the whole mod off (the game runs as without it)
  fsr=0               no FSR FG; the AMD DLLs are never loaded
  dlssg=0             no DLSS FG
  mfg_unlocker=0      never load the DLSS FG Unlocker (RTX 20 / 30 / 40)
  dlss_preset_menu=0  no DLSS Preset row; DLSS is left untouched
  fg_hud_tags=0       no separate HUD image for frame generation
  verbose=1           detailed logs for troubleshooting


Uninstall
---------
Delete the folder Mods\EnshroudedFrameGen and vulkan-1.dll next to enshrouded.exe (and the
folder MFG-Unlocker there, on RTX 20 / 30 / 40).
With Kiln: remove the mod in the Kiln launcher.
(Without the folder the leftover vulkan-1.dll only passes everything on to Windows'
Vulkan loader and writes nothing.)


Troubleshooting
---------------
  * Logs: Mods\EnshroudedFrameGen\ens-fg.log (the mod) and sl.log (NVIDIA Streamline);
    with Kiln, in the mod's folder in Kiln's library. On RTX 20 / 30 / 40 the
    unlocker writes its own log into the folder MFG-Unlocker next to enshrouded.exe.
  * If anything the mod needs is missing or fails to start, it turns itself off and the
    game runs as without it.
  * Crash guard: if two sessions in a row ended within 15 seconds of the game starting its
    graphics (a crash, or the game closed by force), the next start runs without the mod
    once and leaves the note file ens-fg.crashed in the mod folder
    (ignore_crash_guard=1 disables this).
  * Other mods: the mod works next to mods that hook the same game code (it calls through
    them) and logs them in ens-fg.log ("chained after another mod's hook", "HOOK WATCH:").
  * DLSS Swapper: a DLSS DLL swapped in the game folder is used from the next start.
  * Game updates: the mod finds the game code it hooks by byte signatures. If an update
    changes that code, the affected feature (menu rows, frame generation, DLSS Preset)
    stays off and ens-fg.log says which one; the game itself keeps working.
  * Steam "Verify integrity of game files" may delete vulkan-1.dll; extract it again.
  * Frame Generation row missing: check ens-fg.log, e.g. for "CRASH GUARD" or a missing
    file.
  * RTX 30 option missing: first check whether ens-fg.log says the MFGUnlocker.dll file,
    version or SHA-256 was rejected, the backend was duplicate/suppressed, or slInit failed.
    If the companion loaded, check its RTXMFG-*.log for adapter verification, provider
    acceptance and startup admission, and check whether Streamline's
    slIsFeatureSupported result was 0. Do not force the menu or GPU name.
  * RTX 30 option turned itself off: ens-fg.log should have "MFG: runtime verification
    failed" with the last frames_presented value. Keep ens-fg.log, sl.log and the
    RTXMFG logs. F10 can request it again only after a new game start; the failed
    session stays locked to avoid repeatedly creating a non-working feature.


Credits / licenses
------------------
This mod uses NVIDIA DLSS (Super Resolution and Frame Generation), NVIDIA Streamline,
AMD FidelityFX Frame Generation, and the optional MFG-Unlocker v1.8.1. The NVIDIA and
AMD files in Mods\EnshroudedFrameGen are unmodified, signed releases (Streamline SDK
2.14.16, DLSS SDK 310.9.16, FidelityFX SDK 2.4.0). MFGUnlocker.dll is a derivative of
the official v1.8.1 release with its optional overlay disabled by one three-byte patch.
It is not Authenticode-signed; the official release zip/DLL and the integration copy are
pinned by SHA-256 in the build and checked again at startup before the DLL is loaded. Its
MIT licence and third-party notice are included. See Mods\EnshroudedFrameGen\licenses.

The mod's own code is MIT-licensed. The upstream source is
https://github.com/david-dorner/ens-fg; MFG-Unlocker is
https://github.com/dashdogy/MFG-Unlocker.

This mod is not affiliated with, sponsored or endorsed by Keen Games, NVIDIA or AMD.
NVIDIA, GeForce RTX, DLSS, Reflex and Streamline are trademarks of NVIDIA Corporation.
AMD, FidelityFX and FSR are trademarks of Advanced Micro Devices, Inc.
