EnshroudedFrameGen 1.1.1
========================
https://github.com/david-dorner/ens-fg

Adds to Enshrouded:
  * Frame Generation: Off / DLSS FG (2x - 6x) / FSR FG (AMD FidelityFX, 2x)
  * DLSS Model selection: Auto / M / L / K / J, applied instantly
  * FPS overlay (top left): "game fps / shown fps", updated every second

Frame generation works with whatever anti-aliasing / upscaler you pick in the game.
Made for Enshrouded Steam builds 27234833 and 25988036 (see "Game updates" below).


Requirements
------------
  * Windows 10 / 11.
  * DLSS FG: NVIDIA GeForce RTX 40 series or newer (3x - 6x: RTX 50 series) and a
    recent NVIDIA driver.
  * FSR FG: a graphics card with a Vulkan driver (it runs on the GPU like any shader).
  * DLSS Model: an NVIDIA RTX card with DLSS or DLAA selected in the game.

Tested on: GeForce RTX 5080. AMD and Intel graphics cards are untested; on them the mod
either offers FSR FG or, if anything it needs does not start, turns itself off and the
game runs normally.


Install
-------
1. Close Enshrouded.
2. Open the game folder, the folder that contains enshrouded.exe.
   Steam: right-click Enshrouded > Manage > Browse local files.
3. Extract the whole zip into that folder. Afterwards it must look like this:
     enshrouded.exe
     vulkan-1.dll                     <- from the zip, next to enshrouded.exe
     Mods\EnshroudedFrameGen\         <- from the zip: NVIDIA / AMD DLLs, licenses,
                                         this README; settings and logs appear here
4. Start the game.

No game file is changed. DLSS (version 310.9.16) is loaded from the mod folder; if the
game itself ever ships a newer DLSS, the newer one is used.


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
  * "DLSS Model" (below the DLSS quality row; with DLAA below Anti-Aliasing):
      Auto - recommended: picks the model for your card
               RTX 40 series and newer: M (L at Ultra Performance)
               RTX 20 / 30 series:      K
      M    - newest model (2nd-gen transformer), costs a little performance
      L    - newest model, made for Ultra Performance
      K    - 1st-gen transformer, faster; best choice on RTX 20 / 30
      J    - like K, a little less ghosting, a little more flicker
    M and L are much slower on RTX 20 / 30 (these cards lack FP8 support).
    Changes apply immediately.

Hotkeys (only while the game window is in front):
  F10  frame generation on / off (back to the last DLSS FG / FSR FG choice)
  F9   FPS overlay on / off ("60/240" = 60 frames rendered, 240 shown per second)
Change them in Mods\EnshroudedFrameGen\ens-fg.ini (fg_hotkey, overlay_hotkey; hex
virtual-key codes, e.g. 79 = F10).

Latency: while frame generation is on, NVIDIA Reflex is always on, so the game's Reflex
setting only offers On and On + Boost then; the game's FPS limit still applies. With frame
generation off, the setting works as usual. On game versions without that setting the mod
switches Reflex on by itself.
fg_reflex=0 in ens-fg.ini keeps the mod away from Reflex.

HUD: with HDR on, the HUD stays sharp in generated frames (DLSS FG and FSR FG). With HDR
off, the HUD is part of the image frame generation works on and can shimmer slightly
during fast movement.


Settings file
-------------
Mods\EnshroudedFrameGen\ens-fg.ini is created on the first start; every setting has a
comment above it. The menu and hotkeys write to it. Useful ones:
  enabled=0          the whole mod off (the game runs as without it)
  fsr=0              no FSR FG; the AMD DLLs are never loaded
  dlssg=0            no DLSS FG
  dlss_model_menu=0  no DLSS Model row; DLSS is left untouched
  verbose=1          detailed logs for troubleshooting


Uninstall
---------
Delete the folder Mods\EnshroudedFrameGen and vulkan-1.dll next to enshrouded.exe.
(Without the folder the leftover vulkan-1.dll only passes everything on to Windows'
Vulkan loader and writes nothing.)


Troubleshooting
---------------
  * Logs: Mods\EnshroudedFrameGen\ens-fg.log (the mod) and sl.log (NVIDIA Streamline).
  * If anything the mod needs is missing or fails to start, it turns itself off and the
    game runs as without it.
  * Crash guard: if a session with the mod ended within 15 seconds of the game starting
    its graphics, the next start runs without the mod once and leaves the note file
    ens-fg.crashed in the mod folder (ignore_crash_guard=1 disables this).
  * Game updates: the mod finds the game code it hooks by byte signatures. If an update
    changes that code, the affected feature (menu rows, frame generation, DLSS Model)
    stays off and ens-fg.log says which one; the game itself keeps working.
  * Steam "Verify integrity of game files" may delete vulkan-1.dll; extract it again.
  * Frame Generation row missing: check ens-fg.log, e.g. for "CRASH GUARD" or a missing
    file.


Credits / licenses
------------------
This mod uses NVIDIA DLSS (Super Resolution and Frame Generation) and NVIDIA Streamline,
and AMD FidelityFX Frame Generation. The NVIDIA and AMD files in Mods\EnshroudedFrameGen
are unmodified, signed releases (Streamline SDK 2.14.16, DLSS SDK 310.9.16, FidelityFX
SDK 2.4.0) distributed under their licenses: see Mods\EnshroudedFrameGen\licenses.

The mod's own code is MIT-licensed; source: https://github.com/david-dorner/ens-fg

This mod is not affiliated with, sponsored or endorsed by Keen Games, NVIDIA or AMD.
NVIDIA, GeForce RTX, DLSS, Reflex and Streamline are trademarks of NVIDIA Corporation.
AMD, FidelityFX and FSR are trademarks of Advanced Micro Devices, Inc.
