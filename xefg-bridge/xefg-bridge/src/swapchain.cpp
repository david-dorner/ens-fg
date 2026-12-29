// Stage 2: a "virtual swap-chain". The game renders into VkImages of ours; at present the image
// is copied into a shared texture, and D3D12 shows it in the game's window through a DXGI
// swap-chain, with Intel XeSS Frame Generation (xefg.cpp) if possible.
//
// The DXGI swap-chain lives in a child window of its own that covers the game's window. The game's
// window never has one, and its last Vulkan swap-chain stays alive below, to be handed over as
// oldSwapchain on the way back. Without that the driver can refuse the window for good
// (VK_ERROR_NATIVE_WINDOW_IN_USE_KHR: seen after HDR was switched off while XeSS FG was on).
#include "common.h"
#include "xefg.h"
#include "unlocker.h"

#include <windows.h>
#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstring>
#include <map>
#include <memory>
#include <mutex>
#include <utility>
#include <vector>

using Microsoft::WRL::ComPtr;

namespace {

constexpr uint32_t kMaxImages = 8;

#define VK_FNS(X) \
    X(vkCreateImage) X(vkDestroyImage) X(vkGetImageMemoryRequirements) \
    X(vkAllocateMemory) X(vkFreeMemory) X(vkBindImageMemory) \
    X(vkCreateCommandPool) X(vkDestroyCommandPool) X(vkAllocateCommandBuffers) \
    X(vkResetCommandBuffer) X(vkBeginCommandBuffer) X(vkEndCommandBuffer) \
    X(vkCmdPipelineBarrier) X(vkCmdCopyImage) X(vkQueueSubmit) X(vkDeviceWaitIdle) \
    X(vkCreateBuffer) X(vkDestroyBuffer) X(vkGetBufferMemoryRequirements) X(vkBindBufferMemory) \
    X(vkCmdCopyImageToBuffer) X(vkCmdCopyBufferToImage)

struct Vk {
#define DECLARE(n) PFN_##n n{};
    VK_FNS(DECLARE)
    DECLARE(vkGetDeviceProcAddr)
    DECLARE(vkGetPhysicalDeviceMemoryProperties)
#undef DECLARE
};

// The DXGI swap-chain stays when the game makes its swap-chain anew.
struct Presenter {
    HWND hwnd{};   // the game's window
    HWND child{};  // ours, over its whole client area: the DXGI swap-chain is on this one
    std::shared_ptr<ensx::Xefg> fg;  // before chain: destroyed after it
    ComPtr<IDXGISwapChain3> chain;
    ComPtr<ID3D12Fence> done;  // D3D12 is done with a frame
    HANDLE event{};
    uint64_t doneValue{};
    UINT flags{};
    bool ownThread{};  // Present runs on the present thread, see PresentThread
    ~Presenter() {
        chain.Reset();
        fg.reset();
        if (event) CloseHandle(event);
        if (child && !DestroyWindow(child)) PostMessageW(child, WM_CLOSE, 0, 0);  // another thread's
    }
};

struct Slot {
    VkImage image{};
    VkDeviceMemory memory{};
    EnsxImage shared{};
    VkCommandBuffer cmd{};
    ComPtr<ID3D12CommandAllocator> allocator;
    ComPtr<ID3D12GraphicsCommandList> list;
    uint64_t done{};  // value of Presenter::done from which on the slot is free again
    // depth and motion for XeFG
    EnsxImage depth{}, motion{};
    EnsxImage hud{};          // the game's image without the HUD (format and size of the output)
    uint32_t hudW{}, hudH{};
    VkBuffer depthBuffer{};  // in between: D32 cannot be copied to R32 directly
    VkDeviceMemory depthMemory{};
    uint32_t depthW{}, depthH{}, motionW{}, motionH{};
};

struct Swap {
    HWND hwnd{};
    uint32_t width{}, height{}, layers{1};
    LONG clientW{}, clientH{};  // window size when the game made this swap-chain
    VkFormat format{};
    UINT interval{1};
    bool retired{};
    bool dropped{};  // destroyed by the game while the present thread was still busy: freed later
    uint32_t next{};
    std::vector<Slot> slots;
    VkCommandPool pool{};
    uint32_t poolFamily{UINT32_MAX};
};

struct State {
    std::mutex mx;
    EnsxInit init{};
    bool ready{};
    Vk vk;
    EnsxBridge* bridge{};
    EnsxFence toD3d{};  // Vulkan signals, D3D12 waits
    uint64_t toD3dValue{};
    std::unique_ptr<Presenter> presenter;
    std::map<uint64_t, std::unique_ptr<Swap>> swaps;
    std::map<VkSurfaceKHR, HWND> surfaces;
    std::map<VkQueue, uint32_t> queues;
    VkQueue lastPresentQueue{};
    uint64_t nextHandle{0xE5F0000000000001ull};  // the top 16 bits are HANDLE_TAG in ens-fg's xefg.rs
    uint64_t presented{};
    bool stuck{};      // Vulkan did not get the window back: this output stays, without XeSS FG
    bool fgFailed{};   // XeFG does not work: Vulkan for the rest of the session
    uint32_t interpolated{1};  // for the next output: generated images per frame
    bool hangs{};      // D3D12 did not finish its work: what it uses is never freed
    int fgErrors{};    // failed Presents with XeFG in a row
    uint64_t dataRetryAt{};  // no memory for depth / motion: not tried again before this frame
    int rebuilds{};    // outputs given up because XeSS FG broke down
    uint32_t mostImages{UINT32_MAX};  // 1 after XeSS FG broke down twice: 2x may still work
};

// for ensx_state: readable without the lock (ens-fg also asks from inside the frame call)
std::atomic<int> g_state{0};  // 0 Vulkan, 2 D3D12 with XeFG, -1 Vulkan and XeFG not possible
std::atomic<int> g_maxInterpolated{0};
std::atomic<int> g_shown{1};  // for ensx_last_shown
std::atomic<uint32_t> g_presentUs{0}, g_waitUs{0};  // for ensx_last_present_us

// The Xefg of the current output for h_submit. Its own lock: State::mx is held during Present.
std::mutex g_currentMx;
std::shared_ptr<ensx::Xefg> g_current;
void set_current(std::shared_ptr<ensx::Xefg> fg) {
    std::lock_guard<std::mutex> l(g_currentMx);
    g_current.swap(fg);
}
std::atomic<uint32_t> g_limit{0};  // the frame limit asked for (ensx_set_limit)
// The queue the game presents on. Only its submits are the frame's graphics work: uploads and
// other side jobs on other queues must not count as the start of a frame.
std::atomic<VkQueue> g_gameQueue{VK_NULL_HANDLE};

State& S() {
    static State* s = new State;  // never destroyed: no clean-up when the process ends
    return *s;
}

template <class... A> void logf(const char* fmt, A... a) { ensx::say(S().init.log, fmt, a...); }

template <class T> uint64_t key(T h) { return (uint64_t)h; }

Swap* find(VkSwapchainKHR sc) {
    auto it = S().swaps.find(key(sc));
    return it == S().swaps.end() ? nullptr : it->second.get();
}

// How DXGI shows the format and colour space of the game's swap-chain; false: it cannot.
bool dxgi_format(VkFormat f, VkColorSpaceKHR cs, DXGI_FORMAT& fmt, DXGI_COLOR_SPACE_TYPE& space) {
    space = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
    fmt = ensx::to_dxgi(f);
    // these two can be shared, but not shown
    if (fmt == DXGI_FORMAT_UNKNOWN || fmt == DXGI_FORMAT_R16G16_FLOAT || fmt == DXGI_FORMAT_R32_FLOAT) return false;
    if (cs == VK_COLOR_SPACE_HDR10_ST2084_EXT)
        space = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    else if (cs == VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT)
        space = DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
    else if (cs != VK_COLOR_SPACE_SRGB_NONLINEAR_KHR)
        return false;
    return true;
}

bool wait_done(Presenter& p, uint64_t value, DWORD ms) {
    if (p.done->GetCompletedValue() >= value) return true;
    if (FAILED(p.done->SetEventOnCompletion(value, p.event))) return false;
    const ULONGLONG start = GetTickCount64();
    while (p.done->GetCompletedValue() < value) {  // the event may still be set from before
        const ULONGLONG spent = GetTickCount64() - start;
        if (spent >= ms) return false;
        WaitForSingleObject(p.event, static_cast<DWORD>(ms - spent));
    }
    return true;
}

bool d3d_present(Presenter& p, Swap& sw, Slot& t, uint64_t vkValue, uint64_t doneValue, uint32_t id, const EnsxFrame* data);

// On GPUs without Intel's driver, Present of the XeSS FG swap-chain waits 5 - 12 ms for the GPU. On
// the game's thread that is time in which it prepares nothing, and the GPU runs dry afterwards
// (measured: 56 instead of 75 rendered frames per second). So Present gets a thread of its own.
// One frame at a time: the game waits for the previous one before it hands over the next.
// The thread never takes State::mx; whoever changes or frees what it uses calls drain_for() first.
// Never without a limit: Present may wait for Windows to show the last image, and Windows for the
// game to be done with a message to its window, from inside which it makes a new swap-chain.
struct PresentThread {
    struct Job {
        Presenter* p;
        Swap* sw;
        Slot* slot;
        uint64_t vkValue, doneValue;
        uint32_t id;
        bool hasData;
        EnsxFrame data;
    };
    std::mutex mx;
    std::condition_variable cv;
    Job job{};
    enum Result { None, Ok, Failed };
    Result last{None};  // of the last Present, until take_result() asks
    bool busy{}, started{};

