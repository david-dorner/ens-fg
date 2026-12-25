//! Everything that differs between game builds: code addresses, byte signatures and the few
//! struct / stack offsets the hooks read. Both layouts were verified by static analysis of the
//! exe (the newer one by aligning it instruction by instruction with the older one).
//!
//! On an exact build (PE TimeDateStamp + SizeOfImage) the addresses are used directly. On any
//! other build the signatures of the layout that matches it are used (see patch::detect).
//!
//! Offsets NOT listed here were checked to be the same in both builds: camera control object
//! (+0x20b8..+0x20c4), upscaler parameter block (its projection copy +0x90..+0x98 is compared with
//! the view's +0x70..+0x78 every frame, see fg/camera.rs), texture descriptor and pool, upscaler object
//! (U+0, +0x10, +0x29, +0x2c; renderer = U - 0xf38, renderer+0x1110), DLSS context (+0xd4, +0xe0,
//! +0xe8), UI list struct, options manager pointer (root global +0xd0).

/// One place in the game's code.
pub struct Site {
    /// RVA of the instruction on the exact build
    pub rva: usize,
    /// byte signature for other builds ("" = none, exact build only)
    pub sig: &'static str,
    /// offset of the instruction inside the signature
    pub at: usize,
    /// RVA the CALL at `rva` goes to on the exact build (0 = not a call)
    pub callee: usize,
}

pub struct Layout {
    pub name: &'static str,
    pub timestamp: u32,
    pub size_of_image: u32,
    /// camera build: call f(transform, cameraControl)
    pub cam: Site,
    /// upscaler inputs: call f(frameBuilder, U, params), every frame in every AA mode
    pub ups: Site,
    /// settings menu: the Anti-Aliasing list widget call
    pub aa: Site,
    /// settings menu: the VSync list widget call (its callee is the generic u32 list widget)
    pub vsync: Site,
    /// settings menu: the NVIDIA Reflex list widget call (None = this build has no such row)
    pub reflex: Option<Site>,
    /// `mov rax, [rip+settings_root]`
    pub root: Site,
    /// `lea rax, [rip+empty_string]` (optional: the mod has its own empty string)
    pub empty: Site,
    /// call NVSDK_NGX_VULKAN_Init
    pub ngx_init: Site,
    /// one of the five SetUI(params, "DLSS.Hint.Render.Preset.*", ...) calls
    pub set_ui: Site,
    /// call NGX CreateFeature(cmd, feature, params, &handle)
    pub create: Site,
    /// call the per-frame DLSS (re)create check f(frameBuilder, U, sizes)
    pub frame: Site,
    /// settings menu: the DLSS quality list widget call
    pub menu: Site,
    /// call NGX ReleaseFeature(handle) in the DLSS Initialize command
    pub release: Site,
    /// call NGX EvaluateFeature(cmd, handle, params, cb)
    pub eval: Site,
    /// the upscaler hook's `params` = caller's rbp + this
    pub ups_params_off: usize,
    /// caller's rbp slots, one of which holds the frame's `view`
    pub view_slots: [usize; 2],
    /// options manager + this = VSync bool
    pub vsync_off: usize,
}

