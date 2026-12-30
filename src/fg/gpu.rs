//! Small helpers for the mod's own GPU work (FSR motion-vector conversion, FPS overlay blend, Neural
//! Rendering):
//! device functions straight from the system loader (not through Streamline), compute pipelines
//! from embedded SPIR-V (shaders/*.comp, compiled with glslc), device-local images, a ring of
//! command buffers with fences, and image barriers.
//!
//! Every struct below is a byte buffer with the documented Vulkan x64 layout; every call goes
//! through a function pointer resolved for this device. Any failure returns None and the caller
//! switches its feature off for the session.
use super::*;

/// `vk!(ptr, fn(types) -> ret, args)`: call a resolved Vulkan entry point.
macro_rules! vk {
    ($f:expr, fn($($t:ty),*) $(-> $r:ty)?, $($a:expr),* $(,)?) => {{
        let f: unsafe extern "system" fn($($t),*) $(-> $r)? = unsafe { std::mem::transmute::<usize, _>($f) };
        // SAFETY: documented Vulkan entry point resolved for this device (non-zero, checked in
        // Vk::get); every pointer argument points at a live buffer with the documented layout.
        unsafe { f($($a),*) }
    }};
}
pub(super) use vk;

pub(super) fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
pub(super) fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

pub(super) const DEVICE_LOST: i32 = -4;
static LOST: AtomicBool = AtomicBool::new(false);
/// The graphics card gave up on the game's device (seen by `wait_idle`): nothing new may be made on
/// it, the driver can crash in that.
pub(super) fn lost() -> bool {
    LOST.load(SeqCst)
}

/// Waits until the game's device is idle: the call's result, None without the Vulkan functions.
pub(super) fn wait_idle() -> Option<i32> {
    let v = Vk::get()?;
    let t = std::time::Instant::now();
    let r = vk!(v.wait_idle, fn(usize) -> i32, v.dev);
    #[cfg(feature = "testhooks")]
    let r = super::testhooks::lost_device(r);
    let ms = t.elapsed().as_millis();
    if r == DEVICE_LOST && !LOST.swap(true, SeqCst) {
        log(&format!("GPU: the graphics device is lost (vkDeviceWaitIdle -> {r} after {ms} ms): the graphics card stopped with an error, the game has to end"));
    } else if r != 0 && r != DEVICE_LOST || ms >= 500 {
        log(&format!("GPU: vkDeviceWaitIdle -> {r} after {ms} ms"));
    }
    Some(r)
}

/// Is the device lost? Never waits (vkGetFenceStatus on a fence of our own).
pub(super) fn check_lost() -> bool {
    static FENCE: Mutex<(usize, u64)> = Mutex::new((0, 0));
    if let (false, Some(v), Ok(mut g)) = (lost(), Vk::get(), FENCE.lock()) {
        if g.0 != v.dev {
            let ci = [8u64, 0, 0]; // VkFenceCreateInfo
            let mut f = 0u64;
            let r = vk!(v.create_fence, fn(usize, *const u64, usize, *mut u64) -> i32, v.dev, ci.as_ptr(), 0, &mut f);
            *g = if r == 0 { (v.dev, f) } else { (0, 0) };
            if r == DEVICE_LOST {
                LOST.store(true, SeqCst);
            }
        }
        if g.0 != 0 && vk!(v.fence_status, fn(usize, u64) -> i32, v.dev, g.1) == DEVICE_LOST {
            LOST.store(true, SeqCst);
        }
    }
    lost()
}

