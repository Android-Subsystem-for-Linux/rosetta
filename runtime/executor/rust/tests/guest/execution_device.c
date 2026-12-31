// 普通 A64 Linux 程序经 /dev/xta64 的 ioctl/mmap 调用 x64/x86，不依赖 shim 的私有入口。
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <ucontext.h>
#include <unistd.h>

#include "shim_execution.h"

typedef ExecutionEvent (*Entry)(const ExecutionStateView*);
typedef ExecutionEvent (*CallbackEntry)(uint64_t, const ExecutionStateView*);

// 公开接口建议缓存按 EXECUTION_BRIDGE_CACHE_ALIGN 对齐并独占所在页：shim 折叠条目时去掉写权限。
static ExecutionBridgeCache bridge_cache __attribute__((aligned(EXECUTION_BRIDGE_CACHE_ALIGN)));
static void* callback_entry;
static void* callback_code;

static void unexpected_signal(int signal, siginfo_t* info, void* context) {
  ucontext_t* state = context;
  fprintf(stderr, "unexpected signal=%d code=%d address=%p A64 pc=%llx sp=%llx x0=%llx x30=%llx\n",
          signal, info->si_code, info->si_addr, (unsigned long long)state->uc_mcontext.pc,
          (unsigned long long)state->uc_mcontext.sp, (unsigned long long)state->uc_mcontext.regs[0],
          (unsigned long long)state->uc_mcontext.regs[30]);
  _exit(128 + signal);
}

static void require(int condition, const char* operation) {
  if (!condition) {
    fprintf(stderr, "%s: errno=%d (%s)\n", operation, errno, strerror(errno));
    exit(1);
  }
}

static ExecutionEvent run_call(void* entry, ExecutionRegisters* registers,
                               ExecutionFloatingPoint* floating) {
  ExecutionSegments segments = {0};
  ExecutionStateView view = {
      .registers = (uintptr_t)registers,
      .segments = (uintptr_t)&segments,
      .floating_point = (uintptr_t)floating,
  };
  ExecutionEvent event;
  do
    event = ((Entry)entry)(&view);
  while (event.exit == ExecutionExit_Retry);
  return event;
}

static void check_call_from(void* entry, uint64_t target, uint64_t initial, uint64_t expected) {
  ExecutionRegisters registers = {.flags = 0x202, .pc = target};
  ExecutionFloatingPoint floating = {.status = 0xffff0000037fULL, .mxcsr = 0x1f80};
  registers.gpr[0] = initial;
  registers.gpr[7] = 11;
  registers.gpr[6] = 31;
  ExecutionEvent event = run_call(entry, &registers, &floating);
  if (event.exit != ExecutionExit_Syscall || event.detail != 0) {
    fprintf(stderr, "execution event=%llu detail=%llu RIP=%llx\n", (unsigned long long)event.exit,
            (unsigned long long)event.detail, (unsigned long long)registers.pc);
    exit(1);
  }
  require(registers.gpr[0] == expected, "x64 increment result");
  require(registers.gpr[1] == registers.pc && registers.gpr[11] == registers.flags,
          "x64 syscall RCX/R11");
  require(floating.status == 0xffff0000037fULL && floating.mxcsr == 0x1f80, "floating-point state");
}

static void check_call(void* entry, uint64_t target, uint64_t expected) {
  check_call_from(entry, target, expected - 1, expected);
}

// 缓存没有 target 的条目：INT3 照常作为 Breakpoint 返回，RIP 越过 CC。
static void check_breakpoint(void* entry, uint64_t target) {
  ExecutionRegisters registers = {.flags = 0x202, .pc = target};
  ExecutionFloatingPoint floating = {.status = 0xffff0000037fULL, .mxcsr = 0x1f80};
  ExecutionEvent event = run_call(entry, &registers, &floating);
  require(event.exit == ExecutionExit_Breakpoint && registers.pc == target + 1,
          "unregistered bridge breakpoint");
}

static void* map_image(int fd) {
  struct stat st;
  require(fstat(fd, &st) == 0, "stat image");
  if (st.st_size != EXECUTION_IMAGE_SIZE) {
    fprintf(stderr, "image fd=%d size=%lld expected=%d\n", fd, (long long)st.st_size,
            (int)EXECUTION_IMAGE_SIZE);
    exit(1);
  }
  require(fcntl(fd, F_GETFD) & FD_CLOEXEC, "image close-on-exec");
  void* image = mmap(NULL, EXECUTION_IMAGE_SIZE, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0);
  require(image != MAP_FAILED, "map image");
  require(mprotect(image, EXECUTION_IMAGE_SIZE, PROT_READ | PROT_WRITE) == -1 && errno == EACCES,
          "image cannot gain write permission");
  return image;
}

