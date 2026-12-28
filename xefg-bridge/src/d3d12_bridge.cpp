// Vulkan <-> D3D12: D3D12 legt Ressourcen und Fences an, Vulkan importiert sie.
#include "ensxefg_bridge.h"

#include <windows.h>
#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include <cstdio>
#include <cstring>

using Microsoft::WRL::ComPtr;

namespace {
thread_local char g_error[256];

int fail(const char* what, long code) {
    std::snprintf(g_error, sizeof g_error, "%s (0x%08lx)", what,
                  static_cast<unsigned long>(code));
    return -1;
}

#define INSTANCE_FNS(X) \
    X(vkGetDeviceProcAddr) X(vkGetPhysicalDeviceProperties2) \
    X(vkGetPhysicalDeviceMemoryProperties) X(vkGetPhysicalDeviceImageFormatProperties2)

#define DEVICE_FNS(X) \
    X(vkCreateImage) X(vkDestroyImage) X(vkGetImageMemoryRequirements) \
    X(vkAllocateMemory) X(vkFreeMemory) X(vkBindImageMemory) \
    X(vkCreateSemaphore) X(vkDestroySemaphore) \
    X(vkGetMemoryWin32HandlePropertiesKHR) X(vkImportSemaphoreWin32HandleKHR)

DXGI_FORMAT to_dxgi(VkFormat f) {
    switch (f) {
    case VK_FORMAT_R8G8B8A8_UNORM:           return DXGI_FORMAT_R8G8B8A8_UNORM;      // 37
    case VK_FORMAT_B8G8R8A8_UNORM:           return DXGI_FORMAT_B8G8R8A8_UNORM;      // 44
    case VK_FORMAT_A2B10G10R10_UNORM_PACK32: return DXGI_FORMAT_R10G10B10A2_UNORM;   // 64
    case VK_FORMAT_R16G16B16A16_SFLOAT:      return DXGI_FORMAT_R16G16B16A16_FLOAT;  // 97
    case VK_FORMAT_R16G16_SFLOAT:            return DXGI_FORMAT_R16G16_FLOAT;
    case VK_FORMAT_R32_SFLOAT:               return DXGI_FORMAT_R32_FLOAT;
    default:                                 return DXGI_FORMAT_UNKNOWN;
    }
}
} // namespace

struct EnsxBridge {
    VkPhysicalDevice physical{};
    VkDevice device{};
#define DECLARE(n) PFN_##n n{};
    INSTANCE_FNS(DECLARE)
    DEVICE_FNS(DECLARE)
#undef DECLARE
    ComPtr<ID3D12Device> d3d;
    ComPtr<ID3D12CommandQueue> queue;
};