pub(super) struct Vk {
    pub dev: usize,
    pub create_shader: usize,
    pub destroy_shader: usize,
    pub create_dsl: usize,
    pub create_playout: usize,
    pub create_compute: usize,
    pub create_sampler: usize,
    pub create_dpool: usize,
    pub alloc_sets: usize,
    pub update_sets: usize,
    pub bind_pipeline: usize,
    pub bind_sets: usize,
    pub push: usize,
    pub dispatch: usize,
    pub dispatch_indirect: usize,
    pub barrier: usize,
    pub create_cpool: usize,
    pub alloc_cmds: usize,
    pub begin: usize,
    pub end: usize,
    pub reset_cmd: usize,
    pub create_fence: usize,
    pub fence_status: usize,
    pub wait_fences: usize,
    pub reset_fences: usize,
    pub create_sem: usize,
    pub submit: usize,
    pub wait_idle: usize,
    pub get_queue: usize,
    pub create_image: usize,
    pub destroy_image: usize,
    pub mem_req: usize,
    pub alloc_mem: usize,
    pub free_mem: usize,
    pub bind_mem: usize,
    pub create_view: usize,
    pub destroy_view: usize,
    pub create_buffer: usize,
    pub buf_req: usize,
    pub bind_buf: usize,
    pub update_buffer: usize,
    pub copy_image: usize,
}
static VK: OnceLock<Option<Vk>> = OnceLock::new();

impl Vk {
    pub fn get() -> Option<&'static Vk> {
        VK.get_or_init(|| {
            let d = crate::DEVICE.load(SeqCst);
            if d == 0 {
                return None;
            }
            let g = |n: &CStr| crate::sys_gdpa(d, n.as_ptr());
            let v = Vk {
                dev: d,
                create_shader: g(c"vkCreateShaderModule"),
                destroy_shader: g(c"vkDestroyShaderModule"),
                create_dsl: g(c"vkCreateDescriptorSetLayout"),
                create_playout: g(c"vkCreatePipelineLayout"),
                create_compute: g(c"vkCreateComputePipelines"),
                create_sampler: g(c"vkCreateSampler"),
                create_dpool: g(c"vkCreateDescriptorPool"),
                alloc_sets: g(c"vkAllocateDescriptorSets"),
                update_sets: g(c"vkUpdateDescriptorSets"),
                bind_pipeline: g(c"vkCmdBindPipeline"),
                bind_sets: g(c"vkCmdBindDescriptorSets"),
                push: g(c"vkCmdPushConstants"),
                dispatch: g(c"vkCmdDispatch"),
                dispatch_indirect: g(c"vkCmdDispatchIndirect"),
                barrier: g(c"vkCmdPipelineBarrier"),
                create_cpool: g(c"vkCreateCommandPool"),
                alloc_cmds: g(c"vkAllocateCommandBuffers"),
                begin: g(c"vkBeginCommandBuffer"),
                end: g(c"vkEndCommandBuffer"),
                reset_cmd: g(c"vkResetCommandBuffer"),
                create_fence: g(c"vkCreateFence"),
                fence_status: g(c"vkGetFenceStatus"),
                wait_fences: g(c"vkWaitForFences"),
                reset_fences: g(c"vkResetFences"),
                create_sem: g(c"vkCreateSemaphore"),
                submit: g(c"vkQueueSubmit"),
                wait_idle: g(c"vkDeviceWaitIdle"),
                get_queue: g(c"vkGetDeviceQueue"),
                create_image: g(c"vkCreateImage"),
                destroy_image: g(c"vkDestroyImage"),
                mem_req: g(c"vkGetImageMemoryRequirements"),
                alloc_mem: g(c"vkAllocateMemory"),
                free_mem: g(c"vkFreeMemory"),
                bind_mem: g(c"vkBindImageMemory"),
                create_view: g(c"vkCreateImageView"),
                destroy_view: g(c"vkDestroyImageView"),
                create_buffer: g(c"vkCreateBuffer"),
                buf_req: g(c"vkGetBufferMemoryRequirements"),
                bind_buf: g(c"vkBindBufferMemory"),
                update_buffer: g(c"vkCmdUpdateBuffer"),
                copy_image: g(c"vkCmdCopyImage"),
            };
            let all = [
                v.create_shader, v.destroy_shader, v.create_dsl, v.create_playout, v.create_compute, v.create_sampler, v.create_dpool, v.alloc_sets,
                v.update_sets, v.bind_pipeline, v.bind_sets, v.push, v.dispatch, v.dispatch_indirect, v.barrier, v.create_cpool, v.alloc_cmds, v.begin, v.end, v.reset_cmd,
                v.create_fence, v.fence_status, v.wait_fences, v.reset_fences, v.create_sem, v.submit, v.wait_idle, v.get_queue, v.create_image,
                v.destroy_image, v.mem_req, v.alloc_mem, v.free_mem, v.bind_mem, v.create_view, v.destroy_view, v.create_buffer, v.buf_req, v.bind_buf,
                v.update_buffer, v.copy_image,
            ];
            if all.contains(&0) {
                log(&format!("GPU: device functions missing from the system loader ({all:x?})"));
                return None;
            }
            Some(v)
        })
        .as_ref()
    }
}

