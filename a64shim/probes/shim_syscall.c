#include "rosetta_shim.h"
#include <inttypes.h>
#include <stdio.h>

static int intercepted;
static uint64_t syscall_pc;

__attribute__((naked, noinline)) static long guest_svc(void) {
  __asm__ volatile("mov x8, #172\nsvc #0\nret\n");
}

static void on_syscall(RosettaSyscallFrame *frame, void *user) {
  (void)user;
  if (frame->x[8] == 172) {
    intercepted++;
    syscall_pc = frame->pc;
    frame->x[0] = 123;
  }
}

int main(void) {
  RosettaStalker *stalker = rosetta_stalker_new(on_syscall, NULL);
  if (stalker == NULL) return 2;
  if (rosetta_stalker_follow_current(stalker) != 0) return 3;
  long result = guest_svc();
  rosetta_stalker_unfollow_current(stalker);
  uint64_t expected_pc = (uint64_t)(uintptr_t)guest_svc + 4;
  printf("result=%ld intercepted=%d pc=%" PRIx64 " expected=%" PRIx64 "\n",
         result, intercepted, syscall_pc, expected_pc);
  rosetta_stalker_free(stalker);
  return result == 123 && intercepted == 1 && syscall_pc == expected_pc ? 0 : 1;
}