extern "C" {

const char* ensx_last_error(void) { return g_error; }

int ensx_create(VkInstance instance, VkPhysicalDevice physical, VkDevice device,
                PFN_vkGetInstanceProcAddr gipa, EnsxBridge** out) {
    if (!instance || !physical || !device || !gipa || !out) return fail("Parameter fehlt", 0);
    *out = nullptr;
    auto* b = new EnsxBridge{};
    b->physical = physical;
    b->device = device;

    auto abort = [&](const char* what, long code) { delete b; return fail(what, code); };

#define LOAD_I(n) \
    b->n = reinterpret_cast<PFN_##n>(gipa(instance, #n)); \
    if (!b->n) return abort("fehlt: " #n, 0);
    INSTANCE_FNS(LOAD_I)
#undef LOAD_I
#define LOAD_D(n) \
    b->n = reinterpret_cast<PFN_##n>(b->vkGetDeviceProcAddr(device, #n)); \
    if (!b->n) return abort("fehlt: " #n, 0);
    DEVICE_FNS(LOAD_D)
#undef LOAD_D

    // Derselbe Adapter wie Vulkan, per LUID.
    VkPhysicalDeviceIDProperties id{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES};
    VkPhysicalDeviceProperties2 props{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &id};
    b->vkGetPhysicalDeviceProperties2(physical, &props);
    if (!id.deviceLUIDValid) return abort("deviceLUID ungueltig", 0);
    LUID luid{};
    static_assert(sizeof(luid) == VK_LUID_SIZE);
    std::memcpy(&luid, id.deviceLUID, sizeof luid);

    ComPtr<IDXGIFactory4> factory;
    HRESULT hr = CreateDXGIFactory2(0, IID_PPV_ARGS(&factory));
    if (FAILED(hr)) return abort("CreateDXGIFactory2", hr);
    ComPtr<IDXGIAdapter1> adapter;
    hr = factory->EnumAdapterByLuid(luid, IID_PPV_ARGS(&adapter));
    if (FAILED(hr)) return abort("EnumAdapterByLuid", hr);
    hr = D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&b->d3d));
    if (FAILED(hr)) return abort("D3D12CreateDevice", hr);

    D3D12_COMMAND_QUEUE_DESC qd{};
    qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    hr = b->d3d->CreateCommandQueue(&qd, IID_PPV_ARGS(&b->queue));
    if (FAILED(hr)) return abort("CreateCommandQueue", hr);

    *out = b;
    return 0;
}

void ensx_destroy(EnsxBridge* b) { delete b; }

void* ensx_d3d12_device(EnsxBridge* b) { return b ? b->d3d.Get() : nullptr; }
void* ensx_d3d12_queue(EnsxBridge* b) { return b ? b->queue.Get() : nullptr; }

void ensx_destroy_image(EnsxBridge* b, EnsxImage* img) {
    if (!b || !img) return;
    if (img->image) b->vkDestroyImage(b->device, img->image, nullptr);
    if (img->memory) b->vkFreeMemory(b->device, img->memory, nullptr);
    if (img->d3d12) static_cast<ID3D12Resource*>(img->d3d12)->Release();
    *img = EnsxImage{};
}

int ensx_create_image(EnsxBridge* b, uint32_t width, uint32_t height, VkFormat format,
                      int allow_storage, EnsxImage* out) {
    if (!b || !out || !width || !height) return fail("Parameter fehlt", 0);
    *out = EnsxImage{};
    const DXGI_FORMAT dxgi = to_dxgi(format);
    if (dxgi == DXGI_FORMAT_UNKNOWN) return fail("VkFormat nicht unterstuetzt", format);

    constexpr auto handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D12_RESOURCE_BIT;
    VkImageUsageFlags usage = VK_IMAGE_USAGE_TRANSFER_SRC_BIT |
                              VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_SAMPLED_BIT;
    if (allow_storage) usage |= VK_IMAGE_USAGE_STORAGE_BIT;

    // Kann der Treiber dieses Format ueberhaupt importieren?
    VkPhysicalDeviceExternalImageFormatInfo ext{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO, nullptr, handleType};
    VkPhysicalDeviceImageFormatInfo2 info{
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2, &ext, format,
        VK_IMAGE_TYPE_2D, VK_IMAGE_TILING_OPTIMAL, usage, 0};
    VkExternalImageFormatProperties extProps{VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
    VkImageFormatProperties2 fmtProps{VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2, &extProps};
    VkResult vr = b->vkGetPhysicalDeviceImageFormatProperties2(b->physical, &info, &fmtProps);
    if (vr != VK_SUCCESS || !(extProps.externalMemoryProperties.externalMemoryFeatures &
                              VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT))
        return fail("Format nicht importierbar", vr);

    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = D3D12_HEAP_TYPE_DEFAULT;
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = width;
    desc.Height = height;
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.Format = dxgi;
    desc.SampleDesc.Count = 1;
    if (allow_storage) desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;

    ComPtr<ID3D12Resource> res;
    HRESULT hr = b->d3d->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_SHARED, &desc,
        D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&res));
    if (FAILED(hr)) return fail("CreateCommittedResource", hr);
    HANDLE handle = nullptr;
    hr = b->d3d->CreateSharedHandle(res.Get(), nullptr, GENERIC_ALL, nullptr, &handle);
    if (FAILED(hr)) return fail("CreateSharedHandle(Textur)", hr);

    // Ab hier: bei Fehler Handle schliessen und Vulkan-Objekte freigeben.
    auto abort = [&](const char* what, long code) {
        CloseHandle(handle);
        ensx_destroy_image(b, out);
        return fail(what, code);
    };

    VkExternalMemoryImageCreateInfo external{
        VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO, nullptr, handleType};
    VkImageCreateInfo ici{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, &external};
    ici.imageType = VK_IMAGE_TYPE_2D;
    ici.format = format;
    ici.extent = {width, height, 1};
    ici.mipLevels = 1;
    ici.arrayLayers = 1;
    ici.samples = VK_SAMPLE_COUNT_1_BIT;
    ici.tiling = VK_IMAGE_TILING_OPTIMAL;
    ici.usage = usage;
    vr = b->vkCreateImage(b->device, &ici, nullptr, &out->image);
    if (vr != VK_SUCCESS) return abort("vkCreateImage", vr);

    VkMemoryWin32HandlePropertiesKHR hp{VK_STRUCTURE_TYPE_MEMORY_WIN32_HANDLE_PROPERTIES_KHR};
    vr = b->vkGetMemoryWin32HandlePropertiesKHR(b->device, handleType, handle, &hp);
    if (vr != VK_SUCCESS) return abort("vkGetMemoryWin32HandlePropertiesKHR", vr);

    VkMemoryRequirements req{};
    b->vkGetImageMemoryRequirements(b->device, out->image, &req);
    VkPhysicalDeviceMemoryProperties mem{};
    b->vkGetPhysicalDeviceMemoryProperties(b->physical, &mem);
    const uint32_t allowed = req.memoryTypeBits & hp.memoryTypeBits;
    uint32_t type = UINT32_MAX;
    for (uint32_t i = 0; i < mem.memoryTypeCount; ++i)
        if (allowed & (1u << i)) {
            if (type == UINT32_MAX) type = i;
            if (mem.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) {
                type = i;
                break;
            }
        }
    if (type == UINT32_MAX) return abort("kein passender Speichertyp", 0);

    VkMemoryDedicatedAllocateInfo dedicated{
        VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, nullptr, out->image, VK_NULL_HANDLE};
    VkImportMemoryWin32HandleInfoKHR importInfo{
        VK_STRUCTURE_TYPE_IMPORT_MEMORY_WIN32_HANDLE_INFO_KHR, &dedicated, handleType, handle, nullptr};
    VkMemoryAllocateInfo alloc{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, &importInfo, req.size, type};
    vr = b->vkAllocateMemory(b->device, &alloc, nullptr, &out->memory);
    if (vr != VK_SUCCESS) return abort("vkAllocateMemory(Import)", vr);
    vr = b->vkBindImageMemory(b->device, out->image, out->memory, 0);
    if (vr != VK_SUCCESS) return abort("vkBindImageMemory", vr);

    CloseHandle(handle);  // der Import uebernimmt das NT-Handle nicht
    out->d3d12 = res.Detach();
    return 0;
}