static void* entry_at(void* image) {
  return (uint8_t*)image + EXECUTION_ENTER;
}
static void* call_at(void* image) {
  return (uint8_t*)image + EXECUTION_CALL;
}

static uint64_t native_add(uint64_t left, uint64_t right) {
  require(getpid() > 0, "A64 bridge syscall");
  check_call(callback_entry, (uintptr_t)callback_code, 18);
  return left + right;
}

static void check_bridge(void* entry, void* code) {
  callback_entry = entry;
  callback_code = code;
  uint8_t* bridge = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  require(bridge != MAP_FAILED, "allocate public bridge");
  const uint8_t instructions[] = {0xcc, 0x0f, 0x05};
  memcpy(bridge, instructions, sizeof(instructions));
  require(mprotect(bridge, 4096, PROT_READ | PROT_EXEC) == 0, "protect public bridge");
  size_t index = ((uintptr_t)bridge >> 2) & (EXECUTION_BRIDGE_SLOTS - 1);
  ExecutionBridge* slot = &bridge_cache.slots[index];
  __atomic_store_n(&slot->seq, 1, __ATOMIC_RELEASE);
  slot->target = (uintptr_t)native_add;
  slot->continuation = (uintptr_t)bridge + 1;
  __atomic_store_n(&slot->seq, 2, __ATOMIC_RELEASE);
  __atomic_store_n(&slot->pc, (uintptr_t)bridge, __ATOMIC_RELEASE);
  check_call(entry, (uintptr_t)bridge, 42);
  // 编译时已登记的条目被清除，之后又重新登记：两次写入都使 INT3 按缓存的当前内容
  // 重新编译。
  __atomic_store_n(&slot->seq, 4, __ATOMIC_RELEASE);
  __atomic_store_n(&slot->pc, 0, __ATOMIC_RELEASE);
  check_breakpoint(entry, (uintptr_t)bridge);
  __atomic_store_n(&slot->seq, 6, __ATOMIC_RELEASE);
  __atomic_store_n(&slot->pc, (uintptr_t)bridge, __ATOMIC_RELEASE);
  check_call(entry, (uintptr_t)bridge, 42);
  __atomic_store_n(&slot->seq, 8, __ATOMIC_RELEASE);
  __atomic_store_n(&slot->pc, 0, __ATOMIC_RELEASE);
  check_breakpoint(entry, (uintptr_t)bridge);
  require(munmap(bridge, 4096) == 0, "release public bridge");
}

// PLT 一类 `JMP [RIP+disp]` 的目标在可写数据页：改写目标后按新值转移。
static void check_indirect_jump(void* entry, void* code) {
  uint8_t* plt = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  require(plt != MAP_FAILED, "allocate x64 PLT");
  uint64_t* slot = (uint64_t*)(plt + 4096);
  int32_t displacement = 4096 - 6;
  const uint8_t jump[] = {0xff, 0x25};
  memcpy(plt, jump, sizeof(jump));
  memcpy(plt + sizeof(jump), &displacement, sizeof(displacement));
  // 第二个目标：ADD RAX,2；SYSCALL。
  const uint8_t twice[] = {0x48, 0x83, 0xc0, 0x02, 0x0f, 0x05};
  memcpy(plt + 64, twice, sizeof(twice));
  require(mprotect(plt, 4096, PROT_READ | PROT_EXEC) == 0, "protect x64 PLT");
  *slot = (uintptr_t)code;
  check_call_from(entry, (uintptr_t)plt, 10, 11);
  check_call_from(entry, (uintptr_t)plt, 20, 21);
  *slot = (uintptr_t)plt + 64;
  check_call_from(entry, (uintptr_t)plt, 10, 12);
  *slot = (uintptr_t)code;
  check_call_from(entry, (uintptr_t)plt, 30, 31);
  require(munmap(plt, 8192) == 0, "release x64 PLT");
}

static void replaced_entry_signal(int signal) {
  _exit(signal == SIGILL ? 0 : 3);
}