// ------------------------------------------------------------------ images
#[derive(Clone, Copy, Default)]
pub(super) struct Img {
    pub image: u64,
    pub mem: u64,
    pub view: u64,
    pub w: u32,
    pub h: u32,
}

/// Device-local 2D image + view (one mip, one layer).
pub(super) fn make_image(v: &Vk, w: u32, h: u32, format: u32, usage: u32) -> Option<Img> {
    let mut ci = [0u8; 0x58]; // VkImageCreateInfo
    put32(&mut ci, 0, 14);
    put32(&mut ci, 0x14, 1); // 2D
    put32(&mut ci, 0x18, format);
    put32(&mut ci, 0x1c, w);
    put32(&mut ci, 0x20, h);
    put32(&mut ci, 0x24, 1);
    put32(&mut ci, 0x28, 1);
    put32(&mut ci, 0x2c, 1);
    put32(&mut ci, 0x30, 1); // 1 sample; tiling optimal (0) @0x34
    put32(&mut ci, 0x38, usage);
    let mut img = 0u64;
    let r = vk!(v.create_image, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, ci.as_ptr(), 0, &mut img);
    if r != 0 || img == 0 {
        log(&format!("GPU: vkCreateImage {w}x{h} fmt {format} -> {r}"));
        return None;
    }
    let mut out = Img { image: img, w, h, ..Default::default() };
    let mut req = [0u8; 0x18];
    vk!(v.mem_req, fn(usize, u64, *mut u8), v.dev, img, req.as_mut_ptr());
    let bits = u32_at(&req, 0x10);
    let Some(mt) = super::hud::mem_type(bits) else {
        log("GPU: no device-local memory type");
        free_image(v, out);
        return None;
    };
    let mut ai = [0u8; 0x20];
    put32(&mut ai, 0, 5);
    ai[0x10..0x18].copy_from_slice(&req[0..8]);
    put32(&mut ai, 0x18, mt);
    let r = vk!(v.alloc_mem, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, ai.as_ptr(), 0, &mut out.mem);
    let r2 = if r == 0 { vk!(v.bind_mem, fn(usize, u64, u64, u64) -> i32, v.dev, img, out.mem, 0) } else { r };
    if r != 0 || r2 != 0 {
        log(&format!("GPU: image memory {w}x{h}: alloc {r} bind {r2}"));
        free_image(v, out);
        return None;
    }
    out.view = make_view(v, img, format)?;
    if out.view == 0 {
        free_image(v, out);
        return None;
    }
    Some(out)
}

/// 2D colour view (identity swizzle, mip 0, layer 0). Returns Some(0) on failure (logged).
pub(super) fn make_view(v: &Vk, image: u64, format: u32) -> Option<u64> {
    let mut vi = [0u8; 0x50];
    put32(&mut vi, 0, 15);
    put64(&mut vi, 0x18, image);
    put32(&mut vi, 0x20, 1);
    put32(&mut vi, 0x24, format);
    put32(&mut vi, 0x38, 1);
    put32(&mut vi, 0x40, 1);
    put32(&mut vi, 0x48, 1);
    let mut view = 0u64;
    let r = vk!(v.create_view, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, vi.as_ptr(), 0, &mut view);
    if r != 0 {
        log(&format!("GPU: vkCreateImageView fmt {format} -> {r}"));
        return Some(0);
    }
    Some(view)
}

