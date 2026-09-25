#ifndef ROSETTA_SHIM_H
#define ROSETTA_SHIM_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Register state at the original arm64 SVC instruction. x[29] and x[30]
 * are the frame pointer and link register. The callback may replace register
 * values before the translated code continues. */
typedef struct RosettaSyscallFrame {
  uint64_t pc;
  uint64_t sp;
  uint64_t nzcv;
  uint64_t x[31];
} RosettaSyscallFrame;

typedef void (*RosettaSyscallHandler)(RosettaSyscallFrame *frame, void *user);
typedef struct RosettaStalker RosettaStalker;

/* Follow/unfollow must be called on the same native thread as guest code. */
RosettaStalker *rosetta_stalker_new(RosettaSyscallHandler handler, void *user);
int rosetta_stalker_follow_current(RosettaStalker *stalker);
void rosetta_stalker_unfollow_current(RosettaStalker *stalker);
void rosetta_stalker_free(RosettaStalker *stalker);

#ifdef __cplusplus
}
#endif
#endif
