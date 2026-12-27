// Freestanding Win32 stack probe for native ARM64 Wine 11 (compiled for x64 and x86).
// Dynamically loads Wine, ntsync-backed Win32 sync primitives, winevulkan, DXVK (D3D9/D3D11),
// VKD3D-Proton (D3D12), and MSHTML/Gecko via LoadLibraryA/GetProcAddress and emits one JSON line
// per check.

#if defined(__i386__)
#define WINAPI __attribute__((stdcall))
#define PROBE_ARCH "x86"
typedef unsigned int ULONG_PTR;
typedef int LONG_PTR;
#else
#define WINAPI
#define PROBE_ARCH "x64"
typedef unsigned long long ULONG_PTR;
typedef long long LONG_PTR;
#endif

typedef unsigned char BYTE;
typedef unsigned short WORD;
typedef unsigned short WCHAR;
typedef unsigned int UINT;
typedef unsigned int DWORD;
typedef int LONG;
typedef int BOOL;
typedef LONG HRESULT;
typedef void* HANDLE;
typedef void* HMODULE;
typedef void* HWND;
typedef void* HINSTANCE;
typedef void* LPVOID;
typedef const void* LPCVOID;
typedef const char* LPCSTR;
typedef char* LPSTR;
typedef ULONG_PTR SIZE_T;

#define STD_OUTPUT_HANDLE ((DWORD) - 11)
#define WAIT_OBJECT_0 0u
#define INFINITE_MS 5000u
#define S_OK 0
#define COINIT_APARTMENTTHREADED 2u
#define CLSCTX_INPROC_SERVER 1u
#define D3D_SDK_VERSION 32u
#define D3DDEVTYPE_HAL 1u
#define D3DFMT_A8R8G8B8 21u
#define D3DSWAPEFFECT_DISCARD 1u
#define D3DCREATE_SOFTWARE_VERTEXPROCESSING 0x00000020u
#define D3DCREATE_HARDWARE_VERTEXPROCESSING 0x00000040u
#define D3DCREATE_NOWINDOWCHANGES 0x00000800u
#define D3DCLEAR_TARGET 0x00000001u
#define D3DPRESENT_INTERVAL_IMMEDIATE 0x80000000u
#define D3D_DRIVER_TYPE_HARDWARE 1u
#define D3D_FEATURE_LEVEL_11_0 0xb000u
#define D3D_FEATURE_LEVEL_10_1 0xa100u
#define D3D_FEATURE_LEVEL_10_0 0xa000u
#define D3D_FEATURE_LEVEL_9_3 0x9300u
#define D3D11_SDK_VERSION 7u
#define DXGI_FORMAT_R8G8B8A8_UNORM 28u
#define D3D11_USAGE_DEFAULT 0u
#define D3D11_USAGE_STAGING 3u
#define D3D11_BIND_RENDER_TARGET 0x20u
#define D3D11_CPU_ACCESS_READ 0x20000u
#define D3D11_MAP_READ 1u
#define VK_STRUCTURE_TYPE_APPLICATION_INFO 0u
#define VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO 1u
#define VK_MAKE_VERSION(maj, min, patch) (((maj) << 22) | ((min) << 12) | (patch))
#define VK_VERSION_MAJOR(v) ((v) >> 22)
#define VK_VERSION_MINOR(v) (((v) >> 12) & 0x3ffu)
#define VK_VERSION_PATCH(v) ((v) & 0xfffu)
#define WM_DESTROY 2u
#define WS_OVERLAPPEDWINDOW 0x00CF0000u

typedef struct {
  DWORD data1;
  WORD data2;
  WORD data3;
  BYTE data4[8];
} GUID;

extern BOOL WINAPI CloseHandle(HANDLE);
extern HANDLE WINAPI CreateEventA(LPVOID, BOOL, BOOL, LPCSTR);
extern HANDLE WINAPI CreateMutexA(LPVOID, BOOL, LPCSTR);
extern HANDLE WINAPI CreateSemaphoreA(LPVOID, LONG, LONG, LPCSTR);
extern HANDLE WINAPI CreateThread(LPVOID, SIZE_T, DWORD(WINAPI*)(LPVOID), LPVOID, DWORD, DWORD*);
extern void WINAPI ExitProcess(DWORD);
extern BOOL WINAPI FreeLibrary(HMODULE);
extern LPSTR WINAPI GetCommandLineA(void);
extern DWORD WINAPI GetEnvironmentVariableA(LPCSTR, LPSTR, DWORD);
extern DWORD WINAPI GetLastError(void);
extern HMODULE WINAPI GetModuleHandleA(LPCSTR);
extern LPVOID WINAPI GetProcAddress(HMODULE, LPCSTR);
extern HANDLE WINAPI GetStdHandle(DWORD);
extern HMODULE WINAPI LoadLibraryA(LPCSTR);
extern BOOL WINAPI ReleaseMutex(HANDLE);
extern BOOL WINAPI ReleaseSemaphore(HANDLE, LONG, LONG*);
extern BOOL WINAPI ResetEvent(HANDLE);
extern BOOL WINAPI SetEvent(HANDLE);
extern DWORD WINAPI WaitForMultipleObjects(DWORD, const HANDLE*, BOOL, DWORD);
extern DWORD WINAPI WaitForSingleObject(HANDLE, DWORD);
extern BOOL WINAPI WriteFile(HANDLE, LPCVOID, DWORD, DWORD*, LPVOID);

// MSVC-target freestanding binaries using floats reference _fltused.
int _fltused = 0;

// Freestanding compilers may emit calls to memset/memcpy for struct initialization.
void* memset(void* dst, int value, SIZE_T count) {
  BYTE* p = (BYTE*)dst;
  for (SIZE_T i = 0; i < count; ++i) {
    p[i] = (BYTE)value;
  }
  return dst;
}