/// Only once the GPU is done with the image.
pub(super) fn free_image(v: &Vk, i: Img) {
    if i.view != 0 {
        vk!(v.destroy_view, fn(usize, u64, usize), v.dev, i.view, 0);
    }
    if i.image != 0 {
        vk!(v.destroy_image, fn(usize, u64, usize), v.dev, i.image, 0);
    }
    if i.mem != 0 {
        vk!(v.free_mem, fn(usize, u64, usize), v.dev, i.mem, 0);
    }
}

/// Device-local buffer (memory leaked on the error path; the feature is off afterwards).
pub(super) fn make_buffer(v: &Vk, size: u64, usage: u32) -> Option<u64> {
    let mut ci = [0u8; 0x38];
    put32(&mut ci, 0, 12);
    put64(&mut ci, 0x18, size);
    put32(&mut ci, 0x20, usage);
    let mut buf = 0u64;
    let r = vk!(v.create_buffer, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, ci.as_ptr(), 0, &mut buf);
    if r != 0 || buf == 0 {
        log(&format!("GPU: vkCreateBuffer -> {r}"));
        return None;
    }
    let mut req = [0u8; 0x18];
    vk!(v.buf_req, fn(usize, u64, *mut u8), v.dev, buf, req.as_mut_ptr());
    let mt = super::hud::mem_type(u32_at(&req, 0x10))?;
    let mut ai = [0u8; 0x20];
    put32(&mut ai, 0, 5);
    ai[0x10..0x18].copy_from_slice(&req[0..8]);
    put32(&mut ai, 0x18, mt);
    let mut mem = 0u64;
    let r = vk!(v.alloc_mem, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, ai.as_ptr(), 0, &mut mem);
    let r2 = if r == 0 { vk!(v.bind_buf, fn(usize, u64, u64, u64) -> i32, v.dev, buf, mem, 0) } else { r };
    if r != 0 || r2 != 0 {
        log(&format!("GPU: buffer memory: alloc {r} bind {r2}"));
        return None;
    }
    Some(buf)
}

/// Clamp to edge; `linear` or nearest.
pub(super) fn make_sampler(v: &Vk, linear: bool) -> Option<u64> {
    let mut ci = [0u8; 0x50];
    put32(&mut ci, 0, 31);
    put32(&mut ci, 0x14, linear as u32);
    put32(&mut ci, 0x18, linear as u32);
    put32(&mut ci, 0x20, 2);
    put32(&mut ci, 0x24, 2);
    put32(&mut ci, 0x28, 2);
    let mut s = 0u64;
    let r = vk!(v.create_sampler, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, ci.as_ptr(), 0, &mut s);
    (r == 0 && s != 0).then_some(s)
}

// ------------------------------------------------------------------ compute pipelines
pub(super) struct Pipe {
    pub layout: u64,
    pub pipe: u64,
    /// descriptor sets, used round-robin (a set is rewritten only `sets.len()` frames later)
    pub sets: Vec<u64>,
    pub next: usize,
}

pub(super) const DT_COMBINED: u32 = 1;
pub(super) const DT_STORAGE_IMAGE: u32 = 3;
pub(super) const DT_UNIFORM: u32 = 6;
pub(super) const DT_STORAGE_BUFFER: u32 = 7;