/// Steam build 27234833 (game version 1321983, December 2026).
static BUILD_27234833: Layout = Layout {
    name: "27234833",
    timestamp: 0x6b18_1721,
    size_of_image: 0x02a7_c000,
    cam: Site { rva: 0x002b_aa12, callee: 0x00eb_9e20, at: 18, sig: "F2 48 0F 2A 00 F2 0F 59 05 ?? ?? ?? ?? 66 44 0F 5A C0 E8 ?? ?? ?? ?? 48 8B 44 24 78 48 8B 88 50 26 00 00 48 85 C9" },
    ups: Site { rva: 0x0013_eef9, callee: 0x0011_bf60, at: 22, sig: "F3 0F 11 8D 2C 49 00 00 83 BF 80 02 00 00 20 0F 94 85 34 49 00 00 E8 ?? ?? ?? ?? 4C 8B B5 F0 B6 02 00 49 8B 56 10 48 85 D2" },
    aa: Site { rva: 0x00c6_711e, callee: 0x00ae_ce90, at: 18, sig: "48 BB 25 23 22 84 E4 9C F2 CB 49 8D 57 40 48 8D 4D 80 E8 ?? ?? ?? ?? F6 07 08 88 85 60 0C 00 00 0F 84 ?? ?? ?? ??" },
    vsync: Site { rva: 0x00c6_63a3, callee: 0x00af_c8d0, at: 15, sig: "0F 11 78 08 C7 00 02 00 00 00 F2 0F 11 70 18 E8 ?? ?? ?? ?? 8B 8D D8 0C 00 00 0A D8 85 C9" },
    reflex: Some(Site { rva: 0x00c6_655e, callee: 0x00ae_bb50, at: 23, sig: "49 8D 56 30 48 8D 4D B0 0F 11 78 08 C7 00 02 00 00 00 F2 0F 11 70 18 E8 ?? ?? ?? ?? 0A D8 41 38" }),
    root: Site { rva: 0x00ba_0cec, callee: 0, at: 17, sig: "41 56 48 8D AC 24 90 FE FF FF 48 81 EC 70 02 00 00 48 8B 05 ?? ?? ?? ?? 45 33 ED 4C 8B E1 48 8B B8 D0 00 00 00" },
    empty: Site { rva: 0x00ad_f9fd, callee: 0, at: 0, sig: "" },
    ngx_init: Site { rva: 0x00ff_da89, callee: 0x0132_0d40, at: 17, sig: "48 89 44 24 28 48 8B 87 98 07 00 00 48 89 44 24 20 E8 ?? ?? ?? ?? 89 45 88 8B C8 3B C6" },
    set_ui: Site { rva: 0x0104_887b, callee: 0x0131_f790, at: 35, sig: "8B 87 D0 00 00 00 89 45 80 E8 ?? ?? ?? ?? 44 8B 87 D4 00 00 00 48 8D 15 ?? ?? ?? ?? 48 8B 8F E0 00 00 00 E8 ?? ?? ?? ?? 44 8B 87 D4 00 00 00 48 8D 15 ?? ?? ?? ?? 48 8B 8F E0 00 00 00 E8 ?? ?? ?? ??" },
    create: Site { rva: 0x0104_8a2e, callee: 0x0132_0850, at: 9, sig: "4C 8B C3 41 8B D7 49 8B CE E8 ?? ?? ?? ?? 8B C8 81 E1 00 00 F0 FF 81 F9 00 00 D0 BA" },
    frame: Site { rva: 0x0012_e782, callee: 0x0011_c920, at: 21, sig: "48 8D 97 38 0F 00 00 48 89 B5 A8 12 00 00 48 8D 8D F0 84 00 00 E8 ?? ?? ?? ?? 48 8D 8D 30 27 00 00 E8 ?? ?? ?? ?? 0F 10 B5 98 01 00 00" },
    menu: Site { rva: 0x00c6_758d, callee: 0x00ae_feb0, at: 17, sig: "C7 00 01 00 00 00 F2 0F 10 44 24 60 F2 0F 11 40 18 E8 ?? ?? ?? ?? 08 85 60 0C 00 00 F6 07 40 0F 84 ?? ?? ?? ??" },
    release: Site { rva: 0x0104_88e7, callee: 0x0132_1090, at: 11, sig: "41 BF 01 00 00 00 48 85 C9 74 77 E8 ?? ?? ?? ?? 8B C8 81 E1 00 00 F0 FF 81 F9 00 00 D0 BA" },
    eval: Site { rva: 0x0104_8ed6, callee: 0x00fe_90f0, at: 22, sig: "4C 8B 80 E0 00 00 00 48 8B 90 E8 00 00 00 F3 0F 11 85 D0 02 00 00 E8 ?? ?? ?? ?? 44 0F 28 84 24 10 13 00 00 8B C8 0F 28 BC 24 20 13 00 00" },
    ups_params_off: 0x4890,
    view_slots: [0x2b6e0, 0x2b6e8],
    vsync_off: 0x33d55,
};

