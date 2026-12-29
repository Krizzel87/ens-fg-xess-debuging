// C-ABI, damit ens-fg (Rust) die Bruecke per FFI nutzen kann.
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
    VkImage        image;      // Vulkan-Sicht
    VkDeviceMemory memory;
    void*          d3d12;      // ID3D12Resource*, gleicher Speicher
} EnsxImage;

typedef struct EnsxFence {
    VkSemaphore semaphore;     // Timeline-Semaphore
    void*       d3d12;         // ID3D12Fence*
} EnsxFence;

// Das VkDevice muss mit VK_KHR_external_memory_win32,
// VK_KHR_external_semaphore_win32 und dem Feature timelineSemaphore erzeugt sein.
// Alle Funktionen liefern 0 bei Erfolg, sonst einen negativen Fehlercode;
// ensx_last_error() beschreibt ihn.
ENSXEFG_API int  ensx_create(VkInstance, VkPhysicalDevice, VkDevice,
                             PFN_vkGetInstanceProcAddr, EnsxBridge** out);
ENSXEFG_API void ensx_destroy(EnsxBridge*);

// Unterstuetzt: RGBA8, BGRA8, RGB10A2 (HDR10), RGBA16F, RG16F, R32F.
// Tiefe als R32F anlegen und im Spiel per Compute-Shader hineinschreiben.
ENSXEFG_API int  ensx_create_image(EnsxBridge*, uint32_t width, uint32_t height,
                                   VkFormat, EnsxImage* out);
// Vorher muss die GPU mit dem Bild fertig sein (auf beiden APIs).
ENSXEFG_API void ensx_destroy_image(EnsxBridge*, EnsxImage*);

ENSXEFG_API int  ensx_create_fence(EnsxBridge*, EnsxFence* out);
ENSXEFG_API void ensx_destroy_fence(EnsxBridge*, EnsxFence*);

ENSXEFG_API void* ensx_d3d12_device(EnsxBridge*);  // ID3D12Device*
ENSXEFG_API void* ensx_d3d12_queue(EnsxBridge*);   // ID3D12CommandQueue*
ENSXEFG_API const char* ensx_last_error(void);

// Stufe 2: Ausgabe ueber D3D12 (swapchain.cpp).
/* Was XeFG zu einem Bild braucht; fuellt ens-fg beim Present. */
typedef struct EnsxFrame {
    VkImage depth;
    VkImage motion;
    VkFormat depthFormat;
    VkFormat motionFormat;
    VkImageLayout depthLayout;
    VkImageLayout motionLayout;
    uint32_t depthWidth, depthHeight;     /* Groesse der Texturen */
    uint32_t motionWidth, motionHeight;
    uint32_t renderWidth, renderHeight;   /* gueltiger Bereich */
    float jitterX, jitterY;               /* Pixel, [-0.5, 0.5] */
    float motionScaleX, motionScaleY;     /* gespeicherter Wert -> Pixel */
    uint32_t reset;                       /* Kamerasprung: nicht interpolieren */
    float view[16];                       /* zeilenweise, Zeilenvektoren, ohne Jitter */
    float proj[16];                       /* Tiefe umgekehrt */
    VkImage hudless;                      /* Bild ohne HUD in Format/Groesse der Swapchain, oder 0 */
    VkFormat hudlessFormat;
    VkImageLayout hudlessLayout;
    uint32_t interpolated;                /* im Menue gewaehlte Zwischenbilder, 0 = unveraendert */
} EnsxFrame;

/* 1 = out ist gefuellt, 0 = fuer dieses Bild gibt es keine Daten (Menue, Laden).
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
    EnsxFrameFn frame;                /* NULL = keine Frame Generation */
    /* Neue Swapchain mit den Bildern, die das Spiel bekommt. */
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
} EnsxInit;

ENSXEFG_API void  ensx_present_init(const EnsxInit*);
// Fuer die Vulkan-Funktionen der Swapchain: liefert den Ersatz und merkt sich `next`.
ENSXEFG_API void* ensx_hook(const char* name, void* next);
// 0 = the window is fed by Vulkan, 2 = by D3D12 with XeSS FG, -1 = by Vulkan and XeSS FG is not
// possible (it failed in this session, or the swap-chain has a format it cannot do).
ENSXEFG_API int   ensx_state(void);
// Hoechste Zahl Zwischenbilder je Bild, die die GPU kann (0 = noch unbekannt).
ENSXEFG_API int   ensx_max_interpolated(void);
// Images the last present put on the screen: 1 = the rendered one only, 2 = with one generated, ...
ENSXEFG_API int   ensx_last_shown(void);
// How long the game's last vkQueuePresentKHR took in microseconds, everything included; *waited =
// how much of that XeLL held the game back.
ENSXEFG_API uint32_t ensx_last_present_us(uint32_t* waited);
// XeLL-Limit in ausgegebenen Bildern je Sekunde (0 = keins, sonst 20 bis 1000); jederzeit aenderbar.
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
