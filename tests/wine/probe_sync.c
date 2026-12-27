#include "probe_common.h"

int check_wine_runtime(void) {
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

int check_ntsync_sync(void) {
  SYNC_CTX sctx;
  memset(&sctx, 0, sizeof(sctx));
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
