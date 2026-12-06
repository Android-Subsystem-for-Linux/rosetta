#pragma once

// QuickJS 原生绑定共享工具：Node 风格 errno 异常（带 code/errno）、切片安全的字节读取。
// 原生层只暴露操作系统与 C 库的最小原语，业务与协议语义全部留在 TypeScript。

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "quickjs.h"

namespace devtools {

// Cosmopolitan 的 errno 常量是运行时解析的符号，使用 if 链而非 switch 以兼容 APE 编译器。
inline const char* ErrnoCodeName(int err) {
  if (err == EACCES)
    return "EACCES";
  if (err == EADDRINUSE)
    return "EADDRINUSE";
  if (err == EADDRNOTAVAIL)
    return "EADDRNOTAVAIL";
  if (err == EAGAIN || err == EWOULDBLOCK)
    return "EAGAIN";
  if (err == EBADF)
    return "EBADF";
  if (err == ECONNABORTED)
    return "ECONNABORTED";
  if (err == ECONNREFUSED)
    return "ECONNREFUSED";
  if (err == ECONNRESET)
    return "ECONNRESET";
  if (err == EEXIST)
    return "EEXIST";
  if (err == EINTR)
    return "EINTR";
  if (err == EINVAL)
    return "EINVAL";
  if (err == EIO)
    return "EIO";
  if (err == EISDIR)
    return "EISDIR";
  if (err == EMFILE)
    return "EMFILE";
  if (err == ENAMETOOLONG)
    return "ENAMETOOLONG";
  if (err == ENOENT)
    return "ENOENT";
  if (err == ENOMEM)
    return "ENOMEM";
  if (err == ENOSPC)
    return "ENOSPC";
  if (err == ENOSYS)
    return "ENOSYS";
  if (err == ENOTCONN)
    return "ENOTCONN";
  if (err == ENOTDIR)
    return "ENOTDIR";
  if (err == EPERM)
    return "EPERM";
  if (err == EPIPE)
    return "EPIPE";
  if (err == ETIMEDOUT)
    return "ETIMEDOUT";
  return "ERR_SYSTEM";
}

// 抛出带 code 与 errno 属性的 Error，与 Node.js SystemError 约定一致。
inline JSValue DevToolsThrowErrno(JSContext* ctx, const char* syscall, int err) {
  char message[256];
  const char* code = ErrnoCodeName(err);
  if (syscall != nullptr && syscall[0] != '\0') {
    snprintf(message, sizeof(message), "%s: %s (%s)", syscall, strerror(err), code);
  } else {
    snprintf(message, sizeof(message), "%s (%s)", strerror(err), code);
  }
  JSValue error = JS_NewError(ctx);
  if (JS_IsException(error)) {
    return JS_EXCEPTION;
  }
  JS_SetPropertyStr(ctx, error, "message", JS_NewString(ctx, message));
  JS_SetPropertyStr(ctx, error, "code", JS_NewString(ctx, code));
  JS_SetPropertyStr(ctx, error, "errno", JS_NewInt32(ctx, err));
  if (syscall != nullptr && syscall[0] != '\0') {
    JS_SetPropertyStr(ctx, error, "syscall", JS_NewString(ctx, syscall));
  }
  return JS_Throw(ctx, error);
}

inline JSValue DevToolsThrowErrno(JSContext* ctx, const char* syscall) {
  return DevToolsThrowErrno(ctx, syscall, errno);
}

// 读取 TypedArray / DataView / ArrayBuffer 的精确字节切片（保留 subarray 的 offset 与 length）。
inline bool DevToolsBytes(JSContext* ctx, JSValueConst value, const uint8_t** data, size_t* size) {
  size_t byte_offset = 0;
  size_t byte_length = 0;
  JSValue buffer = JS_GetTypedArrayBuffer(ctx, value, &byte_offset, &byte_length, nullptr);
  if (!JS_IsException(buffer)) {
    size_t backing_size = 0;
    const uint8_t* base =
        static_cast<const uint8_t*>(JS_GetArrayBuffer(ctx, &backing_size, buffer));
    JS_FreeValue(ctx, buffer);
    if (base == nullptr) {
      return false;
    }
    if (byte_offset > backing_size || byte_length > backing_size - byte_offset) {
      JS_ThrowRangeError(ctx, "typed array slice out of bounds");
      return false;
    }
    *data = base + byte_offset;
    *size = byte_length;
    return true;
  }
  // 清除 JS_GetTypedArrayBuffer 针对非 TypedArray 留下的挂起异常后再尝试 ArrayBuffer。
  JSValue ignored = JS_GetException(ctx);
  JS_FreeValue(ctx, ignored);

  size_t backing_size = 0;
  const uint8_t* base = static_cast<const uint8_t*>(JS_GetArrayBuffer(ctx, &backing_size, value));
  if (base == nullptr) {
    JSValue ab_exc = JS_GetException(ctx);
    JS_FreeValue(ctx, ab_exc);
    JS_ThrowTypeError(ctx, "expected a TypedArray or ArrayBuffer");
    return false;
  }
  *data = base;
  *size = backing_size;
  return true;
}

}  // namespace devtools

extern "C" {

JSModuleDef* devtools_init_sys(JSContext* ctx, const char* module_name);
JSModuleDef* devtools_init_h2(JSContext* ctx, const char* module_name);
JSModuleDef* devtools_init_npipe(JSContext* ctx, const char* module_name);
int devtools_get_exit_code(void);

}  // extern "C"
