#ifndef ASL_WINE_PROBE_COMMON_H
#define ASL_WINE_PROBE_COMMON_H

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

typedef BOOL(WINAPI* pfn_DestroyWindow)(HWND);

void* memset(void* dst, int value, SIZE_T count);
void* memcpy(void* dst, const void* src, SIZE_T count);

DWORD str_len(const char* s);
BOOL str_eq(const char* a, const char* b);
void write_raw(const char* s, DWORD len);
void write_str(const char* s);
void write_u32(DWORD v);
void write_hex32(DWORD v);
void write_json_str(const char* s);
void write_json_wstr_ascii(const WCHAR* s, DWORD max_len);
BOOL env_eq(const char* name, const char* expected);
int env_dxvk_expect(void);
void emit_prefix(const char* check);
HWND create_hidden_window(HMODULE* out_user32, pfn_DestroyWindow* out_destroy);

static inline BOOL is_low_vk(DWORD vk_major, DWORD vk_minor) {
  return vk_major < 1 || (vk_major == 1 && vk_minor < 3);
}

int check_wine_runtime(void);
int check_ntsync_sync(void);
int check_winevulkan(DWORD* out_major, DWORD* out_minor);
int check_dxvk_d3d9(DWORD vk_major, DWORD vk_minor);
int check_dxvk_d3d11(DWORD vk_major, DWORD vk_minor);
int check_vkd3d_d3d12(DWORD vk_major, DWORD vk_minor);
int check_gecko_mshtml(void);

#endif