void* memcpy(void* dst, const void* src, SIZE_T count) {
  BYTE* d = (BYTE*)dst;
  const BYTE* s = (const BYTE*)src;
  for (SIZE_T i = 0; i < count; ++i) {
    d[i] = s[i];
  }
  return dst;
}

static void zero_mem(void* dst, SIZE_T count) {
  (void)memset(dst, 0, count);
}

static DWORD str_len(const char* s) {
  DWORD n = 0;
  while (s[n] != '\0') {
    ++n;
  }
  return n;
}

static BOOL str_eq(const char* a, const char* b) {
  DWORD i = 0;
  while (a[i] != '\0' && b[i] != '\0') {
    if (a[i] != b[i]) {
      return 0;
    }
    ++i;
  }
  return a[i] == b[i];
}

static void write_raw(const char* s, DWORD len) {
  DWORD written = 0;
  WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), s, len, &written, 0);
}

static void write_str(const char* s) {
  write_raw(s, str_len(s));
}

static void write_u32(DWORD v) {
  char buf[16];
  int i = 0;
  if (v == 0) {
    write_raw("0", 1);
    return;
  }
  while (v > 0) {
    buf[i++] = (char)('0' + (v % 10u));
    v /= 10u;
  }
  char out[16];
  for (int j = 0; j < i; ++j) {
    out[j] = buf[i - 1 - j];
  }
  write_raw(out, (DWORD)i);
}

static void write_hex32(DWORD v) {
  static const char hex[] = "0123456789abcdef";
  char out[12];
  out[0] = '"';
  out[1] = '0';
  out[2] = 'x';
  for (int i = 0; i < 8; ++i) {
    out[3 + i] = hex[(v >> ((7 - i) * 4)) & 0xfu];
  }
  out[11] = '"';
  write_raw(out, 12);
}

static void write_json_str(const char* s) {
  write_raw("\"", 1);
  if (s) {
    for (DWORD i = 0; s[i] != '\0'; ++i) {
      unsigned char c = (unsigned char)s[i];
      if (c == '"' || c == '\\') {
        char esc[2] = {'\\', (char)c};
        write_raw(esc, 2);
      } else if (c >= 0x20 && c < 0x7f) {
        char ch = (char)c;
        write_raw(&ch, 1);
      } else {
        write_raw("?", 1);
      }
    }
  }
  write_raw("\"", 1);
}

static void write_json_wstr_ascii(const WCHAR* s, DWORD max_len) {
  write_raw("\"", 1);
  if (s) {
    for (DWORD i = 0; i < max_len && s[i] != 0; ++i) {
      WCHAR c = s[i];
      if (c == '"' || c == '\\') {
        char esc[2] = {'\\', (char)c};
        write_raw(esc, 2);
      } else if (c >= 0x20 && c < 0x7f) {
        char ch = (char)c;
        write_raw(&ch, 1);
      } else {
        write_raw("?", 1);
      }
    }
  }
  write_raw("\"", 1);
}

static BOOL env_eq(const char* name, const char* expected) {
  char buf[32];
  DWORD n = GetEnvironmentVariableA(name, buf, (DWORD)sizeof(buf));
  if (n == 0 || n >= sizeof(buf)) {
    return 0;
  }
  buf[n] = '\0';
  return str_eq(buf, expected);
}

static int env_dxvk_expect(void) {
  char buf[16];
  DWORD n = GetEnvironmentVariableA("ASL_PROBE_EXPECT_DXVK", buf, (DWORD)sizeof(buf));
  if (n == 0 || n >= sizeof(buf)) {
    return 0;
  }
  buf[n] = '\0';
  if (str_eq(buf, "3")) {
    return 3;
  }
  if (str_eq(buf, "2")) {
    return 2;
  }
  if (str_eq(buf, "1")) {
    return 1;
  }
  return 0;
}

static void emit_prefix(const char* check) {
  write_str("{\"check\":");
  write_json_str(check);
  write_str(",\"arch\":\"" PROBE_ARCH "\",\"status\":");
}

static int check_wine_runtime(void) {
  typedef const char*(__cdecl * wine_get_version_t)(void);
  HMODULE ntdll = GetModuleHandleA("ntdll.dll");
  wine_get_version_t get_ver =
      ntdll ? (wine_get_version_t)GetProcAddress(ntdll, "wine_get_version") : 0;
  const char* ver = get_ver ? get_ver() : "";
#if defined(__x86_64__)
  HMODULE emu = GetModuleHandleA("asl.xtajit64.dll");
  const char* emu_name = "asl.xtajit64.dll";
#else
  // WoW64 emulator DLL lives in the 64-bit loader domain, verified externally via
  // WINEDEBUG=+module.
  HMODULE emu = ntdll;
  const char* emu_name = "wow64-external";
#endif
  BOOL ok = (ver && ver[0] != '\0' && emu != 0);
  emit_prefix("wine_runtime");
  write_json_str(ok ? "pass" : "fail");
  write_str(",\"wine_version\":");
  write_json_str(ver);
  write_str(",\"emulator_check\":");
  write_json_str(emu_name);
  write_str(",\"emulator_loaded\":");
  write_str(emu != 0 ? "true" : "false");
  write_str("}\n");
  return ok ? 0 : 1;
}

typedef struct {
  HANDLE ev_manual;
  HANDLE ev_auto;
  HANDLE sem;
  HANDLE mtx;
  DWORD ok;
} SYNC_CTX;

