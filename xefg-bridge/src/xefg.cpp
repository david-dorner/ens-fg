#include "xefg.h"
#include "common.h"
#include "unlocker.h"

#include <xell/xell_d3d12.h>
#include <xess_fg/xefg_swapchain_d3d12.h>

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstring>
#include <string>

#ifndef CREATE_WAITABLE_TIMER_HIGH_RESOLUTION
#define CREATE_WAITABLE_TIMER_HIGH_RESOLUTION 0x00000002
#endif

#define XELL_FNS(X) \
    X(xellD3D12CreateContext) X(xellDestroyContext) X(xellSetSleepMode) X(xellSleep) X(xellAddMarkerData)
#define XEFG_FNS(X) \
    X(xefgSwapChainD3D12CreateContext) X(xefgSwapChainSetLatencyReduction) X(xefgSwapChainSetLoggingCallback) \
    X(xefgSwapChainD3D12InitFromSwapChainDesc) X(xefgSwapChainD3D12GetSwapChainPtr) \
    X(xefgSwapChainSetNumInterpolatedFrames) X(xefgSwapChainSetEnabled) X(xefgSwapChainSetUiCompositionState) \
    X(xefgSwapChainD3D12TagFrameResource) X(xefgSwapChainTagFrameConstants) \
    X(xefgSwapChainGetProperties) X(xefgSwapChainSetPresentId) X(xefgSwapChainGetLastPresentStatus) X(xefgSwapChainDestroy)

namespace ensx {
namespace {

// The folder of this DLL (libxess_fg.dll and libxell.dll are there too).
std::wstring own_dir() {
    HMODULE self = nullptr;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                       reinterpret_cast<LPCWSTR>(&own_dir), &self);
    wchar_t path[1024];
    const DWORD n = GetModuleFileNameW(self, path, 1024);
    std::wstring s(path, n < 1024 ? n : 0);
    const size_t slash = s.find_last_of(L"\\/");
    return slash == std::wstring::npos ? std::wstring() : s.substr(0, slash + 1);
}

void xefg_log(const char* message, xefg_swapchain_logging_level_t level, void* user) {
    static int n = 0;
    if (message && n < 40) {
        ++n;
        say(reinterpret_cast<Xefg::Log>(user), "Intel (level %d): %s", static_cast<int>(level), message);
    }
}

// Below this many rendered frames per second XeLL's own limit is not reliable on Intel Arc. Measured on
// an Arc 140V with 120 Hz: at 25 and less every rendered frame takes one refresh of the screen too long;
// at 30 it did so for ten minutes and was exact later; at 36 it was a little too low at times.
constexpr uint32_t kXellLimitFrom = 50;

// Whether the bridge limits itself instead of XeLL. `images`: shown per rendered frame.
constexpr bool limits_itself(uint32_t fps, uint32_t images) { return fps && fps < kXellLimitFrom * images; }
static_assert(limits_itself(48, 2) && limits_itself(90, 3) && limits_itself(120, 4) && limits_itself(90, 2));
static_assert(!limits_itself(120, 2) && !limits_itself(150, 3) && !limits_itself(240, 4) && !limits_itself(0, 4));

// A frame limit of our own: wait() returns `images` / `fps` seconds after the time it returned before.
class Limiter {
public:
    Limiter() : timer(CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS)) {
        QueryPerformanceFrequency(&freq);
    }
    ~Limiter() { if (timer) CloseHandle(timer); }
    Limiter(const Limiter&) = delete;
    Limiter& operator=(const Limiter&) = delete;

    void wait(uint32_t fps, uint32_t images) {
        const int64_t period = freq.QuadPart * images / fps;
        int64_t t = now();
        // the start of the next frame counts from the planned one: a little too late once does not add up
        const int64_t due = last + period;
        if (!last || t - due > period / 4 || due - t > period) { last = t; return; }
        last = due;
        // the timer up to the last millisecond, it can be late
        const int64_t coarse = (due - t) * 10'000'000 / freq.QuadPart - 10'000;
        LARGE_INTEGER in{};
        in.QuadPart = -coarse;  // negative: from now on, in 100 ns
        if (coarse > 0 && timer && SetWaitableTimer(timer, &in, 0, nullptr, nullptr, FALSE))
            WaitForSingleObject(timer, 1000);
        while ((t = now()) < due) {
            if (due - t > freq.QuadPart / 500) Sleep(1);  // no timer (Windows before 10 1803)
            else YieldProcessor();
        }
    }
    void reset() { last = 0; }

private:
    static int64_t now() { LARGE_INTEGER t{}; QueryPerformanceCounter(&t); return t.QuadPart; }
    HANDLE timer{};
    LARGE_INTEGER freq{};
    int64_t last{};  // when the last frame should have started
};

}  // namespace

