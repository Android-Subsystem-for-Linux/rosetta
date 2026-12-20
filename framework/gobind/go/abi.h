#ifndef FRAMEWORK_GOBIND_RT_ABI_H
#define FRAMEWORK_GOBIND_RT_ABI_H

#include <stdint.h>
#include <stdlib.h>

_Static_assert(sizeof(void*) == sizeof(int64_t), "64-bit LP64 required");

typedef void (*gobind_go_done_fn)(int64_t call_id, int32_t status, int64_t scalar,
                                  const void* data_ptr, int32_t data_len);
typedef void (*gobind_cancel_kt_fn)(int64_t cb_id);
typedef void (*gobind_drop_kt_fn)(int64_t handle);
typedef int32_t (*gobind_invoke_kt_sync_fn)(int32_t method_id, int64_t handle, int64_t arg0,
                                            const void* args_ptr, int32_t args_len,
                                            void* out_frame);
typedef int32_t (*gobind_invoke_kt_async_fn)(int64_t cb_id, int32_t method_id, int64_t handle,
                                             int64_t arg0, const void* args_ptr, int32_t args_len,
                                             void* out_frame);

static inline void gobind_call_go_done(uintptr_t fn, int64_t call_id, int32_t status,
                                       int64_t scalar, const void* data_ptr, int32_t data_len) {
  ((gobind_go_done_fn)fn)(call_id, status, scalar, data_ptr, data_len);
}

static inline void gobind_call_cancel_kt(uintptr_t fn, int64_t cb_id) {
  ((gobind_cancel_kt_fn)fn)(cb_id);
}

static inline void gobind_call_drop_kt(uintptr_t fn, int64_t handle) {
  ((gobind_drop_kt_fn)fn)(handle);
}

static inline int32_t gobind_call_invoke_kt_sync(uintptr_t fn, int32_t method_id, int64_t handle,
                                                 int64_t arg0, const void* args_ptr,
                                                 int32_t args_len, void* out_frame) {
  return ((gobind_invoke_kt_sync_fn)fn)(method_id, handle, arg0, args_ptr, args_len, out_frame);
}

static inline int32_t gobind_call_invoke_kt_async(uintptr_t fn, int64_t cb_id, int32_t method_id,
                                                  int64_t handle, int64_t arg0,
                                                  const void* args_ptr, int32_t args_len,
                                                  void* out_frame) {
  return ((gobind_invoke_kt_async_fn)fn)(cb_id, method_id, handle, arg0, args_ptr, args_len,
                                         out_frame);
}

#endif
