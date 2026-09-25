#include "frida-gum.h"
#include "rosetta_shim.h"

#include <stdlib.h>

struct RosettaStalker {
  GumStalker *gum;
  GumStalkerTransformer *transformer;
  RosettaSyscallHandler handler;
  void *user;
};

static void on_syscall(GumCpuContext *ctx, gpointer data) {
  RosettaStalker *stalker = (RosettaStalker *)data;
  RosettaSyscallFrame frame = {
      .pc = ctx->pc,
      .sp = ctx->sp,
      .nzcv = ctx->nzcv,
  };
  for (unsigned i = 0; i < 29; i++) frame.x[i] = ctx->x[i];
  frame.x[29] = ctx->fp;
  frame.x[30] = ctx->lr;
  stalker->handler(&frame, stalker->user);
  for (unsigned i = 0; i < 29; i++) ctx->x[i] = frame.x[i];
  ctx->fp = frame.x[29];
  ctx->lr = frame.x[30];
  ctx->sp = frame.sp;
  ctx->nzcv = frame.nzcv;
}

static void transform(GumStalkerIterator *it, GumStalkerOutput *out,
                      gpointer data) {
  (void)out;
  const cs_insn *insn;
  while (gum_stalker_iterator_next(it, &insn)) {
    if (insn->id == ARM64_INS_SVC) {
      gum_stalker_iterator_put_callout(it, on_syscall, data, NULL);
    } else {
      gum_stalker_iterator_keep(it);
    }
  }
}

RosettaStalker *rs_stalker_new(RosettaSyscallHandler handler, void *user) {
  if (handler == NULL) return NULL;
  gum_init_embedded();
  if (!gum_stalker_is_supported()) return NULL;
  RosettaStalker *stalker = calloc(1, sizeof(*stalker));
  if (stalker == NULL) return NULL;
  stalker->handler = handler;
  stalker->user = user;
  stalker->gum = gum_stalker_new();
  stalker->transformer =
      gum_stalker_transformer_make_from_callback(transform, stalker, NULL);
  if (stalker->gum == NULL || stalker->transformer == NULL) {
    if (stalker->transformer != NULL) g_object_unref(stalker->transformer);
    if (stalker->gum != NULL) g_object_unref(stalker->gum);
    free(stalker);
    return NULL;
  }
  return stalker;
}

int rs_stalker_follow_current(RosettaStalker *stalker) {
  if (stalker == NULL) return -1;
  gum_stalker_follow_me(stalker->gum, stalker->transformer, NULL);
  return 0;
}

void rs_stalker_unfollow_current(RosettaStalker *stalker) {
  if (stalker != NULL) gum_stalker_unfollow_me(stalker->gum);
}

void rs_stalker_free(RosettaStalker *stalker) {
  if (stalker == NULL) return;
  g_object_unref(stalker->transformer);
  g_object_unref(stalker->gum);
  free(stalker);
}