    void post(const Job& j) {
        std::unique_lock<std::mutex> l(mx);
        if (!started) {
            // it runs until the process ends: this DLL has to stay loaded
            HMODULE self = nullptr;
            GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                               reinterpret_cast<LPCWSTR>(&g_shown), &self);
            HANDLE t = CreateThread(nullptr, 0, [](void* me) -> DWORD {
                static_cast<PresentThread*>(me)->loop();
            }, this, 0, nullptr);
            if (!t) {  // no thread: present right here
                l.unlock();
                const bool ok = d3d_present(*j.p, *j.sw, *j.slot, j.vkValue, j.doneValue, j.id, j.hasData ? &j.data : nullptr);
                l.lock();
                last = ok ? Ok : Failed;
                return;
            }
            SetThreadPriority(t, THREAD_PRIORITY_HIGHEST);
            CloseHandle(t);
            started = true;
        }
        job = j;
        busy = true;
        cv.notify_all();
    }
    // false: it is still busy
    bool drain_for(int ms) {
        std::unique_lock<std::mutex> l(mx);
        return cv.wait_for(l, std::chrono::milliseconds(ms), [this] { return !busy; });
    }
    // How the last Present went (None: there was none since the last call, or it is not over)
    Result take_result() {
        std::unique_lock<std::mutex> l(mx);
        return busy ? None : std::exchange(last, None);
    }
    [[noreturn]] void loop() {
        std::unique_lock<std::mutex> l(mx);
        for (;;) {
            cv.wait(l, [this] { return busy; });
            const Job j = job;
            l.unlock();
            const bool ok = d3d_present(*j.p, *j.sw, *j.slot, j.vkValue, j.doneValue, j.id, j.hasData ? &j.data : nullptr);
            l.lock();
            last = ok ? Ok : Failed;
            busy = false;
            cv.notify_all();
        }
    }
};
// never destroyed: the thread may still wait in it when the process ends
PresentThread& present_thread() {
    static PresentThread* t = new PresentThread;
    return *t;
}

// After a failed Present: what the game is told. Rebuilding does not help when the device is lost;
// after 3 failures in a row the next swap-chain is made without XeFG.
VkResult present_failed() {
    State& s = S();
    const HRESULT reason = static_cast<ID3D12Device*>(ensx_d3d12_device(s.bridge))->GetDeviceRemovedReason();
    if (FAILED(reason)) {
        logf("D3D12 device lost 0x%08lx", static_cast<unsigned long>(reason));
        return VK_ERROR_DEVICE_LOST;
    }
    if (s.presenter && s.presenter->fg && !s.fgFailed && ++s.fgErrors >= 3) {
        s.fgFailed = true;
        logf("XeSS FG failed 3 times in a row: back to Vulkan for this session");
    }
    return VK_ERROR_OUT_OF_DATE_KHR;
}

// The present thread's result is known one frame later. True: it failed, `result` says how.
bool last_present_failed(VkResult& result) {
    const auto last = present_thread().take_result();
    if (last == PresentThread::Ok) S().fgErrors = 0;
    if (last != PresentThread::Failed) return false;
    result = present_failed();
    return true;
}

// The Vulkan device is lost and signals nothing any more: D3D12 must not go on waiting for it.
void vulkan_lost() {
    State& s = S();
    if (s.toD3d.d3d12) static_cast<ID3D12Fence*>(s.toD3d.d3d12)->Signal(s.toD3dValue);
}

// A graphics card that hangs is reset by Windows within a few seconds: the device is lost then and
// the wait ends. Only if not even that happens is nothing freed any more: the card may still use it.
void wait_presenter_idle() {
    Presenter* p = S().presenter.get();
    if (S().hangs) return;
    if (!present_thread().drain_for(15000)) {
        S().hangs = S().fgFailed = true;
        logf("Present does not come back (waited 15 s): XeSS FG is off for this session, its memory is not freed");
        return;
    }
    if (!p) return;
    auto* q = static_cast<ID3D12CommandQueue*>(ensx_d3d12_queue(S().bridge));
    q->Signal(p->done.Get(), ++p->doneValue);
    if (wait_done(*p, p->doneValue, 15000)) return;
    S().hangs = S().fgFailed = true;
    logf("D3D12 does not answer (waited 15 s): XeSS FG is off for this session, its memory is not freed");
}

void free_data(Slot& t) {
    State& s = S();
    if (s.hangs) {  // left to the GPU
        t.depth = t.motion = t.hud = {};
        t.depthBuffer = VK_NULL_HANDLE;
        t.depthMemory = VK_NULL_HANDLE;
        t.depthW = t.depthH = t.motionW = t.motionH = 0;
        return;
    }
    const VkDevice dev = s.init.device;
    ensx_destroy_image(s.bridge, &t.depth);
    ensx_destroy_image(s.bridge, &t.motion);
    ensx_destroy_image(s.bridge, &t.hud);
    if (t.depthBuffer) s.vk.vkDestroyBuffer(dev, t.depthBuffer, nullptr);
    if (t.depthMemory) s.vk.vkFreeMemory(dev, t.depthMemory, nullptr);
    t.depthBuffer = VK_NULL_HANDLE;
    t.depthMemory = VK_NULL_HANDLE;
    t.depthW = t.depthH = t.motionW = t.motionH = 0;
}

void free_swap(Swap& sw) {
    State& s = S();
    if (s.hangs) {  // left to the GPU, the command lists in the slots as well
        new std::vector<Slot>(std::move(sw.slots));
        sw.slots.clear();
        sw.pool = VK_NULL_HANDLE;
        return;
    }
    const VkDevice dev = s.init.device;
    for (Slot& t : sw.slots) {
        if (t.image) s.vk.vkDestroyImage(dev, t.image, nullptr);
        if (t.memory) s.vk.vkFreeMemory(dev, t.memory, nullptr);
        ensx_destroy_image(s.bridge, &t.shared);
        free_data(t);
    }
    sw.slots.clear();
    if (sw.pool) s.vk.vkDestroyCommandPool(dev, sw.pool, nullptr);
    sw.pool = VK_NULL_HANDLE;
}