/// Steam build 25988036 (October 2026).
static BUILD_25988036: Layout = Layout {
    name: "25988036",
    timestamp: 0x6ad2_0259,
    size_of_image: 0x02a1_a000,
    cam: Site { rva: 0x002b_2af2, callee: 0x00e7_f290, at: 16, sig: "0F 2A 00 F2 0F 59 05 ?? ?? ?? ?? 66 44 0F 5A C0 E8 ?? ?? ?? ?? 48 8B 44 24 78 48 8B 88 00 26 00 00" },
    ups: Site { rva: 0x0013_afdd, callee: 0x0011_8530, at: 16, sig: "00 00 83 BF 80 02 00 00 20 0F 94 85 64 4C 00 00 E8 ?? ?? ?? ?? 4C 8B B5 D0 B6 02 00 49 8B 56 10" },
    aa: Site { rva: 0x00c4_56cb, callee: 0x00ad_7d00, at: 16, sig: "00 00 F2 0F 11 5C CD 98 49 8D 57 3C 48 8D 4D 80 E8 ?? ?? ?? ?? F6 07 08 0F B6 D8 0F 84 ?? ?? ?? ??" },
    vsync: Site { rva: 0x00c4_4fad, callee: 0x00ac_fb60, at: 16, sig: "CD A0 01 00 00 00 F2 0F 11 5C CD B8 48 8D 4D A0 E8 ?? ?? ?? ?? 0F B6 D8 40 0F B6 D6 40 0A DF 44 39 B5 B0 0C 00 00" },
    reflex: None,
    root: Site { rva: 0x00b8_545b, callee: 0, at: 16, sig: "57 48 8D AC 24 90 FE FF FF 48 81 EC 70 02 00 00 48 8B 05 ?? ?? ?? ?? 45 33 FF 4C 8B E1 48 8B B8 D0 00 00 00" },
    empty: Site { rva: 0x00ac_995d, callee: 0, at: 48, sig: "D8 E8 8D 3A 6D 00 48 8B CB E8 ?? ?? ?? ?? 84 C0 74 02 89 33 8B 03 4C 8D 7D 20 48 8B CB 89 45 00 41 0F B6 8E 00 0C 00 00 8B D0 89 85 D8 05 00 00 48 8D 05 ?? ?? ?? ?? 48 89 75 20 49 BC 25 23 22 84 E4 9C F2 CB 48 89 45 28 48 89 75 30 4C 89 65 38 48 89 75 40 48 89 75 48 48 85 C9 74 15 49 8B C6" },
    ngx_init: Site { rva: 0x00fb_d4db, callee: 0x012d_1e20, at: 0x56, sig: "C7 44 24 40 ?? 00 00 00 0F 57 C0 48 89 44 24 38 B9 A3 3D 1A 06 F3 0F 7F 44 24 60" },
    set_ui: Site { rva: 0x0100_4281, callee: 0x012d_0870, at: 25, sig: "04 C6 2C 00 44 8B 87 D4 00 00 00 48 8D 15 ?? ?? ?? ?? 48 8B 8F E0 00 00 00 E8 ?? ?? ?? ?? 44 8B 87 D4 00 00 00 48 8D 15 ?? ?? ?? ?? 48 8B 8F E0 00 00 00" },
    create: Site { rva: 0x0100_4435, callee: 0x012d_1930, at: 16, sig: "4C 8D 8F E8 00 00 00 4C 8B C3 41 8B D5 49 8B CC E8 ?? ?? ?? ?? 8B C8 81 E1 00 00 F0 FF 81 F9 00 00 D0 BA" },
    frame: Site { rva: 0x0012_a8e4, callee: 0x0011_8d40, at: 16, sig: "00 00 48 89 B5 A8 11 00 00 48 8D 8D 50 85 00 00 E8 ?? ?? ?? ?? 48 8D 8D 20 26 00 00 E8 ?? ?? ?? ??" },
    menu: Site { rva: 0x00c4_5b2a, callee: 0x00ad_ab40, at: 16, sig: "00 01 00 00 00 F2 0F 10 44 24 60 F2 0F 11 40 18 E8 ?? ?? ?? ?? 0A D8 F6 07 40 0F 84 ?? ?? ?? ??" },
    release: Site { rva: 0x0100_42ed, callee: 0x012d_2170, at: 16, sig: "35 7E 2B F3 FF 41 BD 01 00 00 00 48 85 C9 74 77 E8 ?? ?? ?? ?? 8B C8 81 E1 00 00 F0 FF 81 F9 00 00 D0 BA" },
    eval: Site { rva: 0x0100_48cf, callee: 0x00fa_97c0, at: 16, sig: "00 48 8B 90 E8 ?? ?? ?? ?? 0F 11 85 00 02 00 00 E8 ?? ?? ?? ?? 44 0F 28 84 24 40 12 00 00 8B C8" },
    ups_params_off: 0x4bc0,
    view_slots: [0x2b6c0, 0x2b6c8],
    vsync_off: 0x33705,
};

/// Newest first.
pub static LAYOUTS: [&Layout; 2] = [&BUILD_27234833, &BUILD_25988036];
