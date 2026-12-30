// XeSS Frame Generation + XeLL on the D3D12 side.
#pragma once
#include "ensxefg_bridge.h"

#include <windows.h>
#include <d3d12.h>
#include <dxgi1_6.h>

#include <memory>

namespace ensx {

class Xefg {
public:
    using Log = void (*)(const char*);
    // Loads the DLLs next to the bridge and creates XeLL and XeFG. nullptr = not possible.
    static std::shared_ptr<Xefg> create(ID3D12Device* device, uint32_t interpolated, Log log);
    ~Xefg();  // The swap-chain has to be released and the GPU done first.

    // The HUD and menus: interpolated with the scene, or (default) taken from the rendered frame.
    void interpolateUi(bool on);  // before init()

    // Creates the proxy swap-chain in the window. Only once per object.
    bool init(ID3D12CommandQueue* queue, IDXGIFactory2* factory, HWND hwnd,
              const DXGI_SWAP_CHAIN_DESC1& desc, IDXGISwapChain3** out);
    void disable();

    // Before each vkQueueSubmit of the game, any thread. `frame`: it is on the queue the game presents on.
    void gameSubmit(bool frame);
    void submitBegin();  // before the frame's Vulkan submit
    void submitEnd();
    // Before Present: tag the data (frame = nullptr: none for this frame).
    uint32_t maxInterpolated() const;
    bool broken() const;             // needs a new output, see SetNumInterpolatedFrames
    // The frame limit in shown images per second, 0 = none. `interpolated`: generated images asked for
    // with this frame, 0 = no frame data. setLimit() only when limitIs() says no: the GPU has to be done.
    bool limitIs(uint32_t fps, uint32_t interpolated) const;
    void setLimit(uint32_t fps, uint32_t interpolated);
    // `id` = frameId() when the game presented; both may run on the present thread.
    void beforePresent(uint32_t id, const EnsxFrame* frame, ID3D12Resource* depth, ID3D12Resource* motion,
                       ID3D12Resource* hudless, uint32_t width, uint32_t height);
    void afterPresent(uint32_t id);
    uint32_t frameId() const;    // the frame the game is working on
    uint32_t lastShown() const;  // images the last present put on the screen (1 = no generated one)
    void pace();         // after Present: the frame limit and XeLL wait, the next frame begins

private:
    uint32_t imagesFor(uint32_t interpolated) const;
    Xefg() = default;
    struct Impl;
    std::unique_ptr<Impl> p;
};

}  // namespace ensx