bool setup() {
    State& s = S();
    if (s.bridge) return true;
    const auto gipa = s.init.gipa;
    s.vk.vkGetDeviceProcAddr = reinterpret_cast<PFN_vkGetDeviceProcAddr>(gipa(s.init.instance, "vkGetDeviceProcAddr"));
    s.vk.vkGetPhysicalDeviceMemoryProperties = reinterpret_cast<PFN_vkGetPhysicalDeviceMemoryProperties>(
        gipa(s.init.instance, "vkGetPhysicalDeviceMemoryProperties"));
    if (!s.vk.vkGetDeviceProcAddr || !s.vk.vkGetPhysicalDeviceMemoryProperties) return false;
#define LOAD(n) \
    s.vk.n = reinterpret_cast<PFN_##n>(s.vk.vkGetDeviceProcAddr(s.init.device, #n)); \
    if (!s.vk.n) { logf("missing function: " #n); return false; }
    VK_FNS(LOAD)
#undef LOAD
    EnsxBridge* b = nullptr;
    if (ensx_create(s.init.instance, s.init.physical, s.init.device, gipa, &b) != 0) {
        logf("bridge: %s", ensx_last_error());
        return false;
    }
    if (ensx_create_fence(b, &s.toD3d) != 0) {
        logf("fence: %s", ensx_last_error());
        ensx_destroy(b);
        return false;
    }
    s.bridge = b;
    return true;
}

bool make_images(Swap& sw, const VkSwapchainCreateInfoKHR& ci, uint32_t count) {
    State& s = S();
    const VkDevice dev = s.init.device;
    auto* d3d = static_cast<ID3D12Device*>(ensx_d3d12_device(s.bridge));
    VkPhysicalDeviceMemoryProperties mem{};
    s.vk.vkGetPhysicalDeviceMemoryProperties(s.init.physical, &mem);

    VkImageFormatListCreateInfo formats{VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO};
    const bool mutableFormat = ci.flags & VK_SWAPCHAIN_CREATE_MUTABLE_FORMAT_BIT_KHR;
    for (auto* n = static_cast<const VkBaseInStructure*>(ci.pNext); n; n = n->pNext)
        if (n->sType == VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO) {
            auto* l = reinterpret_cast<const VkImageFormatListCreateInfo*>(n);
            formats.viewFormatCount = l->viewFormatCount;
            formats.pViewFormats = l->pViewFormats;
        }

    sw.slots.resize(count);
    for (Slot& t : sw.slots) {
        VkImageCreateInfo ici{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
        if (mutableFormat) {
            ici.flags = VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | VK_IMAGE_CREATE_EXTENDED_USAGE_BIT;
            if (formats.viewFormatCount) ici.pNext = &formats;
        }
        ici.imageType = VK_IMAGE_TYPE_2D;
        ici.format = ci.imageFormat;
        ici.extent = {ci.imageExtent.width, ci.imageExtent.height, 1};
        ici.mipLevels = 1;
        ici.arrayLayers = ci.imageArrayLayers;
        ici.samples = VK_SAMPLE_COUNT_1_BIT;
        ici.tiling = VK_IMAGE_TILING_OPTIMAL;
        ici.usage = ci.imageUsage | VK_IMAGE_USAGE_TRANSFER_SRC_BIT |
                    VK_IMAGE_USAGE_TRANSFER_DST_BIT;  // ens-fg's FPS overlay is copied in
        ici.sharingMode = ci.imageSharingMode;
        ici.queueFamilyIndexCount = ci.queueFamilyIndexCount;
        ici.pQueueFamilyIndices = ci.pQueueFamilyIndices;
        VkResult vr = s.vk.vkCreateImage(dev, &ici, nullptr, &t.image);
        if (vr != VK_SUCCESS) { logf("vkCreateImage -> %d", vr); return false; }
        VkMemoryRequirements req{};
        s.vk.vkGetImageMemoryRequirements(dev, t.image, &req);
        const uint32_t type = ensx::memory_type(mem, req.memoryTypeBits);
        if (type == UINT32_MAX) { logf("no graphics memory type"); return false; }
        VkMemoryDedicatedAllocateInfo dedicated{VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, nullptr, t.image, VK_NULL_HANDLE};
        VkMemoryAllocateInfo alloc{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, &dedicated, req.size, type};
        vr = s.vk.vkAllocateMemory(dev, &alloc, nullptr, &t.memory);
        if (vr != VK_SUCCESS) { logf("vkAllocateMemory -> %d", vr); return false; }
        vr = s.vk.vkBindImageMemory(dev, t.image, t.memory, 0);
        if (vr != VK_SUCCESS) { logf("vkBindImageMemory -> %d", vr); return false; }

        if (ensx_create_image(s.bridge, sw.width, sw.height, sw.format, &t.shared) != 0) {
            logf("shared texture: %s", ensx_last_error());
            return false;
        }
        HRESULT hr = d3d->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&t.allocator));
        if (SUCCEEDED(hr))
            hr = d3d->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, t.allocator.Get(), nullptr, IID_PPV_ARGS(&t.list));
        if (FAILED(hr)) { logf("D3D12 command list 0x%08lx", static_cast<unsigned long>(hr)); return false; }
        t.list->Close();
    }
    return true;
}

LRESULT CALLBACK child_proc(HWND h, UINT m, WPARAM w, LPARAM l) {
    switch (m) {
        case WM_NCHITTEST: return HTTRANSPARENT;
        case WM_MOUSEACTIVATE: return MA_NOACTIVATE;
        case WM_ERASEBKGND: return 1;
    }
    return DefWindowProcW(h, m, w, l);
}

// The window of the DXGI swap-chain: covers the game's, takes no input (disabled: mouse and
// keyboard go to the game's window). nullptr if this is not the thread of the game's window,
// which has to run the messages of its child.
HWND make_child(HWND game) {
    if (GetWindowThreadProcessId(game, nullptr) != GetCurrentThreadId()) {
        logf("the swap-chain is not made on the window's thread");
        return nullptr;
    }
    static const HINSTANCE module = [] {
        HMODULE m{};
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                           reinterpret_cast<LPCWSTR>(&child_proc), &m);
        return m;
    }();
    static const ATOM cls = [] {
        WNDCLASSEXW c{sizeof c};
        c.lpfnWndProc = child_proc;
        c.hInstance = module;
        c.lpszClassName = L"ensxefg_output";
        return RegisterClassExW(&c);
    }();
    RECT rc{};
    GetClientRect(game, &rc);
    HWND h = cls ? CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY, reinterpret_cast<LPCWSTR>(static_cast<ULONG_PTR>(cls)), L"", WS_CHILD | WS_VISIBLE | WS_DISABLED,
                                   0, 0, rc.right, rc.bottom, game, nullptr, module, nullptr) : nullptr;
    if (!h) logf("no output window: error %lu", GetLastError());
    return h;
}

// The output ends, its XeSS FG last and on this thread: another thread of the game may still be in it
// for a moment (h_submit, or pace() at the end of h_present), and must not be the one to end it. The
// caller has made the GPU idle.
void drop_presenter() {
    State& s = S();
    if (!s.presenter) return;
    set_current(nullptr);
    std::unique_ptr<Presenter> p = std::move(s.presenter);
    if (s.hangs) {  // left to the GPU, but not in front of the game
        ShowWindowAsync(p.release()->child, SW_HIDE);
        return;
    }
    p->chain.Reset();
    for (int i = 0; i < 200 && p->fg.use_count() > 1; ++i) Sleep(1);
    if (p->fg.use_count() > 1) logf("XeSS FG is still in use after 200 ms");
}

// Makes the DXGI swap-chain or fits it to the new size. With XeFG it is XeFG's proxy.
bool make_presenter(HWND hwnd, const Swap& sw, DXGI_FORMAT fmt, DXGI_COLOR_SPACE_TYPE space) {
    State& s = S();
    auto* d3d = static_cast<ID3D12Device*>(ensx_d3d12_device(s.bridge));
    auto* queue = static_cast<ID3D12CommandQueue*>(ensx_d3d12_queue(s.bridge));
    const UINT buffers = 3;
    VkResult old = VK_SUCCESS;
    last_present_failed(old);  // counts for the decision below; a lost device fails further down
    if (s.presenter) {
        wait_presenter_idle();
        if (s.hangs) return false;
        if (s.presenter->fg) s.presenter->fg->disable();
        const bool broken = s.presenter->fg && s.presenter->fg->broken();
        if (broken && ++s.rebuilds > 3) { logf("XeSS FG broke down again"); return false; }
        if (broken && s.rebuilds == 2) { s.mostImages = 1; logf("XeSS FG broke down twice: 2x from now on"); }
        // MFG-Unlocker only works on XeSS FG contexts made after it started
        if (broken || s.presenter->hwnd != hwnd || ensx::unlocker::state() == ensx::unlocker::Offered) drop_presenter();
    }
    if (s.presenter) {
        RECT rc{};
        if (GetClientRect(hwnd, &rc))
            SetWindowPos(s.presenter->child, HWND_TOP, 0, 0, rc.right, rc.bottom, SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        HRESULT hr = s.presenter->chain->ResizeBuffers(buffers, sw.width, sw.height, fmt, s.presenter->flags);
        if (FAILED(hr)) { logf("ResizeBuffers 0x%08lx", static_cast<unsigned long>(hr)); return false; }
    } else {
        auto p = std::make_unique<Presenter>();
        p->hwnd = hwnd;
        p->child = make_child(hwnd);
        if (!p->child) return false;
        ComPtr<IDXGIFactory5> factory;
        HRESULT hr = CreateDXGIFactory2(0, IID_PPV_ARGS(&factory));
        if (FAILED(hr)) { logf("DXGI factory 0x%08lx", static_cast<unsigned long>(hr)); return false; }
        BOOL tearing = FALSE;
        if (FAILED(factory->CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, &tearing, sizeof tearing))) tearing = FALSE;
        p->flags = tearing ? DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING : 0;
        hr = d3d->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&p->done));
        if (FAILED(hr)) { logf("CreateFence 0x%08lx", static_cast<unsigned long>(hr)); return false; }
        p->event = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!p->event) return false;
        DXGI_SWAP_CHAIN_DESC1 d{};
        d.Width = sw.width;
        d.Height = sw.height;
        d.Format = fmt;
        d.SampleDesc.Count = 1;
        d.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        d.BufferCount = buffers;
        d.Scaling = DXGI_SCALING_STRETCH;
        d.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
        d.AlphaMode = DXGI_ALPHA_MODE_IGNORE;
        d.Flags = p->flags;
        ensx::unlocker::start(d3d, s.init.log);  // nothing to do unless it was offered
        p->fg = ensx::Xefg::create(d3d, std::min(s.interpolated, s.mostImages), s.init.log);
        if (p->fg) p->fg->setUiComposition(!s.init.uiInterpolate);
        if (!p->fg || !p->fg->init(queue, factory.Get(), p->child, d, p->chain.ReleaseAndGetAddressOf())) {
            p->chain.Reset();
            return false;
        }
        // Intel's driver paces the images itself, and there XeLL has to hold back the game.
        ComPtr<IDXGIAdapter1> adapter;
        DXGI_ADAPTER_DESC1 ad{};
        p->ownThread = SUCCEEDED(factory->EnumAdapterByLuid(d3d->GetAdapterLuid(), IID_PPV_ARGS(&adapter))) &&
                       SUCCEEDED(adapter->GetDesc1(&ad)) && ad.VendorId != 0x8086;
        if (p->ownThread) logf("Present runs on its own thread");
        factory->MakeWindowAssociation(p->child, DXGI_MWA_NO_ALT_ENTER);
        s.presenter = std::move(p);
    }
    g_maxInterpolated = s.presenter->fg ? static_cast<int>(std::min<uint32_t>(s.presenter->fg->maxInterpolated(), s.mostImages)) : 0;
    g_state = 2;
    set_current(s.presenter->fg);
    HRESULT hr = s.presenter->chain->SetColorSpace1(space);
    if (FAILED(hr)) logf("colour space %d not set: 0x%08lx", space, static_cast<unsigned long>(hr));
    return true;
}

