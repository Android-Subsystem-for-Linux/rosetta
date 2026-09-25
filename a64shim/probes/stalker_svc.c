#include "frida-gum.h"
#include <stdint.h>
#include <stdio.h>

static volatile int intercepted;

__attribute__((naked, noinline)) static long guest_svc(void) {
  __asm__ volatile("mov x8, #172\nsvc #0\nret\n");
}

static void on_syscall(GumCpuContext *ctx, gpointer data) {
  (void)data;
  intercepted++;
  ctx->x[0] = 123;
}

static void transform(GumStalkerIterator *it, GumStalkerOutput *out,
                      gpointer data) {
  (void)out;
  (void)data;
  const cs_insn *insn;
  uintptr_t start = (uintptr_t)guest_svc;
  while (gum_stalker_iterator_next(it, &insn)) {
    if (insn->id == ARM64_INS_SVC && insn->address >= start &&
        insn->address < start + 12) {
      gum_stalker_iterator_put_callout(it, on_syscall, NULL, NULL);
    } else {
      gum_stalker_iterator_keep(it);
    }
  }
}

int main(void) {
  gum_init_embedded();
  if (!gum_stalker_is_supported()) return 2;
  GumStalker *stalker = gum_stalker_new();
  GumStalkerTransformer *transformer =
      gum_stalker_transformer_make_from_callback(transform, NULL, NULL);
  gum_stalker_follow_me(stalker, transformer, NULL);
  long result = guest_svc();
  gum_stalker_unfollow_me(stalker);
  printf("result=%ld intercepted=%d\n", result, intercepted);
  g_object_unref(transformer);
  g_object_unref(stalker);
  gum_deinit_embedded();
  return result == 123 && intercepted == 1 ? 0 : 1;
}