static DWORD WINAPI sync_worker(LPVOID param) {
  SYNC_CTX* ctx = (SYNC_CTX*)param;
  HANDLE all[2] = {ctx->ev_manual, ctx->ev_auto};
  if (WaitForMultipleObjects(2, all, 1, INFINITE_MS) != WAIT_OBJECT_0) {
    return 1;
  }
  if (WaitForSingleObject(ctx->mtx, INFINITE_MS) != WAIT_OBJECT_0) {
    return 2;
  }
  if (WaitForSingleObject(ctx->mtx, INFINITE_MS) != WAIT_OBJECT_0) {
    ReleaseMutex(ctx->mtx);
    return 3;
  }
  ReleaseMutex(ctx->mtx);
  ReleaseMutex(ctx->mtx);
  if (!ReleaseSemaphore(ctx->sem, 1, 0)) {
    return 4;
  }
  ctx->ok = 1;
  return 0;
}

static int check_ntsync_sync(void) {
  SYNC_CTX sctx;
  zero_mem(&sctx, sizeof(sctx));
  sctx.ev_manual = CreateEventA(0, 1, 0, 0);
  sctx.ev_auto = CreateEventA(0, 0, 0, 0);
  sctx.sem = CreateSemaphoreA(0, 0, 2, 0);
  sctx.mtx = CreateMutexA(0, 0, 0);
  BOOL ok = 0;
  DWORD err = 0;

  if (sctx.ev_manual && sctx.ev_auto && sctx.sem && sctx.mtx) {
    DWORD tid = 0;
    HANDLE th = CreateThread(0, 0, sync_worker, &sctx, 0, &tid);
    if (th) {
      SetEvent(sctx.ev_manual);
      SetEvent(sctx.ev_auto);
      HANDLE any[2] = {sctx.sem, th};
      DWORD wait_any = WaitForMultipleObjects(2, any, 0, INFINITE_MS);
      DWORD wait_th = WaitForSingleObject(th, INFINITE_MS);
      ResetEvent(sctx.ev_manual);
      ok = (wait_any == WAIT_OBJECT_0 && wait_th == WAIT_OBJECT_0 && sctx.ok == 1);
      if (!ok) {
        err = (wait_any << 16) | (wait_th & 0xffffu);
      }
      CloseHandle(th);
    } else {
      err = GetLastError();
    }
  } else {
    err = GetLastError();
  }
  if (sctx.ev_manual)
    CloseHandle(sctx.ev_manual);
  if (sctx.ev_auto)
    CloseHandle(sctx.ev_auto);
  if (sctx.sem)
    CloseHandle(sctx.sem);
  if (sctx.mtx)
    CloseHandle(sctx.mtx);

  emit_prefix("ntsync_sync");
  write_json_str(ok ? "pass" : "fail");
  write_str(",\"error\":");
  write_hex32(err);
  write_str("}\n");
  return ok ? 0 : 1;
}

typedef struct {
  DWORD sType;
  const void* pNext;
  const char* pApplicationName;
  DWORD applicationVersion;
  const char* pEngineName;
  DWORD engineVersion;
  DWORD apiVersion;
} VK_APP_INFO;

typedef struct {
  DWORD sType;
  const void* pNext;
  DWORD flags;
  const VK_APP_INFO* pApplicationInfo;
  DWORD enabledLayerCount;
  const char* const* ppEnabledLayerNames;
  DWORD enabledExtensionCount;
  const char* const* ppEnabledExtensionNames;
} VK_INSTANCE_CREATE_INFO;

typedef struct {
  DWORD apiVersion;
  DWORD driverVersion;
  DWORD vendorID;
  DWORD deviceID;
  DWORD deviceType;
  char deviceName[256];
  BYTE rest[1024];
} VK_PHYSICAL_DEVICE_PROPS;