// The D3D12 output lets go of the window; the game's swap-chains on it are out of date from here on.
void leave_window() {
    State& s = S();
    if (!s.presenter) return;
    wait_presenter_idle();
    VkResult ignored = VK_SUCCESS;
    last_present_failed(ignored);
    if (s.presenter->fg && !s.hangs) s.presenter->fg->disable();
    drop_presenter();
    for (auto& [h, sw] : s.swaps) sw->retired = true;
    g_state = s.fgFailed ? -1 : 0;
}

// ------------------------------------------------------------------ the replacement functions

PFN_vkCreateWin32SurfaceKHR n_createSurface;
PFN_vkDestroySurfaceKHR n_destroySurface;
PFN_vkGetDeviceQueue n_getQueue;
PFN_vkGetDeviceQueue2 n_getQueue2;
PFN_vkCreateSwapchainKHR n_createSwapchain;
PFN_vkDestroySwapchainKHR n_destroySwapchain;
PFN_vkGetSwapchainImagesKHR n_getImages;
PFN_vkAcquireNextImageKHR n_acquire;
PFN_vkAcquireNextImage2KHR n_acquire2;
PFN_vkQueuePresentKHR n_present;
PFN_vkSetHdrMetadataEXT n_setHdr;
PFN_vkWaitForPresentKHR n_waitPresent;
PFN_vkWaitForPresent2KHR n_waitPresent2;
PFN_vkDestroyDevice n_destroyDevice;
PFN_vkCreateImage n_createImage;
PFN_vkQueueSubmit n_submit;
PFN_vkQueueSubmit2 n_submit2;
PFN_vkQueueSubmit2KHR n_submit2khr;
PFN_vkQueueBindSparse n_bindSparse;

// Without a queue of the mod's own, h_acquire submits to one of the game's, which the game cannot
// know: its own submits, from any thread, have to wait for that. Taken last, after State::mx.
std::mutex g_queueMx;
std::atomic<bool> g_shareQueue{false};
std::unique_lock<std::mutex> queue_lock() {
    return g_shareQueue.load() && g_state.load() == 2 ? std::unique_lock<std::mutex>(g_queueMx) : std::unique_lock<std::mutex>();
}

VKAPI_ATTR VkResult VKAPI_CALL h_bindSparse(VkQueue queue, uint32_t n, const VkBindSparseInfo* infos, VkFence fence) {
    const auto l = queue_lock();
    return n_bindSparse(queue, n, infos, fence);
}

// XeLL: the game's first submit of a frame on its present queue is where the frame's GPU work
// begins. `seen`: one log line per entry point, to tell which one the game uses.
void game_submit(VkQueue queue, uint32_t n, std::atomic<bool>& seen, const char* name) {
    if (!n || g_state.load() != 2 || queue != g_gameQueue.load()) return;
    if (!seen.load() && !seen.exchange(true)) logf("the game submits its frames with %s", name);
    std::shared_ptr<ensx::Xefg> fg;
    {
        std::lock_guard<std::mutex> l(g_currentMx);
        fg = g_current;
    }
    if (fg) fg->gameSubmit();
}

VKAPI_ATTR VkResult VKAPI_CALL h_submit(VkQueue queue, uint32_t n, const VkSubmitInfo* infos, VkFence fence) {
    static std::atomic<bool> seen{false};
    game_submit(queue, n, seen, "vkQueueSubmit");
    const auto l = queue_lock();
    return n_submit(queue, n, infos, fence);
}

VKAPI_ATTR VkResult VKAPI_CALL h_submit2(VkQueue queue, uint32_t n, const VkSubmitInfo2* infos, VkFence fence) {
    static std::atomic<bool> seen{false};
    game_submit(queue, n, seen, "vkQueueSubmit2");
    const auto l = queue_lock();
    return n_submit2(queue, n, infos, fence);
}

VKAPI_ATTR VkResult VKAPI_CALL h_submit2khr(VkQueue queue, uint32_t n, const VkSubmitInfo2* infos, VkFence fence) {
    static std::atomic<bool> seen{false};
    game_submit(queue, n, seen, "vkQueueSubmit2KHR");
    const auto l = queue_lock();
    return n_submit2khr(queue, n, infos, fence);
}

// It must be possible to copy the game's depth and motion vectors.
VKAPI_ATTR VkResult VKAPI_CALL h_createImage(VkDevice dev, const VkImageCreateInfo* ci,
                                             const VkAllocationCallbacks* a, VkImage* out) {
    const State& s = S();
    const VkImageUsageFlags targets = VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT |
                                      VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT;
    if (ci && s.ready && dev == s.init.device && s.init.frame && (ci->usage & targets) &&
        !(ci->usage & VK_IMAGE_USAGE_TRANSIENT_ATTACHMENT_BIT) &&
        (ci->format == VK_FORMAT_D32_SFLOAT || ci->format == VK_FORMAT_D32_SFLOAT_S8_UINT ||
         ci->format == VK_FORMAT_R32_SFLOAT || ci->format == VK_FORMAT_R16G16_SFLOAT)) {
        VkImageCreateInfo mine = *ci;
        mine.usage |= VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        return n_createImage(dev, &mine, a, out);
    }
    return n_createImage(dev, ci, a, out);
}

VKAPI_ATTR VkResult VKAPI_CALL h_createSurface(VkInstance i, const VkWin32SurfaceCreateInfoKHR* ci,
                                               const VkAllocationCallbacks* a, VkSurfaceKHR* out) {
    VkResult r = n_createSurface(i, ci, a, out);
    if (r == VK_SUCCESS && ci && out) {
        std::lock_guard<std::mutex> l(S().mx);
        S().surfaces[*out] = ci->hwnd;
    }
    return r;
}

VKAPI_ATTR void VKAPI_CALL h_destroySurface(VkInstance i, VkSurfaceKHR surface, const VkAllocationCallbacks* a) {
    {
        State& s = S();
        std::lock_guard<std::mutex> l(s.mx);
        auto it = s.surfaces.find(surface);
        if (it != s.surfaces.end()) {
            if (s.presenter && s.presenter->hwnd == it->second) {
                wait_presenter_idle();
                drop_presenter();
                g_state = s.fgFailed ? -1 : 0;
            }
            s.surfaces.erase(it);
        }
    }
    n_destroySurface(i, surface, a);
}

VKAPI_ATTR void VKAPI_CALL h_getQueue(VkDevice d, uint32_t family, uint32_t index, VkQueue* out) {
    n_getQueue(d, family, index, out);
    if (out && *out) {
        std::lock_guard<std::mutex> l(S().mx);
        S().queues[*out] = family;
    }
}

VKAPI_ATTR void VKAPI_CALL h_getQueue2(VkDevice d, const VkDeviceQueueInfo2* info, VkQueue* out) {
    n_getQueue2(d, info, out);
    if (info && out && *out) {
        std::lock_guard<std::mutex> l(S().mx);
        S().queues[*out] = info->queueFamilyIndex;
    }
}

// The game's swap-chain through XeSS FG. nullptr: made (`out`), else why not.
const char* create_xess(const VkSwapchainCreateInfoKHR* ci, HWND hwnd, DXGI_FORMAT fmt, DXGI_COLOR_SPACE_TYPE space,
                        VkSwapchainKHR* out) {
    State& s = S();
    if (!setup()) return "no D3D12 device for this graphics card";
    if (Swap* old = find(ci->oldSwapchain)) old->retired = true;
    auto sw = std::make_unique<Swap>();
    sw->hwnd = hwnd;
    sw->width = ci->imageExtent.width;
    sw->height = ci->imageExtent.height;
    sw->layers = ci->imageArrayLayers;
    sw->format = ci->imageFormat;
    RECT client{};
    if (GetClientRect(sw->hwnd, &client)) {
        sw->clientW = client.right;
        sw->clientH = client.bottom;
    }
    sw->interval = (ci->presentMode == VK_PRESENT_MODE_FIFO_KHR ||
                    ci->presentMode == VK_PRESENT_MODE_FIFO_RELAXED_KHR) ? 1 : 0;
    const uint32_t count = std::min(std::max(ci->minImageCount, 3u), kMaxImages);
    if (!make_images(*sw, *ci, count) || !make_presenter(hwnd, *sw, fmt, space)) {
        free_swap(*sw);
        return "the output could not be made";
    }
    s.dataRetryAt = 0;
    const uint64_t h = s.nextHandle++;
    logf("XeSS FG output: %ux%u, VkFormat %d, colour space %d, %u images, VSync %u",
         sw->width, sw->height, sw->format, ci->imageColorSpace, count, sw->interval);
    if (s.init.swapchain) {  // before the game's views: the HUD separation needs the images
        uint64_t images[kMaxImages]{};
        for (uint32_t i = 0; i < count; ++i) images[i] = key(sw->slots[i].image);
        s.init.swapchain(sw->width, sw->height, sw->format, ci->imageColorSpace, images, count);
    }
    s.swaps[h] = std::move(sw);
    *out = (VkSwapchainKHR)h;
    return nullptr;
}

