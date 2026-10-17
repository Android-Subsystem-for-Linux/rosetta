#define _GNU_SOURCE
#include <errno.h>
#include <inttypes.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { N = 131072, M = 262144, KERNELS = 5, WARMUP = 24 };
typedef struct { uint64_t value; size_t left, right; } Node;
typedef struct Entry { uint64_t key; struct Entry *left, *right; } Entry;
static uint64_t values[N], sorted[N], words[M];
static Node nodes[N];
static unsigned char text[524288];
static volatile uint64_t sink;
static const char *names[KERNELS] = {"integer", "memory_rmw", "heapsort", "recursive_tree", "text_parser"};

static void check(int value) { if (!value) abort(); }
static void boundary(void) { __asm__ volatile("" ::: "memory"); }
static uint64_t rotate(uint64_t value, unsigned bits) { return value << bits | value >> (64 - bits); }
static uint64_t now(clockid_t clock) {
    struct timespec value;
    check(clock_gettime(clock, &value) == 0);
    return (uint64_t)value.tv_sec * 1000000000 + (uint64_t)value.tv_nsec;
}
static long raw(long number, long a, long b, long c) {
#if defined(__aarch64__)
    register long nr __asm__("x8") = number;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    register long x3 __asm__("x3") = 0;
    register long x4 __asm__("x4") = 0;
    register long x5 __asm__("x5") = 0;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(nr), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5) : "memory", "cc");
    return x0;
#elif defined(__x86_64__)
    long result;
    register long fourth __asm__("r10") = 0;
    register long fifth __asm__("r8") = 0;
    register long sixth __asm__("r9") = 0;
    __asm__ volatile("syscall" : "=a"(result) : "a"(number), "D"(a), "S"(b), "d"(c), "r"(fourth), "r"(fifth), "r"(sixth) : "rcx", "r11", "memory", "cc");
    return result;
