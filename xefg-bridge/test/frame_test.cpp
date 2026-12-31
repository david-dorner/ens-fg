// The whole mod without the game: a small Vulkan program with a still scene, a scrolling UI panel, depth and
// motion vectors, in a window beyond the screen's edge. It loads the test build of vulkan-1.dll (cargo feature
// "testhooks") from a game-like folder and feeds it like the game does, so DLSS FG, FSR FG and XeSS FG all
// really generate frames. tools/offscreen-test.ps1 builds the folders, runs it and reads the logs. Not shipped.
//
//   frame_test <folder> <out.bmp> <sdr|hdr> <none|hud|rgba> <frames>
//     none: no image without UI; hud: with one (SDR); rgba: with one and a UI image (HDR)
//   RESIZE=n / FLIP=n (environment): every n frames another window size / the other of SDR and HDR
//   OLDFIRST=1: the old swap-chain is destroyed before the new one is made, as some game builds do
//   WORKER=1: a second thread submits to a queue of its own all the time
//   DRAG=1: Windows shows nothing while a swap-chain is made, as when the window is dragged to a screen
//     with another scaling (the game makes it inside a window message); refused creates are repeated
//   FAULT=1: when the graphics card stops with an error, says at which address, and who had it
//   GAME=1: the picture reaches the back buffer as in the game: SDR a HUD pass that loads it, HDR a compute
//     composite; the last one is read back and compared with what the game alone would show. PIC=<raw RGBA
//     file, 2560x1440>: with that picture. HALF=1: depth and motion vectors in half the size
//   STANDIN=1 (with GAME): the driver cannot scale. At the start and after every second rebuild the picture,
//     here with UI, goes into a smaller image, which is stretched into the swap-chain's with black bars at
//     the end of the frame. The mod's last image without UI is compared with what the same blit makes of ours.
//     STANDIN=2: the picture is larger than the swap-chain's images
//   SHOTS=n: photos of the window while it runs (<out.bmp>.shots: frame number, then the pixels)
#include <algorithm>
#include <execution>
#include <numeric>
#include <thread>
#include <windows.h>
#include <d3d11.h>
#include <dxgi1_3.h>
#include <atomic>
#include <mutex>
#define VK_USE_PLATFORM_WIN32_KHR
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <cstdio>
#include <cmath>
#include <string>
#include <vector>
#include <cstring>
#include <cstdlib>
static const uint32_t COMPOSITE[] = {
#include "composite.h"
};
#define FNS(X)                                                                                                        \
  X(vkEnumeratePhysicalDevices)                                                                                       \
  X(vkGetPhysicalDeviceProperties) X(vkGetPhysicalDeviceQueueFamilyProperties) X(vkGetPhysicalDeviceMemoryProperties) \
      X(vkCreateDevice) X(vkGetDeviceQueue) X(vkCreateWin32SurfaceKHR) X(vkGetPhysicalDeviceSurfaceSupportKHR)        \
          X(vkCreateImage) X(vkGetImageMemoryRequirements) X(vkAllocateMemory) X(vkBindImageMemory)                   \
              X(vkCreateImageView) X(vkCreateBuffer) X(vkGetBufferMemoryRequirements) X(vkBindBufferMemory)           \
                  X(vkMapMemory) X(vkCreateCommandPool) X(vkAllocateCommandBuffers) X(vkBeginCommandBuffer)           \
                      X(vkEndCommandBuffer) X(vkCmdPipelineBarrier) X(vkCmdClearColorImage)                           \
                          X(vkCmdClearDepthStencilImage) X(vkCmdCopyBufferToImage) X(vkQueueSubmit)                   \
                              X(vkDeviceWaitIdle) X(vkQueueWaitIdle) X(vkCreateSemaphore) X(vkCreateSwapchainKHR)     \
                                  X(vkGetSwapchainImagesKHR) X(vkAcquireNextImageKHR) X(vkQueuePresentKHR)            \
                                      X(vkDestroyDevice) X(vkDestroyImage) X(vkDestroyImageView) X(vkFreeMemory)      \
                                          X(vkDestroySwapchainKHR) X(vkDestroySurfaceKHR) X(vkDestroyInstance)      \
  X(vkCreateShaderModule) X(vkCreateDescriptorSetLayout) X(vkCreatePipelineLayout) X(vkCreateComputePipelines)        \
      X(vkCreateDescriptorPool) X(vkAllocateDescriptorSets) X(vkUpdateDescriptorSets) X(vkCreateSampler)              \
          X(vkCmdBindPipeline) X(vkCmdBindDescriptorSets) X(vkCmdDispatch) X(vkCmdBeginRendering) X(vkCmdEndRendering) \
              X(vkCmdCopyImageToBuffer) X(vkCmdBlitImage)