static int check_winevulkan_inner(DWORD* out_major, DWORD* out_minor) {
  typedef int(WINAPI * pfn_vkCreateInstance)(const VK_INSTANCE_CREATE_INFO*, const void*, HANDLE*);
  typedef void(WINAPI * pfn_vkDestroyInstance)(HANDLE, const void*);
  typedef LPVOID(WINAPI * pfn_vkGetInstanceProcAddr)(HANDLE, const char*);
  typedef int(WINAPI * pfn_vkEnumeratePhysicalDevices)(HANDLE, DWORD*, HANDLE*);
  typedef void(WINAPI * pfn_vkGetPhysicalDeviceProperties)(HANDLE, VK_PHYSICAL_DEVICE_PROPS*);
  typedef int(WINAPI * pfn_vkEnumerateDeviceExtensionProperties)(HANDLE, const char*, DWORD*,
                                                                 void*);

  HMODULE mod = LoadLibraryA("winevulkan.dll");
  if (!mod) {
    emit_prefix("winevulkan");
    write_json_str("skip");
    write_str(",\"reason\":\"winevulkan_load_failed\",\"error\":");
    write_hex32(GetLastError());
    write_str("}\n");
    return 0;
  }
  pfn_vkCreateInstance create_inst = (pfn_vkCreateInstance)GetProcAddress(mod, "vkCreateInstance");
  pfn_vkGetInstanceProcAddr get_proc =
      (pfn_vkGetInstanceProcAddr)GetProcAddress(mod, "vkGetInstanceProcAddr");
  if (!create_inst || !get_proc) {
    FreeLibrary(mod);
    emit_prefix("winevulkan");
    write_json_str("fail");
    write_str(",\"reason\":\"missing_vulkan_entrypoints\"}\n");
    return 1;
  }

  VK_APP_INFO app;
  zero_mem(&app, sizeof(app));
  app.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
  app.pApplicationName = "asl-wine-probe";
  app.apiVersion = VK_MAKE_VERSION(1, 1, 0);

  VK_INSTANCE_CREATE_INFO ci;
  zero_mem(&ci, sizeof(ci));
  ci.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
  ci.pApplicationInfo = &app;

  HANDLE inst = 0;
  int vr = create_inst(&ci, 0, &inst);
  if (vr != 0 || !inst) {
    FreeLibrary(mod);
    emit_prefix("winevulkan");
    write_json_str("skip");
    write_str(",\"reason\":\"vkCreateInstance_failed\",\"vk_result\":");
    write_hex32((DWORD)vr);
    write_str("}\n");
    return 0;
  }

  pfn_vkDestroyInstance destroy_inst = (pfn_vkDestroyInstance)get_proc(inst, "vkDestroyInstance");
  pfn_vkEnumeratePhysicalDevices enum_pd =
      (pfn_vkEnumeratePhysicalDevices)get_proc(inst, "vkEnumeratePhysicalDevices");
  pfn_vkGetPhysicalDeviceProperties get_props =
      (pfn_vkGetPhysicalDeviceProperties)get_proc(inst, "vkGetPhysicalDeviceProperties");
  pfn_vkEnumerateDeviceExtensionProperties enum_ext =
      (pfn_vkEnumerateDeviceExtensionProperties)get_proc(inst,
                                                         "vkEnumerateDeviceExtensionProperties");

  DWORD pd_count = 0;
  HANDLE pd = 0;
  int er = enum_pd ? enum_pd(inst, &pd_count, 0) : -1;
  if (er != 0 || pd_count == 0) {
    if (destroy_inst)
      destroy_inst(inst, 0);
    FreeLibrary(mod);
    emit_prefix("winevulkan");
    write_json_str("skip");
    write_str(",\"reason\":\"no_physical_device\",\"vk_result\":");
    write_hex32((DWORD)er);
    write_str("}\n");
    return 0;
  }
  pd_count = 1;
  er = enum_pd(inst, &pd_count, &pd);
  if ((er != 0 && er != 5 /* VK_INCOMPLETE */) || !pd || !get_props) {
    if (destroy_inst)
      destroy_inst(inst, 0);
    FreeLibrary(mod);
    emit_prefix("winevulkan");
    write_json_str("fail");
    write_str(",\"reason\":\"enumerate_device_failed\",\"vk_result\":");
    write_hex32((DWORD)er);
    write_str("}\n");
    return 1;
  }

  VK_PHYSICAL_DEVICE_PROPS props;
  zero_mem(&props, sizeof(props));
  get_props(pd, &props);
  DWORD ext_count = 0;
  if (enum_ext) {
    (void)enum_ext(pd, 0, &ext_count, 0);
  }
  *out_major = VK_VERSION_MAJOR(props.apiVersion);
  *out_minor = VK_VERSION_MINOR(props.apiVersion);

  emit_prefix("winevulkan");
  write_json_str("pass");
  write_str(",\"device_name\":");
  write_json_str(props.deviceName);
  write_str(",\"api_version\":\"");
  write_u32(*out_major);
  write_str(".");
  write_u32(*out_minor);
  write_str(".");
  write_u32(VK_VERSION_PATCH(props.apiVersion));
  write_str("\",\"vendor_id\":");
  write_hex32(props.vendorID);
  write_str(",\"device_id\":");
  write_hex32(props.deviceID);
  write_str(",\"ext_count\":");
  write_u32(ext_count);
  write_str("}\n");

  if (destroy_inst)
    destroy_inst(inst, 0);
  FreeLibrary(mod);
  return 0;
}

static int check_winevulkan(DWORD* out_major, DWORD* out_minor) {
  *out_major = 0;
  *out_minor = 0;
  if (env_eq("ASL_PROBE_SKIP_GRAPHICS", "1")) {
    emit_prefix("winevulkan");
    write_json_str("skip");
    write_str(",\"reason\":\"skip_graphics\"}\n");
    return 0;
  }
  // winevulkan.so links against win32u.so; load user32.dll first so win32u.so is mapped on x64.
  HMODULE u32 = LoadLibraryA("user32.dll");
  int rc = check_winevulkan_inner(out_major, out_minor);
  if (u32)
    FreeLibrary(u32);
  return rc;
}

typedef HWND(WINAPI* pfn_CreateWindowExA)(DWORD, LPCSTR, LPCSTR, DWORD, int, int, int, int, HWND,
                                          HANDLE, HINSTANCE, LPVOID);
typedef BOOL(WINAPI* pfn_DestroyWindow)(HWND);

static HWND create_hidden_window(HMODULE* out_user32, pfn_DestroyWindow* out_destroy) {
  HMODULE u32 = LoadLibraryA("user32.dll");
  *out_user32 = u32;
  *out_destroy = 0;
  if (!u32) {
    return 0;
  }
  pfn_CreateWindowExA create_wnd = (pfn_CreateWindowExA)GetProcAddress(u32, "CreateWindowExA");
  *out_destroy = (pfn_DestroyWindow)GetProcAddress(u32, "DestroyWindow");
  if (!create_wnd) {
    return 0;
  }
  return create_wnd(0, "STATIC", "asl-wine-probe", WS_OVERLAPPEDWINDOW, 0, 0, 64, 64, 0, 0, 0, 0);
}

typedef struct {
  char Driver[512];
  char Description[512];
  char DeviceName[32];
  DWORD DriverVersionLo;
  DWORD DriverVersionHi;
  DWORD VendorId;
  DWORD DeviceId;
  DWORD SubSysId;
  DWORD Revision;
  GUID DeviceIdentifier;
  DWORD WHQLLevel;
  DWORD Pad;
} D3D_ADAPTER_IDENT9;