#else
#error unsupported benchmark architecture
#endif
}
static void initialize(void) {
    uint64_t state = UINT64_C(0x123456789abcdef0);
    for (size_t index = 0; index < N; ++index) {
        state ^= state << 13; state ^= state >> 7; state ^= state << 17;
        values[index] = state;
        nodes[index] = (Node){state, index * 2 + 1, index * 2 + 2};
    }
    const char pattern[] = "{\"name\":\"item_123\",\"value\":987654321,\"flag\":true}\n";
    for (size_t index = 0; index < sizeof(text); ++index)
        text[index] = (unsigned char)pattern[index % (sizeof(pattern) - 1)];
}
__attribute__((noinline)) static uint64_t integer(void) {
    uint64_t value = values[0];
    for (unsigned index = 0; index < 2000000; ++index) {
        value ^= value >> 13; value *= UINT64_C(0x9e3779b185ebca87);
        value = rotate(value, 17) + index;
    }
    return value;
}
__attribute__((noinline)) static uint64_t memory(void) {
    uint64_t sum = 0;
    for (unsigned pass = 0; pass < 16; ++pass)
        for (size_t index = 0; index < M; ++index) {
            words[index] = rotate(words[index], 9) + index + pass;
            sum += words[index];
        }
    return sum;
}
static void sift(size_t root, size_t count) {
    for (;;) {
        size_t child = root * 2 + 1;
        if (child >= count) return;
        if (child + 1 < count && sorted[child] < sorted[child + 1]) ++child;
        if (sorted[root] >= sorted[child]) return;
        uint64_t temporary = sorted[root]; sorted[root] = sorted[child]; sorted[child] = temporary;
        root = child;
    }
}
__attribute__((noinline)) static uint64_t heapsort(void) {
    for (size_t index = N / 2; index > 0; --index) sift(index - 1, N);
    for (size_t count = N; count > 1; --count) {
        uint64_t temporary = sorted[0]; sorted[0] = sorted[count - 1]; sorted[count - 1] = temporary;
        sift(0, count - 1);
    }
    return sorted[N / 2];
}
__attribute__((noinline)) static uint64_t tree(size_t index) {
    if (index >= N) return 0;
    return nodes[index].value + tree(nodes[index].left) + tree(nodes[index].right);
}
__attribute__((noinline)) static uint64_t parser(void) {
    size_t cursor = 0;
    uint64_t sum = 0;
    while (cursor < sizeof(text)) {
        unsigned char value = text[cursor];
        if (value >= '0' && value <= '9') {
            uint64_t number = 0;
            do { number = number * 10 + text[cursor++] - '0'; }
            while (cursor < sizeof(text) && text[cursor] >= '0' && text[cursor] <= '9');
            sum += number;
        } else if (value == '"') {
            ++cursor;
            while (cursor < sizeof(text) && text[cursor] != '"') {
                if (text[cursor] == '\\') ++cursor;
                if (cursor < sizeof(text)) sum += text[cursor++];
            }
            cursor += cursor < sizeof(text);
        } else ++cursor;
    }
    return sum;
}
static uint64_t kernel(unsigned index) {
    switch (index) {
        case 0: return integer();
        case 1: return memory();
        case 2: return heapsort();
        case 3: {
            uint64_t sum = 0;
            for (unsigned count = 0; count < 16; ++count) { sum += tree(0); boundary(); }
            return sum;
        }
        case 4: {
            uint64_t sum = 0;
            for (unsigned count = 0; count < 8; ++count) { sum += parser(); boundary(); }
            return sum;
        }
        default: abort();
    }
}
static void reset(unsigned index) {
    if (index == 1) for (size_t item = 0; item < M; ++item) words[item] = values[item % N];
    if (index == 2) memcpy(sorted, values, sizeof(values));
}
static void report(const char *suite, const char *name, int pass, uint64_t ns, uint64_t cpu, uint64_t operations, uint64_t sum) {
    sink = sum;
    printf("{\"suite\":\"%s\",\"kernel\":\"%s\",\"pass\":%d,\"ns\":%" PRIu64 ",\"cpu_ns\":%" PRIu64 ",\"operations\":%" PRIu64 ",\"checksum\":%" PRIu64 "}\n",
           suite, name, pass, ns, cpu, operations, sum);
    fflush(stdout);
}
static void compute(unsigned passes) {
    uint64_t expected[KERNELS];
    for (unsigned index = 0; index < KERNELS; ++index) {
        reset(index);
        uint64_t cpu = now(CLOCK_THREAD_CPUTIME_ID), wall = now(CLOCK_MONOTONIC);
        boundary(); expected[index] = kernel(index); boundary();
        wall = now(CLOCK_MONOTONIC) - wall; cpu = now(CLOCK_THREAD_CPUTIME_ID) - cpu;
        report("compute", names[index], -1, wall, cpu, 1, expected[index]);
    }
    for (unsigned pass = 0; pass < WARMUP; ++pass)
        for (unsigned index = 0; index < KERNELS; ++index) {
            reset(index); check(kernel(index) == expected[index]); boundary();
        }
    for (unsigned pass = 0; pass < passes; ++pass)
        for (unsigned index = 0; index < KERNELS; ++index) {
            reset(index);
            uint64_t cpu = now(CLOCK_THREAD_CPUTIME_ID), wall = now(CLOCK_MONOTONIC);
            boundary(); uint64_t sum = kernel(index); boundary();
            wall = now(CLOCK_MONOTONIC) - wall; cpu = now(CLOCK_THREAD_CPUTIME_ID) - cpu;
            check(sum == expected[index]);
            if (index == 2) for (size_t item = 1; item < N; ++item) check(sorted[item - 1] <= sorted[item]);
            report("compute", names[index], (int)pass, wall, cpu, 1, sum);
        }
}
static void syscalls(unsigned passes) {
    long pid = raw(SYS_getpid, 0, 0, 0);
    check(pid > 0);
    int value = 1, descriptors[2];
    check(pipe(descriptors) == 0);
    for (unsigned pass = 0; pass < passes; ++pass) {
        for (unsigned operation = 0; operation < 3; ++operation) {
            unsigned calls = operation == 2 ? 10000 : 200000;
            uint64_t sum = 0, cpu = now(CLOCK_THREAD_CPUTIME_ID), wall = now(CLOCK_MONOTONIC);
            for (unsigned index = 0; index < calls; ++index) {
                if (operation == 0) sum += (uint64_t)raw(SYS_getpid, 0, 0, 0);
                if (operation == 1) sum += (uint64_t)-raw(SYS_futex, (long)&value, 128, 0);
                if (operation == 2) {
                    uint64_t input = index, output = UINT64_MAX;
                    check(raw(SYS_write, descriptors[1], (long)&input, 8) == 8);
                    check(raw(SYS_read, descriptors[0], (long)&output, 8) == 8);
                    check(output == input); sum += output;
                }
            }
            wall = now(CLOCK_MONOTONIC) - wall; cpu = now(CLOCK_THREAD_CPUTIME_ID) - cpu;
            uint64_t expected = operation == 0 ? (uint64_t)pid * calls : operation == 1 ? (uint64_t)EAGAIN * calls : (uint64_t)calls * (calls - 1) / 2;
            check(sum == expected);
            report("syscall", operation == 0 ? "getpid" : operation == 1 ? "futex_eagain" : "pipe_roundtrip", (int)pass, wall, cpu, calls, operation == 0 ? calls : sum);
        }
    }
    check(close(descriptors[0]) == 0 && close(descriptors[1]) == 0);
}
static uint64_t release(Entry *entry) {
    if (!entry) return 0;
    uint64_t sum = entry->key + release(entry->left) + release(entry->right);
    free(entry); return sum;
}
static void business(unsigned passes) {
    for (unsigned pass = 0; pass < passes; ++pass) {
        uint64_t cpu = now(CLOCK_THREAD_CPUTIME_ID), wall = now(CLOCK_MONOTONIC), expected = 0;
        Entry *root = NULL;
        for (size_t index = 0; index < 32768; ++index) {
            Entry **slot = &root;
            while (*slot) slot = values[index] < (*slot)->key ? &(*slot)->left : &(*slot)->right;
            *slot = malloc(sizeof(Entry)); check(*slot != NULL);
            **slot = (Entry){values[index], NULL, NULL}; expected += values[index];
        }
        uint64_t sum = release(root);
        wall = now(CLOCK_MONOTONIC) - wall; cpu = now(CLOCK_THREAD_CPUTIME_ID) - cpu;
        check(sum == expected);
        report("business", "allocate_tree_free", (int)pass, wall, cpu, 32768, sum);
    }
}
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    unsigned passes = (unsigned)strtoul(argv[2], NULL, 10);
    if (passes < 2 || passes > 20) return 2;
    if (!strcmp(argv[1], "startup")) { puts("STARTED"); return 0; }
    if (strcmp(argv[1], "compute") && strcmp(argv[1], "syscall") && strcmp(argv[1], "business")) return 2;
    printf("READY %ld\n", raw(SYS_getpid, 0, 0, 0)); fflush(stdout); check(getchar() == 'G');
    initialize();
    if (!strcmp(argv[1], "compute")) compute(passes);
    if (!strcmp(argv[1], "syscall")) syscalls(passes);
    if (!strcmp(argv[1], "business")) business(passes);
    puts("DONE"); fflush(stdout); check(getchar() == 'G');
    return 0;
}
