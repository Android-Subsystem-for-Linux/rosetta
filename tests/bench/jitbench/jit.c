// 两种 ISA 同一逻辑的 JIT 代码改写基准。同一份源码分别编译为 A64 与 x64
// 静态 ELF：A64 原生、A64 经 shim、x64 经原版 Box64、x64 经 shim 四条路径
// 运行相同的轮数，比较每轮墙钟。
//
//   jit call N     写入一次只含 MOV 与 RET 的函数，调用 N 次：只剩调用与返回的分派
//   jit stable N   写入一次，调用 N 次：分派、链接与函数体的稳态成本
//   jit patch N    每轮原地改写同一函数的立即数后调用：撤销与重新翻译
//   jit emit N     每轮在 64 个槽位中轮换写入 16 条指令的新函数后调用
//
// A64 每次改写后按 libgcc __clear_cache 维护缓存；x64 依 ISA 规则直接调用。
// 输出 mode、轮数、每轮纳秒与校验和；结果不符时以非零状态退出。
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>

#define SLOTS 64
#define SLOT_BYTES 256

typedef uint32_t (*function)(void);

#if defined(__aarch64__)
// MOVZ W0,#lo；MOVK W0,#hi,LSL#16；ADD W0,W0,#1 × pad；RET
static size_t emit(uint8_t *at, uint32_t value, int pad) {
    uint32_t *word = (uint32_t *)at;
    size_t count = 0;
    word[count++] = 0x52800000u | ((value & 0xffffu) << 5);
    word[count++] = 0x72a00000u | ((value >> 16) << 5);
    for (int index = 0; index < pad; ++index) word[count++] = 0x11000400u;
    word[count++] = 0xd65f03c0u;
    return count * 4;
}
// 与 libgcc __clear_cache 相同：逐行 DC CVAU、DSB、逐行 IC IVAU、DSB、ISB。
// 不用 __builtin___clear_cache：Zig 0.16 的 compiler-rt 在 IC 之后缺少 DSB，
// 真机上会执行旧指令。
static void sync_code(uint8_t *start, size_t length) {
    uint64_t ctr;
    __asm__ volatile("mrs %0, ctr_el0" : "=r"(ctr));
    uintptr_t end = (uintptr_t)start + length;
    uintptr_t data = 4u << ((ctr >> 16) & 15);
    uintptr_t instruction = 4u << (ctr & 15);
    for (uintptr_t line = (uintptr_t)start & ~(data - 1); line < end; line += data)
        __asm__ volatile("dc cvau, %0" ::"r"(line) : "memory");
    __asm__ volatile("dsb ish" ::: "memory");
    for (uintptr_t line = (uintptr_t)start & ~(instruction - 1); line < end; line += instruction)
        __asm__ volatile("ic ivau, %0" ::"r"(line) : "memory");
    __asm__ volatile("dsb ish\n\tisb" ::: "memory");
}
#elif defined(__x86_64__)
// MOV EAX,imm32；INC EAX × pad；RET
static size_t emit(uint8_t *at, uint32_t value, int pad) {
    size_t count = 0;
    at[count++] = 0xb8;
    memcpy(at + count, &value, 4);
    count += 4;
    for (int index = 0; index < pad; ++index) {
        at[count++] = 0xff;
        at[count++] = 0xc0;
    }
    at[count++] = 0xc3;
    return count;
}
static void sync_code(uint8_t *start, size_t length) {
    (void)start;
    (void)length;
}
#else
#error "unsupported ISA"
#endif

static uint64_t now(void) {
    struct timespec value;
    clock_gettime(CLOCK_MONOTONIC, &value);
    return (uint64_t)value.tv_sec * 1000000000u + (uint64_t)value.tv_nsec;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: %s call|stable|patch|emit ITERATIONS\n", argv[0]);
        return 2;
    }
    const char *mode = argv[1];
    long iterations = strtol(argv[2], NULL, 10);
    uint8_t *code = mmap(NULL, SLOTS * SLOT_BYTES, PROT_READ | PROT_WRITE | PROT_EXEC,
                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (code == MAP_FAILED || iterations <= 0) return 3;
    const int pad = strcmp(mode, "call") == 0 ? 0 : 14;
    uint64_t checksum = 0;
    size_t length = emit(code, 7, pad);
    sync_code(code, length);
    uint64_t begin = now();
    if (strcmp(mode, "stable") == 0 || strcmp(mode, "call") == 0) {
        for (long round = 0; round < iterations; ++round) {
            uint32_t result = ((function)code)();
            if (result != 7u + pad) return 10;
            checksum += result;
        }
    } else if (strcmp(mode, "patch") == 0) {
        for (long round = 0; round < iterations; ++round) {
            uint32_t value = (uint32_t)round * 2654435761u;
            length = emit(code, value, pad);
            sync_code(code, length);
            uint32_t result = ((function)code)();
            if (result != value + pad) return 11;
            checksum += result;
        }
    } else if (strcmp(mode, "emit") == 0) {
        for (long round = 0; round < iterations; ++round) {
            uint8_t *slot = code + (size_t)(round % SLOTS) * SLOT_BYTES;
            uint32_t value = (uint32_t)round * 40503u;
            length = emit(slot, value, pad);
            sync_code(slot, length);
            uint32_t result = ((function)slot)();
            if (result != value + pad) return 12;
            checksum += result;
        }
    } else {
        return 2;
    }
    uint64_t elapsed = now() - begin;
    printf("mode=%s iterations=%ld ns_per_iter=%.1f checksum=%llu\n", mode, iterations,
           (double)elapsed / (double)iterations, (unsigned long long)checksum);
    return 0;
}