static void check_callback(void* image) {
  uint8_t* page = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  require(page != MAP_FAILED, "allocate callback code and stack");
  // 1. 快路径：add rax, rdi; add rax, rsi; add rax, [rsp+8]; mov rdx, 0x55; ret
  const uint8_t fast[] = {
      0x48, 0x01, 0xf8, 0x48, 0x01, 0xf0, 0x48, 0x03, 0x44, 0x24,
      0x08, 0x48, 0xc7, 0xc2, 0x55, 0x00, 0x00, 0x00, 0xc3,
  };
  // 2. x87 非空慢退路径：fld1; ret
  const uint8_t x87[] = {0xd9, 0xe8, 0xc3};
  memcpy(page, fast, sizeof(fast));
  memcpy(page + 64, x87, sizeof(x87));
  require(mprotect(page, 4096, PROT_READ | PROT_EXEC) == 0, "protect callback code");

  uint64_t* stack_top = (uint64_t*)(page + 8192 - 64);
  stack_top[0] = 23;  // 压哨兵后位于 [rsp + 8]
  ExecutionRegisters registers = {.flags = 0x202};
  registers.gpr[0] = 10;
  registers.gpr[4] = (uintptr_t)stack_top;
  registers.gpr[6] = 9;    // RSI
  registers.gpr[7] = 100;  // RDI
  ExecutionSegments segments = {0};
  ExecutionFloatingPoint floating = {.status = 0xffff0000037fULL, .mxcsr = 0x1f80};
  ExecutionStateView view = {
      .registers = (uintptr_t)&registers,
      .segments = (uintptr_t)&segments,
      .floating_point = (uintptr_t)&floating,
  };
  ExecutionEvent event = ((CallbackEntry)call_at(image))((uintptr_t)page, &view);
  while (event.exit == ExecutionExit_Retry)
    event = ((Entry)entry_at(image))(&view);
  if (event.exit != ExecutionExit_Returned || event.detail != 142) {
    fprintf(stderr, "fast callback got exit=%llu detail=%llu rax=%llu rdx=%llu rip=%llx\n",
            (unsigned long long)event.exit, (unsigned long long)event.detail,
            (unsigned long long)registers.gpr[0], (unsigned long long)registers.gpr[2],
            (unsigned long long)registers.pc);
    exit(1);
  }
  require(registers.gpr[0] == 142 && registers.gpr[2] == 0x55, "callback RAX/RDX writeback");

  // 第二次热调用：零 Retry，纯汇编 EXECUTION_CALL -> EXECUTION_CALLBACK_RETURN 直返。
  registers.gpr[0] = 20;
  registers.gpr[4] = (uintptr_t)stack_top;
  registers.gpr[2] = 0;
  event = ((CallbackEntry)call_at(image))((uintptr_t)page, &view);
  require(event.exit == ExecutionExit_Returned && event.detail == 152, "warm fast callback return");
  require(registers.gpr[0] == 152 && registers.gpr[2] == 0x55, "warm callback RAX/RDX writeback");

  registers.gpr[4] = (uintptr_t)stack_top;
  floating.status = 0xffff0000037fULL;
  event = ((CallbackEntry)call_at(image))((uintptr_t)(page + 64), &view);
  while (event.exit == ExecutionExit_Retry)
    event = ((Entry)entry_at(image))(&view);
  require(event.exit == ExecutionExit_Returned, "x87 slow callback return");
  require(((floating.status >> 32) & 0xffff) != 0xffff, "x87 non-empty FTW exported");
  require(munmap(page, 8192) == 0, "release callback mappings");
}