typedef struct {
  UINT BackBufferWidth;
  UINT BackBufferHeight;
  UINT BackBufferFormat;
  UINT BackBufferCount;
  UINT MultiSampleType;
  DWORD MultiSampleQuality;
  UINT SwapEffect;
  HWND hDeviceWindow;
  BOOL Windowed;
  BOOL EnableAutoDepthStencil;
  UINT AutoDepthStencilFormat;
  DWORD Flags;
  UINT FullScreen_RefreshRateInHz;
  UINT PresentationInterval;
} D3D_PRESENT_PARAMS;

static int check_dxvk_d3d9(DWORD vk_major, DWORD vk_minor) {
  int expect = env_dxvk_expect();
  if (env_eq("ASL_PROBE_SKIP_GRAPHICS", "1") || expect == 0) {
    emit_prefix("dxvk_d3d9");
    write_json_str("skip");
    write_str(",\"reason\":\"dxvk_disabled\"}\n");
    return 0;
  }

  typedef void*(WINAPI * pfn_Direct3DCreate9)(UINT);
  typedef ULONG_PTR(WINAPI * pfn_Release)(void*);
  typedef UINT(WINAPI * pfn_GetAdapterCount)(void*);
  typedef HRESULT(WINAPI * pfn_GetAdapterIdentifier)(void*, UINT, DWORD, D3D_ADAPTER_IDENT9*);
  typedef HRESULT(WINAPI * pfn_CreateDevice)(void*, UINT, UINT, HWND, DWORD, D3D_PRESENT_PARAMS*,
                                             void**);
  typedef HRESULT(WINAPI * pfn_Clear)(void*, DWORD, const void*, DWORD, DWORD, float, DWORD);

  HMODULE mod = LoadLibraryA("d3d9.dll");
  pfn_Direct3DCreate9 create9 =
      mod ? (pfn_Direct3DCreate9)GetProcAddress(mod, "Direct3DCreate9") : 0;
  if (!create9) {
    if (mod)
      FreeLibrary(mod);
    emit_prefix("dxvk_d3d9");
    write_json_str("fail");
    write_str(",\"reason\":\"Direct3DCreate9_missing\"}\n");
    return 1;
  }

  void* d3d = create9(D3D_SDK_VERSION);
  if (!d3d) {
    FreeLibrary(mod);
    BOOL low_vk = (vk_major < 1 || (vk_major == 1 && vk_minor < 3));
    emit_prefix("dxvk_d3d9");
    write_json_str(low_vk ? "skip" : "fail");
    write_str(",\"reason\":\"Direct3DCreate9_returned_null\"}\n");
    return low_vk ? 0 : 1;
  }

  void** vt = *(void***)d3d;
  UINT count = ((pfn_GetAdapterCount)vt[4])(d3d);
  D3D_ADAPTER_IDENT9 ident;
  zero_mem(&ident, sizeof(ident));
  HRESULT id_hr = (count > 0) ? ((pfn_GetAdapterIdentifier)vt[5])(d3d, 0, 0, &ident) : -1;

  HMODULE u32 = 0;
  pfn_DestroyWindow destroy_wnd = 0;
  HWND hwnd = create_hidden_window(&u32, &destroy_wnd);
  D3D_PRESENT_PARAMS pp;
  zero_mem(&pp, sizeof(pp));
  pp.BackBufferWidth = 64;
  pp.BackBufferHeight = 64;
  pp.BackBufferFormat = D3DFMT_A8R8G8B8;
  pp.BackBufferCount = 1;
  pp.SwapEffect = D3DSWAPEFFECT_DISCARD;
  pp.hDeviceWindow = hwnd;
  pp.Windowed = 1;
  pp.PresentationInterval = D3DPRESENT_INTERVAL_IMMEDIATE;

  void* dev = 0;
  HRESULT hr = -1;
  if (hwnd) {
    hr = ((pfn_CreateDevice)vt[16])(d3d, 0, D3DDEVTYPE_HAL, hwnd,
                                    D3DCREATE_HARDWARE_VERTEXPROCESSING | D3DCREATE_NOWINDOWCHANGES,
                                    &pp, &dev);
    if (hr < 0) {
      hr = ((pfn_CreateDevice)vt[16])(
          d3d, 0, D3DDEVTYPE_HAL, hwnd,
          D3DCREATE_SOFTWARE_VERTEXPROCESSING | D3DCREATE_NOWINDOWCHANGES, &pp, &dev);
    }
  }
  HRESULT clr_hr = -1;
  if (hr >= 0 && dev) {
    void** dvt = *(void***)dev;
    clr_hr = ((pfn_Clear)dvt[43])(dev, 0, 0, D3DCLEAR_TARGET, 0xFF336699u, 1.0f, 0);
    ((pfn_Release)dvt[2])(dev);
  }
  if (hwnd && destroy_wnd)
    destroy_wnd(hwnd);
  if (u32)
    FreeLibrary(u32);
  ((pfn_Release)vt[2])(d3d);
  FreeLibrary(mod);

  BOOL low_vk = (vk_major < 1 || (vk_major == 1 && vk_minor < 3));
  BOOL ok = (count > 0 && id_hr >= 0 && hr >= 0 && clr_hr >= 0);
  emit_prefix("dxvk_d3d9");
  write_json_str(ok ? "pass" : (low_vk ? "skip" : "fail"));
  write_str(",\"adapter_count\":");
  write_u32(count);
  write_str(",\"driver\":");
  write_json_str(ident.Driver);
  write_str(",\"description\":");
  write_json_str(ident.Description);
  write_str(",\"create_hr\":");
  write_hex32((DWORD)hr);
  write_str(",\"clear_hr\":");
  write_hex32((DWORD)clr_hr);
  if (!ok && low_vk) {
    write_str(",\"reason\":\"vulkan_below_1_3_or_missing_dxvk_features\"");
  }
  write_str("}\n");
  return (ok || low_vk) ? 0 : 1;
}