struct Xefg::Impl {
    Log log{};
#define DECLARE(n) decltype(&::n) n{};
    XELL_FNS(DECLARE)
    XEFG_FNS(DECLARE)
#undef DECLARE
    xell_context_handle_t xell{};
    xefg_swapchain_handle_t fg{};
    uint32_t interpolated{1};
    uint32_t limit{};         // frame limit, as last asked for
    uint32_t limitImages{1};  // and the images per rendered frame it was set for
    Limiter limiter;          // game thread
    bool ownLimit{};          // it limits, not XeLL
    std::atomic<uint32_t> images{1};  // shown per rendered frame now
    std::atomic<int64_t> limiterTicks{};  // its waits since the last status line
    int limitLines{};
    uint32_t maxInterpolated{1};
    std::atomic<bool> submitted{false};  // the game has handed this frame's first work to the GPU
    std::atomic<uint32_t> id{1};         // frame number, the same for XeLL and XeFG
    uint32_t tagged{};        // frames with data in a row
    bool enabled{};
    bool ready{};
    std::atomic<bool> broken{};
    int lastResult{};
    std::atomic<int> errors{};  // game thread and present thread
    uint64_t rendered{}, output{}, withData{}, withHud{};
    uint64_t lastRendered{};  // for the frame rate since the last status line
    uint64_t lastOutput{};
    ULONGLONG since{};
    LARGE_INTEGER last{}, freq{};  // GetTickCount64 is too coarse for frame times (10-16 ms)
    bool uiInterpolated{};
    // XeLL's marks since the last status line: frames whose first submit was seen before Present, how
    // long before (QPC ticks), and submits on other queues that came earlier (they do not count).
    std::atomic<int64_t> firstSubmit{};
    std::atomic<uint32_t> early{}, others{};
    std::atomic<int64_t> earlyTicks{};
    std::atomic<int64_t> sleepTicks{};  // since the last status line: XeLL's wait (game thread)
    double presentMs{};                 // and Present (present thread)
    LARGE_INTEGER presentStart{};
    uint32_t lastShown{1};
    inline static int shown{};     // lines about the frame data, for the whole session

    void marker(xell_latency_marker_type_t m) { marker(m, id); }
    void marker(xell_latency_marker_type_t m, uint32_t frame) {
        if (ready) xellAddMarkerData(xell, frame, m);
    }
    void check(const char* what, int r) {
        if (r != 0 && errors < 12) {
            ++errors;
            say(log, "%s -> %d", what, r);
        }
    }
    void enable(bool on) {
        if (!ready || on == enabled) return;
        const int r = xefgSwapChainSetEnabled(fg, on ? 1 : 0);
        check("xefgSwapChainSetEnabled", r);
        if (r >= 0) enabled = on;
        images = enabled ? interpolated + 1 : 1;
        static int n = 0;
        if (n++ < 20) say(log, "generated images %s (rc %d)", on ? "on" : "off", r);
    }
};

