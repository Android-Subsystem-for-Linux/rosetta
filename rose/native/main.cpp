// rose 宿主：初始化 QuickJS 运行时，注册原生扩展模块，执行内嵌字节码。
//
// 这里没有任何业务逻辑：命令行解析、协议、会话状态机都在 TypeScript 里，
// 编译成 QuickJS 字节码后由 qjsc 生成数组链接进来。

#include <cstdio>
#include <cstring>

#include "quickjs-libc.h"
#include "quickjs.h"
#include "rose_module.h"

// 两个可执行文件各自内嵌一份字节码，符号名由 CMake 按目标注入。
extern const uint32_t ROSE_BUNDLE_SIZE;
extern const uint8_t ROSE_BUNDLE_DATA[];

namespace {

JSModuleDef* LoadModule(JSContext* ctx, const char* name, void* opaque) {
  if (strcmp(name, "rose:sys") == 0) {
    return rose_init_sys(ctx, name);
  }
  if (strcmp(name, "rose:h2") == 0) {
    return rose_init_h2(ctx, name);
  }
  if (strcmp(name, "rose:npipe") == 0) {
    return rose_init_npipe(ctx, name);
  }
  // 其余交给 quickjs-libc：std 与 os 是内建模块，不能在我们的加载器里截断。
  return js_module_loader(ctx, name, opaque, JS_UNDEFINED);
}

void ReportError(JSContext* ctx) {
  JSValue error = JS_GetException(ctx);
  const char* text = JS_ToCString(ctx, error);
  if (text != nullptr) {
    fprintf(stderr, "%s\n", text);
    JS_FreeCString(ctx, text);
  }
  JSValue stack = JS_GetPropertyStr(ctx, error, "stack");
  if (!JS_IsUndefined(stack)) {
    const char* trace = JS_ToCString(ctx, stack);
    if (trace != nullptr) {
      fprintf(stderr, "%s\n", trace);
      JS_FreeCString(ctx, trace);
    }
  }
  JS_FreeValue(ctx, stack);
  JS_FreeValue(ctx, error);
}

}  // namespace

int main(int argc, char** argv) {
  JSRuntime* rt = JS_NewRuntime();
  if (rt == nullptr) {
    fprintf(stderr, "rose: 无法创建 QuickJS 运行时\n");
    return 1;
  }
  JSContext* ctx = JS_NewContext(rt);
  if (ctx == nullptr) {
    fprintf(stderr, "rose: 无法创建 QuickJS 上下文\n");
    JS_FreeRuntime(rt);
    return 1;
  }
  js_std_init_handlers(rt);
  // std 与 os 由 quickjs-libc 提供，必须先注册成 C 模块，加载器才能解析 import "std"。
  if (js_init_module_std(ctx, "std") == nullptr || js_init_module_os(ctx, "os") == nullptr) {
    fprintf(stderr, "rose: 无法注册内建模块\n");
    return 1;
  }
  JS_SetModuleLoaderFunc(rt, nullptr, LoadModule, nullptr);
  js_std_add_helpers(ctx, argc - 1, argv + 1);

  JSValue compiled = JS_ReadObject(ctx, ROSE_BUNDLE_DATA, ROSE_BUNDLE_SIZE, JS_READ_OBJ_BYTECODE);
  if (JS_IsException(compiled)) {
    ReportError(ctx);
    js_std_free_handlers(rt);
    JS_FreeContext(ctx);
    JS_FreeRuntime(rt);
    return 1;
  }
  JSValue result = JS_EvalFunction(ctx, compiled);
  if (JS_IsException(result)) {
    ReportError(ctx);
    js_std_free_handlers(rt);
    JS_FreeContext(ctx);
    JS_FreeRuntime(rt);
    return 1;
  }
  JS_FreeValue(ctx, result);
  js_std_loop(ctx);
  js_std_free_handlers(rt);
  JS_FreeContext(ctx);
  JS_FreeRuntime(rt);
  return 0;
}