/// Compute pipeline with one descriptor set (`types[i]` at binding i), `push` bytes of push
/// constants and `nsets` descriptor sets.
pub(super) fn compute_pipeline(v: &Vk, name: &str, spv: &[u8], types: &[u32], push: u32, nsets: u32) -> Option<Pipe> {
    if spv.len() % 4 != 0 || spv.len() < 20 || spv[0..4] != [0x03, 0x02, 0x23, 0x07] {
        log(&format!("GPU: {name}: embedded SPIR-V is malformed"));
        return None;
    }
    // copy into u32 storage: include_bytes! data has no alignment guarantee
    let words: Vec<u32> = spv.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let mut smi = [0u8; 0x28];
    put32(&mut smi, 0, 16);
    put64(&mut smi, 0x18, spv.len() as u64);
    put64(&mut smi, 0x20, words.as_ptr() as u64);
    let mut module = 0u64;
    let r = vk!(v.create_shader, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, smi.as_ptr(), 0, &mut module);
    if r != 0 || module == 0 {
        log(&format!("GPU: {name}: vkCreateShaderModule -> {r}"));
        return None;
    }
    let result = (|| {
        let mut binds = vec![0u8; 0x18 * types.len()];
        for (i, t) in types.iter().enumerate() {
            let b = &mut binds[i * 0x18..];
            put32(b, 0, i as u32);
            put32(b, 4, *t);
            put32(b, 8, 1);
            put32(b, 0xc, 0x20); // COMPUTE
        }
        let mut dci = [0u8; 0x20];
        put32(&mut dci, 0, 32);
        put32(&mut dci, 0x14, types.len() as u32);
        put64(&mut dci, 0x18, binds.as_ptr() as u64);
        let mut dsl = 0u64;
        let r = vk!(v.create_dsl, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, dci.as_ptr(), 0, &mut dsl);
        if r != 0 || dsl == 0 {
            log(&format!("GPU: {name}: vkCreateDescriptorSetLayout -> {r}"));
            return None;
        }
        let pcr: [u32; 3] = [0x20, 0, push];
        let mut pci = [0u8; 0x30];
        put32(&mut pci, 0, 30);
        put32(&mut pci, 0x14, 1);
        put64(&mut pci, 0x18, &dsl as *const u64 as u64);
        if push > 0 {
            put32(&mut pci, 0x20, 1);
            put64(&mut pci, 0x28, pcr.as_ptr() as u64);
        }
        let mut layout = 0u64;
        let r = vk!(v.create_playout, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, pci.as_ptr(), 0, &mut layout);
        if r != 0 || layout == 0 {
            log(&format!("GPU: {name}: vkCreatePipelineLayout -> {r}"));
            return None;
        }
        let mut cci = [0u8; 0x60];
        put32(&mut cci, 0, 29);
        put32(&mut cci, 0x18, 18); // stage: VkPipelineShaderStageCreateInfo @0x18
        put32(&mut cci, 0x18 + 0x14, 0x20);
        put64(&mut cci, 0x18 + 0x18, module);
        put64(&mut cci, 0x18 + 0x20, c"main".as_ptr() as u64);
        put64(&mut cci, 0x48, layout);
        cci[0x58..0x5c].copy_from_slice(&(-1i32).to_le_bytes());
        let mut pipe = 0u64;
        let r = vk!(v.create_compute, fn(usize, u64, u32, *const u8, usize, *mut u64) -> i32, v.dev, 0, 1, cci.as_ptr(), 0, &mut pipe);
        if r != 0 || pipe == 0 {
            log(&format!("GPU: {name}: vkCreateComputePipelines -> {r}"));
            return None;
        }
        // pool with enough descriptors of every type used
        let mut sizes: Vec<[u32; 2]> = Vec::new();
        for t in types {
            match sizes.iter_mut().find(|s| s[0] == *t) {
                Some(s) => s[1] += nsets,
                None => sizes.push([*t, nsets]),
            }
        }
        let mut pc = [0u8; 0x28];
        put32(&mut pc, 0, 33);
        put32(&mut pc, 0x14, nsets);
        put32(&mut pc, 0x18, sizes.len() as u32);
        put64(&mut pc, 0x20, sizes.as_ptr() as u64);
        let mut pool = 0u64;
        let r = vk!(v.create_dpool, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, pc.as_ptr(), 0, &mut pool);
        if r != 0 || pool == 0 {
            log(&format!("GPU: {name}: vkCreateDescriptorPool -> {r}"));
            return None;
        }
        let layouts = vec![dsl; nsets as usize];
        let mut sets = vec![0u64; nsets as usize];
        let mut ai = [0u8; 0x28];
        put32(&mut ai, 0, 34);
        put64(&mut ai, 0x10, pool);
        put32(&mut ai, 0x18, nsets);
        put64(&mut ai, 0x20, layouts.as_ptr() as u64);
        let r = vk!(v.alloc_sets, fn(usize, *const u8, *mut u64) -> i32, v.dev, ai.as_ptr(), sets.as_mut_ptr());
        if r != 0 || sets.contains(&0) {
            log(&format!("GPU: {name}: vkAllocateDescriptorSets -> {r}"));
            return None;
        }
        log(&format!("GPU: {name} compute pipeline ready ({} bytes SPIR-V, {nsets} descriptor sets)", spv.len()));
        Some(Pipe { layout, pipe, sets, next: 0 })
    })();
    // the module is not needed once the pipeline exists (or creation failed)
    vk!(v.destroy_shader, fn(usize, u64, usize), v.dev, module, 0);
    result
}

