// Freestanding Win32 stack probe for native ARM64 Wine 11 (compiled for x64 and x86).
// Dynamically loads Wine, ntsync-backed Win32 sync primitives, winevulkan, DXVK (D3D9/D3D11),
// VKD3D-Proton (D3D12), and MSHTML/Gecko via LoadLibraryA/GetProcAddress and emits one JSON line
// per check.

#include "probe_common.h"

void mainCRTStartup(void) {
  (void)GetCommandLineA();
  int failed = 0;
  DWORD vk_major = 0;
  DWORD vk_minor = 0;
  failed += check_wine_runtime();
  failed += check_ntsync_sync();
  failed += check_winevulkan(&vk_major, &vk_minor);
  failed += check_dxvk_d3d9(vk_major, vk_minor);
  failed += check_dxvk_d3d11(vk_major, vk_minor);
  failed += check_vkd3d_d3d12(vk_major, vk_minor);
  failed += check_gecko_mshtml();
  ExitProcess(failed == 0 ? 0u : 1u);
}
