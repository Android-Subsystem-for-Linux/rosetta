#define _GNU_SOURCE
#include <errno.h>
#include <inttypes.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

typedef void (*Lookup)(void);
extern uint64_t lookup_loop(void *, const uint64_t *, uint64_t, uint64_t,
                            Lookup);
#define DECL(n) extern void lookup_##n(void)
DECL(native);
DECL(dense);
DECL(dense_proven);
DECL(sparse);
DECL(sparse_proven);
DECL(compact);
DECL(gateway);
DECL(gateway_bti);
DECL(affine);
DECL(pic1);
DECL(pic4);
DECL(hash);
struct Mode {
  const char *name;
  Lookup function;
};
static const struct Mode modes[] = {{"native", lookup_native},
                                    {"hash", lookup_hash},
                                    {"dense", lookup_dense},
                                    {"dense_proven", lookup_dense_proven},
                                    {"sparse", lookup_sparse},
                                    {"sparse_proven", lookup_sparse_proven},
                                    {"compact", lookup_compact},
                                    {"gateway", lookup_gateway},
                                    {"gateway_bti", lookup_gateway_bti},
                                    {"affine", lookup_affine},
                                    {"pic1", lookup_pic1},
                                    {"pic4", lookup_pic4}};
static uint64_t now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC_RAW, &t);
  return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}