/// One descriptor write: (binding, type, image (sampler, view, layout) or buffer (buf, off, range)).
pub(super) enum Desc {
    Image(u32, u32, u64, u64, u32),
    Buffer(u32, u32, u64, u64, u64),
}
pub(super) fn write_set(v: &Vk, set: u64, descs: &[Desc]) {
    let mut infos = vec![[0u64; 3]; descs.len()];
    let mut writes = vec![0u8; 0x40 * descs.len()];
    for (i, d) in descs.iter().enumerate() {
        let w = &mut writes[i * 0x40..(i + 1) * 0x40];
        put32(w, 0, 35);
        put64(w, 0x10, set);
        put32(w, 0x20, 1);
        match *d {
            Desc::Image(b, t, sampler, view, layout) => {
                infos[i] = [sampler, view, layout as u64];
                put32(w, 0x18, b);
                put32(w, 0x24, t);
                put64(w, 0x28, infos[i].as_ptr() as u64);
            }
            Desc::Buffer(b, t, buf, off, range) => {
                infos[i] = [buf, off, range];
                put32(w, 0x18, b);
                put32(w, 0x24, t);
                put64(w, 0x30, infos[i].as_ptr() as u64);
            }
        }
    }
    vk!(v.update_sets, fn(usize, u32, *const u8, u32, usize), v.dev, descs.len() as u32, writes.as_ptr(), 0, 0);
}

pub(super) const ST_COMPUTE: u32 = 0x800;
pub(super) const ST_TRANSFER: u32 = 0x1000;
pub(super) const ST_ALL: u32 = 0x10000;
pub(super) const A_SHADER_READ: u32 = 0x20;
pub(super) const A_SHADER_WRITE: u32 = 0x40;
pub(super) const A_TRANSFER_WRITE: u32 = 0x1000;
pub(super) const A_MEM_READ: u32 = 0x8000;
pub(super) const A_MEM_WRITE: u32 = 0x10000;

