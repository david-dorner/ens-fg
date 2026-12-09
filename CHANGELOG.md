# Changelog

Each release on GitHub uses the section of its version below as its release notes
(`.github/workflows/build.yml`). Add a section before tagging a release.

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
