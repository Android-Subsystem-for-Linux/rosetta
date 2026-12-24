// Freestanding Win32 smoke test for native ARM64 Wine 10/11 (compiled for both x64 and x86).
// Covers: 5-arg Win32 call (WriteFile), VEH/SEH SIGSEGV recovery (ResetToConsistentState),
// dynamic code + VirtualProtect + FlushInstructionCache (SMC), and SuspendThread +
// GetThreadContext.

#if defined(__i386__)
#define WINAPI __attribute__((stdcall))
typedef unsigned int ULONG_PTR;
#else
#define WINAPI
typedef unsigned long long ULONG_PTR;
#endif

typedef unsigned char BYTE;
typedef unsigned short WORD;
typedef unsigned int DWORD;
typedef int LONG;
typedef int BOOL;
typedef void* HANDLE;
typedef void* LPVOID;
typedef const void* LPCVOID;
typedef ULONG_PTR SIZE_T;

#define STD_OUTPUT_HANDLE ((DWORD) - 11)
#define MEM_COMMIT 0x00001000u
#define MEM_RESERVE 0x00002000u
#define MEM_RELEASE 0x00008000u
#define PAGE_READWRITE 0x04u
#define PAGE_EXECUTE_READ 0x20u
#define EXCEPTION_ACCESS_VIOLATION 0xC0000005u
#define EXCEPTION_CONTINUE_EXECUTION (-1)
#define EXCEPTION_CONTINUE_SEARCH 0

typedef struct {
  DWORD ExceptionCode;
  DWORD ExceptionFlags;
  void* ExceptionRecord;
  void* ExceptionAddress;
  DWORD NumberParameters;
  ULONG_PTR ExceptionInformation[15];
} EXCEPTION_RECORD;

#if defined(__x86_64__)
#define CONTEXT_CONTROL_INTEGER_FLAG 0x00100003u
typedef struct __attribute__((aligned(16))) {
  unsigned long long P[6];
  DWORD ContextFlags;
  DWORD MxCsr;
  WORD Seg[6];
  DWORD EFlags;
  unsigned long long Dr[6];
  unsigned long long Gpr[16];
  unsigned long long Rip;
  BYTE Rest[0x4d0 - 0x100];
} MIN_CONTEXT;
#else
#define CONTEXT_CONTROL_INTEGER_FLAG 0x00010003u
typedef struct {
  DWORD ContextFlags;
  DWORD Dr[6];
  BYTE FloatSave[0x70];
  DWORD Seg[4];
  DWORD Gpr[6];
  DWORD Ebp;
  DWORD Eip;
  DWORD SegCs;
  DWORD EFlags;
  DWORD Esp;
  DWORD SegSs;
  BYTE Ext[512];
} MIN_CONTEXT;
#endif

typedef struct {
  EXCEPTION_RECORD* ExceptionRecord;
  MIN_CONTEXT* ContextRecord;
} EXCEPTION_POINTERS;

typedef LONG(WINAPI* PVECTORED_EXCEPTION_HANDLER)(EXCEPTION_POINTERS*);
typedef DWORD(WINAPI* PTHREAD_START_ROUTINE)(LPVOID);

extern HANDLE WINAPI GetStdHandle(DWORD);
extern HANDLE WINAPI GetCurrentProcess(void);
extern BOOL WINAPI WriteFile(HANDLE, LPCVOID, DWORD, DWORD*, LPVOID);
extern LPVOID WINAPI VirtualAlloc(LPVOID, SIZE_T, DWORD, DWORD);
extern BOOL WINAPI VirtualProtect(LPVOID, SIZE_T, DWORD, DWORD*);
extern BOOL WINAPI VirtualFree(LPVOID, SIZE_T, DWORD);
extern BOOL WINAPI FlushInstructionCache(HANDLE, LPCVOID, SIZE_T);
extern LPVOID WINAPI AddVectoredExceptionHandler(DWORD, PVECTORED_EXCEPTION_HANDLER);
extern DWORD WINAPI RemoveVectoredExceptionHandler(LPVOID);
extern HANDLE WINAPI CreateThread(LPVOID, SIZE_T, PTHREAD_START_ROUTINE, LPVOID, DWORD, DWORD*);
extern DWORD WINAPI SuspendThread(HANDLE);
extern DWORD WINAPI ResumeThread(HANDLE);
extern BOOL WINAPI GetThreadContext(HANDLE, MIN_CONTEXT*);
extern DWORD WINAPI WaitForSingleObject(HANDLE, DWORD);
extern BOOL WINAPI CloseHandle(HANDLE);
extern void WINAPI ExitProcess(DWORD);

static volatile LONG g_veh_hits = 0;
static volatile LONG g_worker_ready = 0;
static volatile LONG g_worker_stop = 0;
static unsigned int g_fault_slot = 0x12345678u;

static void write_str(const char* s) {
  DWORD len = 0;
  while (s[len] != '\0') {
    ++len;
  }
  DWORD written = 0;
  WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), s, len, &written, 0);
}

