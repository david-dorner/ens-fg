# MFG-Unlocker integration copy

DLSS FG on RTX 20 / 30 and 3x - 6x on RTX 40 use the official MFG-Unlocker v1.8.1 binary from:

https://github.com/dashdogy/MFG-Unlocker/releases/download/v1.8.1/MFGUnlocker-v1.8.1.zip

The fetched file `MFGUnlocker.dll` is the unmodified official binary:

- SHA-256: `9e2173a119684b0352f3390cd762905239ffcc23ad52b1011949700c5d1e8fa7`
- file version: 1.8.1.72

The release zip is pinned separately in `tools/fetch-third-party.ps1` to
`76c935760981f9870f63d5d0295ae75d4eeb69c97ccc6bdfc32fcdfab414fd1a`.

## Why the integration copy is modified

MFG-Unlocker's optional overlay assumes the game executable or a statically imported
Streamline host. ens-fg is a separate `vulkan-1.dll` proxy, so the overlay rejects it as a
host and its resolver hooks return raw device functions to the game. That bypasses ens-fg's
device and swap-chain wrappers. It also conflicts with RTX 30's native DLSS-G path when the
proxy and MFG-Unlocker are both loaded.

The native backend does not need MFG-Unlocker's overlay, menu or XeMFG frontend. The
integration copy disables only `single_module::OverlayAllowed()` (RVA `0x11EC24`, file offset
`0x11E024` in this pinned binary):

```text
before: 40 53 48 83 EC 20 32 DB ...   (push rbx; sub rsp,20h; ...)
after:  31 C0 C3 ...                   (xor eax,eax; ret)
```

`tools/prepare-mfg-unlocker.ps1` checks the official hash and the original instruction
bytes, applies those three bytes to a new file `MFGUnlocker.integration.dll`, and verifies
the result:

- SHA-256: `043c03da539ecbbf6c85935272fce50b7c1b46d0d9de51c625dd6350d5299cdc`

The packaged file is named `MFGUnlocker.dll` so the application can load it. No other
behaviour is changed. MFG-Unlocker is MIT-licensed; its licence and third-party notice are
included in `licenses`. The patch is specific to the pinned binary and fails closed if the
official bytes differ.

At startup `src/mfg.rs` computes the SHA-256 of the companion before `LoadLibrary` and
accepts only `043c03da...99cdc`. The official original (`9e2173a1...1e8fa7`) is rejected
even though its file version and export table are identical.