static void check_x86(void* entry) {
  uint8_t* page =
      mmap((void*)0x20000000ULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  require(page != MAP_FAILED && (uintptr_t)page < 0x100000000ULL, "allocate 32-bit x86 page");
  // 1. 32-bit add eax, 1; mov gs, bx; int 0x80
  const uint8_t code[] = {0x83, 0xc0, 0x01, 0x8e, 0xeb, 0xcd, 0x80};
  memcpy(page, code, sizeof(code));
  require(mprotect(page, 4096, PROT_READ | PROT_EXEC) == 0, "protect x86 code");

  ExecutionRegisters registers = {.flags = 0x202, .pc = (uintptr_t)page};
  registers.gpr[0] = 41;
  registers.gpr[3] = 0x0063;  // EBX selector for GS
  registers.gpr[4] = (uintptr_t)(page + 8192 - 16);
  ExecutionSegments segments = {0};
  ExecutionFloatingPoint floating = {.status = 0xffff0000037fULL, .mxcsr = 0x1f80};
  ExecutionStateView view = {
      .registers = (uintptr_t)&registers,
      .segments = (uintptr_t)&segments,
      .floating_point = (uintptr_t)&floating,
      .flags = EXECUTION_VIEW_MODE_X86 | EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL,
  };
  ExecutionEvent event;
  do
    event = ((Entry)entry)(&view);
  while (event.exit == ExecutionExit_Retry);
  require(event.exit == ExecutionExit_SegmentLoad, "x86 mov gs triggers SegmentLoad");
  require((event.detail & 0xff) == EXECUTION_SEG_GS &&
              ((event.detail >> EXECUTION_SEG_LOAD_LENGTH_SHIFT) & 0xff) == 2 &&
              ((event.detail >> EXECUTION_SEG_LOAD_SELECTOR_SHIFT) & 0xffff) == 0x0063 &&
              ((event.detail >> EXECUTION_SEG_LOAD_POP_SHIFT) & 0xff) == 0,
          "x86 SegmentLoad detail");
  require(registers.gpr[0] == 42 && registers.pc == (uintptr_t)page + 3 &&
              segments.selectors[EXECUTION_SEG_GS] == 0,
          "x86 EAX increment and pre-commit SegmentLoad state");
  segments.selectors[EXECUTION_SEG_GS] =
      (uint16_t)((event.detail >> EXECUTION_SEG_LOAD_SELECTOR_SHIFT) & 0xffff);
  registers.pc += (event.detail >> EXECUTION_SEG_LOAD_LENGTH_SHIFT) & 0xff;

  do
    event = ((Entry)entry)(&view);
  while (event.exit == ExecutionExit_Retry);
  require(event.exit == ExecutionExit_Interrupt && (event.detail & 0xff) == 0x80 &&
              ((event.detail >> 8) & 0xff) == 2,
          "x86 int 0x80 exits with Interrupt(0x80, len=2)");
  require(registers.pc == (uintptr_t)page + 5, "x86 int 0x80 preserves faulting EIP");
  require(munmap(page, 8192) == 0, "release x86 page");
}

static void check_replaced_mapping(void* image, uint64_t target) {
  pid_t child = fork();
  require(child >= 0, "fork replacement probe");
  if (child == 0) {
    check_call(entry_at(image), target, 51);
    require(signal(SIGILL, replaced_entry_signal) != SIG_ERR, "install SIGILL handler");
    void* replaced = mmap(image, EXECUTION_IMAGE_SIZE, PROT_READ | PROT_WRITE,
                          MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    require(replaced == image, "replace execution image with ordinary zero bytes");
    require(mprotect(image, EXECUTION_IMAGE_SIZE, PROT_READ | PROT_EXEC) == 0,
            "make ordinary bytes executable");
    check_call(entry_at(image), target, 52);
    _exit(4);
  }
  int status;
  require(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0,
          "ordinary bytes cannot retain an execution entry");
}

int main(void) {
  struct sigaction action = {.sa_sigaction = unexpected_signal, .sa_flags = SA_SIGINFO};
  require(sigaction(SIGSEGV, &action, NULL) == 0, "install fault diagnostic");
  int device = open("/dev/xta64", O_RDONLY | O_CLOEXEC);
  require(device >= 0, "open /dev/xta64");
  require(ioctl(device, 0, 0) == -1 && errno == ENOTTY, "unknown ioctl");
  ExecutionConfig config = {
      .isa = 99, .nan_mode = 0, .round_mode = 0, .bridge_cache = (uintptr_t)&bridge_cache};
  require(ioctl(device, SHIM_PREPARE_EXECUTION, &config) == -1 && errno == EINVAL, "invalid ISA");
  config.isa = EXECUTION_ISA_X64 | EXECUTION_ISA_X86;
  config.round_mode = EXECUTION_ROUND_MODES;
  require(ioctl(device, SHIM_PREPARE_EXECUTION, &config) == -1 && errno == EINVAL,
          "invalid rounding mode");
  config.round_mode = 0;
  int execution = ioctl(device, SHIM_PREPARE_EXECUTION, &config);
  require(execution >= 0, "prepare execution");
  require(close(device) == 0, "close device");
  void* image = map_image(execution);
  void* code = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  require(code != MAP_FAILED, "allocate x64 code");
  const uint8_t instructions[] = {0x48, 0x83, 0xc0, 0x01, 0x0f, 0x05};
  memcpy(code, instructions, sizeof(instructions));
  require(mprotect(code, 4096, PROT_READ | PROT_EXEC) == 0, "protect x64 code");
  fprintf(stderr, "calling mapped entry=%p x64=%p\n", image, code);
  check_call(entry_at(image), (uintptr_t)code, 42);
  fputs("entry passed\n", stderr);
  check_x86(entry_at(image));
  fputs("x86 dual-ISA mode passed\n", stderr);
  check_bridge(entry_at(image), code);
  fputs("bridge syscall and nested callback passed\n", stderr);
  check_callback(image);
  fputs("reverse callback fast and x87 slow paths passed\n", stderr);
  check_indirect_jump(entry_at(image), code);
  fputs("indirect jump through a rewritten slot passed\n", stderr);
  pid_t child = fork();
  require(child >= 0, "fork execution client");
  if (child == 0) {
    check_call(entry_at(image), (uintptr_t)code, 44);
    _exit(0);
  }
  int status;
  require(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0,
          "inherited execution mapping");
  check_replaced_mapping(image, (uintptr_t)code);
  require(close(execution) == 0, "close execution fd");
  check_call(entry_at(image), (uintptr_t)code, 45);
  require(munmap(image, EXECUTION_IMAGE_SIZE) == 0 && munmap(code, 4096) == 0, "release mappings");
  puts(
      "/dev/xta64: entry, bridge/callback, indirect jump, fork, close/mmap lifetime and "
      "provenance passed");
  return 0;
}