VKAPI_ATTR VkResult VKAPI_CALL h_createSwapchain(VkDevice dev, const VkSwapchainCreateInfoKHR* ci,
                                                 const VkAllocationCallbacks* a, VkSwapchainKHR* out) {
    State& s = S();
    HWND hwnd = nullptr;
    DXGI_FORMAT fmt{};
    DXGI_COLOR_SPACE_TYPE space{};
    bool ready, holding = false, back = false;
    {
        std::lock_guard<std::mutex> l(s.mx);
        ready = s.ready && dev == s.init.device;
    }
    if (!ready || !ci || !out) return n_createSwapchain(dev, ci, a, out);
    {
        std::lock_guard<std::mutex> l(s.mx);
        auto surface = s.surfaces.find(ci->surface);
        if (surface != s.surfaces.end()) hwnd = surface->second;
        // XeFG cannot do scRGB (FP16)
        const bool can = !s.fgFailed && hwnd && dxgi_format(ci->imageFormat, ci->imageColorSpace, fmt, space) &&
                         fmt != DXGI_FORMAT_R16G16B16A16_FLOAT;
        if (!can && g_state.load() == 0) {
            g_state = -1;
            if (!s.fgFailed) logf("XeSS FG not possible with VkFormat %d, colour space %d", ci->imageFormat, ci->imageColorSpace);
        } else if (can && g_state.load() < 0) {
            g_state = 0;
        }
        if (!can) hwnd = nullptr;
        holding = s.presenter != nullptr;
    }
    if (holding) {
        // The last image is not out yet: the game destroys its old swap-chain after a refusal and asks
        // again at its next frame.
        std::lock_guard<std::mutex> l(s.mx);
        if (!s.hangs && !present_thread().drain_for(300)) {
            static int n = 0;
            if (n++ % 100 == 0) logf("no new swap-chain yet, the last image is not on the screen: the game has to ask again");
            *out = VK_NULL_HANDLE;
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        bool idle = false;
        for (auto it = s.swaps.begin(); it != s.swaps.end();) {
            if (!it->second->dropped) { ++it; continue; }
            if (!idle) wait_presenter_idle();
            idle = true;
            free_swap(*it->second);
            it = s.swaps.erase(it);
        }
    }
    const HWND window = hwnd;
    // The three calls into ens-fg run without the lock: it waits for the GPU and destroys swap-chains.
    const int wanted = hwnd && s.init.wanted ? s.init.wanted() : 1;
    if (wanted <= 0) hwnd = nullptr;
    if (hwnd && !holding && s.init.release) {
        s.init.release(dev, ci->oldSwapchain, a);
        if (s.init.wanted && s.init.wanted() <= 0) hwnd = nullptr;  // it found the device lost
    }
    VkSwapchainCreateInfoKHR mine = *ci;
    {
        std::lock_guard<std::mutex> l(s.mx);
        s.stuck = false;
        s.interpolated = static_cast<uint32_t>(std::max(wanted, 1));
        if (hwnd) {
            const char* no = create_xess(ci, hwnd, fmt, space, out);
            if (!no) return VK_SUCCESS;
            s.fgFailed = true;
            logf("XeSS FG is off for this session (%s): back to Vulkan", no);
        }
        if (s.presenter) {
            leave_window();
            back = true;
            logf("the window goes back to Vulkan");
        }
        if (s.fgFailed) g_state = -1;
        // the driver does not know our handles
        if (find(mine.oldSwapchain) || key(mine.oldSwapchain) >> 48 == 0xE5F0) mine.oldSwapchain = VK_NULL_HANDLE;
    }
    const VkResult r = n_createSwapchain(dev, &mine, a, out);
    if (r == VK_SUCCESS || !back || !window || r == VK_ERROR_DEVICE_LOST) return r;
    // Refused although it was handed over: the game would try for ever and show nothing. The
    // picture goes on through this output, without frame generation, until the next swap-chain.
    std::lock_guard<std::mutex> l(s.mx);
    if (s.fgFailed) return r;
    mine.oldSwapchain = VK_NULL_HANDLE;
    const char* no = create_xess(&mine, window, fmt, space, out);
    logf("Vulkan did not get the window back (VkResult %d): %s", r, no ? no : "the picture stays on the XeSS FG output, restart the game to use another frame generation");
    if (no) return r;
    s.stuck = true;
    return VK_SUCCESS;
}

VKAPI_ATTR void VKAPI_CALL h_destroySwapchain(VkDevice dev, VkSwapchainKHR sc, const VkAllocationCallbacks* a) {
    {
        State& s = S();
        std::lock_guard<std::mutex> l(s.mx);
        if (Swap* sw = find(sc)) {
            if (!s.hangs && !present_thread().drain_for(300)) {
                sw->retired = sw->dropped = true;
                return;
            }
            wait_presenter_idle();
            free_swap(*sw);
            s.swaps.erase(key(sc));
            return;
        }
    }
    n_destroySwapchain(dev, sc, a);
}

VKAPI_ATTR VkResult VKAPI_CALL h_getImages(VkDevice dev, VkSwapchainKHR sc, uint32_t* count, VkImage* images) {
    {
        std::lock_guard<std::mutex> l(S().mx);
        if (Swap* sw = find(sc)) {
            const uint32_t n = static_cast<uint32_t>(sw->slots.size());
            if (!images) { *count = n; return VK_SUCCESS; }
            const uint32_t m = std::min(*count, n);
            for (uint32_t i = 0; i < m; ++i) images[i] = sw->slots[i].image;
            *count = m;
            return m < n ? VK_INCOMPLETE : VK_SUCCESS;
        }
    }
    return n_getImages(dev, sc, count, images);
}

VKAPI_ATTR VkResult VKAPI_CALL h_acquire(VkDevice dev, VkSwapchainKHR sc, uint64_t timeout,
                                         VkSemaphore semaphore, VkFence fence, uint32_t* index) {
    bool ours = false, stay = false;
    {
        State& s = S();
        std::lock_guard<std::mutex> l(s.mx);
        if (Swap* sw = find(sc)) {
            if (sw->retired || !s.presenter) return VK_ERROR_OUT_OF_DATE_KHR;
            const uint32_t i = sw->next;
            // never wait without end: after 5 s the swap-chain counts as unusable
            const uint64_t ms = timeout == UINT64_MAX ? 5000 : std::min<uint64_t>((timeout + 999999) / 1000000, 5000);
            if (!wait_done(*s.presenter, sw->slots[i].done, static_cast<DWORD>(ms))) {
                if (timeout == 0) return VK_NOT_READY;
                if (timeout != UINT64_MAX) return VK_TIMEOUT;
                logf("acquire: D3D12 is not done after 5 s");
                return VK_ERROR_OUT_OF_DATE_KHR;
            }
            VkQueue q = s.init.acquireQueue;
            if (!q) q = s.lastPresentQueue;
            if (!q && !s.queues.empty()) q = s.queues.begin()->first;
            if (!q) { logf("acquire: no queue known"); return VK_ERROR_OUT_OF_DATE_KHR; }
            VkSubmitInfo si{VK_STRUCTURE_TYPE_SUBMIT_INFO};
            si.signalSemaphoreCount = semaphore ? 1 : 0;
            si.pSignalSemaphores = &semaphore;
            const auto shared = queue_lock();
            VkResult r = s.vk.vkQueueSubmit(q, 1, &si, fence);
            if (r == VK_ERROR_DEVICE_LOST) vulkan_lost();
            if (r != VK_SUCCESS) return r;
            sw->next = (i + 1) % static_cast<uint32_t>(sw->slots.size());
            *index = i;
            ours = true;
            stay = s.stuck;
        }
    }
    if (ours) return !stay && S().init.leave && S().init.leave() ? VK_SUBOPTIMAL_KHR : VK_SUCCESS;
    return n_acquire(dev, sc, timeout, semaphore, fence, index);
}

VKAPI_ATTR VkResult VKAPI_CALL h_acquire2(VkDevice dev, const VkAcquireNextImageInfoKHR* info, uint32_t* index) {
    bool ours;
    {
        std::lock_guard<std::mutex> l(S().mx);
        ours = info && find(info->swapchain) != nullptr;
    }
    if (ours) return h_acquire(dev, info->swapchain, info->timeout, info->semaphore, info->fence, index);
    return n_acquire2(dev, info, index);
}

void barrier(VkCommandBuffer cmd, VkImage image, uint32_t layers, VkImageLayout from, VkImageLayout to,
             VkAccessFlags src, VkAccessFlags dst, uint32_t srcFamily = VK_QUEUE_FAMILY_IGNORED,
             uint32_t dstFamily = VK_QUEUE_FAMILY_IGNORED, VkImageAspectFlags aspect = VK_IMAGE_ASPECT_COLOR_BIT) {
    VkImageMemoryBarrier b{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
    b.srcAccessMask = src;
    b.dstAccessMask = dst;
    b.oldLayout = from;
    b.newLayout = to;
    b.srcQueueFamilyIndex = srcFamily;
    b.dstQueueFamilyIndex = dstFamily;
    b.image = image;
    b.subresourceRange = {aspect, 0, 1, 0, layers};
    S().vk.vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
                                0, 0, nullptr, 0, nullptr, 1, &b);
}

// The whole of a colour image; `from` is TRANSFER_SRC, `to` TRANSFER_DST.
void copy_image(VkCommandBuffer cmd, VkImage from, VkImage to, uint32_t width, uint32_t height) {
    VkImageCopy region{};
    region.srcSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
    region.dstSubresource = region.srcSubresource;
    region.extent = {width, height, 1};
    S().vk.vkCmdCopyImage(cmd, from, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, to, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                          1, &region);
}

// Shared textures and buffers to fit the game's textures.
bool make_data(Slot& t, const EnsxFrame& f) {
    State& s = S();
    const VkDevice dev = s.init.device;
    if (t.depthW == f.depthWidth && t.depthH == f.depthHeight && t.motionW == f.motionWidth &&
        t.motionH == f.motionHeight)
        return true;
    wait_presenter_idle();
    if (s.hangs) return false;
    free_data(t);
    if (ensx_create_image(s.bridge, f.depthWidth, f.depthHeight, VK_FORMAT_R32_SFLOAT, &t.depth) != 0 ||
        ensx_create_image(s.bridge, f.motionWidth, f.motionHeight, VK_FORMAT_R16G16_SFLOAT, &t.motion) != 0) {
        logf("depth/motion: %s", ensx_last_error());
        return false;
    }
    VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
    bci.size = static_cast<VkDeviceSize>(f.depthWidth) * f.depthHeight * 4;
    bci.usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    if (s.vk.vkCreateBuffer(dev, &bci, nullptr, &t.depthBuffer) != VK_SUCCESS) return false;
    VkMemoryRequirements req{};
    s.vk.vkGetBufferMemoryRequirements(dev, t.depthBuffer, &req);
    VkPhysicalDeviceMemoryProperties mem{};
    s.vk.vkGetPhysicalDeviceMemoryProperties(s.init.physical, &mem);
    const uint32_t type = ensx::memory_type(mem, req.memoryTypeBits);
    if (type == UINT32_MAX) return false;
    VkMemoryAllocateInfo alloc{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, nullptr, req.size, type};
    if (s.vk.vkAllocateMemory(dev, &alloc, nullptr, &t.depthMemory) != VK_SUCCESS ||
        s.vk.vkBindBufferMemory(dev, t.depthBuffer, t.depthMemory, 0) != VK_SUCCESS)
        return false;
    t.depthW = f.depthWidth;
    t.depthH = f.depthHeight;
    t.motionW = f.motionWidth;
    t.motionH = f.motionHeight;
    logf("depth %ux%u (VkFormat %d), motion %ux%u (VkFormat %d), rendered %ux%u", f.depthWidth, f.depthHeight,
         f.depthFormat, f.motionWidth, f.motionHeight, f.motionFormat, f.renderWidth, f.renderHeight);
    return true;
}

void record_data(VkCommandBuffer cmd, Slot& t, const EnsxFrame& f, uint32_t family) {
    State& s = S();
    const bool direct = f.depthFormat == VK_FORMAT_R32_SFLOAT;
    VkImageAspectFlags depthAspect = direct ? VK_IMAGE_ASPECT_COLOR_BIT : VK_IMAGE_ASPECT_DEPTH_BIT;
    const VkImageAspectFlags depthBarrier =
        f.depthFormat == VK_FORMAT_D32_SFLOAT_S8_UINT ? depthAspect | VK_IMAGE_ASPECT_STENCIL_BIT : depthAspect;
    auto game = [&](VkImage image, VkImageAspectFlags aspect, VkImageLayout from, VkImageLayout to) {
        barrier(cmd, image, 1, from, to, VK_ACCESS_MEMORY_WRITE_BIT,
                VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT, VK_QUEUE_FAMILY_IGNORED,
                VK_QUEUE_FAMILY_IGNORED, aspect);
    };
    auto target = [&](VkImage image) {
        barrier(cmd, image, 1, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 0,
                VK_ACCESS_TRANSFER_WRITE_BIT);
    };
    auto release = [&](VkImage image) {
        barrier(cmd, image, 1, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_GENERAL,
                VK_ACCESS_TRANSFER_WRITE_BIT, 0, family, VK_QUEUE_FAMILY_EXTERNAL);
    };
    game(f.depth, depthBarrier, f.depthLayout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    game(f.motion, VK_IMAGE_ASPECT_COLOR_BIT, f.motionLayout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    target(t.depth.image);
    target(t.motion.image);

    copy_image(cmd, f.motion, t.motion.image, f.motionWidth, f.motionHeight);
    if (direct) {
        copy_image(cmd, f.depth, t.depth.image, f.depthWidth, f.depthHeight);
    } else {
        VkBufferImageCopy region{};
        region.imageSubresource = {depthAspect, 0, 0, 1};
        region.imageExtent = {f.depthWidth, f.depthHeight, 1};
        s.vk.vkCmdCopyImageToBuffer(cmd, f.depth, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, t.depthBuffer, 1, &region);
        VkBufferMemoryBarrier b{VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER};
        b.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
        b.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
        b.srcQueueFamilyIndex = b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
        b.buffer = t.depthBuffer;
        b.size = VK_WHOLE_SIZE;
        s.vk.vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0,
                                  nullptr, 1, &b, 0, nullptr);
        region.imageSubresource.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
        s.vk.vkCmdCopyBufferToImage(cmd, t.depthBuffer, t.depth.image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1,
                                    &region);
    }
    release(t.depth.image);
    release(t.motion.image);
    if (f.hudless) {
        game(f.hudless, VK_IMAGE_ASPECT_COLOR_BIT, f.hudlessLayout, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        target(t.hud.image);
        copy_image(cmd, f.hudless, t.hud.image, t.hudW, t.hudH);
        release(t.hud.image);
        game(f.hudless, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, f.hudlessLayout);
    }
    game(f.depth, depthBarrier, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, f.depthLayout);
    game(f.motion, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, f.motionLayout);
}

// Checks what comes from ens-fg and prepares the slot.
bool fetch_data(VkQueue queue, const Swap& sw, Slot& t, EnsxFrame& f) {
    State& s = S();
    // Call frame() after a copy error too: ens-fg counts its frames by it
    if (!s.presenter->fg || !s.init.frame(queue, sw.width, sw.height, &f) || s.presented < s.dataRetryAt) return false;
    const bool depthOk = f.depthFormat == VK_FORMAT_D32_SFLOAT || f.depthFormat == VK_FORMAT_D32_SFLOAT_S8_UINT ||
                         f.depthFormat == VK_FORMAT_R32_SFLOAT;
    if (!depthOk || f.motionFormat != VK_FORMAT_R16G16_SFLOAT) {
        static int n = 0;
        if (n++ < 4) logf("format not supported: depth %d, motion %d", f.depthFormat, f.motionFormat);
        return false;
    }
    if (!f.depth || !f.motion || !f.renderWidth || !f.renderHeight ||
        f.depthLayout == VK_IMAGE_LAYOUT_UNDEFINED || f.motionLayout == VK_IMAGE_LAYOUT_UNDEFINED) {
        static int n = 0;
        if (n++ < 4) logf("depth/motion without a valid state: layout %d / %d", f.depthLayout, f.motionLayout);
        return false;
    }
    if (f.renderWidth > f.depthWidth || f.renderHeight > f.depthHeight ||
        f.renderWidth > f.motionWidth || f.renderHeight > f.motionHeight) {
        static int n = 0;
        if (n++ < 4) logf("rendered area %ux%u larger than depth %ux%u / motion %ux%u", f.renderWidth, f.renderHeight,
                          f.depthWidth, f.depthHeight, f.motionWidth, f.motionHeight);
        return false;
    }
    if (!make_data(t, f)) {
        s.dataRetryAt = s.presented + 600;  // often only for a moment, while a map loads
        static int n = 0;
        if (n++ < 10) logf("no memory for depth / motion: no generated frames, next try in 600 frames");
        return false;
    }
    // Image without the HUD: only if it fits the output format. Every change goes to the log, or nobody notices.
    const bool unfit = f.hudless && (f.hudlessFormat != sw.format || f.hudlessLayout == VK_IMAGE_LAYOUT_UNDEFINED);
    const int hudState = !f.hudless ? 1 : unfit ? 2 : 0;
    static int lastHudState = 0, hudLines = 0;
    if (hudState != lastHudState && hudLines < 40) {
        ++hudLines;
        const auto frame = static_cast<unsigned long long>(s.presented);
        if (hudState == 1) logf("no image without the HUD: ens-fg has none (frame %llu)", frame);
        else if (hudState == 2) logf("image without the HUD not used: VkFormat %d, output %d, layout %d (frame %llu)",
                                     f.hudlessFormat, sw.format, f.hudlessLayout, frame);
        else logf("image without the HUD is back (frame %llu)", frame);
    }
    lastHudState = hudState;
    if (unfit) f.hudless = VK_NULL_HANDLE;
    if (f.hudless && !t.hud.image &&
        ensx_create_image(s.bridge, sw.width, sw.height, sw.format, &t.hud) != 0) {
        static int n = 0;
        if (n++ < 4) logf("texture without the HUD: %s", ensx_last_error());
        f.hudless = VK_NULL_HANDLE;
    }
    t.hudW = sw.width;
    t.hudH = sw.height;
    return true;
}

bool record_copy(Swap& sw, Slot& t, uint32_t family, const EnsxFrame* data) {
    State& s = S();
    const VkDevice dev = s.init.device;
    if (sw.poolFamily != family) {
        if (sw.pool) {
            s.vk.vkDeviceWaitIdle(dev);
            s.vk.vkDestroyCommandPool(dev, sw.pool, nullptr);
            sw.pool = VK_NULL_HANDLE;
        }
        VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, nullptr,
                                    VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, family};
        if (s.vk.vkCreateCommandPool(dev, &pci, nullptr, &sw.pool) != VK_SUCCESS) return false;
        for (Slot& x : sw.slots) {
            VkCommandBufferAllocateInfo ai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, nullptr,
                                           sw.pool, VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
            if (s.vk.vkAllocateCommandBuffers(dev, &ai, &x.cmd) != VK_SUCCESS) return false;
        }
        sw.poolFamily = family;
    }
    s.vk.vkResetCommandBuffer(t.cmd, 0);
    VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, nullptr,
                                VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT, nullptr};
    if (s.vk.vkBeginCommandBuffer(t.cmd, &bi) != VK_SUCCESS) return false;
    barrier(t.cmd, t.image, sw.layers, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            VK_ACCESS_MEMORY_WRITE_BIT, VK_ACCESS_TRANSFER_READ_BIT);
    barrier(t.cmd, t.shared.image, 1, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            0, VK_ACCESS_TRANSFER_WRITE_BIT);
    copy_image(t.cmd, t.image, t.shared.image, sw.width, sw.height);
    barrier(t.cmd, t.shared.image, 1, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_GENERAL,
            VK_ACCESS_TRANSFER_WRITE_BIT, 0, family, VK_QUEUE_FAMILY_EXTERNAL);
    barrier(t.cmd, t.image, sw.layers, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
            VK_ACCESS_TRANSFER_READ_BIT, VK_ACCESS_MEMORY_READ_BIT);
    if (data) record_data(t.cmd, t, *data, family);
    return s.vk.vkEndCommandBuffer(t.cmd) == VK_SUCCESS;
}

// Signals `doneValue` in every case: the slot is free again after that.
bool d3d_present(Presenter& p, Swap& sw, Slot& t, uint64_t vkValue, uint64_t doneValue, uint32_t id, const EnsxFrame* data) {
    State& s = S();
    auto* queue = static_cast<ID3D12CommandQueue*>(ensx_d3d12_queue(s.bridge));
    ComPtr<ID3D12Resource> back;
    HRESULT hr = queue->Wait(static_cast<ID3D12Fence*>(s.toD3d.d3d12), vkValue);
    if (SUCCEEDED(hr)) hr = p.chain->GetBuffer(p.chain->GetCurrentBackBufferIndex(), IID_PPV_ARGS(&back));
    if (SUCCEEDED(hr)) hr = t.allocator->Reset();
    if (SUCCEEDED(hr)) hr = t.list->Reset(t.allocator.Get(), nullptr);
    if (SUCCEEDED(hr)) {
        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition.pResource = back.Get();
        b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_PRESENT;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_DEST;
        t.list->ResourceBarrier(1, &b);
        t.list->CopyResource(back.Get(), static_cast<ID3D12Resource*>(t.shared.d3d12));
        std::swap(b.Transition.StateBefore, b.Transition.StateAfter);
        t.list->ResourceBarrier(1, &b);
        hr = t.list->Close();
    }
    if (SUCCEEDED(hr)) {
        ID3D12CommandList* lists[] = {t.list.Get()};
        queue->ExecuteCommandLists(1, lists);
        const UINT flags = (sw.interval == 0 && p.flags) ? DXGI_PRESENT_ALLOW_TEARING : 0;
        if (p.fg)
            p.fg->beforePresent(id, data, static_cast<ID3D12Resource*>(t.depth.d3d12),
                                static_cast<ID3D12Resource*>(t.motion.d3d12),
                                data && data->hudless ? static_cast<ID3D12Resource*>(t.hud.d3d12) : nullptr,
                                sw.width, sw.height);
        hr = p.chain->Present(sw.interval, flags);
        if (p.fg) p.fg->afterPresent(id);
        g_shown = p.fg ? static_cast<int>(p.fg->lastShown()) : 1;
    }
    queue->Signal(p.done.Get(), doneValue);  // after the Vulkan copy, which the queue waits for
    if (FAILED(hr)) {
        static int n = 0;
        if (n++ < 8) logf("D3D12 Present 0x%08lx", static_cast<unsigned long>(hr));
        return false;
    }
    return true;
}

VKAPI_ATTR VkResult VKAPI_CALL h_present(VkQueue queue, const VkPresentInfoKHR* info) {
    using Clock = std::chrono::steady_clock;
    const auto us = [](Clock::duration d) {
        return static_cast<uint32_t>(std::chrono::duration_cast<std::chrono::microseconds>(d).count());
    };
    const auto begin = Clock::now();
    State& s = S();
    std::shared_ptr<ensx::Xefg> pace;
    VkResult result = VK_SUCCESS;
    {
        std::lock_guard<std::mutex> l(s.mx);
        Swap* sw = (info && info->swapchainCount == 1) ? find(info->pSwapchains[0]) : nullptr;
        if (sw) {
            s.lastPresentQueue = queue;
            g_gameQueue = queue;
            const uint32_t i = info->pImageIndices[0];
            RECT rc{};
            if (sw->retired || !s.presenter || i >= sw->slots.size() || (s.presenter->fg && s.presenter->fg->broken()))
                result = VK_ERROR_OUT_OF_DATE_KHR;
            else if (GetClientRect(sw->hwnd, &rc) && rc.right > 0 && rc.bottom > 0 &&
                     (rc.right != sw->clientW || rc.bottom != sw->clientH))
                // The window changed since: the game makes a new swap-chain. Not compared with the
                // image size: in fullscreen below the screen's resolution the two always differ
                // (DXGI scales the image), and the game would rebuild every frame.
                result = VK_ERROR_OUT_OF_DATE_KHR;

            // The previous frame is out, and what the present thread used is free from here on.
            if (!s.hangs && !present_thread().drain_for(2000)) {
                logf("the previous image is not out after 2 s: the game makes a new swap-chain");
                result = VK_ERROR_OUT_OF_DATE_KHR;
            }
            last_present_failed(result);

            auto family = s.queues.find(queue);
            EnsxFrame frame{};
            bool data = result == VK_SUCCESS && fetch_data(queue, *sw, sw->slots[i], frame);
            // after fetch_data, where ens-fg set the limit. XeLL wants the GPU to be idle for this.
            const uint32_t limit = g_limit.load();
            if (result == VK_SUCCESS && s.presenter->fg && s.presenter->fg->limit() != limit) {
                wait_presenter_idle();
                s.presenter->fg->setLimit(limit);
            }
            if (result == VK_SUCCESS &&
                (family == s.queues.end() || !record_copy(*sw, sw->slots[i], family->second, data ? &frame : nullptr))) {
                static int n = 0;
                if (n++ < 4) logf("copy not possible (queue %s)", family == s.queues.end() ? "unknown" : "known");
                result = VK_ERROR_OUT_OF_DATE_KHR;
            }

            // The game's semaphores are consumed in any case.
            VkFence presentFence = VK_NULL_HANDLE;
            for (auto* n = static_cast<const VkBaseInStructure*>(info->pNext); n; n = n->pNext)
                if (n->sType == VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_FENCE_INFO_EXT)
                    presentFence = reinterpret_cast<const VkSwapchainPresentFenceInfoEXT*>(n)->pFences[0];
            std::vector<VkPipelineStageFlags> stages(info->waitSemaphoreCount, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT);
            const uint64_t value = s.toD3dValue + 1;
            VkTimelineSemaphoreSubmitInfo timeline{VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO};
            timeline.signalSemaphoreValueCount = 1;
            timeline.pSignalSemaphoreValues = &value;
            VkSubmitInfo si{VK_STRUCTURE_TYPE_SUBMIT_INFO};
            si.waitSemaphoreCount = info->waitSemaphoreCount;
            si.pWaitSemaphores = info->pWaitSemaphores;
            si.pWaitDstStageMask = stages.data();
            if (result == VK_SUCCESS) {
                si.pNext = &timeline;
                si.commandBufferCount = 1;
                si.pCommandBuffers = &sw->slots[i].cmd;
                si.signalSemaphoreCount = 1;
                si.pSignalSemaphores = &s.toD3d.semaphore;
            }
            auto fg = (result == VK_SUCCESS) ? s.presenter->fg : nullptr;
            if (fg) fg->submitBegin();
            VkResult vr;
            {
                const auto shared = queue_lock();
                vr = s.vk.vkQueueSubmit(queue, 1, &si, presentFence);
            }
            if (fg) fg->submitEnd();
            if (vr != VK_SUCCESS) {
                logf("vkQueueSubmit at present -> %d", vr);
                if (vr == VK_ERROR_DEVICE_LOST) vulkan_lost();
                result = vr;
            } else if (result == VK_SUCCESS) {
                s.toD3dValue = value;
                Presenter& p = *s.presenter;
                Slot& slot = sw->slots[i];
                slot.done = ++p.doneValue;
                const uint32_t id = fg ? fg->frameId() : 0;
                if (p.ownThread)
                    present_thread().post({&p, sw, &slot, value, slot.done, id, data, frame});
                else if (!d3d_present(p, *sw, slot, value, slot.done, id, data ? &frame : nullptr))
                    result = present_failed();
                else
                    s.fgErrors = 0;
                if (result == VK_SUCCESS && (++s.presented == 1 || s.presented == 600))
                    logf("%llu frames shown through D3D12", static_cast<unsigned long long>(s.presented));
            }
            if (info->pResults) info->pResults[0] = result;
            pace = fg;
        } else {
            result = VK_NOT_READY;  // marks: not our swap-chain
        }
    }
    if (result == VK_NOT_READY) return n_present(queue, info);
    const auto wait = Clock::now();
    if (pace) pace->pace();  // XeLL waits here, without holding the lock
    const auto end = Clock::now();
    g_waitUs = us(end - wait);
    g_presentUs = us(end - begin);
    return result;
}

VKAPI_ATTR void VKAPI_CALL h_setHdr(VkDevice dev, uint32_t n, const VkSwapchainKHR* scs, const VkHdrMetadataEXT* meta) {
    for (uint32_t i = 0; i < n; ++i) {
        bool ours;
        {
            std::lock_guard<std::mutex> l(S().mx);
            ours = find(scs[i]) != nullptr;
        }
        if (!ours) n_setHdr(dev, 1, &scs[i], &meta[i]);
    }
}

VKAPI_ATTR VkResult VKAPI_CALL h_waitPresent(VkDevice dev, VkSwapchainKHR sc, uint64_t id, uint64_t timeout) {
    {
        std::lock_guard<std::mutex> l(S().mx);
        if (find(sc)) return VK_SUCCESS;
    }
    return n_waitPresent(dev, sc, id, timeout);
}

VKAPI_ATTR VkResult VKAPI_CALL h_waitPresent2(VkDevice dev, VkSwapchainKHR sc, const VkPresentWait2InfoKHR* info) {
    {
        std::lock_guard<std::mutex> l(S().mx);
        if (find(sc)) return VK_SUCCESS;
    }
    return n_waitPresent2(dev, sc, info);
}

VKAPI_ATTR void VKAPI_CALL h_destroyDevice(VkDevice dev, const VkAllocationCallbacks* a) {
    {
        State& s = S();
        std::lock_guard<std::mutex> l(s.mx);
        if (s.ready && dev == s.init.device) {
            if (s.bridge) {
                if (s.vk.vkDeviceWaitIdle(dev) == VK_ERROR_DEVICE_LOST) vulkan_lost();
                wait_presenter_idle();
                for (auto& [h, sw] : s.swaps) free_swap(*sw);
                s.swaps.clear();
                drop_presenter();
                g_state = 0;
                if (!s.hangs) {
                    ensx_destroy_fence(s.bridge, &s.toD3d);
                    ensx_destroy(s.bridge);
                }
                s.bridge = nullptr;
            }
            logf("device ends, %llu frames shown through D3D12", static_cast<unsigned long long>(s.presented));
            s.ready = false;
            s.queues.clear();
            s.lastPresentQueue = VK_NULL_HANDLE;
            g_gameQueue = VK_NULL_HANDLE;
        }
    }
    n_destroyDevice(dev, a);
}

} // namespace

