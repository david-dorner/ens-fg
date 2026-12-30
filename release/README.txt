EnshroudedFrameGen @VERSION@
========================
https://github.com/david-dorner/ens-fg

Adds to Enshrouded:
  * Frame Generation: Off / DLSS FG (NVIDIA, 2x - 6x) / FSR FG (AMD FidelityFX, 2x) /
    XeSS FG (Intel, 2x; 2x - 4x on Arc)
  * Neural Rendering (DLSS 5): an NVIDIA AI model reworks light, shading and surfaces of
    the picture (RTX 50)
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
  * XeSS FG: a graphics card with Direct3D 12.
      GeForce RTX: 2x; 3x - 6x with the experimental unlocker (see below)
      Intel Arc:   2x - 4x
      AMD:         2x; 3x - 6x with the experimental unlocker (untested)
  * Neural Rendering: GeForce RTX 50 series and a recent NVIDIA driver.
  * DLSS Preset: an NVIDIA RTX card with DLSS or DLAA selected in the game.

Tested on: GeForce RTX 5080 (DLSS FG, FSR FG, XeSS FG, Neural Rendering with HDR off); the
DLSS FG Unlocker on an RTX 3060 Ti at 2x - 6x; XeSS FG by its author on an Intel Arc 140V.
RTX 20, RTX 40 and AMD cards are untested. If anything the mod needs does not start, it
turns itself off and the game runs normally.


Install
-------
1. Close Enshrouded.
2. Open the game folder, the folder that contains enshrouded.exe.
   Steam: right-click Enshrouded > Manage > Browse local files.
3. Extract the whole zip into that folder. Afterwards it must look like this:
     enshrouded.exe
     vulkan-1.dll                     <- from the zip, next to enshrouded.exe
     Mods\EnshroudedFrameGen\         <- from the zip: NVIDIA / AMD / Intel /
                                         MFG-Unlocker DLLs,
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
  * "Frame Generation" (directly above Anti-Aliasing): Off / DLSS FG / FSR FG /
    XeSS FG.
    Only what your graphics card supports is listed. Switching takes a moment (the screen
    may go black or flash once).
  * "Frame Generation Mode" (shown below it with DLSS FG or XeSS FG): 2x ... 6x, only
    the multipliers your card supports.
  * VSync: DLSS FG on Vulkan does not support VSync, so while DLSS FG is selected the
    mod switches VSync off and greys it out. It is switched back on when you leave
    DLSS FG. FSR FG and XeSS FG keep your VSync setting.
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
  F10  frame generation on / off (back to the last choice)
  F9   FPS overlay on / off ("60/240" = 60 frames rendered, 240 shown per second)
Change them in Mods\EnshroudedFrameGen\ens-fg.ini (fg_hotkey, overlay_hotkey; hex
virtual-key codes, e.g. 79 = F10). With Shift, Ctrl or Alt held they do nothing.

Latency: while frame generation is on, NVIDIA Reflex is always on, so the game's Reflex
setting only offers On and On + Boost then; the game's FPS limit still applies. XeSS FG uses
Intel's XeLL instead of Reflex and has its own "XeLL Frame Limit" row. With frame
generation off, the setting works as usual (after XeSS FG: from the next start of the game
or once DLSS FG or FSR FG was used; the FPS limit applies). On game versions without that setting the mod
switches Reflex on by itself.
fg_reflex=0 in ens-fg.ini keeps the mod away from Reflex.

HUD: the HUD stays sharp in generated frames, with HDR on and with
HDR off. You can switch HDR in the game's settings at any time. If another mod's on-screen
UI flickers with frame generation on, try fg_hud_tags=0 in ens-fg.ini.

Neural Rendering (DLSS 5)
-------------------------
On GeForce RTX 50 cards Settings > Graphics has the row "Neural Rendering (DLSS 5)". It is off by
default. An NVIDIA AI model then reworks light, shading and surfaces of the finished picture. It works
with every anti-aliasing mode / upscaler, with or without frame generation, and leaves the HUD alone.
It takes about 3 - 4 ms per frame at 2560x1440 on an RTX 5080, so the frame rate drops. While it is on,
these rows appear; changes apply at once:
  NR Intensity   how much of the reworked picture is shown (default 100 %)
  NR Structure   shapes and surface detail (default 70 %)
  NR Tone        light and contrast (default 30 %)
  NR Auto Mask   characters are recognised and get their own strength (default On)
  NR Character   how strongly characters are reworked (default 50 %)
  NR Model       three looks made by NVIDIA (default Model A)
In ens-fg.ini (nr_intensity, nr_structure, ...) any value from 0 to 100 works.
It needs nvngx_dlssnr.dll (266 MB) in the mod folder. If you do not want it, you can delete that file.


RTX 20 / 30 / 40: DLSS FG Unlocker (experimental)
-------------------------------------------------
On these cards Settings > Graphics has one more row: "DLSS FG Unlocker (Experimental)". It is
off by default. Set it to On and more options appear, without a restart:
  RTX 20 / 30: "DLSS FG" appears under Frame Generation, 2x - 6x
  RTX 40:      3x - 6x appear under Frame Generation Mode (2x works without the unlocker)
Higher modes cost more on older cards; start with 2x.

It uses MFG-Unlocker 1.8.1 (by dashdogy), which is in the mod folder. On RTX 20 / 30 / 40 it is
loaded when the game starts, but unlocks nothing while the row is Off. On other cards, or in a
PC that also has an RTX 50, it is not loaded for DLSS FG. To never load it on your card either, set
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