/// One image barrier (colour, mip 0, layer 0) plus an optional global memory barrier.
#[allow(clippy::too_many_arguments)]
pub(super) fn barrier(v: &Vk, cmd: usize, image: u64, old: u32, new: u32, src_access: u32, dst_access: u32, src_stage: u32, dst_stage: u32, mem: Option<(u32, u32)>) {
    barrier_of(v, cmd, image, 1, old, new, src_access, dst_access, src_stage, dst_stage, mem);
}
/// ... for any image aspect (VkImageAspectFlags).
#[allow(clippy::too_many_arguments)]
pub(super) fn barrier_of(v: &Vk, cmd: usize, image: u64, aspect: u32, old: u32, new: u32, src_access: u32, dst_access: u32, src_stage: u32, dst_stage: u32, mem: Option<(u32, u32)>) {
    let mut ib = [0u8; 0x48];
    put32(&mut ib, 0, 45);
    put32(&mut ib, 0x10, src_access);
    put32(&mut ib, 0x14, dst_access);
    put32(&mut ib, 0x18, old);
    put32(&mut ib, 0x1c, new);
    put32(&mut ib, 0x20, u32::MAX);
    put32(&mut ib, 0x24, u32::MAX);
    put64(&mut ib, 0x28, image);
    put32(&mut ib, 0x30, aspect);
    put32(&mut ib, 0x38, 1);
    put32(&mut ib, 0x40, 1);
    let mut mb = [0u8; 0x18];
    put32(&mut mb, 0, 46);
    let nm = match mem {
        Some((s, d)) => {
            put32(&mut mb, 0x10, s);
            put32(&mut mb, 0x14, d);
            1
        }
        None => 0,
    };
    let ni = (image != 0) as u32;
    vk!(v.barrier, fn(usize, u32, u32, u32, u32, *const u8, u32, usize, u32, *const u8), cmd, src_stage, dst_stage, 0, nm, mb.as_ptr(), 0, 0, ni, ib.as_ptr());
}

/// The whole of a colour image into another one of the same size; `src` is in TRANSFER_SRC, `dst` in
/// TRANSFER_DST layout.
pub(super) fn copy_image(v: &Vk, cmd: usize, src: u64, dst: u64, w: u32, h: u32) {
    // VkImageCopy: srcSubresource @0 (aspect, mip, layer, count), srcOffset @0x10, dstSubresource
    // @0x1c, dstOffset @0x2c, extent @0x38
    let region: [u32; 17] = [1, 0, 0, 1, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0, w, h, 1];
    vk!(v.copy_image, fn(usize, u64, u32, u64, u32, u32, *const u32), cmd, src, 6, dst, 7, 1, region.as_ptr());
}

// ------------------------------------------------------------------ command ring
/// Command buffers of our own on one queue family, each with a fence and a binary semaphore.
pub(super) struct Ring {
    cmds: Vec<usize>,
    fences: Vec<u64>,
    pub sems: Vec<u64>,
    pending: Vec<bool>,
    next: usize,
}

pub(super) fn make_ring(v: &Vk, family: u32, n: usize) -> Option<Ring> {
    let mut pc = [0u8; 0x18];
    put32(&mut pc, 0, 39);
    put32(&mut pc, 0x10, 2); // RESET_COMMAND_BUFFER
    put32(&mut pc, 0x14, family);
    let mut pool = 0u64;
    let r = vk!(v.create_cpool, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, pc.as_ptr(), 0, &mut pool);
    if r != 0 || pool == 0 {
        log(&format!("GPU: vkCreateCommandPool (family {family}) -> {r}"));
        return None;
    }
    let mut ai = [0u8; 0x20];
    put32(&mut ai, 0, 40);
    put64(&mut ai, 0x10, pool);
    put32(&mut ai, 0x1c, n as u32);
    let mut cmds = vec![0usize; n];
    let r = vk!(v.alloc_cmds, fn(usize, *const u8, *mut usize) -> i32, v.dev, ai.as_ptr(), cmds.as_mut_ptr());
    if r != 0 || cmds.contains(&0) {
        log(&format!("GPU: vkAllocateCommandBuffers x{n} -> {r}"));
        return None;
    }
    let mut fences = vec![0u64; n];
    let mut sems = vec![0u64; n];
    for i in 0..n {
        let mut fi = [0u8; 0x18];
        put32(&mut fi, 0, 8);
        let mut si = [0u8; 0x18];
        put32(&mut si, 0, 9);
        let a = vk!(v.create_fence, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, fi.as_ptr(), 0, &mut fences[i]);
        let b = vk!(v.create_sem, fn(usize, *const u8, usize, *mut u64) -> i32, v.dev, si.as_ptr(), 0, &mut sems[i]);
        if a != 0 || b != 0 {
            log(&format!("GPU: fence/semaphore -> {a}/{b}"));
            return None;
        }
    }
    Some(Ring { cmds, fences, sems, pending: vec![false; n], next: 0 })
}