static LONG WINAPI veh_handler(EXCEPTION_POINTERS* ep) {
  if (ep->ExceptionRecord->ExceptionCode == EXCEPTION_ACCESS_VIOLATION) {
    g_veh_hits = 1;
    // Skip faulting 2-byte `mov eax, [rax]` (`8b 00`) or patch base pointer to valid slot.
#if defined(__x86_64__)
    ep->ContextRecord->Gpr[0] = (ULONG_PTR)&g_fault_slot;
#else
    ep->ContextRecord->Gpr[5] = (ULONG_PTR)&g_fault_slot;
#endif
    return EXCEPTION_CONTINUE_EXECUTION;
  }
  return EXCEPTION_CONTINUE_SEARCH;
}

static int test_seh_recovery(void) {
  LPVOID handle = AddVectoredExceptionHandler(1, veh_handler);
  if (!handle) {
    return 1;
  }
  unsigned int val = 0;
#if defined(__x86_64__)
  __asm__ volatile(
      "xor %%eax, %%eax\n\t"
      "mov (%%rax), %%eax\n\t"
      : "=a"(val)
      :
      : "memory");
#else
  __asm__ volatile(
      "xor %%eax, %%eax\n\t"
      "mov (%%eax), %%eax\n\t"
      : "=a"(val)
      :
      : "memory");
#endif
  RemoveVectoredExceptionHandler(handle);
  return (g_veh_hits == 1 && val == 0x12345678u) ? 0 : 2;
}

static int test_smc_jit(void) {
  BYTE* page = (BYTE*)VirtualAlloc(0, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
  if (!page) {
    return 10;
  }
  // `mov eax, 0x11111111; ret` (valid on both x86 and x64)
  static const BYTE code_v1[6] = {0xb8, 0x11, 0x11, 0x11, 0x11, 0xc3};
  static const BYTE code_v2[6] = {0xb8, 0x22, 0x22, 0x22, 0x22, 0xc3};
  for (int i = 0; i < 6; ++i) {
    page[i] = code_v1[i];
  }
  DWORD old_prot = 0;
  if (!VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &old_prot)) {
    return 11;
  }
  FlushInstructionCache(GetCurrentProcess(), page, 64);
  typedef DWORD (*fn_t)(void);
  fn_t fn = (fn_t)page;
  if (fn() != 0x11111111u) {
    return 12;
  }
  if (!VirtualProtect(page, 4096, PAGE_READWRITE, &old_prot)) {
    return 13;
  }
  for (int i = 0; i < 6; ++i) {
    page[i] = code_v2[i];
  }
  if (!VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &old_prot)) {
    return 14;
  }
  FlushInstructionCache(GetCurrentProcess(), page, 64);
  DWORD r2 = fn();
  VirtualFree(page, 0, MEM_RELEASE);
  return (r2 == 0x22222222u) ? 0 : 15;
}

static DWORD WINAPI worker_proc(LPVOID arg) {
  (void)arg;
  g_worker_ready = 1;
  while (!g_worker_stop) {
    __asm__ volatile("pause" ::: "memory");
  }
  return 0x5au;
}

static int test_suspend_context(void) {
  DWORD tid = 0;
  HANDLE h = CreateThread(0, 0, worker_proc, 0, 0, &tid);
  if (!h) {
    return 20;
  }
  while (!g_worker_ready) {
    __asm__ volatile("pause" ::: "memory");
  }
  if (SuspendThread(h) == (DWORD)-1) {
    return 21;
  }
  MIN_CONTEXT ctx;
  BYTE* p = (BYTE*)&ctx;
  for (SIZE_T i = 0; i < sizeof(ctx); ++i) {
    p[i] = 0;
  }
  ctx.ContextFlags = CONTEXT_CONTROL_INTEGER_FLAG;
  BOOL ok = GetThreadContext(h, &ctx);
  g_worker_stop = 1;
  ResumeThread(h);
  WaitForSingleObject(h, 5000);
  CloseHandle(h);
  ULONG_PTR fn_start = (ULONG_PTR)worker_proc;
#if defined(__x86_64__)
  ULONG_PTR ip = (ULONG_PTR)ctx.Rip;
#else
  ULONG_PTR ip = (ULONG_PTR)ctx.Eip;
#endif
  return (ok && ip >= fn_start && ip < fn_start + 0x200u) ? 0 : 22;
}

void mainCRTStartup(void) {
  int rc = test_seh_recovery();
  if (rc != 0) {
    write_str("FAIL: seh\n");
    ExitProcess((DWORD)rc);
  }
  rc = test_smc_jit();
  if (rc != 0) {
    write_str("FAIL: smc\n");
    ExitProcess((DWORD)rc);
  }
  rc = test_suspend_context();
  if (rc != 0) {
    write_str("FAIL: suspend\n");
    ExitProcess((DWORD)rc);
  }
  write_str("PASS: wine smoke\n");
  ExitProcess(0);
}