static size_t round_page(size_t n) { return (n + 4095) & ~(size_t)4095; }
static void *mapping(size_t bytes) {
  void *p = mmap(NULL, round_page(bytes), PROT_READ | PROT_WRITE,
                 MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  if (p == MAP_FAILED) {
    perror("mmap");
    exit(2);
  }
  return p;
}
static void rx(void *p, size_t n) {
  __builtin___clear_cache(p, (char *)p + round_page(n));
  if (mprotect(p, round_page(n), PROT_READ | PROT_EXEC)) {
    perror("mprotect");
    exit(2);
  }
}
static uint32_t branch(void *from, void *to) {
  int64_t d = (char *)to - (char *)from;
  if (d % 4 || d < -(1LL << 27) || d >= (1LL << 27)) {
    fputs("branch range\n", stderr);
    exit(2);
  }
  return 0x14000000 | ((uint32_t)(d / 4) & 0x3ffffff);
}
static uint64_t rng(uint64_t *s) {
  *s ^= *s << 13;
  *s ^= *s >> 7;
  *s ^= *s << 17;
  return *s;
}
struct Run {
  void *context;
  uint64_t *sequence;
  uint64_t iterations, mask, expected;
  Lookup function;
  pthread_barrier_t *barrier;
  uint64_t elapsed;
  int cpu;
};
static void *run(void *arg) {
  struct Run *r = arg;
  cpu_set_t set;
  CPU_ZERO(&set);
  CPU_SET(r->cpu, &set);
  if (sched_setaffinity(0, sizeof(set), &set)) {
    perror("affinity");
    exit(2);
  }
  if (r->barrier)
    pthread_barrier_wait(r->barrier);
  uint64_t t = now(), v = lookup_loop(r->context, r->sequence, r->iterations,
                                      r->mask, r->function);
  r->elapsed = now() - t;
  if (v != r->expected) {
    fprintf(stderr, "checksum got=%" PRIu64 " want=%" PRIu64 "\n", v,
            r->expected);
    exit(3);
  }
  return NULL;
}
int main(int argc, char **argv) {
  if (argc != 10) {
    fprintf(stderr, "usage: lookup MODE COUNT STRIDE random|cycle ITERATIONS "
                    "THREADS CPU BODY_STRIDE REPEAT\n");
    return 2;
  }
  const struct Mode *mode = NULL;
  for (unsigned i = 0; i < sizeof(modes) / sizeof(*modes); i++)
    if (!strcmp(argv[1], modes[i].name))
      mode = &modes[i];
  size_t count = strtoull(argv[2], 0, 0), stride = strtoull(argv[3], 0, 0),
         body_stride = strtoull(argv[8], 0, 0);
  uint64_t iterations = strtoull(argv[5], 0, 0);
  int threads = atoi(argv[6]), cpu = atoi(argv[7]), repeat = atoi(argv[9]);
  if (!mode || !count || count > 32768 || stride < 4 || stride % 4 ||
      threads < 1 || threads > 2 || body_stride < 16 || body_stride % 4)
    return 2;
  const size_t seqn = 65536, span = (count - 1) * stride + 4,
               code_bytes = count * body_stride + 4096;
  uint64_t *context[2] = {0}, *sequence = malloc(seqn * 8);
  uint64_t expected_cycle = 0, seed = 0x123456789abcdef;
  char *body = mapping(code_bytes);
  for (size_t i = 0; i < count; i++) {
    uint32_t *p = (uint32_t *)(body + 4096 + i * body_stride);
    p[0] = 0xd50324df; // BTI jc, valid hint on pre-BTI CPUs.
    p[1] = 0x91000000 | (((i % 4095) + 1) << 10); // ADD x0,x0,#value.
    p[2] = 0xd61f0120;                            // BR x9, common continuation.
  }
  Lookup selected = mode->function;
  if (!strncmp(mode->name, "pic", 3)) {
    size_t predictions = !strcmp(mode->name, "pic1") ? 1 : 4;
    uint32_t *p = (uint32_t *)body;
    for (size_t i = 0; i < predictions; i++) {
      p[i * 4] = 0xf9400000 | ((7 + i * 2) << 10) | (28 << 5) |
                 16;             // LDR x16,[x28,#predicted_pc].
      p[i * 4 + 1] = 0xca050210; // EOR x16,x16,x5.
      p[i * 4 + 2] = 0xb5000050; // CBNZ x16,+8.
      p[i * 4 + 3] =
          branch(p + i * 4 + 3, body + 4096 + (i % count) * body_stride);
    }
    p[predictions * 4] = 0x58000050;     // LDR x16, literal at +8.
    p[predictions * 4 + 1] = 0xd61f0200; // BR x16.
    uint64_t fallback = (uint64_t)lookup_dense;
    memcpy(p + predictions * 4 + 2, &fallback, 8);
    selected = (Lookup)body;
  }
  rx(body, code_bytes);
  uint64_t *dense = NULL, *sparse = NULL;
  uint32_t *compact = NULL;
  char *gate = NULL;
  int is_gate = !strcmp(mode->name, "gateway") ||
                !strcmp(mode->name, "gateway_bti") ||
                !strcmp(mode->name, "affine");
  int scale = !strcmp(mode->name, "gateway_bti") ? 2
              : !strcmp(mode->name, "affine")    ? 8
                                                 : 1;
  if (!strcmp(mode->name, "hash") || !strncmp(mode->name, "dense", 5) ||
      !strncmp(mode->name, "pic", 3))
    dense = mapping(span * 2);
  if (!strncmp(mode->name, "sparse", 6))
    sparse = mapping(span * 8);
  if (!strcmp(mode->name, "compact"))
    compact = mapping(span);
  // Gateway and bodies share one allocation so relative B is in range.
  size_t gate_bytes = round_page(span * scale),
         gate_total = gate_bytes + code_bytes;
  if (is_gate) {
    gate = mapping(gate_total);
    for (size_t i = 0; i < count; i++) {
      uint32_t *p = (uint32_t *)(gate + i * stride * scale),
               *b = (uint32_t *)(gate + gate_bytes + 4096 + i * body_stride);
      memcpy(b, body + 4096 + i * body_stride, 12);
      if (scale == 8)
        memcpy(p, b, 12);
      else if (scale == 2) {
        p[0] = 0xd50324df;
        p[1] = branch(p + 1, b);
      } else
        p[0] = branch(p, b);
    }
    rx(gate, gate_total);
  }
  for (size_t i = 0; i < count; i++) {
    uint64_t g = i * stride, h = (uint64_t)(body + 4096 + i * body_stride);
    if (dense)
      dense[g / 4] = h;
    if (sparse)
      sparse[g] = h;
    if (compact)
      compact[g / 4] = 4096 + i * body_stride;
  }
  for (size_t i = 0; i < seqn; i++) {
    uint64_t random = rng(&seed);
    size_t id =
        !strcmp(argv[4], "random") ? random % count
        : !strcmp(argv[4], "skew90")
            ? (random % 10 != 0 || count == 1 ? 0
                                              : 1 + (random / 10) % (count - 1))
            : i % count;
    sequence[i] = !strcmp(mode->name, "native")
                      ? (uint64_t)(body + 4096 + id * body_stride)
                      : id * stride;
    expected_cycle += (id % 4095) + 1;
  }
  uint64_t expected = iterations / seqn * expected_cycle;
  for (size_t i = 0; i < iterations % seqn; i++) {
    uint64_t id = !strcmp(mode->name, "native")
                      ? (sequence[i] - (uint64_t)body - 4096) / body_stride
                      : sequence[i] / stride;
    expected += (id % 4095) + 1;
  }
  for (int j = 0; j < threads; j++) {
    if (posix_memalign((void **)&context[j], 16384, 32768))
      return 2;
    memset(context[j], 0, 32768);
    context[j][0] = (uint64_t)dense;
    context[j][1] = (uint64_t)sparse;
    context[j][2] = (uint64_t)compact;
    context[j][3] = (uint64_t)body;
    context[j][4] = (uint64_t)gate;
    context[j][5] = (uint64_t)gate;
    context[j][6] = (uint64_t)gate;
    for (size_t i = 0; i < 4; i++) {
      context[j][7 + i * 2] = (i % count) * stride;
      context[j][8 + i * 2] =
          (uint64_t)(body + 4096 + (i % count) * body_stride);
    }
    uint64_t *h = context[j] + 2048;
    for (unsigned i = 0; i < 1024; i++)
      h[i * 2] = (i + 1) % 1024;
  }
  // First timing is cold lookup state but all code/table allocation is already
  // complete.
  for (int pass = 0; pass < repeat; pass++) {
    pthread_barrier_t barrier;
    pthread_barrier_init(&barrier, NULL, threads);
    pthread_t th[2];
    struct Run runs[2];
    for (int j = 0; j < threads; j++) {
      runs[j] =
          (struct Run){context[j], sequence, iterations, seqn - 1, expected,
                       selected,   &barrier, 0,          cpu - j};
      if (pthread_create(&th[j], NULL, run, &runs[j]))
        return 2;
    }
    for (int j = 0; j < threads; j++)
      pthread_join(th[j], NULL);
    pthread_barrier_destroy(&barrier);
    for (int j = 0; j < threads; j++)
      printf("{\"mode\":\"%s\",\"count\":%zu,\"stride\":%zu,\"order\":\"%s\","
             "\"iterations\":%" PRIu64
             ",\"threads\":%d,\"cpu\":%d,\"body_stride\":%zu,\"pass\":%d,"
             "\"ns\":%" PRIu64 ",\"checksum\":%" PRIu64 "}\n",
             mode->name, count, stride, argv[4], iterations, threads,
             runs[j].cpu, body_stride, pass, runs[j].elapsed, expected);
  }
  return 0;
}
