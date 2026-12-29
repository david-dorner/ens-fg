#include "xefg.h"

#include <xell/xell_d3d12.h>
#include <xess_fg/xefg_swapchain_d3d12.h>

#include <algorithm>
#include <cmath>
#include <cstdarg>
#include <cstdio>
#include <cstring>
#include <string>

#define XELL_FNS(X) \
    X(xellD3D12CreateContext) X(xellDestroyContext) X(xellSetSleepMode) X(xellSleep) X(xellAddMarkerData)
#define XEFG_FNS(X) \
    X(xefgSwapChainD3D12CreateContext) X(xefgSwapChainSetLatencyReduction) X(xefgSwapChainSetLoggingCallback) \
    X(xefgSwapChainD3D12InitFromSwapChainDesc) X(xefgSwapChainD3D12GetSwapChainPtr) \
    X(xefgSwapChainSetNumInterpolatedFrames) X(xefgSwapChainSetEnabled) \
    X(xefgSwapChainD3D12TagFrameResource) X(xefgSwapChainTagFrameConstants) \
    X(xefgSwapChainGetProperties) X(xefgSwapChainSetPresentId) X(xefgSwapChainGetLastPresentStatus) X(xefgSwapChainDestroy)

namespace ensx {
namespace {

void say(Xefg::Log log, const char* fmt, ...) {
    char buf[512];
    va_list a;
    va_start(a, fmt);
    std::vsnprintf(buf, sizeof buf, fmt, a);
    va_end(a);
    if (log) log(buf);
}

// Ordner, in dem diese DLL liegt (dort liegen auch libxess_fg.dll und libxell.dll).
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
        say(reinterpret_cast<Xefg::Log>(user), "Intel (Stufe %d): %s", static_cast<int>(level), message);
    }
}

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
    uint32_t limit{};         // Bildraten-Limit, wie zuletzt verlangt
    uint32_t appliedInterval{};  // zuletzt an XeLL gegebenes Intervall (us); 0 = aus
    int limitLines{};
    uint32_t maxInterpolated{1};
    uint32_t id{1};           // Bildnummer fuer XeLL und XeFG, gleich
    uint32_t tagged{};        // Bilder mit Daten in Folge
    bool enabled{};
    bool ready{};
    int lastResult{};
    int errors{};
    uint64_t rendered{}, output{}, withData{}, withHud{};
    uint64_t lastRendered{};  // fuer die Bildrate seit der letzten Meldung
    uint64_t lastOutput{};
    ULONGLONG since{};
    LARGE_INTEGER last{}, freq{};  // GetTickCount64 ist fuer Bildzeiten zu grob (10-16 ms)
    int shown{};                   // Diagnosezeilen zu den Bilddaten
    bool rendering{};              // Grafikarbeit dieses Bildes ist XeLL schon gemeldet
    bool early{};                  // ... und zwar beim ersten Submit des Spiels
    LARGE_INTEGER renderAt{};
    uint64_t earlyFrames{};        // seit der letzten Meldung
    double earlyMs{};              // Summe: erster Submit bis Present

    void marker(xell_latency_marker_type_t m) {
        if (ready) xellAddMarkerData(xell, id, m);
    }
    // Spiellogik ist fertig, ab jetzt Grafikarbeit (einmal je Bild)
    bool startRender() {
        if (!ready || rendering) return false;
        rendering = true;
        early = false;
        marker(XELL_SIMULATION_END);
        marker(XELL_RENDERSUBMIT_START);
        return true;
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
        static int n = 0;
        if (n++ < 20) say(log, "Zwischenbilder %s (rc %d)", on ? "ein" : "aus", r);
    }
};

