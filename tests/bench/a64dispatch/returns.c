#define _GNU_SOURCE
#include <inttypes.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
extern uint64_t returns_loop(void *, uint64_t, uint64_t, uint64_t);
static uint64_t now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC_RAW, &t);
  return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}
int main(int argc, char **argv) {
  if (argc != 2)
    return 2;
  int cpu = atoi(argv[1]);
  cpu_set_t set;
  CPU_ZERO(&set);
  CPU_SET(cpu, &set);
  if (sched_setaffinity(0, sizeof(set), &set))
    return 2;
  uint64_t *context = calloc(1, 8192), iterations = 1000000;
  for (unsigned d = 0; d < 4; d++) {
    uint64_t depth = (uint64_t[]){1, 4, 16, 64}[d];
    for (unsigned pass = 0; pass < 5; pass++)
      for (unsigned m = 0; m < 2; m++) {
        unsigned shadow = pass % 2 ? 1 - m : m;
        memset(context, 0, 8192);
        uint64_t t = now(),
                 actual = returns_loop(context, iterations, depth, shadow),
                 ns = now() - t;
        if (actual != iterations * (depth + 1) || context[512] != 0)
          return 3;
        printf("{\"cpu\":%d,\"depth\":%" PRIu64
               ",\"shadow\":%u,\"pass\":%u,\"calls\":%" PRIu64
               ",\"ns\":%" PRIu64 ",\"checksum\":%" PRIu64 "}\n",
               cpu, depth, shadow, pass, iterations * (depth + 1), ns, actual);
      }
  }
  free(context);
  return 0;
}