XeSS FG Unlocker (experimental)
-------------------------------
With XeSS FG selected, Settings > Graphics has the row "XeSS FG Unlocker (Experimental)". It is off by
default. Set it to On and Frame Generation Mode offers up to 6x for XeSS FG after a few seconds; the
picture stands still for a moment then. It uses the same MFGUnlocker.dll and
only loads it when the row is On and XeSS FG is selected. Intel cards do not have the row: the
unlocker does not support them, and Intel Arc does 2x - 4x by itself.
  * It is not tested on AMD cards. There it can fail or make the graphics driver reset (black
    screen for some seconds, the game closes). Please report how it went, with ens-fg.log.
  * If a mode does not show all its frames, XeSS FG goes back to 2x until you switch the row off and on.
    With the row off, XeSS FG does 2x.
  * If the game crashes with it, the row is Off at the next start.
  * With it on, the frame limit of RivaTuner (RTSS) does not count the generated frames of XeSS FG.
    Use the "XeLL Frame Limit" row instead; it counts them.
  * RTX 20 / 30 / 40: after a crash with the DLSS FG Unlocker this row is missing until "DLSS FG
    Unlocker" is set to On and the game is restarted.


Settings file
-------------
Mods\EnshroudedFrameGen\ens-fg.ini is created on the first start; every setting has a
comment above it. The menu and hotkeys write to it. Useful ones:
  enabled=0           the whole mod off (the game runs as without it)
  fsr=0               no FSR FG; the AMD DLLs are never loaded
  xess_fg_unlocker=0  no XeSS FG above what the card does by itself
  xess=0              no XeSS FG; its DLLs are never loaded
  xefg_ui=0           XeSS FG also interpolates the HUD: smoother map markers, but menus can smear
  dlssg=0             no DLSS FG
  neural_rendering=0  no Neural Rendering
  mfg_unlocker=0      never load the DLSS FG Unlocker (RTX 20 / 30 / 40)
  dlss_preset_menu=0  no DLSS Preset row; DLSS is left untouched
  fg_hud_tags=0       no separate HUD image for frame generation
  verbose=1           detailed logs for troubleshooting


Uninstall
---------
Delete the folder Mods\EnshroudedFrameGen and vulkan-1.dll next to enshrouded.exe (and the
folder MFG-Unlocker there, if it exists).
With Kiln: remove the mod in the Kiln launcher.
(Without the folder the leftover vulkan-1.dll only passes everything on to Windows'
Vulkan loader and writes nothing.)


Troubleshooting
---------------
  * Logs: Mods\EnshroudedFrameGen\ens-fg.log (the mod) and sl.log (NVIDIA Streamline);
    with Kiln, in the mod's folder in Kiln's library. An unlocker that was
    loaded writes its own log into the folder MFG-Unlocker next to enshrouded.exe.
  * If anything the mod needs is missing or fails to start, it turns itself off and the
    game runs as without it.
  * Crash guard: if two sessions in a row ended within 15 seconds of the game starting its
    graphics (a crash, or the game closed by force), the next start runs without the mod
    once and leaves the note file ens-fg.crashed in the mod folder
    (ignore_crash_guard=1 disables this).
  * Other mods: the mod works next to mods that hook the same game code (it calls through
    them) and logs them in ens-fg.log ("chained after another mod's hook", "HOOK WATCH:").
  * DLSS Swapper: a DLSS DLL swapped in the game folder is used from the next start and
    stays in use after updates of this mod, also when the original is put back or a game update
    replaced it. For the mod's DLSS: delete ngx-sync.txt in the mod folder, extract the zip again.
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
  * RTX 20 / 30: DLSS FG turned itself off: ens-fg.log has a line "MFG: 2x did not work"
    with the last count. To try again, set "DLSS FG Unlocker" to Off and then to On, no
    restart needed. For a report keep ens-fg.log, sl.log and the RTXMFG logs.


Credits / licenses
------------------
XeSS FG was written by Krizzel87 (ensxefg_bridge.dll). Thanks to Miuzarte for the
integration of MFG-Unlocker and the RTX 30 testing, and to itasli for a crash fix.

This mod uses NVIDIA DLSS (Super Resolution, Frame Generation and Neural Rendering), NVIDIA Streamline,
AMD FidelityFX Frame Generation, Intel XeSS Frame Generation, and the optional
MFG-Unlocker v1.8.1. The NVIDIA, AMD and Intel files in Mods\EnshroudedFrameGen are
unmodified, signed releases (Streamline SDK 2.14.16, DLSS SDK 310.9.16, nvngx_dlssnr.dll
310.9.16 from RTX Remix 1.6.1, FidelityFX SDK 2.4.0, libxess_fg 1.3.1, libxell 1.3.2). MFGUnlocker.dll is a derivative of
the official v1.8.1 release with its optional overlay disabled by one three-byte patch.
It is not Authenticode-signed; the official release zip/DLL and the integration copy are
pinned by SHA-256 in the build and checked again at startup before the DLL is loaded. Its
MIT licence and third-party notice are included. See Mods\EnshroudedFrameGen\licenses.

The mod's own code is MIT-licensed. The upstream source is
https://github.com/david-dorner/ens-fg; MFG-Unlocker is
https://github.com/dashdogy/MFG-Unlocker.

This mod is not affiliated with, sponsored or endorsed by Keen Games, NVIDIA, AMD or Intel.
NVIDIA, GeForce RTX, DLSS, Reflex and Streamline are trademarks of NVIDIA Corporation.
AMD, FidelityFX and FSR are trademarks of Advanced Micro Devices, Inc.
Intel, Arc and XeSS are trademarks of Intel Corporation.