std::shared_ptr<Xefg> Xefg::create(ID3D12Device* device, uint32_t interpolated, Log log) {
    std::shared_ptr<Xefg> x(new Xefg);
    x->p = std::make_unique<Impl>();
    Impl& s = *x->p;
    s.log = log;
    s.interpolated = std::clamp(interpolated, 1u, 3u);
    QueryPerformanceFrequency(&s.freq);
    const std::wstring dir = own_dir();
    HMODULE ll = LoadLibraryExW((dir + L"libxell.dll").c_str(), nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    HMODULE fg = LoadLibraryExW((dir + L"libxess_fg.dll").c_str(), nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    if (!ll || !fg) {
        say(log, "libxell.dll / libxess_fg.dll laden nicht");
        return nullptr;
    }
#define LOAD(mod, n) \
    s.n = reinterpret_cast<decltype(&::n)>(GetProcAddress(mod, #n)); \
    if (!s.n) { say(log, "Funktion fehlt: " #n); return nullptr; }
#define LOAD_LL(n) LOAD(ll, n)
#define LOAD_FG(n) LOAD(fg, n)
    XELL_FNS(LOAD_LL)
    XEFG_FNS(LOAD_FG)
#undef LOAD_FG
#undef LOAD_LL
#undef LOAD
    int r = s.xellD3D12CreateContext(device, &s.xell);
    if (r != 0) { say(log, "XeLL-Kontext -> %d", r); s.xell = nullptr; return nullptr; }
    r = s.xefgSwapChainD3D12CreateContext(device, &s.fg);
    if (r < 0) { say(log, "XeFG-Kontext -> %d", r); s.fg = nullptr; return nullptr; }
    r = s.xefgSwapChainSetLatencyReduction(s.fg, s.xell);
    if (r < 0) { say(log, "XeFG mit XeLL verbinden -> %d", r); return nullptr; }
    xefg_swapchain_properties_t props{};
    r = s.xefgSwapChainGetProperties(s.fg, &props);
    s.check("xefgSwapChainGetProperties", r);
    if (r >= 0 && props.maxSupportedInterpolations) s.maxInterpolated = std::min(props.maxSupportedInterpolations, 3u);
    if (r >= 0 && props.maxSupportedInterpolations && s.interpolated > props.maxSupportedInterpolations) {
        say(log, "%u Zwischenbilder verlangt, GPU kann %u", s.interpolated, props.maxSupportedInterpolations);
        s.interpolated = props.maxSupportedInterpolations;
    }
    s.xefgSwapChainSetLoggingCallback(s.fg, XEFG_SWAPCHAIN_LOGGING_LEVEL_WARNING, &xefg_log,
                                      reinterpret_cast<void*>(log));
    return x;
}

uint32_t Xefg::maxInterpolated() const { return p->maxInterpolated; }

Xefg::~Xefg() {
    if (!p) return;
    disable();
    if (p->fg && p->xefgSwapChainDestroy) p->check("xefgSwapChainDestroy", p->xefgSwapChainDestroy(p->fg));
    if (p->xell && p->xellDestroyContext) p->xellDestroyContext(p->xell);  // erst nach XeFG
}

bool Xefg::init(ID3D12CommandQueue* queue, IDXGIFactory2* factory, HWND hwnd,
                const DXGI_SWAP_CHAIN_DESC1& desc, IDXGISwapChain3** out) {
    Impl& s = *p;
    xefg_swapchain_d3d12_init_params_t init{};
    init.initFlags = XEFG_SWAPCHAIN_INIT_FLAG_INVERTED_DEPTH;
    init.maxInterpolatedFrames = XEFG_SWAPCHAIN_USE_MAX_SUPPORTED_INTERPOLATED_FRAMES;
    init.uiMode = XEFG_SWAPCHAIN_UI_MODE_AUTO;
    // -12 (MISMATCH_INPUT_RESOURCES) und -9 (OPERATION_IN_PROGRESS) heissen: Eingaben noch
    // nicht bereit. Beim Einschalten normal (README: -12, direkt danach 0), also kurz warten.
    int r = s.xefgSwapChainD3D12InitFromSwapChainDesc(s.fg, hwnd, &desc, nullptr, queue, factory, &init);
    for (int i = 0; i < 3 && (r == -12 || r == -9); ++i) {
        say(s.log, "XeFG-Swapchain anlegen -> %d (Versuch %d)", r, i + 1);
        r = s.xefgSwapChainD3D12InitFromSwapChainDesc(s.fg, hwnd, &desc, nullptr, queue, factory, &init);
    }
    if (r < 0) { say(s.log, "XeFG-Swapchain anlegen -> %d", r); return false; }
    r = s.xefgSwapChainD3D12GetSwapChainPtr(s.fg, IID_PPV_ARGS(out));
    if (r < 0 || !*out) { say(s.log, "XeFG-Swapchain abholen -> %d", r); return false; }
    const int nr = s.xefgSwapChainSetNumInterpolatedFrames(s.fg, s.interpolated);
    s.check("xefgSwapChainSetNumInterpolatedFrames", nr);
    xell_sleep_params_t sleep{};
    sleep.bLowLatencyMode = 1;
    const int sr = s.xellSetSleepMode(s.xell, &sleep);
    s.check("xellSetSleepMode", sr);
    s.ready = true;
    s.since = GetTickCount64();
    say(s.log, "XeFG-Swapchain bereit, %u Zwischenbild(er) je Bild", s.interpolated);
    s.check("xellSleep", s.xellSleep(s.xell, s.id));
    s.marker(XELL_SIMULATION_START);
    return true;
}

uint32_t Xefg::limit() const { return p->limit; }

void Xefg::setLimit(uint32_t fps) {
    Impl& s = *p;
    s.limit = fps;  // Wunsch merken: gilt auch, wenn der Aufruf vor init() kommt
    if (!s.ready) return;
    // Nur bei echter Aenderung an XeLL geben: xellSetSleepMode laesst die GPU warten.
    const bool valid = fps >= 20 && fps <= 1000;
    const uint32_t interval = valid ? 1000000u / fps : 0;
    if (interval == s.appliedInterval && s.limitLines) return;
    s.appliedInterval = interval;
    xell_sleep_params_t sleep{};
    sleep.bLowLatencyMode = 1;
    // XeLL zaehlt die Zwischenbilder selbst mit: der Wert gilt fuer die ausgegebenen Bilder
    sleep.minimumIntervalUs = interval;
    const int r = s.xellSetSleepMode(s.xell, &sleep);
    s.check("xellSetSleepMode", r);
    if (s.limitLines >= 40) return;
    ++s.limitLines;
    if (valid) say(s.log, "Bildraten-Limit %u/s (rc %d)", fps, r);
    else if (fps) say(s.log, "Bildraten-Limit %u ignoriert (erlaubt: 20 bis 1000)", fps);
    else say(s.log, "Bildraten-Limit aus (rc %d)", r);
}

void Xefg::disable() {
    if (p) p->enable(false);
    if (p) p->tagged = 0;
}

void Xefg::renderStart() {
    Impl& s = *p;
    if (!s.startRender()) return;
    s.early = true;
    QueryPerformanceCounter(&s.renderAt);
}

void Xefg::submitBegin() {
    Impl& s = *p;
    if (s.early) {
        LARGE_INTEGER now{};
        QueryPerformanceCounter(&now);
        s.earlyMs += (now.QuadPart - s.renderAt.QuadPart) * 1000.0 / s.freq.QuadPart;
        ++s.earlyFrames;
        s.early = false;
    }
    s.startRender();  // kein frueher Submit gesehen: wie bisher erst hier
}

void Xefg::submitEnd() { p->marker(XELL_RENDERSUBMIT_END); }

void Xefg::beforePresent(const EnsxFrame* frame, ID3D12Resource* depth, ID3D12Resource* motion,
                         ID3D12Resource* hudless, uint32_t width, uint32_t height) {
    Impl& s = *p;
    if (!s.ready) return;
    LARGE_INTEGER now{};
    QueryPerformanceCounter(&now);
    const float ms = s.last.QuadPart
        ? static_cast<float>((now.QuadPart - s.last.QuadPart) * 1000.0 / s.freq.QuadPart) : 0.0f;
    s.last = now;
    // Auswahl im Menue geaendert: nur dann, der Aufruf kann Shader neu bauen
    const uint32_t wanted = frame ? std::min(frame->interpolated, s.maxInterpolated) : 0;
    if (wanted && wanted != s.interpolated) {
        s.enable(false);
        s.tagged = 0;
        const int r = s.xefgSwapChainSetNumInterpolatedFrames(s.fg, wanted);
        say(s.log, "Zwischenbilder je Bild: %u (rc %d)", wanted, r);
        s.interpolated = wanted;  // auch nach Fehler: nicht jedes Bild neu versuchen
    }
    bool ok = frame && depth && motion;
    if (ok) {
        xefg_swapchain_d3d12_resource_data_t res{};
        res.validity = XEFG_SWAPCHAIN_RV_UNTIL_NEXT_PRESENT;
        res.resourceSize = {frame->renderWidth, frame->renderHeight};
        res.incomingState = D3D12_RESOURCE_STATE_COMMON;
        res.type = XEFG_SWAPCHAIN_RES_DEPTH;
        res.pResource = depth;
        int r = s.xefgSwapChainD3D12TagFrameResource(s.fg, nullptr, s.id, &res);
        s.check("TagFrameResource(Tiefe)", r);
        ok = r >= 0;
        res.type = XEFG_SWAPCHAIN_RES_MOTION_VECTOR;
        res.pResource = motion;
        r = s.xefgSwapChainD3D12TagFrameResource(s.fg, nullptr, s.id, &res);
        s.check("TagFrameResource(Bewegung)", r);
        ok = ok && r >= 0;
        if (hudless) {  // optional: ohne geht es auch, nur das HUD flackert dann eher
            res.type = XEFG_SWAPCHAIN_RES_HUDLESS_COLOR;
            res.pResource = hudless;
            res.resourceSize = {width, height};
            r = s.xefgSwapChainD3D12TagFrameResource(s.fg, nullptr, s.id, &res);
            s.check("TagFrameResource(ohne HUD)", r);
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
            say(s.log, "Bilddaten %u: Jitter %.3f %.3f%s, MV-Skala %.3f %.3f, Reset %u, %.2f ms", s.id,
                frame->jitterX, frame->jitterY, jitterBad ? " (AUSSERHALB +-0.5)" : "",
                frame->motionScaleX, frame->motionScaleY, c.resetHistory, ms);
            for (int i = 0; i < 4; ++i)
                say(s.log, "  View[%d] %.4f %.4f %.4f %.4f | Proj[%d] %.4f %.4f %.4f %.4f", i, v[i * 4],
                    v[i * 4 + 1], v[i * 4 + 2], v[i * 4 + 3], i, m[i * 4], m[i * 4 + 1], m[i * 4 + 2], m[i * 4 + 3]);
        }
        r = s.xefgSwapChainTagFrameConstants(s.fg, s.id, &c);
        s.check("TagFrameConstants", r);
        ok = ok && r >= 0;
    }
    s.tagged = ok ? s.tagged + 1 : 0;
    if (ok) ++s.withData;
    s.enable(s.tagged >= 2);
    s.check("SetPresentId", s.xefgSwapChainSetPresentId(s.fg, s.id));
    s.marker(XELL_PRESENT_START);
}

void Xefg::afterPresent() {
    Impl& s = *p;
    if (!s.ready) return;
    s.marker(XELL_PRESENT_END);
    xefg_swapchain_present_status_t st{};
    const int r = s.xefgSwapChainGetLastPresentStatus(s.fg, &st);
    ++s.rendered;
    if (r >= 0) {
        s.output += st.framesPresented;
        if (static_cast<int>(st.frameGenResult) != s.lastResult) {
            s.lastResult = static_cast<int>(st.frameGenResult);
            static int n = 0;
            if (n++ < 20) say(s.log, "XeFG-Ergebnis jetzt %d (0 = gut), Bild %llu", s.lastResult,
                              static_cast<unsigned long long>(s.rendered));
        }
    }
    if (s.rendered == 1 || s.rendered == 120 || s.rendered % 600 == 0) {
        const ULONGLONG now = GetTickCount64();
        const double sec = (now - s.since) / 1000.0;
        say(s.log, "Stand: %llu Bilder vom Spiel, %llu ausgegeben, %llu mit Tiefe/Bewegung, %llu ohne HUD, %.1f Spielbilder/s, %.1f ausgegeben/s",
            static_cast<unsigned long long>(s.rendered), static_cast<unsigned long long>(s.output),
            static_cast<unsigned long long>(s.withData), static_cast<unsigned long long>(s.withHud),
            sec > 0 ? (s.rendered - s.lastRendered) / sec : 0.0, sec > 0 ? (s.output - s.lastOutput) / sec : 0.0);
        say(s.log, "XeLL: %llu von %llu Bildern mit Marke beim ersten Submit, im Schnitt %.1f ms vor Present",
            static_cast<unsigned long long>(s.earlyFrames), static_cast<unsigned long long>(s.rendered - s.lastRendered),
            s.earlyFrames ? s.earlyMs / s.earlyFrames : 0.0);
        s.earlyFrames = 0;
        s.earlyMs = 0;
        s.since = now;
        s.lastRendered = s.rendered;
        s.lastOutput = s.output;
    }
}

void Xefg::pace() {
    Impl& s = *p;
    if (!s.ready) return;
    ++s.id;
    // XeLL will xellSleep in jedem Bild, auch ohne Limit (Developer Guide): hier passiert die
    // Latenzsenkung, und mit Limit haelt derselbe Aufruf die Bildrate.
    s.check("xellSleep", s.xellSleep(s.xell, s.id));
    s.marker(XELL_SIMULATION_START);
    s.rendering = false;
}

}  // namespace ensx