// The graphics card of the game's Vulkan device; false: not known, or the device was made without
// the extensions for images shared with D3D12.
bool game_adapter(LUID* luid) {
    EnsxInit init;
    {
        std::lock_guard<std::mutex> l(S().mx);
        if (!S().ready) return false;
        init = S().init;
    }
    auto gdpa = reinterpret_cast<PFN_vkGetDeviceProcAddr>(init.gipa(init.instance, "vkGetDeviceProcAddr"));
    auto props2 = reinterpret_cast<PFN_vkGetPhysicalDeviceProperties2>(init.gipa(init.instance, "vkGetPhysicalDeviceProperties2"));
    if (!gdpa || !props2 || !gdpa(init.device, "vkGetMemoryWin32HandlePropertiesKHR") || !gdpa(init.device, "vkImportSemaphoreWin32HandleKHR"))
        return false;
    VkPhysicalDeviceIDProperties id{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES};
    VkPhysicalDeviceProperties2 props{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &id};
    props2(init.physical, &props);
    std::memcpy(luid, id.deviceLUID, sizeof *luid);
    return id.deviceLUIDValid;
}

extern "C" {

void ensx_present_init(const EnsxInit* init) {
    State& s = S();
    std::lock_guard<std::mutex> l(s.mx);
    if (!init || s.ready) return;
    if (init->size != sizeof(EnsxInit) || init->frameSize != sizeof(EnsxFrame)) {
        g_state = -1;  // DLLs of two builds; nothing in the struct can be trusted, not even log
        return;
    }
    s.init = *init;
    s.ready = true;
    g_shareQueue = !init->acquireQueue;
    logf("XeSS FG bridge ready, acquire queue %s", init->acquireQueue ? "of the mod" : "of the game");
}

void* ensx_hook(const char* name, void* next) {
    if (!name || !next) return next;
#define HOOK(vk, var, fn)                                            \
    if (std::strcmp(name, #vk) == 0) {                               \
        if (next != reinterpret_cast<void*>(&fn))                    \
            var = reinterpret_cast<PFN_##vk>(next);                  \
        return reinterpret_cast<void*>(&fn);                         \
    }
    HOOK(vkCreateWin32SurfaceKHR, n_createSurface, h_createSurface)
    HOOK(vkDestroySurfaceKHR, n_destroySurface, h_destroySurface)
    HOOK(vkGetDeviceQueue, n_getQueue, h_getQueue)
    HOOK(vkGetDeviceQueue2, n_getQueue2, h_getQueue2)
    HOOK(vkCreateSwapchainKHR, n_createSwapchain, h_createSwapchain)
    HOOK(vkDestroySwapchainKHR, n_destroySwapchain, h_destroySwapchain)
    HOOK(vkGetSwapchainImagesKHR, n_getImages, h_getImages)
    HOOK(vkAcquireNextImageKHR, n_acquire, h_acquire)
    HOOK(vkAcquireNextImage2KHR, n_acquire2, h_acquire2)
    HOOK(vkQueuePresentKHR, n_present, h_present)
    HOOK(vkSetHdrMetadataEXT, n_setHdr, h_setHdr)
    HOOK(vkWaitForPresentKHR, n_waitPresent, h_waitPresent)
    HOOK(vkWaitForPresent2KHR, n_waitPresent2, h_waitPresent2)
    HOOK(vkDestroyDevice, n_destroyDevice, h_destroyDevice)
    HOOK(vkCreateImage, n_createImage, h_createImage)
    HOOK(vkQueueSubmit, n_submit, h_submit)
    HOOK(vkQueueSubmit2, n_submit2, h_submit2)
    HOOK(vkQueueSubmit2KHR, n_submit2khr, h_submit2khr)
    HOOK(vkQueueBindSparse, n_bindSparse, h_bindSparse)
#undef HOOK
    return next;
}

int ensx_state(void) { return g_state.load(); }
int ensx_max_interpolated(void) { return g_maxInterpolated.load(); }
int ensx_last_shown(void) { return g_shown.load(); }
uint32_t ensx_last_present_us(uint32_t* waited) {
    if (waited) *waited = g_waitUs.load();
    return g_presentUs.load();
}
void ensx_set_limit(uint32_t fps) { g_limit = fps; }
void ensx_offer_unlocker(void* module) { ensx::unlocker::offer(module); }
int ensx_unlocker_state(void) { return ensx::unlocker::state(); }

} // extern "C"
