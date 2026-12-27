#include "probe_common.h"

#define COINIT_APARTMENTTHREADED 2u
#define CLSCTX_INPROC_SERVER 1u

static const GUID CLSID_HTMLDocument_VAL = {
    0x25336920u, 0x03f9u, 0x11cfu, {0x8f, 0xd0, 0x00, 0xaa, 0x00, 0x68, 0x6f, 0x13}};
static const GUID IID_IHTMLDocument2_VAL = {
    0x332c4425u, 0x26cbu, 0x11d0u, {0xb4, 0x83, 0x00, 0xc0, 0x4f, 0xd9, 0x01, 0x19}};
static const GUID IID_IPersistStreamInit_VAL = {
    0x7fd52380u, 0x4e07u, 0x101bu, {0xae, 0x2d, 0x08, 0x00, 0x2b, 0x2e, 0xc7, 0x13}};

int check_gecko_mshtml(void) {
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
