// C ABI, so that ens-fg (Rust) can use the bridge through FFI.
#pragma once
#include <stdint.h>
#include <vulkan/vulkan.h>

#ifdef ENSXEFG_BUILD
#define ENSXEFG_API __declspec(dllexport)
#else
#define ENSXEFG_API __declspec(dllimport)
#endif

#ifdef __cplusplus
extern "C" {
#endif

typedef struct EnsxBridge EnsxBridge;

typedef struct EnsxImage {
    VkImage        image;      // as Vulkan sees it
    VkDeviceMemory memory;
    void*          d3d12;      // ID3D12Resource*, the same memory
} EnsxImage;

typedef struct EnsxFence {
    VkSemaphore semaphore;     // timeline semaphore
    void*       d3d12;         // ID3D12Fence*
} EnsxFence;

// The VkDevice must have been created with VK_KHR_external_memory_win32,
// VK_KHR_external_semaphore_win32 and the feature timelineSemaphore.
// All functions return 0 on success, else a negative error code;
// ensx_last_error() describes it.
ENSXEFG_API int  ensx_create(VkInstance, VkPhysicalDevice, VkDevice,
                             PFN_vkGetInstanceProcAddr, EnsxBridge** out);
ENSXEFG_API void ensx_destroy(EnsxBridge*);

// Supported: RGBA8, BGRA8, RGB10A2 (HDR10), RGBA16F, RG16F, R32F.
// Depth: make it R32F and write into it with a compute shader in the game.
ENSXEFG_API int  ensx_create_image(EnsxBridge*, uint32_t width, uint32_t height,
                                   VkFormat, EnsxImage* out);
// The GPU has to be done with the image first (on both APIs).
ENSXEFG_API void ensx_destroy_image(EnsxBridge*, EnsxImage*);

ENSXEFG_API int  ensx_create_fence(EnsxBridge*, EnsxFence* out);
ENSXEFG_API void ensx_destroy_fence(EnsxBridge*, EnsxFence*);

ENSXEFG_API void* ensx_d3d12_device(EnsxBridge*);  // ID3D12Device*
ENSXEFG_API void* ensx_d3d12_queue(EnsxBridge*);   // ID3D12CommandQueue*
ENSXEFG_API const char* ensx_last_error(void);

// Stage 2: output through D3D12 (swapchain.cpp).
/* What XeFG needs for a frame; filled by ens-fg at present. */
typedef struct EnsxFrame {
    VkImage depth;
    VkImage motion;
    VkFormat depthFormat;
    VkFormat motionFormat;
    VkImageLayout depthLayout;
    VkImageLayout motionLayout;
    uint32_t depthWidth, depthHeight;     /* size of the textures */
    uint32_t motionWidth, motionHeight;
    uint32_t renderWidth, renderHeight;   /* the part in use */
    float jitterX, jitterY;               /* pixels, [-0.5, 0.5] */
    float motionScaleX, motionScaleY;     /* stored value -> pixels */
    uint32_t reset;                       /* camera cut: do not interpolate */
    float view[16];                       /* row-major, row vectors, without jitter */
    float proj[16];                       /* reversed depth */
    VkImage hudless;                      /* image without the HUD, format and size of the swap-chain, or 0 */
    VkFormat hudlessFormat;
    VkImageLayout hudlessLayout;
    uint32_t interpolated;                /* generated images chosen in the menu, 0 = unchanged */
} EnsxFrame;

/* 1 = out is filled, 0 = there is no data for this frame (menu, loading).
   `queue` = the one the game presents on. */
typedef int (*EnsxFrameFn)(VkQueue queue, uint32_t swapWidth, uint32_t swapHeight, EnsxFrame* out);

typedef struct EnsxInit {
    uint32_t                  size;       /* sizeof(EnsxInit) and sizeof(EnsxFrame) of the caller: */
    uint32_t                  frameSize;  /* the bridge stays off when they differ from its own */
    VkInstance                instance;
    VkPhysicalDevice          physical;
    VkDevice                  device;
    PFN_vkGetInstanceProcAddr gipa;
    void (*log)(const char* line);
    VkQueue                   acquireQueue;  // the mod's own; 0 = there is none, the game's is shared
    EnsxFrameFn frame;                /* NULL = no frame generation */
    /* A new swap-chain, with the images the game gets. */
    void (*swapchain)(uint32_t width, uint32_t height, VkFormat, VkColorSpaceKHR,
                      const uint64_t* images, uint32_t count);
    /* XeSS FG on demand. Each new swap-chain: 0 = a normal Vulkan one, else through XeSS FG, with
       this many generated images per frame to begin with. */
    int (*wanted)(void);
    /* Before the first XeSS FG swap-chain: nothing may present to the window any more. The Vulkan
       swap-chain can stay (XeSS FG shows its images in a child window of its own).
       `old` = oldSwapchain of the game's create info. */
    void (*release)(VkDevice, VkSwapchainKHR old, const VkAllocationCallbacks*);
    /* Each acquire on a XeSS FG swap-chain: 1 = have the game make a new swap-chain (the image is
       acquired all the same, the game is told VK_SUBOPTIMAL_KHR). */
    int (*leave)(void);
    /* 0 = the HUD and menus of the rendered frame are put on top of the generated images (UI
       composition), 1 = XeSS FG interpolates them with the scene. */
    uint32_t uiInterpolate;
} EnsxInit;

ENSXEFG_API void  ensx_present_init(const EnsxInit*);
// For the Vulkan functions of the swap-chain: returns the replacement and remembers `next`.
ENSXEFG_API void* ensx_hook(const char* name, void* next);
// 0 = the window is fed by Vulkan, 2 = by D3D12 with XeSS FG, -1 = by Vulkan and XeSS FG is not
// possible (it failed in this session, or the swap-chain has a format it cannot do).
ENSXEFG_API int   ensx_state(void);
// The most generated images per frame the GPU can do (0 = not known yet).
ENSXEFG_API int   ensx_max_interpolated(void);
// Images the last present put on the screen: 1 = the rendered one only, 2 = with one generated, ...
ENSXEFG_API int   ensx_last_shown(void);
// How long the game's last vkQueuePresentKHR took in microseconds, everything included; *waited =
// how much of that XeLL held the game back.
ENSXEFG_API uint32_t ensx_last_present_us(uint32_t* waited);
// XeLL limit in shown images per second (0 = none, else 20 to 1000); may change at any time.
ENSXEFG_API void  ensx_set_limit(uint32_t fps);
// MFGUnlocker.dll (HMODULE), loaded and ready: more than one generated image per frame on GeForce RTX.
// It is started when the next XeSS FG swap-chain is made; any thread. NULL: taken back, if it was not
// started yet.
ENSXEFG_API void  ensx_offer_unlocker(void* module);
// 0 = not offered, 1 = waits for the next swap-chain, 2 = in use, -1 = it does not work here
ENSXEFG_API int   ensx_unlocker_state(void);

#ifdef __cplusplus
}
#endif
