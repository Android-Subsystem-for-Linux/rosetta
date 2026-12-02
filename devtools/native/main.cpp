// devtools 宿主：初始化 QuickJS 运行时，注册原生扩展模块，执行内嵌字节码。
//
// 这里没有任何业务逻辑：命令行解析、协议、会话状态机都在 TypeScript 里，
// 编译成 QuickJS 字节码后由 qjsc 生成数组链接进来。

#include <signal.h>

#include <cstdio>
#include <cstring>

#include "devtools_module.h"
#include "quickjs-libc.h"
#include "quickjs.h"

// 两个可执行文件各自内嵌一份字节码，符号名由 CMake 按目标注入。
extern const uint32_t DEVTOOLS_BUNDLE_SIZE;
extern const uint8_t DEVTOOLS_BUNDLE_DATA[];

namespace {

struct RejectionState {
  int unhandled = 0;
};

JSModuleDef* LoadModule(JSContext* ctx, const char* name, void* opaque) {
  if (strcmp(name, "devtools:sys") == 0) {
    return devtools_init_sys(ctx, name);
  }
  if (strcmp(name, "devtools:h2") == 0) {
    return devtools_init_h2(ctx, name);
  }
  if (strcmp(name, "devtools:npipe") == 0) {
    return devtools_init_npipe(ctx, name);
  }
  return js_module_loader(ctx, name, opaque, JS_UNDEFINED);
}

void PrintErrorValue(JSContext* ctx, JSValueConst error) {
  const char* text = JS_ToCString(ctx, error);
  if (text != nullptr) {
    fprintf(stderr, "%s\n", text);
    JS_FreeCString(ctx, text);
  }
  JSValue stack = JS_GetPropertyStr(ctx, error, "stack");
  if (!JS_IsUndefined(stack) && !JS_IsNull(stack)) {
    const char* trace = JS_ToCString(ctx, stack);
    if (trace != nullptr) {
      fprintf(stderr, "%s\n", trace);
      JS_FreeCString(ctx, trace);
    }
  }
  JS_FreeValue(ctx, stack);
}

void ReportException(JSContext* ctx) {
  JSValue error = JS_GetException(ctx);
  PrintErrorValue(ctx, error);
  JS_FreeValue(ctx, error);
}

void OnPromiseRejection(JSContext* ctx, JSValueConst, JSValueConst reason, bool is_handled,
                        void* opaque) {
  auto* state = static_cast<RejectionState*>(opaque);
  if (!is_handled) {
    state->unhandled += 1;
    fprintf(stderr, "devtools: unhandled promise rejection: ");
    PrintErrorValue(ctx, reason);
  } else if (state->unhandled > 0) {
    state->unhandled -= 1;
  }
}

}  // namespace

int main(int argc, char** argv) {
  // 对端关闭 socket/pipe 时由 write 返回 EPIPE，避免进程被 SIGPIPE 静默终止。
  signal(SIGPIPE, SIG_IGN);

  JSRuntime* rt = JS_NewRuntime();
  if (rt == nullptr) {
    fprintf(stderr, "devtools: 无法创建 QuickJS 运行时\n");
    return 1;
  }
  JSContext* ctx = JS_NewContext(rt);
  if (ctx == nullptr) {
    fprintf(stderr, "devtools: 无法创建 QuickJS 上下文\n");
    JS_FreeRuntime(rt);
    return 1;
  }

  RejectionState rejection_state;
  JS_SetHostPromiseRejectionTracker(rt, OnPromiseRejection, &rejection_state);
  js_std_init_handlers(rt);

  if (js_init_module_std(ctx, "std") == nullptr || js_init_module_os(ctx, "os") == nullptr) {
    fprintf(stderr, "devtools: 无法注册内建模块\n");
    js_std_free_handlers(rt);
    JS_FreeContext(ctx);
    JS_FreeRuntime(rt);
    return 1;
  }
  JS_SetModuleLoaderFunc(rt, nullptr, LoadModule, nullptr);
  // 完整 argv 传给 scriptArgs（含 argv[0]），TS 层 process.argv 与 Node.js 一致。
  js_std_add_helpers(ctx, argc, argv);

  int exit_code = 0;
  JSValue compiled =
      JS_ReadObject(ctx, DEVTOOLS_BUNDLE_DATA, DEVTOOLS_BUNDLE_SIZE, JS_READ_OBJ_BYTECODE);
  if (JS_IsException(compiled)) {
    ReportException(ctx);
    exit_code = 1;
  } else {
    JSValue result = JS_EvalFunction(ctx, compiled);
    if (JS_IsException(result)) {
      ReportException(ctx);
      exit_code = 1;
    } else {
      JS_FreeValue(ctx, result);
      js_std_loop(ctx);
      exit_code = devtools_get_exit_code();
      if (exit_code == 0 && rejection_state.unhandled > 0) {
        exit_code = 1;
      }
    }
  }

  js_std_free_handlers(rt);
  JS_FreeContext(ctx);
  JS_FreeRuntime(rt);
  return exit_code;
}