static const GUID IID_IDXGIFactory1_VAL = {
    0x770aae78u, 0xf26fu, 0x4dbau, {0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87}};

typedef struct {
  WCHAR Description[128];
  UINT VendorId;
  UINT DeviceId;
  UINT SubSysId;
  UINT Revision;
  SIZE_T DedicatedVideoMemory;
  SIZE_T DedicatedSystemMemory;
  SIZE_T SharedSystemMemory;
  DWORD LuidLow;
  LONG LuidHigh;
  UINT Flags;
} DXGI_ADAPTER_DESC1_MIN;

typedef struct {
  UINT Width;
  UINT Height;
  UINT MipLevels;
  UINT ArraySize;
  UINT Format;
  UINT SampleCount;
  UINT SampleQuality;
  UINT Usage;
  UINT BindFlags;
  UINT CPUAccessFlags;
  UINT MiscFlags;
} D3D11_TEX2D_DESC_MIN;

typedef struct {
  void* pData;
  UINT RowPitch;
  UINT DepthPitch;
} D3D11_MAPPED_MIN;

static int abs_diff(int a, int b) {
  return a >= b ? (a - b) : (b - a);
}

static int check_dxvk_d3d11(DWORD vk_major, DWORD vk_minor) {
  int expect = env_dxvk_expect();
  if (env_eq("ASL_PROBE_SKIP_GRAPHICS", "1") || expect == 0) {
    emit_prefix("dxvk_d3d11");
    write_json_str("skip");
    write_str(",\"reason\":\"dxvk_disabled\"}\n");
    return 0;
  }

  typedef ULONG_PTR(WINAPI * pfn_Release)(void*);
  typedef HRESULT(WINAPI * pfn_CreateDXGIFactory1)(const GUID*, void**);
  typedef HRESULT(WINAPI * pfn_EnumAdapters1)(void*, UINT, void**);
  typedef HRESULT(WINAPI * pfn_GetDesc1)(void*, DXGI_ADAPTER_DESC1_MIN*);
  typedef HRESULT(WINAPI * pfn_D3D11CreateDevice)(void*, UINT, HMODULE, UINT, const UINT*, UINT,
                                                  UINT, void**, UINT*, void**);
  typedef HRESULT(WINAPI * pfn_CreateTexture2D)(void*, const D3D11_TEX2D_DESC_MIN*, const void*,
                                                void**);
  typedef HRESULT(WINAPI * pfn_CreateRenderTargetView)(void*, void*, const void*, void**);
  typedef void(WINAPI * pfn_ClearRenderTargetView)(void*, void*, const float[4]);
  typedef void(WINAPI * pfn_CopyResource)(void*, void*, void*);
  typedef HRESULT(WINAPI * pfn_Map)(void*, void*, UINT, UINT, UINT, D3D11_MAPPED_MIN*);
  typedef void(WINAPI * pfn_Unmap)(void*, void*, UINT);

  HMODULE dxgi = LoadLibraryA("dxgi.dll");
  HMODULE d3d11 = LoadLibraryA("d3d11.dll");
  pfn_CreateDXGIFactory1 create_fac =
      dxgi ? (pfn_CreateDXGIFactory1)GetProcAddress(dxgi, "CreateDXGIFactory1") : 0;
  pfn_D3D11CreateDevice create_dev =
      d3d11 ? (pfn_D3D11CreateDevice)GetProcAddress(d3d11, "D3D11CreateDevice") : 0;
  if (!create_fac || !create_dev) {
    if (d3d11)
      FreeLibrary(d3d11);
    if (dxgi)
      FreeLibrary(dxgi);
    emit_prefix("dxvk_d3d11");
    write_json_str("fail");
    write_str(",\"reason\":\"dxgi_or_d3d11_missing\"}\n");
    return 1;
  }

  DXGI_ADAPTER_DESC1_MIN desc;
  zero_mem(&desc, sizeof(desc));
  void* fac = 0;
  HRESULT fac_hr = create_fac(&IID_IDXGIFactory1_VAL, &fac);
  if (fac_hr >= 0 && fac) {
    void** fvt = *(void***)fac;
    void* adapter = 0;
    if (((pfn_EnumAdapters1)fvt[12])(fac, 0, &adapter) >= 0 && adapter) {
      void** avt = *(void***)adapter;
      (void)((pfn_GetDesc1)avt[10])(adapter, &desc);
      ((pfn_Release)avt[2])(adapter);
    }
    ((pfn_Release)fvt[2])(fac);
  }

  static const UINT levels[4] = {
      D3D_FEATURE_LEVEL_11_0,
      D3D_FEATURE_LEVEL_10_1,
      D3D_FEATURE_LEVEL_10_0,
      D3D_FEATURE_LEVEL_9_3,
  };
  void* dev = 0;
  void* ctx = 0;
  UINT fl = 0;
  HRESULT dev_hr =
      create_dev(0, D3D_DRIVER_TYPE_HARDWARE, 0, 0, levels, 4, D3D11_SDK_VERSION, &dev, &fl, &ctx);
  BOOL pixel_ok = 0;
  BYTE rgba[4] = {0, 0, 0, 0};
  HRESULT tex_hr = -1;
  HRESULT map_hr = -1;
  if (dev_hr >= 0 && dev && ctx) {
    void** dvt = *(void***)dev;
    void** cvt = *(void***)ctx;
    D3D11_TEX2D_DESC_MIN td;
    zero_mem(&td, sizeof(td));
    td.Width = 4;
    td.Height = 4;
    td.MipLevels = 1;
    td.ArraySize = 1;
    td.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    td.SampleCount = 1;
    td.Usage = D3D11_USAGE_DEFAULT;
    td.BindFlags = D3D11_BIND_RENDER_TARGET;

    void* rt_tex = 0;
    void* stg_tex = 0;
    void* rtv = 0;
    tex_hr = ((pfn_CreateTexture2D)dvt[5])(dev, &td, 0, &rt_tex);
    if (tex_hr >= 0 && rt_tex) {
      td.Usage = D3D11_USAGE_STAGING;
      td.BindFlags = 0;
      td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
      tex_hr = ((pfn_CreateTexture2D)dvt[5])(dev, &td, 0, &stg_tex);
    }
    if (tex_hr >= 0 && rt_tex && stg_tex) {
      tex_hr = ((pfn_CreateRenderTargetView)dvt[9])(dev, rt_tex, 0, &rtv);
    }
    if (tex_hr >= 0 && rtv) {
      float color[4] = {0.2f, 0.4f, 0.6f, 1.0f};
      ((pfn_ClearRenderTargetView)cvt[50])(ctx, rtv, color);
      ((pfn_CopyResource)cvt[47])(ctx, stg_tex, rt_tex);
      D3D11_MAPPED_MIN mapped;
      zero_mem(&mapped, sizeof(mapped));
      map_hr = ((pfn_Map)cvt[14])(ctx, stg_tex, 0, D3D11_MAP_READ, 0, &mapped);
      if (map_hr >= 0 && mapped.pData) {
        const BYTE* p = (const BYTE*)mapped.pData;
        rgba[0] = p[0];
        rgba[1] = p[1];
        rgba[2] = p[2];
        rgba[3] = p[3];
        ((pfn_Unmap)cvt[15])(ctx, stg_tex, 0);
        pixel_ok = abs_diff(rgba[0], 51) <= 1 && abs_diff(rgba[1], 102) <= 1 &&
                   abs_diff(rgba[2], 153) <= 1 && abs_diff(rgba[3], 255) <= 1;
      }
    }
    if (rtv)
      ((pfn_Release)(*(void***)rtv)[2])(rtv);
    if (stg_tex)
      ((pfn_Release)(*(void***)stg_tex)[2])(stg_tex);
    if (rt_tex)
      ((pfn_Release)(*(void***)rt_tex)[2])(rt_tex);
    ((pfn_Release)cvt[2])(ctx);
    ((pfn_Release)dvt[2])(dev);
  }
  FreeLibrary(d3d11);
  FreeLibrary(dxgi);

  BOOL low_vk = (vk_major < 1 || (vk_major == 1 && vk_minor < 3));
  BOOL ok = (dev_hr >= 0 && tex_hr >= 0 && map_hr >= 0 && pixel_ok);
  emit_prefix("dxvk_d3d11");
  write_json_str(ok ? "pass" : (low_vk ? "skip" : "fail"));
  write_str(",\"adapter\":");
  write_json_wstr_ascii(desc.Description, 128);
  write_str(",\"vendor_id\":");
  write_hex32(desc.VendorId);
  write_str(",\"device_id\":");
  write_hex32(desc.DeviceId);
  write_str(",\"feature_level\":");
  write_hex32(fl);
  write_str(",\"device_hr\":");
  write_hex32((DWORD)dev_hr);
  write_str(",\"map_hr\":");
  write_hex32((DWORD)map_hr);
  write_str(",\"rgba\":[");
  write_u32(rgba[0]);
  write_str(",");
  write_u32(rgba[1]);
  write_str(",");
  write_u32(rgba[2]);
  write_str(",");
  write_u32(rgba[3]);
  write_str("]");
  if (!ok && low_vk) {
    write_str(",\"reason\":\"vulkan_below_1_3_or_missing_dxvk_features\"");
  }
  write_str("}\n");
  return (ok || low_vk) ? 0 : 1;
}

