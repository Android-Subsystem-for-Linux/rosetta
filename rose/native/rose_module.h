#pragma once

// QuickJS 扩展模块与宿主共享的小工具：模块导出登记、errno 异常、ArrayBuffer 取值。
// 每个模块只导出 `rose_init_*`，宿主按模块名分派，业务语义不进入这一层。

#include <errno.h>
#include <stdint.h>
#include <string.h>

#include "quickjs.h"

namespace rose {

// 在模块定义阶段登记一个导出名；init 回调里再用 RoseSetExport 填值。
inline void RoseDeclareExport(JSContext* ctx, JSModuleDef* m, const char* name) {
  JS_AddModuleExport(ctx, m, name);
}

inline void RoseSetExport(JSContext* ctx, JSModuleDef* m, const char* name, JSValue value) {
  JS_SetModuleExport(ctx, m, name, value);
}

inline void RoseSetFunction(JSContext* ctx, JSModuleDef* m, const char* name, JSCFunction* fn,
                            int argc) {
  RoseSetExport(ctx, m, name, JS_NewCFunction(ctx, fn, name, argc));
}

// 抛出带 errno 文本的 Error，TS 侧只读 message。
inline JSValue RoseThrowErrno(JSContext* ctx, const char* what, int err) {
  if (what == nullptr || what[0] == '\0') {
    return JS_ThrowInternalError(ctx, "%s", strerror(err));
  }
  char buf[256];
  snprintf(buf, sizeof(buf), "%s: %s", what, strerror(err));
  return JS_ThrowInternalError(ctx, "%s", buf);
}

inline JSValue RoseThrowErrno(JSContext* ctx, const char* what) {
  return RoseThrowErrno(ctx, what, errno);
}

// 读取 ArrayBuffer / TypedArray 的字节区间；失败时返回 false 并已抛异常。
inline bool RoseBytes(JSContext* ctx, JSValueConst value, const uint8_t** data, size_t* size) {
  size_t byte_offset = 0;
  JSValue buffer = JS_GetTypedArrayBuffer(ctx, value, &byte_offset, size, nullptr);
  if (!JS_IsException(buffer)) {
    *data = static_cast<const uint8_t*>(JS_GetArrayBuffer(ctx, size, buffer)) + byte_offset;
    JS_FreeValue(ctx, buffer);
    return *data != nullptr;
  }
  JS_FreeValue(ctx, buffer);
  size_t len = 0;
  *data = static_cast<const uint8_t*>(JS_GetArrayBuffer(ctx, &len, value));
  if (*data == nullptr) {
    JS_ThrowTypeError(ctx, "expected an ArrayBuffer or a typed array");
    return false;
  }
  *size = len;
  return true;
}

}  // namespace rose

extern "C" {

JSModuleDef* rose_init_sys(JSContext* ctx, const char* module_name);
JSModuleDef* rose_init_h2(JSContext* ctx, const char* module_name);
JSModuleDef* rose_init_npipe(JSContext* ctx, const char* module_name);

}  // extern "C"
