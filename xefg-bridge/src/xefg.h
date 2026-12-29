// XeSS Frame Generation + XeLL auf der D3D12-Seite.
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
    // Laedt die DLLs neben der Bruecke und erzeugt XeLL und XeFG. nullptr = nicht moeglich.
    static std::shared_ptr<Xefg> create(ID3D12Device* device, uint32_t interpolated, Log log);
    ~Xefg();  // Vorher muss die Swapchain freigegeben und die GPU fertig sein.

    // Erzeugt die Proxy-Swapchain im Fenster. Nur einmal je Objekt.
    bool init(ID3D12CommandQueue* queue, IDXGIFactory2* factory, HWND hwnd,
              const DXGI_SWAP_CHAIN_DESC1& desc, IDXGISwapChain3** out);
    void disable();

    void gameSubmit();   // before each vkQueueSubmit of the game, any thread
    void submitBegin();  // vor der Vulkan-Abgabe des Bildes
    void submitEnd();
    // Vor Present: Daten markieren (frame = nullptr: fuer dieses Bild keine).
    uint32_t maxInterpolated() const;
    bool broken() const;             // needs a new output, see SetNumInterpolatedFrames
    uint32_t limit() const;          // zuletzt gesetzter Wunsch
    void setLimit(uint32_t fps);     // ausgegebene Bilder je Sekunde, 0 = keins; GPU muss fertig sein
    // `id` = frameId() when the game presented; both may run on the present thread.
    void beforePresent(uint32_t id, const EnsxFrame* frame, ID3D12Resource* depth, ID3D12Resource* motion,
                       ID3D12Resource* hudless, uint32_t width, uint32_t height);
    void afterPresent(uint32_t id);
    uint32_t frameId() const;    // the frame the game is working on
    uint32_t lastShown() const;  // images the last present put on the screen (1 = no generated one)
    void pace();         // nach Present: XeLL wartet, naechstes Bild beginnt

private:
    Xefg() = default;
    struct Impl;
    std::unique_ptr<Impl> p;
};

}  // namespace ensx