impl Ring {
    /// Next command buffer, reset and begun; None if the GPU still uses it (skip this frame).
    pub fn begin(&mut self, v: &Vk) -> Option<(usize, usize)> {
        let i = self.next % self.cmds.len();
        if self.pending[i] {
            if vk!(v.fence_status, fn(usize, u64) -> i32, v.dev, self.fences[i]) != 0 {
                return None;
            }
            if vk!(v.reset_fences, fn(usize, u32, *const u64) -> i32, v.dev, 1, &self.fences[i]) != 0 {
                return None;
            }
            self.pending[i] = false;
        }
        let cmd = self.cmds[i];
        if vk!(v.reset_cmd, fn(usize, u32) -> i32, cmd, 0) != 0 {
            return None;
        }
        let mut bi = [0u8; 0x20];
        put32(&mut bi, 0, 42);
        put32(&mut bi, 0x10, 1); // ONE_TIME_SUBMIT
        if vk!(v.begin, fn(usize, *const u8) -> i32, cmd, bi.as_ptr()) != 0 {
            return None;
        }
        self.next += 1;
        Some((i, cmd))
    }

    /// End + submit slot `i` on `queue`, waiting `wait` semaphores (all stages) and signalling
    /// this slot's semaphore if `signal`. Returns the vkQueueSubmit result.
    pub fn submit(&mut self, v: &Vk, i: usize, queue: usize, wait: &[u64], signal: bool) -> i32 {
        let own = [self.sems[i]];
        self.submit_with(v, i, queue, wait, if signal { &own } else { &[] })
    }

    /// Does the GPU still work on slot `i`?
    pub fn busy(&self, v: &Vk, i: usize) -> bool {
        self.pending[i] && vk!(v.fence_status, fn(usize, u64) -> i32, v.dev, self.fences[i]) != 0
    }

    /// Like `submit`, signalling the given semaphores.
    pub fn submit_with(&mut self, v: &Vk, i: usize, queue: usize, wait: &[u64], signal: &[u64]) -> i32 {
        let cmd = self.cmds[i];
        let r = vk!(v.end, fn(usize) -> i32, cmd);
        if r != 0 {
            return r;
        }
        let stages = vec![ST_ALL; wait.len()];
        let mut si = [0u8; 0x48];
        put32(&mut si, 0, 4);
        put32(&mut si, 0x10, wait.len() as u32);
        put64(&mut si, 0x18, wait.as_ptr() as u64);
        put64(&mut si, 0x20, stages.as_ptr() as u64);
        put32(&mut si, 0x28, 1);
        put64(&mut si, 0x30, &cmd as *const usize as u64);
        put32(&mut si, 0x38, signal.len() as u32);
        put64(&mut si, 0x40, signal.as_ptr() as u64);
        let r = vk!(v.submit, fn(usize, u32, *const u8, u64) -> i32, queue, 1, si.as_ptr(), self.fences[i]);
        self.pending[i] = r == 0;
        r
    }

    /// Waits (bounded) until every submitted command buffer finished. False on timeout.
    pub fn drain(&mut self, v: &Vk) -> bool {
        let f: Vec<u64> = self.fences.iter().zip(&self.pending).filter(|(_, p)| **p).map(|(f, _)| *f).collect();
        if f.is_empty() {
            return true;
        }
        vk!(v.wait_fences, fn(usize, u32, *const u64, u32, u64) -> i32, v.dev, f.len() as u32, f.as_ptr(), 1, 2_000_000_000) == 0
    }
}