void ensx_destroy_fence(EnsxBridge* b, EnsxFence* f) {
    if (!b || !f) return;
    if (f->semaphore) b->vkDestroySemaphore(b->device, f->semaphore, nullptr);
    if (f->d3d12) static_cast<ID3D12Fence*>(f->d3d12)->Release();
    *f = EnsxFence{};
}

int ensx_create_fence(EnsxBridge* b, EnsxFence* out) {
    if (!b || !out) return fail("Parameter fehlt", 0);
    *out = EnsxFence{};
    ComPtr<ID3D12Fence> fence;
    HRESULT hr = b->d3d->CreateFence(0, D3D12_FENCE_FLAG_SHARED, IID_PPV_ARGS(&fence));
    if (FAILED(hr)) return fail("CreateFence", hr);
    HANDLE handle = nullptr;
    hr = b->d3d->CreateSharedHandle(fence.Get(), nullptr, GENERIC_ALL, nullptr, &handle);
    if (FAILED(hr)) return fail("CreateSharedHandle(Fence)", hr);

    VkSemaphoreTypeCreateInfo timeline{VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, nullptr,
                                       VK_SEMAPHORE_TYPE_TIMELINE, 0};
    VkSemaphoreCreateInfo sci{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, &timeline, 0};
    VkResult vr = b->vkCreateSemaphore(b->device, &sci, nullptr, &out->semaphore);
    if (vr == VK_SUCCESS) {
        VkImportSemaphoreWin32HandleInfoKHR importInfo{
            VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_WIN32_HANDLE_INFO_KHR};
        importInfo.semaphore = out->semaphore;
        importInfo.handleType = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_D3D12_FENCE_BIT;
        importInfo.handle = handle;
        vr = b->vkImportSemaphoreWin32HandleKHR(b->device, &importInfo);
    }
    CloseHandle(handle);
    if (vr != VK_SUCCESS) {
        ensx_destroy_fence(b, out);
        return fail("Semaphore-Import", vr);
    }
    out->d3d12 = fence.Detach();
    return 0;
}

} // extern "C"