#define D(n) static PFN_##n n;
FNS(D)
static void die(const char* w, long c) {
  printf("FAILED %s %ld\n", w, c);
  fflush(stdout);
  ExitProcess(1);
}
#define VK(x)                \
  do {                       \
    VkResult r_ = x;         \
    if (r_ < 0) die(#x, r_); \
  } while (0)
static int W = 1280, H = 720;
static const int BAR = 20;  // STANDIN: the black bars
// DRAG: DXGI tells through a handle that an image was shown and the next one may come; the driver
// waits for it in Vulkan as well. Each such handle is replaced by one that gets the signal later.
static std::atomic<bool> creating;
static std::atomic<int> handles, signals, held, ranOut;
static HANDLE(STDMETHODCALLTYPE* o_waitable)(IDXGISwapChain2*);
static HANDLE STDMETHODCALLTYPE h_waitable(IDXGISwapChain2* s) {
  const HANDLE real = o_waitable(s), mine = CreateSemaphoreW(0, 0, 16, 0);
  HANDLE kept = 0;
  DuplicateHandle(GetCurrentProcess(), mine, GetCurrentProcess(), &kept, 0, FALSE, DUPLICATE_SAME_ACCESS);
  ++handles;
  std::thread([real, kept] {
    while (WaitForSingleObject(real, INFINITE) == WAIT_OBJECT_0) {
      ++signals;
      Sleep(2);
      if (creating) {
        ++held;
        int i = 0;
        while (creating && ++i < 1000) Sleep(10);
        if (i == 1000) ++ranOut;
      }
      ReleaseSemaphore(kept, 1, 0);
    }
  }).detach();
  return mine;
}
static void hook_dxgi(HWND w) {
  DXGI_SWAP_CHAIN_DESC d{};
  d.BufferDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
  d.BufferDesc.Width = d.BufferDesc.Height = 64;
  d.SampleDesc.Count = 1;
  d.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
  d.BufferCount = 2;
  d.OutputWindow = w;
  d.Windowed = TRUE;
  d.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
  IDXGISwapChain* s = nullptr;
  ID3D11Device* dv = nullptr;
  const HRESULT hr = D3D11CreateDeviceAndSwapChain(0, D3D_DRIVER_TYPE_WARP, 0, 0, 0, 0, D3D11_SDK_VERSION, &d, &s, &dv, 0, 0);
  if (FAILED(hr)) die("D3D11CreateDeviceAndSwapChain", hr);
  void** v = *(void***)s;
  DWORD old;
  VirtualProtect(v, 34 * 8, PAGE_READWRITE, &old);
  *(void**)&o_waitable = v[33];
  v[33] = (void*)h_waitable;
  VirtualProtect(v, 34 * 8, old, &old);
  s->Release();
  dv->Release();
}
static VkPhysicalDevice pd;
static VkDevice dev;
struct Img {
  VkImage i;
  VkImageView v;
  VkDeviceMemory m;
  VkFormat f;
  VkImageUsageFlags u;
};
static uint32_t memtype(uint32_t bits, VkMemoryPropertyFlags p) {
  VkPhysicalDeviceMemoryProperties m;
  vkGetPhysicalDeviceMemoryProperties(pd, &m);
  for (uint32_t t = 0; t < m.memoryTypeCount; ++t)
    if ((bits >> t & 1) && (m.memoryTypes[t].propertyFlags & p) == p) return t;
  die("memtype", 0);
  return 0;
}
static Img image(VkFormat f, VkImageUsageFlags u, bool depth = false, bool alphaView = false) {
  Img r{};
  r.f = f;
  r.u = u;
  VkImageCreateInfo c{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
  c.imageType = VK_IMAGE_TYPE_2D;
  c.format = f;
  c.extent = {(uint32_t)W, (uint32_t)H, 1};
  c.mipLevels = c.arrayLayers = 1;
  c.samples = VK_SAMPLE_COUNT_1_BIT;
  c.usage = u;
  VK(vkCreateImage(dev, &c, 0, &r.i));
  VkMemoryRequirements q;
  vkGetImageMemoryRequirements(dev, r.i, &q);
  VkMemoryAllocateInfo a{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 0, q.size,
                         memtype(q.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)};
  VK(vkAllocateMemory(dev, &a, 0, &r.m));
  VK(vkBindImageMemory(dev, r.i, r.m, 0));
  VkImageViewCreateInfo v{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
  v.image = r.i;
  v.viewType = VK_IMAGE_VIEW_TYPE_2D;
  v.format = f;
  if (alphaView) v.components.r = VK_COMPONENT_SWIZZLE_A;
  v.subresourceRange = {(VkImageAspectFlags)(depth ? VK_IMAGE_ASPECT_DEPTH_BIT : VK_IMAGE_ASPECT_COLOR_BIT), 0, 1, 0,
                        1};
  VK(vkCreateImageView(dev, &v, 0, &r.v));
  return r;
}
static float pq(float nits) {
  float y = powf(fmaxf(nits, 0) / 10000, 0.1593017578f);
  return powf((0.8359375f + 18.8515625f * y) / (1 + 18.6875f * y), 78.84375f);
}
static uint32_t hsh(uint32_t x) {
  x ^= x >> 16;
  x *= 0x45d9f3b;
  x ^= x >> 16;
  x *= 0x45d9f3b;
  return x ^ x >> 16;
}
static float s2l[256];
static bool hdr;
// premultiplied UI, 8 bit, sRGB values
static const bool MARKER = getenv("MARKER");
static void ui_pixel(int x, int y, float scroll, uint8_t o[4]) {
  o[0] = o[1] = o[2] = o[3] = 0;
  if (MARKER) {
    int mx = 1010 + (int)scroll % 150;
    if (y >= 300 && y < 324 && x >= mx && x < mx + 100) {
      bool on = hsh((x - mx) / 4 + 91 * ((y - 300) / 4)) & 1;
      o[0] = o[1] = on ? 240 : 10;
      o[2] = 60;
      o[3] = 255;
      return;
    }
  }
  if (x < 300 || x >= 980 || y < 100 || y >= 620) return;
  o[0] = 20;
  o[1] = 24;
  o[2] = 34;
  o[3] = 200;
  if (y < 140) {
    if (((x / 3 + y / 3) & 7) < 3 && x > 320 && x < 700) {
      o[0] = o[1] = 230;
      o[2] = 180;
      o[3] = 255;
    }
    return;
  }
  if (y >= 600) return;
  float yy = (float)y + scroll;
  int row = (int)floorf(yy / 40);
  float ly = yy - row * 40;
  if (ly < 4 || ly >= 36) return;
  o[0] = 40;
  o[1] = 46;
  o[2] = 60;
  o[3] = 220;
  if (ly >= 11 && ly < 29 && x >= 330 && x < 750) {
    int g = (x - 330) / 14, gx = (x - 330) % 14, gy = (int)((ly - 11) / 3);
    if (gx < 11 && g < 12 + (int)(hsh(row) % 18) && (hsh(row * 977 + g * 31 + gy * 7 + gx / 3) & 1)) {
      o[0] = 235;
      o[1] = 235;
      o[2] = 225;
      o[3] = 255;
    }
  }
  if (ly >= 9 && ly < 31 && x >= 800 && x < 800 + (int)(hsh(row + 5) % 140)) {
    o[0] = 230;
    o[1] = 150;
    o[2] = 40;
    o[3] = 255;
  }
}
static std::vector<float> scene;
static uint32_t enc(const float c[3]) {  // to back-buffer texel
  if (hdr) {
    uint32_t r = (uint32_t)(pq(c[0]) * 1023 + .5f), g = (uint32_t)(pq(c[1]) * 1023 + .5f),
             b = (uint32_t)(pq(c[2]) * 1023 + .5f);
    return r | g << 10 | b << 20 | 3u << 30;
  }
  auto e = [](float v) {
    v = v / 200;
    v = v <= 0.0031308f ? v * 12.92f : 1.055f * powf(v, 1 / 2.4f) - 0.055f;
    return (uint32_t)(fminf(fmaxf(v, 0), 1) * 255 + .5f);
  };
  return e(c[2]) | e(c[1]) << 8 | e(c[0]) << 16 | 255u << 24;
}
static uint16_t to_half(float f) {
  uint32_t x;
  memcpy(&x, &f, 4);
  const int e = (int)(x >> 23 & 255) - 112;
  return e <= 0 ? 0 : e >= 31 ? 0x7bff : (uint16_t)(e << 10 | (x >> 13 & 1023));
}
static void barrier(VkCommandBuffer c, VkImage i, VkImageLayout a, VkImageLayout b,
                    VkImageAspectFlags as = VK_IMAGE_ASPECT_COLOR_BIT) {
  VkImageMemoryBarrier m{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
  m.srcAccessMask = m.dstAccessMask = VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT;
  m.oldLayout = a;
  m.newLayout = b;
  m.srcQueueFamilyIndex = m.dstQueueFamilyIndex = ~0u;
  m.image = i;
  m.subresourceRange = {as, 0, 1, 0, 1};
  vkCmdPipelineBarrier(c, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, 0, 0, 0, 1, &m);
}
// FAULT: every range of GPU addresses the driver hands out or takes back in this process, and by whom
struct Range {
  ULONGLONG ms;
  bool unbind;
  uint64_t at, size, object;
  VkObjectType type;
  void* from[14];
};
static std::mutex rangesMx;
static std::vector<Range> ranges;
static ULONGLONG t0;
static std::atomic<bool> watching, watched{true};
static VKAPI_ATTR VkBool32 VKAPI_CALL on_range(VkDebugUtilsMessageSeverityFlagBitsEXT, VkDebugUtilsMessageTypeFlagsEXT,
                                               const VkDebugUtilsMessengerCallbackDataEXT* d, void*) {
  for (auto* n = (const VkBaseInStructure*)d->pNext; n; n = n->pNext) {
    if (n->sType != VK_STRUCTURE_TYPE_DEVICE_ADDRESS_BINDING_CALLBACK_DATA_EXT) continue;
    auto* b = (const VkDeviceAddressBindingCallbackDataEXT*)n;
    Range r{GetTickCount64() - t0, b->bindingType == VK_DEVICE_ADDRESS_BINDING_TYPE_UNBIND_EXT, b->baseAddress, b->size, 0, VK_OBJECT_TYPE_UNKNOWN, {}};
    if (d->objectCount) r.object = d->pObjects[0].objectHandle, r.type = d->pObjects[0].objectType;
    CaptureStackBackTrace(1, 14, r.from, 0);
    std::lock_guard<std::mutex> l(rangesMx);
    ranges.push_back(r);
  }
  return VK_FALSE;
}
static void show(const Range& r) {
  printf("  %6llu ms %s %llx + %llx, object type %d %llx, from", r.ms, r.unbind ? "gone " : "bound", (unsigned long long)r.at,
         (unsigned long long)r.size, r.type, (unsigned long long)r.object);
  for (void* p : r.from) {
    HMODULE m = 0;
    char n[MAX_PATH] = "";
    if (!p || !GetModuleHandleExA(6, (LPCSTR)p, &m)) continue;
    GetModuleFileNameA(m, n, MAX_PATH);
    const char* s = strrchr(n, '\\');
    if (!strstr(n, "nvoglv64")) printf(" %s+%llx", s ? s + 1 : n, (unsigned long long)((char*)p - (char*)m));
  }
  printf("\n");
}
static void watch_faults(PFN_vkGetDeviceProcAddr gdpa) {
  auto fence = (PFN_vkCreateFence)gdpa(dev, "vkCreateFence");
  auto status = (PFN_vkGetFenceStatus)gdpa(dev, "vkGetFenceStatus");
  auto info = (PFN_vkGetDeviceFaultInfoEXT)gdpa(dev, "vkGetDeviceFaultInfoEXT");
  VkFenceCreateInfo fc{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
  VkFence f;
  if (!fence || !status || !info || fence(dev, &fc, 0, &f) < 0) die("no fault information", 0);
  printf("watching for faults\n");
  watching = true;
  watched = false;
  std::thread([=] {
    while (watching && status(dev, f) != VK_ERROR_DEVICE_LOST) Sleep(5);
    if (!watching) {
      watched = true;
      return;
    }
    printf("DEVICE LOST at %llu ms\n", GetTickCount64() - t0);
    VkDeviceFaultCountsEXT n{VK_STRUCTURE_TYPE_DEVICE_FAULT_COUNTS_EXT};
    VkResult r = info(dev, &n, 0);
    std::vector<VkDeviceFaultAddressInfoEXT> a(n.addressInfoCount + 1);
    std::vector<VkDeviceFaultVendorInfoEXT> v(n.vendorInfoCount + 1);
    n.vendorBinarySize = 0;
    VkDeviceFaultInfoEXT i{VK_STRUCTURE_TYPE_DEVICE_FAULT_INFO_EXT};
    i.pAddressInfos = a.data();
    i.pVendorInfos = v.data();
    r = info(dev, &n, &i);
    printf("fault information %d: \"%s\", %u addresses, %u of the driver\n", r, i.description, n.addressInfoCount, n.vendorInfoCount);
    for (uint32_t k = 0; k < n.vendorInfoCount; ++k)
      printf(" driver: \"%s\" code %llx data %llx\n", v[k].description, (unsigned long long)v[k].vendorFaultCode, (unsigned long long)v[k].vendorFaultData);
    std::lock_guard<std::mutex> l(rangesMx);
    printf("%zu ranges recorded\n", ranges.size());
    for (uint32_t k = 0; k < n.addressInfoCount; ++k) {
      const uint64_t p = a[k].addressPrecision ? a[k].addressPrecision : 1, lo = a[k].reportedAddress & ~(p - 1);
      printf(" address %llx, precision %llx, type %d\n", (unsigned long long)a[k].reportedAddress, (unsigned long long)p, a[k].addressType);
      const Range* below = 0;
      for (auto& x : ranges) {
        if (x.at < lo + p && x.at + x.size > lo) show(x);
        if (x.at + x.size <= lo && (!below || x.at + x.size >= below->at + below->size)) below = &x;
      }
      if (below) printf(" nearest below:\n"), show(*below);
    }
    printf("end of fault information\n");
    watched = true;
  }).detach();
}
// SAMENAME: what OptiScaler's newer builds do to every load of a "vulkan-1.dll", also with a full path: the
// caller gets the module Windows finds under the bare name, which is the mod
static HMODULE WINAPI loadSameName(const wchar_t* path) {
  HMODULE m = LoadLibraryW(path);
  const wchar_t* file = wcsrchr(path, L'\\');
  if (m && file && !_wcsicmp(file + 1, L"vulkan-1.dll")) GetModuleHandleExW(0, L"vulkan-1", &m);
  return m;
}
static bool replaceImport(HMODULE in, const char* name, void* with) {
  auto base = (uint8_t*)in;
  auto nt = (IMAGE_NT_HEADERS*)(base + ((IMAGE_DOS_HEADER*)base)->e_lfanew);
  auto d = (IMAGE_IMPORT_DESCRIPTOR*)(base + nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT].VirtualAddress);
  int done = 0;
  for (; d->Name; d++) {
    auto names = (IMAGE_THUNK_DATA*)(base + d->OriginalFirstThunk), slots = (IMAGE_THUNK_DATA*)(base + d->FirstThunk);
    for (; names->u1.AddressOfData; names++, slots++) {
      if (IMAGE_SNAP_BY_ORDINAL(names->u1.Ordinal)) continue;
      if (strcmp(((IMAGE_IMPORT_BY_NAME*)(base + names->u1.AddressOfData))->Name, name)) continue;
      DWORD old;
      if (!VirtualProtect(&slots->u1.Function, 8, PAGE_READWRITE, &old)) return false;
      slots->u1.Function = (ULONGLONG)with;
      VirtualProtect(&slots->u1.Function, 8, old, &old);
      done++;
    }
  }
  return done > 0;
}
int main(int c, char** v) {
  t0 = GetTickCount64();
  setvbuf(stdout, 0, _IONBF, 0);
  if (c < 6) die("arguments", c);
  std::string dir = v[1], out = v[2], tag = v[4];
  hdr = !strcmp(v[3], "hdr");
  const int N = atoi(v[5]);
  const float STEP = getenv("STEP") ? (float)atof(getenv("STEP")) : 10;
  const int PAN = getenv("PAN") ? atoi(getenv("PAN")) : 0;
  const float MVX = getenv("MVX") ? (float)atof(getenv("MVX")) : (float)PAN;  // wrong motion vectors on purpose
  SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
  // as with Kiln while OptiScaler has loaded Windows' Vulkan already; the game asks by name
  if (getenv("WINFIRST") && !LoadLibraryExA("vulkan-1.dll", 0, LOAD_LIBRARY_SEARCH_SYSTEM32)) die("WINFIRST", GetLastError());
  HMODULE m = LoadLibraryExA((dir + "\\vulkan-1.dll").c_str(), 0, LOAD_WITH_ALTERED_SEARCH_PATH);
  if (!m) die("mod", GetLastError());
  if (LoadLibraryA("vulkan-1.dll") != m || LoadLibraryW(L"vulkan-1.dll") != m || GetModuleHandleA("vulkan-1.dll") != m)
    die("the game gets another vulkan-1.dll", 0);
  if (getenv("SAMENAME") && !replaceImport(m, "LoadLibraryW", (void*)loadSameName)) die("SAMENAME", 0);
  auto T_in = (void (*)(uint64_t, uint64_t, uint32_t, uint64_t, uint64_t, uint32_t, uint32_t, uint32_t))GetProcAddress(
      m, "ens_test_inputs");
  auto T_hud = (void (*)(void*, uint64_t, uint64_t, uint32_t, uint32_t, uint64_t, uint64_t, uint32_t,
                         uint32_t))GetProcAddress(m, "ens_test_hud");
  auto T_hudless = (uint64_t(*)(uint32_t*))GetProcAddress(m, "ens_test_hudless");
  auto T_ui = (uint64_t(*)())GetProcAddress(m, "ens_test_ui");
  if (!T_in || !T_hud) printf("no test functions: output only\n");
  auto gipa = (PFN_vkGetInstanceProcAddr)GetProcAddress(m, "vkGetInstanceProcAddr");
  VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
  app.apiVersion = VK_API_VERSION_1_3;
  // every other swap-chain smaller than the window and scaled up by the driver, like the game's in fullscreen
  static const bool SCALING = getenv("SCALING"), FAULT = getenv("FAULT");
  std::vector<const char*> ie = {"VK_KHR_surface", "VK_KHR_win32_surface", "VK_EXT_swapchain_colorspace"};
  if (SCALING) ie.insert(ie.end(), {"VK_KHR_get_surface_capabilities2", "VK_EXT_surface_maintenance1"});
  if (FAULT) ie.push_back("VK_EXT_debug_utils");
  VkInstanceCreateInfo ic{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, 0, 0, &app, 0, 0, (uint32_t)ie.size(), ie.data()};
  VkInstance inst;
  VK(((PFN_vkCreateInstance)gipa(0, "vkCreateInstance"))(&ic, 0, &inst));
#define L(n)                                  \
  n = (PFN_##n)gipa(inst, #n);                \
  if (!n) n = (PFN_##n)GetProcAddress(m, #n); \
  if (!n) die(#n, 1);
  FNS(L)
  uint32_t n = 8;
  VkPhysicalDevice pds[8];
  vkEnumeratePhysicalDevices(inst, &n, pds);
  for (uint32_t i = 0; i < n; ++i) {
    VkPhysicalDeviceProperties q;
    vkGetPhysicalDeviceProperties(pds[i], &q);
    if (q.vendorID == 0x10de) pd = pds[i];
  }
  float pr[] = {1};
  VkDeviceQueueCreateInfo qc[2] = {{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, 0, 0, 0, 1, pr},
                                   {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, 0, 0, 2, 1, pr}};
  uint32_t families = 0;
  vkGetPhysicalDeviceQueueFamilyProperties(pd, &families, 0);
  const bool worker = getenv("WORKER") && families > 2;
  if (getenv("WORKER") && !worker) die("no third queue family", families);
  VkPhysicalDeviceVulkan13Features f13{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES};
  f13.synchronization2 = 1;
  f13.dynamicRendering = 1;
  VkPhysicalDeviceVulkan12Features f12{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, &f13};
  f12.timelineSemaphore = 1;
  f12.bufferDeviceAddress = 1;
  f12.descriptorIndexing = 1;
  VkPhysicalDeviceSwapchainMaintenance1FeaturesEXT fm{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SWAPCHAIN_MAINTENANCE_1_FEATURES_EXT};
  fm.swapchainMaintenance1 = 1;
  if (SCALING) f13.pNext = &fm;
  std::vector<const char*> de = {"VK_KHR_swapchain", "VK_KHR_external_memory_win32", "VK_KHR_external_semaphore_win32"};
  if (SCALING) de.push_back("VK_EXT_swapchain_maintenance1");
  VkPhysicalDeviceFaultFeaturesEXT ff{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FAULT_FEATURES_EXT, &f12, 1};
  VkPhysicalDeviceAddressBindingReportFeaturesEXT fa{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ADDRESS_BINDING_REPORT_FEATURES_EXT, &ff, 1};
  if (FAULT) {
    de.insert(de.end(), {"VK_EXT_device_fault", "VK_EXT_device_address_binding_report"});
    VkDebugUtilsMessengerCreateInfoEXT mc{VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT};
    mc.messageSeverity = 0x1111;
    mc.messageType = VK_DEBUG_UTILS_MESSAGE_TYPE_DEVICE_ADDRESS_BINDING_BIT_EXT;
    mc.pfnUserCallback = on_range;
    VkDebugUtilsMessengerEXT me;
    auto make = (PFN_vkCreateDebugUtilsMessengerEXT)gipa(inst, "vkCreateDebugUtilsMessengerEXT");
    if (!make) die("vkCreateDebugUtilsMessengerEXT", 0);
    VK(make(inst, &mc, 0, &me));
  }
  VkDeviceCreateInfo dc{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, FAULT ? (void*)&fa : &f12, 0, worker ? 2u : 1u, qc, 0, 0, (uint32_t)de.size(), de.data()};
  VK(vkCreateDevice(pd, &dc, 0, &dev));
  auto gdpa = (PFN_vkGetDeviceProcAddr)gipa(inst, "vkGetDeviceProcAddr");
  if (FAULT) watch_faults(gdpa);
#define L2(n)                                                                                                       \
  if (!strstr(#n, "PhysicalDevice") && !strstr(#n, "Win32") && !strstr(#n, "Surface") && !strstr(#n, "Instance") && \
      strcmp(#n, "vkCreateDevice")) {                                                                               \
    auto x = (PFN_##n)gdpa(dev, #n);                                                                                \
    if (x) n = x;                                                                                                   \
    else printf("no %s\n", #n);                                                                                     \
  }
  FNS(L2)
  VkQueue q;
  vkGetDeviceQueue(dev, 0, 0, &q);
  WNDCLASSW wc{};
  wc.lpfnWndProc = DefWindowProcW;
  wc.hInstance = GetModuleHandleW(0);
  wc.lpszClassName = L"frametest";
  RegisterClassW(&wc);
  HWND hw = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, L"frametest", L"frametest", WS_POPUP | WS_VISIBLE,
                            GetSystemMetrics(SM_XVIRTUALSCREEN) - 6000, 60, W, H, 0, 0, wc.hInstance, 0);
  {  // this process only: the window counts as focused without taking the focus
    uint8_t code[13] = {0x49, 0xba, 0, 0, 0, 0, 0, 0, 0, 0, 0x4c, 0x89, 0xd0};
    memcpy(code + 2, &hw, 8);
    uint8_t* fn = (uint8_t*)GetProcAddress(GetModuleHandleA("user32.dll"), "GetForegroundWindow");
    DWORD old;
    VirtualProtect(fn, 16, PAGE_EXECUTE_READWRITE, &old);
    memcpy(fn, code, 13);
    fn[13] = 0xc3;
    VirtualProtect(fn, 16, old, &old);
    printf("focus %d\n", GetForegroundWindow() == hw);
  }
  VkWin32SurfaceCreateInfoKHR sc{VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR, 0, 0, wc.hInstance, hw};
  VkSurfaceKHR su;
  VK(vkCreateWin32SurfaceKHR(inst, &sc, 0, &su));
  VkBool32 sup;
  vkGetPhysicalDeviceSurfaceSupportKHR(pd, 0, su, &sup);
  VkFormat bf = hdr ? VK_FORMAT_A2B10G10R10_UNORM_PACK32 : VK_FORMAT_B8G8R8A8_UNORM;
  Img hud{}, ui{}, al{}, dep{}, mv{}, lin{}, stand{}, wantBig{}, wantUi{};
  static const bool STANDIN = getenv("STANDIN");
  bool ownScale = false;  // the picture goes into `stand`
  int OW = W, OH = H;  // the swap-chain's size
  static const bool GAME = getenv("GAME"), HALF = getenv("HALF");
  VkImageView bv[16]{};
  auto buffer = [&](VkDeviceSize size, VkBufferUsageFlags usage, void** mapped) {
    VkBufferCreateInfo bc{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, 0, 0, size, usage};
    VkBuffer b;
    VK(vkCreateBuffer(dev, &bc, 0, &b));
    VkMemoryRequirements br;
    vkGetBufferMemoryRequirements(dev, b, &br);
    VkMemoryAllocateInfo ba{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 0, br.size, memtype(br.memoryTypeBits, 6)};
    VkDeviceMemory bm;
    VK(vkAllocateMemory(dev, &ba, 0, &bm));
    VK(vkBindBufferMemory(dev, b, bm, 0));
    VK(vkMapMemory(dev, bm, 0, VK_WHOLE_SIZE, 0, mapped));
    return b;
  };
  // GAME, HDR: the composite pass
  struct Constants {
    int32_t primaries, transfer;
    float paper, clamp;
    uint32_t w, h;
    float iw, ih;
    uint32_t flags, unused[3];
  };
  VkPipelineLayout cpl{};
  VkPipeline cpipe{};
  VkDescriptorSet cset[16]{};
  VkBuffer cbuf{};
  uint8_t* cmap{};
  if (GAME) {
    VkSamplerCreateInfo sc{VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};
    sc.magFilter = sc.minFilter = VK_FILTER_LINEAR;
    sc.addressModeU = sc.addressModeV = sc.addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
    VkSampler sm;
    VK(vkCreateSampler(dev, &sc, 0, &sm));
    const VkDescriptorType ty[] = {VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER_DYNAMIC, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, VK_DESCRIPTOR_TYPE_SAMPLER};
    VkDescriptorSetLayoutBinding lb[5]{};
    VkDescriptorPoolSize ps[5];
    for (uint32_t i = 0; i < 5; ++i) lb[i] = {i, ty[i], 1, VK_SHADER_STAGE_COMPUTE_BIT, i == 4 ? &sm : 0}, ps[i] = {ty[i], 16};
    VkDescriptorSetLayoutCreateInfo lc{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, 0, 0, 5, lb};
    VkDescriptorSetLayout sl;
    VK(vkCreateDescriptorSetLayout(dev, &lc, 0, &sl));
    VkPipelineLayoutCreateInfo pl{VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, 0, 0, 1, &sl};
    VK(vkCreatePipelineLayout(dev, &pl, 0, &cpl));
    VkShaderModuleCreateInfo mc{VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, 0, 0, sizeof COMPOSITE, COMPOSITE};
    VkShaderModule sh;
    VK(vkCreateShaderModule(dev, &mc, 0, &sh));
    VkComputePipelineCreateInfo pc{VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO};
    pc.stage = {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, 0, 0, VK_SHADER_STAGE_COMPUTE_BIT, sh, "main"};
    pc.layout = cpl;
    VK(vkCreateComputePipelines(dev, 0, 1, &pc, 0, &cpipe));
    VkDescriptorPoolCreateInfo dc{VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, 0, 0, 16, 5, ps};
    VkDescriptorPool dp;
    VK(vkCreateDescriptorPool(dev, &dc, 0, &dp));
    std::vector<VkDescriptorSetLayout> sls(16, sl);
    VkDescriptorSetAllocateInfo da{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, 0, dp, 16, sls.data()};
    VK(vkAllocateDescriptorSets(dev, &da, cset));
    cbuf = buffer(1024, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT, (void**)&cmap);
  }
  VkSwapchainKHR sw{};
  VkImage bb[16];
  int rebuilt = 0;
  const bool oldfirst = getenv("OLDFIRST"), drag = getenv("DRAG");
  if (drag) {
    HWND dummy = CreateWindowExW(0, L"frametest", L"", WS_POPUP, 0, 0, 64, 64, 0, 0, wc.hInstance, 0);  // never shown
    hook_dxgi(dummy);
    DestroyWindow(dummy);
  }
  int refused = 0;
  auto rebuild = [&](int w, int h) {
    if (drag) vkQueueWaitIdle(q);  // like the game
    else vkDeviceWaitIdle(dev);
    for (Img* g : {&hud, &ui, &al, &dep, &mv, &lin, &stand, &wantBig, &wantUi})
      if (g->i) {
        vkDestroyImageView(dev, g->v, 0);
        vkDestroyImage(dev, g->i, 0);
        vkFreeMemory(dev, g->m, 0);
        *g = {};
      }
    for (auto& i : bv)
      if (i) vkDestroyImageView(dev, i, 0), i = 0;
    const bool scaled = SCALING && rebuilt % 2 == 1;
    ownScale = STANDIN && rebuilt % 2 == 0;
    const bool above = STANDIN && *getenv("STANDIN") == '2';
    const int ow = !ownScale ? w : above ? w * 3 / 5 : w * 3 / 2, oh = !ownScale ? h : (above ? h * 3 / 5 : h * 3 / 2) + 2 * BAR;
    if (!scaled && (ow != OW || oh != OH)) SetWindowPos(hw, 0, 0, 0, ow, oh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    OW = ow;
    OH = oh;
    W = w;
    H = h;
    bf = hdr ? VK_FORMAT_A2B10G10R10_UNORM_PACK32 : VK_FORMAT_B8G8R8A8_UNORM;
    hud = image(bf, 0xf), ui = image(VK_FORMAT_R8G8B8A8_UNORM, 0x1f), al = image(VK_FORMAT_R8_UNORM, 0xf);
    if (GAME && hdr) lin = image(VK_FORMAT_R16G16B16A16_SFLOAT, 0xf);
    if (HALF) W /= 2, H /= 2;
    dep = image(VK_FORMAT_D32_SFLOAT, 0x27, true), mv = image(VK_FORMAT_R16G16_SFLOAT, 0xf);
    W = w;
    H = h;
    if (oldfirst && sw) {
      vkDestroySwapchainKHR(dev, sw, 0);
      sw = 0;
    }
    VkSwapchainCreateInfoKHR ci{VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR};
    ci.surface = su;
    ci.minImageCount = 3;
    ci.imageFormat = bf;
    ci.imageColorSpace = hdr ? VK_COLOR_SPACE_HDR10_ST2084_EXT : VK_COLOR_SPACE_SRGB_NONLINEAR_KHR;
    ci.imageExtent = {(uint32_t)OW, (uint32_t)OH};
    ci.imageArrayLayers = 1;
    ci.imageUsage = GAME ? 0x1f : 0x1e;
    ci.preTransform = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR;
    ci.compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR;
    ci.presentMode = drag ? VK_PRESENT_MODE_FIFO_KHR : VK_PRESENT_MODE_IMMEDIATE_KHR;
    ci.oldSwapchain = sw;
    VkSwapchainPresentScalingCreateInfoEXT ps{VK_STRUCTURE_TYPE_SWAPCHAIN_PRESENT_SCALING_CREATE_INFO_EXT};
    ps.scalingBehavior = VK_PRESENT_SCALING_STRETCH_BIT_EXT;
    if (scaled) ci.pNext = &ps;
    VkSwapchainKHR nw{};
    creating = true;
    VkResult made = vkCreateSwapchainKHR(dev, &ci, 0, &nw);
    creating = false;
    for (int i = 0; drag && made == VK_ERROR_INITIALIZATION_FAILED && i < 100; ++i) {
      ++refused;
      if (sw) vkDestroySwapchainKHR(dev, sw, 0);
      ci.oldSwapchain = sw = 0;
      Sleep(16);
      MSG ms;
      while (PeekMessageW(&ms, 0, 0, 0, PM_REMOVE)) DispatchMessageW(&ms);
      creating = true;
      made = vkCreateSwapchainKHR(dev, &ci, 0, &nw);
      creating = false;
    }
    if (made == VK_ERROR_DEVICE_LOST && getenv("ENS_LOST")) {  // the end the game would make
      if (sw) vkDestroySwapchainKHR(dev, sw, 0);
      vkDestroySurfaceKHR(inst, su, 0);
      vkDestroyDevice(dev, 0);
      printf("told that the device is lost\n");
      fflush(stdout);
      ExitProcess(0);
    }
    VK(made);
    if (sw) vkDestroySwapchainKHR(dev, sw, 0);
    sw = nw;
    n = 16;
    VK(vkGetSwapchainImagesKHR(dev, sw, &n, 0));
    VK(vkGetSwapchainImagesKHR(dev, sw, &n, bb));
    ++rebuilt;
    if (ownScale) {
      stand = image(bf, 0x1f);
      W = OW, H = OH;
      wantBig = image(bf, 0xf), wantUi = image(VK_FORMAT_R8G8B8A8_UNORM, 0xf);
      W = w, H = h;
    }
    for (uint32_t i = 0; GAME && i < n; ++i) {
      VkImageViewCreateInfo vc{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, 0, 0, ownScale ? stand.i : bb[i], VK_IMAGE_VIEW_TYPE_2D, bf, {}, {1, 0, 1, 0, 1}};
      VK(vkCreateImageView(dev, &vc, 0, &bv[i]));
      if (!hdr) continue;
      const Constants k{1, 2, 200, 1, (uint32_t)W, (uint32_t)H, 1.f / W, 1.f / H, 1};
      memcpy(cmap + 256, &k, sizeof k);  // used with a dynamic offset, like the game's
      VkDescriptorBufferInfo b{cbuf, 0, sizeof k};
      VkDescriptorImageInfo in[3] = {{0, lin.v, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL}, {0, ui.v, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL}, {0, bv[i], VK_IMAGE_LAYOUT_GENERAL}};
      VkWriteDescriptorSet ws[4]{};
      const VkDescriptorType ty[] = {VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER_DYNAMIC, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE};
      for (uint32_t j = 0; j < 4; ++j) ws[j] = {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, 0, cset[i], j, 0, 1, ty[j], j ? &in[j - 1] : 0, j ? 0 : &b, 0};
      vkUpdateDescriptorSets(dev, 4, ws, 0, 0);
    }
  };
  rebuild(W, H);
  rebuilt = 0;
  VkCommandPoolCreateInfo pc{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, 0, 2, 0};
  VkCommandPool pool;
  VK(vkCreateCommandPool(dev, &pc, 0, &pool));
  VkCommandBufferAllocateInfo ca{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, 0, pool,
                                 VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
  VkCommandBuffer cb;
  VK(vkAllocateCommandBuffers(dev, &ca, &cb));
  VkCommandBuffer cb2;
  VK(vkAllocateCommandBuffers(dev, &ca, &cb2));
  VkBufferCreateInfo bc{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, 0, 0, (VkDeviceSize)W * H * 16, VK_BUFFER_USAGE_TRANSFER_SRC_BIT};
  VkBuffer buf;
  VK(vkCreateBuffer(dev, &bc, 0, &buf));
  VkMemoryRequirements br;
  vkGetBufferMemoryRequirements(dev, buf, &br);
  VkMemoryAllocateInfo ba{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, 0, br.size, memtype(br.memoryTypeBits, 6)};
  VkDeviceMemory bm;
  VK(vkAllocateMemory(dev, &ba, 0, &bm));
  VK(vkBindBufferMemory(dev, buf, bm, 0));
  uint32_t* map;
  VK(vkMapMemory(dev, bm, 0, VK_WHOLE_SIZE, 0, (void**)&map));
  VkSemaphore acq[4], don[8];
  VkSemaphoreCreateInfo si{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
  for (auto& s : acq) vkCreateSemaphore(dev, &si, 0, &s);
  for (auto& s : don) vkCreateSemaphore(dev, &si, 0, &s);
  for (int i = 0; i < 256; ++i) {
    float x = i / 255.0f;
    s2l[i] = 200 * (x <= 0.04045f ? x / 12.92f : powf((x + 0.055f) / 1.055f, 2.4f));
  }
  std::vector<int> rows(H);  // for the parallel loop over the picture
  std::iota(rows.begin(), rows.end(), 0);
  const int W0 = W, H0 = H, SW = W + 1400;
  scene.resize(SW * H * 3);
  std::vector<uint32_t> henc(SW * H);
  std::vector<uint8_t> pic;
  if (getenv("PIC")) {
    pic.resize(2560 * 1440 * 4);
    FILE* f = fopen(getenv("PIC"), "rb");
    if (!f || fread(pic.data(), 1, pic.size(), f) != pic.size()) die("PIC", 0);
    fclose(f);
  }
  uint16_t* half = 0;
  uint32_t* back = 0;
  VkBuffer hbuf{}, rbuf{}, bigbuf{};
  uint32_t* big = 0;
  if (STANDIN) bigbuf = buffer((VkDeviceSize)(W * 3 / 2) * (H * 3 / 2 + 2 * BAR) * 16, VK_BUFFER_USAGE_TRANSFER_DST_BIT, (void**)&big);
  if (GAME) {
    hbuf = buffer((VkDeviceSize)W * H * 8, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, (void**)&half);
    rbuf = buffer((VkDeviceSize)W * H * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, (void**)&back);
  }
  auto paint = [&] {
    for (int y = 0; y < H0; ++y)
      for (int x = 0; x < SW; ++x) {
        float t =
            0.5f + 0.25f * sinf(x * 0.05f) * cosf(y * 0.07f) + 0.25f * ((hsh(x / 6 * 7919 + y / 6) & 255) / 255.0f);
        float* s = &scene[(y * SW + x) * 3];
        float k = hdr ? 400.f : 150.f;
        s[0] = k * t * 0.5f;
        s[1] = k * t;
        s[2] = k * t * 0.4f;
        if (!pic.empty())
          for (int j = 0; j < 3; ++j) {
            const int a = (y * 2 % 1440 * 2560 + x * 2 % 2560) * 4 + j;
            s[j] = s2l[(pic[a] + pic[a + 4] + pic[(a + 2560 * 4) % pic.size()] + pic[(a + 2561 * 4) % pic.size()]) / 4];
            if (hdr) s[j] += 4 * fmaxf(s[j] - 120, 0);
          }
        henc[y * SW + x] = enc(s);
      }
  };
  paint();
  const int RESIZE = getenv("RESIZE") ? atoi(getenv("RESIZE")) : 0, FLIP = getenv("FLIP") ? atoi(getenv("FLIP")) : 0;
  const int FRAME_MS = getenv("FRAME_MS") ? atoi(getenv("FRAME_MS")) : 0;  // the game's own pace
  VkResult last = VK_SUCCESS;
  static volatile bool stop = false;
  static volatile int cur = 0;
  const int SHOTS = getenv("SHOTS") ? atoi(getenv("SHOTS")) : 0;
  std::thread shooter([&, hw] {
    if (!SHOTS) return;
    while (cur < 60 && !stop) Sleep(5);
    HDC w = GetDC(hw), md = CreateCompatibleDC(w);
    BITMAPINFO b{};
    b.bmiHeader = {sizeof(BITMAPINFOHEADER), W, H, 1, 32, BI_RGB};
    void* px;
    HBITMAP bmm = CreateDIBSection(w, &b, 0, &px, 0, 0);
    SelectObject(md, bmm);
    FILE* f = fopen((out + ".shots").c_str(), "wb");
    int k = 0;
    for (; k < SHOTS && !stop; ++k) {
      if (!PrintWindow(hw, md, PW_CLIENTONLY | 2)) break;
      GdiFlush();
      int n = cur;
      fwrite(&n, 4, 1, f);
      fwrite(px, 4, W * H, f);
      Sleep(17);
    }
    fclose(f);
    printf("shots %d\n", k);
  });
  std::thread submitter([&] {
    if (!worker) return;
    VkQueue own;
    vkGetDeviceQueue(dev, 2, 0, &own);
    uint64_t n = 0;
    while (!stop) {
      VK(vkQueueSubmit(own, 0, 0, 0));
      ++n;
    }
    printf("worker: %llu submits\n", (unsigned long long)n);
  });
  for (int fr = 0; fr < N; ++fr) {
    cur = fr;
    const bool flip = FLIP && fr % FLIP == FLIP - 1, size = RESIZE && fr % RESIZE == RESIZE - 1;
    if (flip) {
      hdr = !hdr;
      paint();
    }
    if (flip || size || last == VK_ERROR_OUT_OF_DATE_KHR || last == VK_SUBOPTIMAL_KHR) {
      static const int sz[][2] = {{1280, 720}, {1003, 611}, {1280, 680}, {854, 720}};
      static int k = 0;
      if (size) ++k;
      rebuild(sz[k % 4][0], sz[k % 4][1]);
      last = VK_SUCCESS;
      if (rebuilt > 400) die("too many rebuilds", 0);
    }
    if (FRAME_MS) {
      static ULONGLONG next = GetTickCount64();
      next += FRAME_MS;
      const ULONGLONG now = GetTickCount64();
      if (next > now) Sleep((DWORD)(next - now)); else next = now;
    }
    MSG ms;
    while (PeekMessageW(&ms, 0, 0, 0, PM_REMOVE)) DispatchMessageW(&ms);
    float sc_ = (float)fr * STEP;
    int px_ = (fr * PAN) % 1300;
    uint8_t* a8 = (uint8_t*)(map + W * H * 3);
    std::for_each(std::execution::par, rows.begin(), rows.begin() + H, [&](int y) {
      for (int x = 0; x < W; ++x) {
        int i = y * W + x, si_ = y * SW + x + px_;
        uint8_t u[4];
        ui_pixel(x, y, sc_, u);
        map[W * H + i] = henc[si_];
        uint32_t uv;
        memcpy(&uv, u, 4);
        map[W * H * 2 + i] = uv;
        a8[i] = u[3];
        if (!u[3]) {
          map[i] = henc[si_];
          continue;
        }
        if (hdr) {
          float t = 1 - u[3] / 255.f, k[3];
          for (int j = 0; j < 3; ++j) k[j] = scene[si_ * 3 + j] * t + s2l[u[j]];
          map[i] = enc(k);
        } else {
          uint32_t h = henc[si_], r = 255u << 24;
          int sh[] = {16, 8, 0};
          for (int j = 0; j < 3; ++j) {
            int val = (int)(u[j] + (h >> sh[j] & 255) * (255 - u[3]) / 255.f + .5f);
            r |= (uint32_t)(val > 255 ? 255 : val) << sh[j];
          }
          map[i] = r;
        }
      }
    });
    uint32_t ix;
    last = vkAcquireNextImageKHR(dev, sw, ~0ull, acq[fr % 4], 0, &ix);
    if (last < 0) {
      if (last != VK_ERROR_OUT_OF_DATE_KHR) die("acquire", last);
      continue;
    }
    VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    vkBeginCommandBuffer(cb, &bi);
    const auto U = VK_IMAGE_LAYOUT_UNDEFINED, G = VK_IMAGE_LAYOUT_GENERAL;
    barrier(cb, mv.i, U, G);
    barrier(cb, dep.i, U, G, VK_IMAGE_ASPECT_DEPTH_BIT);
    VkClearColorValue z{};
    z.float32[0] = MVX / W;
    VkImageSubresourceRange ra{1, 0, 1, 0, 1}, rd{2, 0, 1, 0, 1};
    vkCmdClearColorImage(cb, mv.i, G, &z, 1, &ra);
    VkClearDepthStencilValue dv{0.01f, 0};
    vkCmdClearDepthStencilImage(cb, dep.i, G, &dv, 1, &rd);
    barrier(cb, mv.i, G, G);
    barrier(cb, dep.i, G, G, VK_IMAGE_ASPECT_DEPTH_BIT);
    if (T_in) T_in((uint64_t)dep.i, (uint64_t)dep.v, dep.f, (uint64_t)mv.i, (uint64_t)mv.v, mv.f, HALF ? W / 2 : W, HALF ? H / 2 : H);
    VkImage dst[] = {bb[ix], hud.i, ui.i, al.i};
    for (int j = GAME; j < 4; ++j) {
      barrier(cb, dst[j], U, G);
      VkBufferImageCopy r{};
      r.bufferOffset = (VkDeviceSize)W * H * 4 * j;
      r.imageSubresource = {1, 0, 0, 1};
      r.imageExtent = {(uint32_t)W, (uint32_t)H, 1};
      vkCmdCopyBufferToImage(cb, buf, dst[j], G, 1, &r);
      barrier(cb, dst[j], G, j ? G : VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
    }
    if (GAME) {
      const auto RO = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, CA = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
      VkBufferImageCopy r{};
      r.imageSubresource = {1, 0, 0, 1};
      r.imageExtent = {(uint32_t)W, (uint32_t)H, 1};
      VkClearColorValue none{};
      const VkImageSubresourceRange all{1, 0, 1, 0, 1};
      const VkImage pic = ownScale ? stand.i : bb[ix];
      VkBufferImageCopy withUi = r;
      barrier(cb, pic, U, G);
      if (hdr) {
        std::for_each(std::execution::par, rows.begin(), rows.begin() + H, [&](int y) {
          for (int i = y * W; i < (y + 1) * W; ++i)
            for (int j = 0; j < 4; ++j) {
              const float l = j == 3 ? 1 : scene[(y * SW + i - y * W + px_) * 3 + j] / 200;
              half[i * 4 + j] = to_half(l <= 0.0031308f ? l * 12.92f : 1.055f * powf(l, 1 / 2.4f) - 0.055f);
            }
        });
        barrier(cb, lin.i, U, G);
        vkCmdCopyBufferToImage(cb, hbuf, lin.i, G, 1, &r);
        barrier(cb, lin.i, G, RO);
        withUi.bufferOffset = (VkDeviceSize)W * H * 8;
        if (STANDIN) vkCmdCopyBufferToImage(cb, buf, ui.i, G, 1, &withUi);
        else vkCmdClearColorImage(cb, ui.i, G, &none, 1, &all);
        barrier(cb, ui.i, G, RO);
        const uint32_t at = 256;
        vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, cpipe);
        vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, cpl, 0, 1, &cset[ix], 1, &at);
        vkCmdDispatch(cb, (W + 7) / 8, (H + 7) / 8, 1);
        barrier(cb, pic, G, G);
      } else {
        r.bufferOffset = (VkDeviceSize)W * H * 4;  // the picture without UI
        vkCmdCopyBufferToImage(cb, buf, pic, G, 1, &r);
        barrier(cb, pic, G, CA);
        VkRenderingAttachmentInfo at{VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO};
        at.imageView = bv[ix];
        at.imageLayout = CA;
        at.loadOp = VK_ATTACHMENT_LOAD_OP_LOAD;
        at.storeOp = VK_ATTACHMENT_STORE_OP_STORE;
        VkRenderingInfo ri{VK_STRUCTURE_TYPE_RENDERING_INFO};
        ri.renderArea = {{0, 0}, {(uint32_t)W, (uint32_t)H}};
        ri.layerCount = ri.colorAttachmentCount = 1;
        ri.pColorAttachments = &at;
        vkCmdBeginRendering(cb, &ri);
        vkCmdEndRendering(cb);
        barrier(cb, pic, CA, G);
        if (STANDIN) vkCmdCopyBufferToImage(cb, buf, pic, G, 1, &withUi), barrier(cb, pic, G, G);
      }
      if (fr == N - 1) {
        r.bufferOffset = 0;
        vkCmdCopyImageToBuffer(cb, pic, G, rbuf, 1, &r);
      }
      barrier(cb, pic, G, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
    }
    if (T_hud && tag != "none")
      T_hud(cb, (uint64_t)hud.i, (uint64_t)hud.v, bf, G, tag == "rgba" ? (uint64_t)ui.i : 0,
            tag == "rgba" ? (uint64_t)ui.v : 0, W, H);
    VK(vkEndCommandBuffer(cb));
    bool hudless = false, bigUi = false;
    if (ownScale) {  // as the game: a command buffer of its own after the frame's
      const auto P = VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, S = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, T = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
      vkBeginCommandBuffer(cb2, &bi);
      barrier(cb2, stand.i, P, S);
      barrier(cb2, bb[ix], U, T);
      VkImageBlit bl{{1, 0, 0, 1}, {{0, 0, 0}, {W, H, 1}}, {1, 0, 0, 1}, {{0, BAR, 0}, {OW, OH - BAR, 1}}};
      vkCmdBlitImage(cb2, stand.i, S, bb[ix], T, 1, &bl, VK_FILTER_LINEAR);
      barrier(cb2, stand.i, S, P);
      barrier(cb2, bb[ix], T, P);
      uint32_t layout = 0;
      const VkImage mod = fr == N - 1 && T_hudless ? (VkImage)T_hudless(&layout) : 0;
      if (mod) {
        hudless = true;
        VkClearColorValue black{};
        black.float32[3] = 1;
        const VkImageSubresourceRange all{1, 0, 1, 0, 1};
        barrier(cb2, wantBig.i, U, G);
        vkCmdClearColorImage(cb2, wantBig.i, G, &black, 1, &all);
        barrier(cb2, wantBig.i, G, G);
        vkCmdBlitImage(cb2, hud.i, G, wantBig.i, G, 1, &bl, VK_FILTER_LINEAR);
        barrier(cb2, wantBig.i, G, G);
        VkBufferImageCopy r{};
        r.imageSubresource = {1, 0, 0, 1};
        r.imageExtent = {(uint32_t)OW, (uint32_t)OH, 1};
        vkCmdCopyImageToBuffer(cb2, wantBig.i, G, bigbuf, 1, &r);
        r.bufferOffset = (VkDeviceSize)OW * OH * 4;
        const auto L = (VkImageLayout)layout;
        barrier(cb2, mod, L, S);
        vkCmdCopyImageToBuffer(cb2, mod, S, bigbuf, 1, &r);
        barrier(cb2, mod, S, L);
        const VkImage modUi = hdr && T_ui ? (VkImage)T_ui() : 0;
        if (modUi) {
          bigUi = true;
          const auto RO = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
          VkClearColorValue none{};
          barrier(cb2, wantUi.i, U, G);
          vkCmdClearColorImage(cb2, wantUi.i, G, &none, 1, &all);
          barrier(cb2, wantUi.i, G, G);
          barrier(cb2, ui.i, RO, S);
          vkCmdBlitImage(cb2, ui.i, S, wantUi.i, G, 1, &bl, VK_FILTER_LINEAR);
          barrier(cb2, ui.i, S, RO);
          barrier(cb2, wantUi.i, G, G);
          r.bufferOffset = (VkDeviceSize)OW * OH * 8;
          vkCmdCopyImageToBuffer(cb2, wantUi.i, G, bigbuf, 1, &r);
          r.bufferOffset = (VkDeviceSize)OW * OH * 12;
          barrier(cb2, modUi, RO, S);
          vkCmdCopyImageToBuffer(cb2, modUi, S, bigbuf, 1, &r);
          barrier(cb2, modUi, S, RO);
        }
      }
      VK(vkEndCommandBuffer(cb2));
    }
    VkPipelineStageFlags st = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;
    VkSubmitInfo sb{VK_STRUCTURE_TYPE_SUBMIT_INFO, 0, 1, &acq[fr % 4], &st, 1, &cb, 1, &don[ix % 8]};
    if (ownScale) {
      sb.signalSemaphoreCount = 0;
      VK(vkQueueSubmit(q, 1, &sb, 0));
      sb = {VK_STRUCTURE_TYPE_SUBMIT_INFO, 0, 0, 0, 0, 1, &cb2, 1, &don[ix % 8]};
    }
    VK(vkQueueSubmit(q, 1, &sb, 0));
    VkPresentInfoKHR pi{VK_STRUCTURE_TYPE_PRESENT_INFO_KHR, 0, 1, &don[ix % 8], 1, &sw, &ix};
    VkResult pr_ = vkQueuePresentKHR(q, &pi);
    vkQueueWaitIdle(q);
    if (pr_ < 0) last = pr_;
    if (pr_ < 0 && pr_ != VK_ERROR_OUT_OF_DATE_KHR) die("present", pr_);
    if (GAME && fr == N - 1) {
      const int bits = hdr ? 10 : 8;
      double sum = 0;
      int most = 0;
      for (int i = 0; i < W * H; ++i)
        for (int j = 0; j < 3; ++j) {
          const int a = back[i] >> (bits * j) & ((1 << bits) - 1), b = map[W * H + i] >> (bits * j) & ((1 << bits) - 1), d = abs(a - b);
          sum += d;
          most = d > most ? d : most;
        }
      printf("change: %.2f of %d, at most %d\n", sum / (W * H * 3.0), (1 << bits) - 1, most);
      if (ownScale && !hudless) printf("stretched: nothing\n");
      if (hudless) {
        sum = most = 0;
        int bars = 0;
        for (int i = 0; i < OW * OH; ++i)
          for (int j = 0; j < 3; ++j) {
            const int a = big[OW * OH + i] >> (bits * j) & ((1 << bits) - 1), b = big[i] >> (bits * j) & ((1 << bits) - 1), d = abs(a - b);
            sum += d;
            most = d > most ? d : most;
            if (a && (i < OW * BAR || i >= OW * (OH - BAR))) ++bars;
          }
        if (bigUi) {
          int off = 0, seen = 0;
          for (int i = 0; i < OW * OH * 4; ++i) {
            const int a = ((uint8_t*)(big + OW * OH * 3))[i], b = ((uint8_t*)(big + OW * OH * 2))[i];
            off = std::max(off, abs(a - b));
            seen += b != 0;
          }
          printf("stretched UI: at most %d off, %s\n", off, seen ? "not empty" : "EMPTY");
        }
        printf("stretched: %dx%d, off by %.2f, at most %d, %d in the bars\n", OW, OH, sum / (OW * OH * 3.0), most, bars);
      }
      if (FILE* f = fopen((out + ".raw").c_str(), "wb")) fwrite(back, 4, W * H, f), fclose(f);
      if (FILE* f = fopen((out + ".game.raw").c_str(), "wb")) fwrite(map + W * H, 4, W * H, f), fclose(f);
    }
  }
  stop = true;
  shooter.join();
  submitter.join();
  Sleep(400);
  HDC w = GetDC(hw), md = CreateCompatibleDC(w);
  BITMAPINFO b{};
  b.bmiHeader = {sizeof(BITMAPINFOHEADER), W, H, 1, 32, BI_RGB};
  void* px;
  HBITMAP bmm = CreateDIBSection(w, &b, 0, &px, 0, 0);
  SelectObject(md, bmm);
  if (!PrintWindow(hw, md, PW_CLIENTONLY | 2)) die("PrintWindow", 0);
  GdiFlush();
  BITMAPFILEHEADER fh{0x4d42, (DWORD)(54 + W * H * 4), 0, 0, 54};
  b.bmiHeader.biSizeImage = W * H * 4;
  FILE* fo = fopen(out.c_str(), "wb");
  fwrite(&fh, 14, 1, fo);
  fwrite(&b.bmiHeader, 40, 1, fo);
  fwrite(px, 4, W * H, fo);
  fclose(fo);
  printf("saved, rebuilt %d times\n", rebuilt);
  if (drag) printf("drag: %d handles, %d signals, %d held back, %d for too long, %d creates refused\n", handles.load(), signals.load(), held.load(), ranOut.load(), refused);
  vkDeviceWaitIdle(dev);
  vkDestroySwapchainKHR(dev, sw, 0);
  vkDestroySurfaceKHR(inst, su, 0);
  watching = false;
  while (!watched) Sleep(1);
  vkDestroyDevice(dev, 0);
  printf("device gone\n");
  ExitProcess(0);
}