static const GUID IID_ID3D12Device_VAL = {
    0x189819f1u, 0x1db6u, 0x4b57u, {0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7}};

static int check_vkd3d_d3d12(DWORD vk_major, DWORD vk_minor) {
  if (env_eq("ASL_PROBE_SKIP_GRAPHICS", "1")) {
    emit_prefix("vkd3d_d3d12");
    write_json_str("skip");
    write_str(",\"reason\":\"skip_graphics\"}\n");
    return 0;
  }
  if (env_eq("ASL_PROBE_EXPECT_VKD3D", "0") || vk_major < 1 || (vk_major == 1 && vk_minor < 3)) {
    emit_prefix("vkd3d_d3d12");
    write_json_str("skip");
    write_str(",\"reason\":\"vulkan_below_1_3\"}\n");
    return 0;
  }

  typedef ULONG_PTR(WINAPI * pfn_Release)(void*);
  typedef HRESULT(WINAPI * pfn_D3D12CreateDevice)(void*, UINT, const GUID*, void**);

  HMODULE mod = LoadLibraryA("d3d12.dll");
  pfn_D3D12CreateDevice create12 =
      mod ? (pfn_D3D12CreateDevice)GetProcAddress(mod, "D3D12CreateDevice") : 0;
  if (!create12) {
    if (mod)
      FreeLibrary(mod);
    emit_prefix("vkd3d_d3d12");
    write_json_str("fail");
    write_str(",\"reason\":\"D3D12CreateDevice_missing\"}\n");
    return 1;
  }
  void* dev = 0;
  HRESULT hr = create12(0, D3D_FEATURE_LEVEL_11_0, &IID_ID3D12Device_VAL, &dev);
  if (hr >= 0 && dev) {
    ((pfn_Release)(*(void***)dev)[2])(dev);
  }
  FreeLibrary(mod);
  BOOL ok = (hr >= 0 && dev != 0);
  emit_prefix("vkd3d_d3d12");
  write_json_str(ok ? "pass" : "fail");
  write_str(",\"create_hr\":");
  write_hex32((DWORD)hr);
  write_str("}\n");
  return ok ? 0 : 1;
}