std::shared_ptr<Xefg> Xefg::create(ID3D12Device* device, uint32_t interpolated, Log log) {
    std::shared_ptr<Xefg> x(new Xefg);
    x->p = std::make_unique<Impl>();
    Impl& s = *x->p;
    s.log = log;
    // Intel's own maximum is 3 (4x); MFG-Unlocker's is 5
    const uint32_t most = unlocker::state() == unlocker::InUse ? 5 : 3;
    s.interpolated = std::clamp(interpolated, 1u, most);
    QueryPerformanceFrequency(&s.freq);
    const std::wstring dir = own_dir();
    HMODULE ll = LoadLibraryExW((dir + L"libxell.dll").c_str(), nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    HMODULE fg = LoadLibraryExW((dir + L"libxess_fg.dll").c_str(), nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    if (!ll || !fg) {
        say(log, "libxell.dll / libxess_fg.dll do not load");
        return nullptr;
    }
#define LOAD(mod, n) \
    s.n = reinterpret_cast<decltype(&::n)>(GetProcAddress(mod, #n)); \
    if (!s.n) { say(log, "missing function: " #n); return nullptr; }
#define LOAD_LL(n) LOAD(ll, n)
#define LOAD_FG(n) LOAD(fg, n)
    XELL_FNS(LOAD_LL)
    XEFG_FNS(LOAD_FG)
#undef LOAD_FG
#undef LOAD_LL
#undef LOAD
    int r = s.xellD3D12CreateContext(device, &s.xell);
    if (r != 0) { say(log, "XeLL context -> %d", r); s.xell = nullptr; return nullptr; }
    r = s.xefgSwapChainD3D12CreateContext(device, &s.fg);
    if (r < 0) { say(log, "XeFG context -> %d", r); s.fg = nullptr; return nullptr; }
    r = s.xefgSwapChainSetLatencyReduction(s.fg, s.xell);
    if (r < 0) { say(log, "connecting XeFG to XeLL -> %d", r); return nullptr; }
    xefg_swapchain_properties_t props{};
    r = s.xefgSwapChainGetProperties(s.fg, &props);
    s.check("xefgSwapChainGetProperties", r);
    if (r >= 0 && props.maxSupportedInterpolations) s.maxInterpolated = std::min(props.maxSupportedInterpolations, most);
    if (r >= 0 && props.maxSupportedInterpolations && s.interpolated > props.maxSupportedInterpolations) {
        say(log, "%u generated images asked for, the GPU can do %u", s.interpolated, props.maxSupportedInterpolations);
        s.interpolated = props.maxSupportedInterpolations;
    }
    s.xefgSwapChainSetLoggingCallback(s.fg, XEFG_SWAPCHAIN_LOGGING_LEVEL_WARNING, &xefg_log,
                                      reinterpret_cast<void*>(log));
    return x;
}

// xefg_swapchain.h on xefgSwapChainSetNumInterpolatedFrames: after any error but this one XeSS FG has
// switched itself off and the swap-chain has to be made anew.
static bool fatal(int r) { return r < 0 && r != XEFG_SWAPCHAIN_RESULT_ERROR_INVALID_ARGUMENT; }

uint32_t Xefg::maxInterpolated() const { return p->maxInterpolated; }

Xefg::~Xefg() {
    if (!p) return;
    disable();
    if (p->fg && p->xefgSwapChainDestroy) p->check("xefgSwapChainDestroy", p->xefgSwapChainDestroy(p->fg));
    if (p->xell && p->xellDestroyContext) p->xellDestroyContext(p->xell);  // only after XeFG
}

void Xefg::interpolateUi(bool on) { p->uiInterpolated = on; }

bool Xefg::init(ID3D12CommandQueue* queue, IDXGIFactory2* factory, HWND hwnd,
                const DXGI_SWAP_CHAIN_DESC1& desc, IDXGISwapChain3** out) {
    Impl& s = *p;
    xefg_swapchain_d3d12_init_params_t init{};
    init.initFlags = XEFG_SWAPCHAIN_INIT_FLAG_INVERTED_DEPTH;
    init.maxInterpolatedFrames = XEFG_SWAPCHAIN_USE_MAX_SUPPORTED_INTERPOLATED_FRAMES;
    init.uiMode = XEFG_SWAPCHAIN_UI_MODE_AUTO;
    int r = s.xefgSwapChainD3D12InitFromSwapChainDesc(s.fg, hwnd, &desc, nullptr, queue, factory, &init);
    if (r < 0) { say(s.log, "creating the XeFG swap-chain -> %d", r); return false; }
    r = s.xefgSwapChainD3D12GetSwapChainPtr(s.fg, IID_PPV_ARGS(out));
    if (r < 0 || !*out) { say(s.log, "getting the XeFG swap-chain -> %d", r); return false; }
    const int nr = s.xefgSwapChainSetNumInterpolatedFrames(s.fg, s.interpolated);
    s.check("xefgSwapChainSetNumInterpolatedFrames", nr);
    s.broken = fatal(nr);
    // By default XeSS FG interpolates the HUD and menus with the scene (ghosting in menus) and only
    // looks at the HUD-less image. With composition it generates from the HUD-less image and puts
    // the UI of the rendered frame on top.
    if (s.uiInterpolated)
        say(s.log, "HUD and menus are interpolated (xefg_ui=0)");
    else
        s.check("xefgSwapChainSetUiCompositionState",
                s.xefgSwapChainSetUiCompositionState(s.fg, XEFG_SWAPCHAIN_UI_COMPOSITION_STATE_ENABLED));
    xell_sleep_params_t sleep{};
    sleep.bLowLatencyMode = 1;
    const int sr = s.xellSetSleepMode(s.xell, &sleep);
    s.check("xellSetSleepMode", sr);
    s.ready = true;
    s.since = GetTickCount64();
    say(s.log, "XeFG swap-chain ready, %u generated image(s) per frame", s.interpolated);
    s.check("xellSleep", s.xellSleep(s.xell, s.id));
    s.marker(XELL_SIMULATION_START);
    return true;
}

bool Xefg::broken() const { return p->broken; }

// `interpolated` = 0: no frame data, the mode stays as it is
uint32_t Xefg::imagesFor(uint32_t interpolated) const {
    return interpolated ? std::min(interpolated, p->maxInterpolated) + 1 : p->limitImages;
}

bool Xefg::limitIs(uint32_t fps, uint32_t interpolated) const {
    const uint32_t images = imagesFor(interpolated);
    return p->limit == fps && (images == p->limitImages || limits_itself(fps, images) == p->ownLimit);
}

void Xefg::setLimit(uint32_t fps, uint32_t interpolated) {
    Impl& s = *p;
    if (!s.ready) return;
    s.limitImages = imagesFor(interpolated);
    s.limit = fps;
    const bool valid = fps >= 20 && fps <= 1000;
    xell_sleep_params_t sleep{};
    sleep.bLowLatencyMode = 1;
    s.ownLimit = valid && limits_itself(fps, s.limitImages);
    s.limiter.reset();
    // XeLL counts the generated images itself: the value is for the images shown
    sleep.minimumIntervalUs = valid && !s.ownLimit ? 1000000u / fps : 0;
    const int r = s.xellSetSleepMode(s.xell, &sleep);
    s.check("xellSetSleepMode", r);
    if (s.limitLines >= 40) return;
    ++s.limitLines;
    if (s.ownLimit) say(s.log, "frame limit %u/s, by the mod instead of XeLL: fewer than %u rendered/s (rc %d)", fps,
                        kXellLimitFrom, r);
    else if (valid) say(s.log, "frame limit %u/s (rc %d)", fps, r);
    else if (fps) say(s.log, "frame limit %u ignored (allowed: 20 to 1000)", fps);
    else say(s.log, "frame limit off (rc %d)", r);
}

void Xefg::disable() {
    if (p) p->enable(false);
    if (p) p->tagged = 0;
}

// XeLL lets a frame start so that its first GPU work arrives when the GPU is done with the last
// frame. That is the game's first submit, not our copy at the end of the frame.
void Xefg::gameSubmit(bool frame) {
    Impl& s = *p;
    if (!s.ready || s.submitted) return;
    if (!frame) { ++s.others; return; }
    if (s.submitted.exchange(true)) return;
    s.marker(XELL_SIMULATION_END);
    s.marker(XELL_RENDERSUBMIT_START);
    LARGE_INTEGER now{};
    QueryPerformanceCounter(&now);
    s.firstSubmit = now.QuadPart;
}

void Xefg::submitBegin() {
    Impl& s = *p;
    if (const int64_t first = s.firstSubmit.exchange(0)) {
        LARGE_INTEGER now{};
        QueryPerformanceCounter(&now);
        s.earlyTicks += now.QuadPart - first;
        ++s.early;
    }
    gameSubmit(true);  // if the game submitted nothing itself
    s.firstSubmit = 0;
}

void Xefg::submitEnd() { p->marker(XELL_RENDERSUBMIT_END); }

uint32_t Xefg::frameId() const { return p->id; }

void Xefg::beforePresent(uint32_t id, const EnsxFrame* frame, ID3D12Resource* depth, ID3D12Resource* motion,
                         ID3D12Resource* hudless, uint32_t width, uint32_t height) {
    Impl& s = *p;
    if (!s.ready) return;
    LARGE_INTEGER now{};
    QueryPerformanceCounter(&now);
    const float ms = s.last.QuadPart
        ? static_cast<float>((now.QuadPart - s.last.QuadPart) * 1000.0 / s.freq.QuadPart) : 0.0f;
    s.last = now;
    // Only when the choice in the menu changed: the call may rebuild shaders
    const uint32_t wanted = frame ? std::min(frame->interpolated, s.maxInterpolated) : 0;
    if (wanted && wanted != s.interpolated) {
        s.enable(false);
        s.tagged = 0;
        const int r = s.xefgSwapChainSetNumInterpolatedFrames(s.fg, wanted);
        say(s.log, "generated images per frame: %u (rc %d)", wanted, r);
        s.interpolated = wanted;  // after an error too: not tried again every frame
        if (fatal(r)) s.broken = true;
    }
    bool ok = frame && depth && motion;
    if (ok) {
        xefg_swapchain_d3d12_resource_data_t res{};
        res.validity = XEFG_SWAPCHAIN_RV_UNTIL_NEXT_PRESENT;
        res.resourceSize = {frame->renderWidth, frame->renderHeight};
        res.incomingState = D3D12_RESOURCE_STATE_COMMON;
        res.type = XEFG_SWAPCHAIN_RES_DEPTH;
        res.pResource = depth;
        int r = s.xefgSwapChainD3D12TagFrameResource(s.fg, nullptr, id, &res);
        s.check("TagFrameResource(depth)", r);
        ok = r >= 0;
        res.type = XEFG_SWAPCHAIN_RES_MOTION_VECTOR;
        res.pResource = motion;
        r = s.xefgSwapChainD3D12TagFrameResource(s.fg, nullptr, id, &res);
        s.check("TagFrameResource(motion)", r);
        ok = ok && r >= 0;
        if (hudless) {  // optional: it works without, but the HUD is more likely to flicker
            res.type = XEFG_SWAPCHAIN_RES_HUDLESS_COLOR;
            res.pResource = hudless;
            res.resourceSize = {width, height};
            r = s.xefgSwapChainD3D12TagFrameResource(s.fg, nullptr, id, &res);
            s.check("TagFrameResource(without HUD)", r);
            if (r >= 0) ++s.withHud;
        }

        xefg_swapchain_frame_constant_data_t c{};
        std::memcpy(c.viewMatrix, frame->view, sizeof c.viewMatrix);
        std::memcpy(c.projectionMatrix, frame->proj, sizeof c.projectionMatrix);
        c.jitterOffsetX = std::clamp(frame->jitterX, -0.5f, 0.5f);
        c.jitterOffsetY = std::clamp(frame->jitterY, -0.5f, 0.5f);
        c.motionVectorScaleX = frame->motionScaleX;
        c.motionVectorScaleY = frame->motionScaleY;
        c.resetHistory = (frame->reset || s.tagged == 0) ? 1 : 0;
        c.frameRenderTime = ms;
        const bool jitterBad = std::abs(frame->jitterX) > 0.5f || std::abs(frame->jitterY) > 0.5f;
        if (s.shown < 3 || (jitterBad && s.shown < 8)) {
            ++s.shown;
            const float* v = frame->view;
            const float* m = frame->proj;
            say(s.log, "frame data %u: jitter %.3f %.3f%s, MV scale %.3f %.3f, reset %u, %.2f ms", id,
                frame->jitterX, frame->jitterY, jitterBad ? " (OUTSIDE +-0.5)" : "",
                frame->motionScaleX, frame->motionScaleY, c.resetHistory, ms);
            for (int i = 0; i < 4; ++i)
                say(s.log, "  View[%d] %.4f %.4f %.4f %.4f | Proj[%d] %.4f %.4f %.4f %.4f", i, v[i * 4],
                    v[i * 4 + 1], v[i * 4 + 2], v[i * 4 + 3], i, m[i * 4], m[i * 4 + 1], m[i * 4 + 2], m[i * 4 + 3]);
        }
        r = s.xefgSwapChainTagFrameConstants(s.fg, id, &c);
        s.check("TagFrameConstants", r);
        ok = ok && r >= 0;
    }
    s.tagged = ok ? s.tagged + 1 : 0;
    if (ok) ++s.withData;
    s.enable(s.tagged >= 2);
    s.check("SetPresentId", s.xefgSwapChainSetPresentId(s.fg, id));
    s.marker(XELL_PRESENT_START, id);
    QueryPerformanceCounter(&s.presentStart);
}

void Xefg::afterPresent(uint32_t id) {
    Impl& s = *p;
    if (!s.ready) return;
    s.marker(XELL_PRESENT_END, id);
    LARGE_INTEGER presented{};
    QueryPerformanceCounter(&presented);
    s.presentMs += (presented.QuadPart - s.presentStart.QuadPart) * 1000.0 / s.freq.QuadPart;
    s.lastShown = 1;
    xefg_swapchain_present_status_t st{};
    const int r = s.xefgSwapChainGetLastPresentStatus(s.fg, &st);
    ++s.rendered;
    if (r >= 0) {
        s.output += st.framesPresented;
        s.lastShown = st.framesPresented;
        if (static_cast<int>(st.frameGenResult) != s.lastResult) {
            s.lastResult = static_cast<int>(st.frameGenResult);
            static int n = 0;
            if (n++ < 20) say(s.log, "XeFG result now %d (0 = good), frame %llu", s.lastResult,
                              static_cast<unsigned long long>(s.rendered));
        }
    }
    if (s.rendered == 1 || s.rendered == 120 || s.rendered == 240 || s.rendered % 600 == 0) {
        const ULONGLONG now = GetTickCount64();
        const double sec = (now - s.since) / 1000.0;
        say(s.log, "status: %llu frames from the game, %llu shown, %llu with depth/motion, %llu without HUD, %.1f rendered/s, %.1f shown/s",
            static_cast<unsigned long long>(s.rendered), static_cast<unsigned long long>(s.output),
            static_cast<unsigned long long>(s.withData), static_cast<unsigned long long>(s.withHud),
            sec > 0 ? (s.rendered - s.lastRendered) / sec : 0.0, sec > 0 ? (s.output - s.lastOutput) / sec : 0.0);
        const double n = static_cast<double>(std::max<uint64_t>(s.rendered - s.lastRendered, 1));
        say(s.log, "per rendered frame: XeLL waits %.2f ms, the mod's frame limit %.2f ms, Present takes %.2f ms",
            s.sleepTicks.exchange(0) * 1000.0 / s.freq.QuadPart / n,
            s.limiterTicks.exchange(0) * 1000.0 / s.freq.QuadPart / n, s.presentMs / n);
        const uint32_t early = s.early.exchange(0), others = s.others.exchange(0);
        const double ticks = static_cast<double>(s.earlyTicks.exchange(0));
        say(s.log, "XeLL: first submit seen in %.0f %% of the frames, %.2f ms before Present; %.2f submits per frame on other queues before it; limit %u/s",
            100.0 * early / n, early ? ticks * 1000.0 / s.freq.QuadPart / early : 0.0, others / n, s.limit);
        s.presentMs = 0;
        s.since = now;
        s.lastRendered = s.rendered;
        s.lastOutput = s.output;
    }
}

void Xefg::pace() {
    Impl& s = *p;
    if (!s.ready) return;
    LARGE_INTEGER begin{}, a{}, b{};
    QueryPerformanceCounter(&begin);
    // before xellSleep, as Intel's guide says for a limiter of one's own
    if (s.ownLimit) s.limiter.wait(s.limit, s.images);
    QueryPerformanceCounter(&a);
    s.limiterTicks += a.QuadPart - begin.QuadPart;
    ++s.id;
    s.check("xellSleep", s.xellSleep(s.xell, s.id));
    s.marker(XELL_SIMULATION_START);
    s.submitted = false;
    QueryPerformanceCounter(&b);
    s.sleepTicks += b.QuadPart - a.QuadPart;
}

uint32_t Xefg::lastShown() const { return p->lastShown; }

}  // namespace ensx
