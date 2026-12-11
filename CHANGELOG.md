# Changelog

Each release on GitHub uses the section of its version below as its release notes
(`.github/workflows/build.yml`). Add a section before tagging a release.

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

- Frame Generation row in Settings > Graphics: Off / DLSS FG (2x–6x) / FSR FG (AMD
  FidelityFX, 2x).
- DLSS Model row: Auto / M / L / K / J, applied instantly.
- FPS overlay (F9), frame generation hotkey (F10).
- HUD stays sharp in generated frames with HDR on.