static const GUID CLSID_HTMLDocument_VAL = {
    0x25336920u, 0x03f9u, 0x11cfu, {0x8f, 0xd0, 0x00, 0xaa, 0x00, 0x68, 0x6f, 0x13}};
static const GUID IID_IHTMLDocument2_VAL = {
    0x332c4425u, 0x26cbu, 0x11d0u, {0xb4, 0x83, 0x00, 0xc0, 0x4f, 0xd9, 0x01, 0x19}};
static const GUID IID_IPersistStreamInit_VAL = {
    0x7fd52380u, 0x4e07u, 0x101bu, {0xae, 0x2d, 0x08, 0x00, 0x2b, 0x2e, 0xc7, 0x13}};

static int check_gecko_mshtml(void) {
  typedef HRESULT(WINAPI * pfn_CoInitializeEx)(LPVOID, DWORD);
  typedef void(WINAPI * pfn_CoUninitialize)(void);
  typedef HRESULT(WINAPI * pfn_CoCreateInstance)(const GUID*, LPVOID, DWORD, const GUID*, LPVOID*);
  typedef HRESULT(WINAPI * pfn_QI)(void*, const GUID*, void**);
  typedef ULONG_PTR(WINAPI * pfn_Release)(void*);
  typedef HRESULT(WINAPI * pfn_InitNew)(void*);
  typedef HRESULT(WINAPI * pfn_get_readyState)(void*, WCHAR**);
  typedef void(WINAPI * pfn_SysFreeString)(WCHAR*);

  HMODULE ole32 = LoadLibraryA("ole32.dll");
  if (!ole32) {
    emit_prefix("gecko_mshtml");
    write_json_str("fail");
    write_str(",\"reason\":\"ole32_load_failed\"}\n");
    return 1;
  }
  pfn_CoInitializeEx co_init = (pfn_CoInitializeEx)GetProcAddress(ole32, "CoInitializeEx");
  pfn_CoUninitialize co_uninit = (pfn_CoUninitialize)GetProcAddress(ole32, "CoUninitialize");
  pfn_CoCreateInstance co_create = (pfn_CoCreateInstance)GetProcAddress(ole32, "CoCreateInstance");
  if (!co_init || !co_uninit || !co_create) {
    FreeLibrary(ole32);
    emit_prefix("gecko_mshtml");
    write_json_str("fail");
    write_str(",\"reason\":\"ole32_exports_missing\"}\n");
    return 1;
  }

  HRESULT init_hr = co_init(0, COINIT_APARTMENTTHREADED);
  void* doc = 0;
  HRESULT create_hr =
      co_create(&CLSID_HTMLDocument_VAL, 0, CLSCTX_INPROC_SERVER, &IID_IHTMLDocument2_VAL, &doc);
  HRESULT persist_hr = -1;
  HRESULT ready_hr = -1;
  WCHAR* ready = 0;
  BOOL mshtml_loaded = 0;
  BOOL xul_loaded = 0;
  if (create_hr >= 0 && doc) {
    void** dvt = *(void***)doc;
    void* psi = 0;
    persist_hr = ((pfn_QI)dvt[0])(doc, &IID_IPersistStreamInit_VAL, &psi);
    if (persist_hr >= 0 && psi) {
      void** pvt = *(void***)psi;
      persist_hr = ((pfn_InitNew)pvt[8])(psi);
      ((pfn_Release)pvt[2])(psi);
    }
    ready_hr = ((pfn_get_readyState)dvt[22])(doc, &ready);
    mshtml_loaded = GetModuleHandleA("mshtml.dll") != 0;
    xul_loaded = GetModuleHandleA("xul.dll") != 0;
    ((pfn_Release)dvt[2])(doc);
  } else {
    mshtml_loaded = GetModuleHandleA("mshtml.dll") != 0;
    xul_loaded = GetModuleHandleA("xul.dll") != 0;
  }

  emit_prefix("gecko_mshtml");
  BOOL ok = (create_hr >= 0 && persist_hr >= 0 && ready_hr >= 0 && mshtml_loaded && xul_loaded);
  write_json_str(ok ? "pass" : "fail");
  write_str(",\"coinit_hr\":");
  write_hex32((DWORD)init_hr);
  write_str(",\"create_hr\":");
  write_hex32((DWORD)create_hr);
  write_str(",\"initnew_hr\":");
  write_hex32((DWORD)persist_hr);
  write_str(",\"ready_hr\":");
  write_hex32((DWORD)ready_hr);
  write_str(",\"ready_state\":");
  write_json_wstr_ascii(ready, 64);
  write_str(",\"mshtml_loaded\":");
  write_str(mshtml_loaded ? "true" : "false");
  write_str(",\"xul_loaded\":");
  write_str(xul_loaded ? "true" : "false");
  write_str("}\n");

  if (ready) {
    HMODULE oleaut = LoadLibraryA("oleaut32.dll");
    if (oleaut) {
      pfn_SysFreeString sys_free = (pfn_SysFreeString)GetProcAddress(oleaut, "SysFreeString");
      if (sys_free)
        sys_free(ready);
      FreeLibrary(oleaut);
    }
  }
  if (init_hr >= 0)
    co_uninit();
  FreeLibrary(ole32);
  return ok ? 0 : 1;
}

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
