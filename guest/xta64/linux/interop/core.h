// 只对 Box64 的 src/core.c 强制包含：
// 1. 在 LoadEnvVariables 完成之后，若用户未显式设置 BOX64_AVX（is_avx_overridden == 0），
//    默认启用 AVX2（box64env.avx = 2，不置位 overridden，以便 box64rc 仍可按应用覆写）；
// 2. 在 LoadLDPath 完成之后、LoadAndCheckElfHeader 与 LoadNeededLibs 之前，把随 core.erofs
//    打包的上游 Box64 预编译 x86/x64 兜底库目录追加到 my_context->box64_ld_lib 末尾，
//    确保优先级严格为：LD_LIBRARY_PATH > BOX64_LD_LIBRARY_PATH > 容器自有库目录 >
//    /mnt/asl/opt/xta64/{x64lib,x86lib}。
// 先于系统头文件生效，必须与 core.c 的特性宏保持一致。
#define _GNU_SOURCE
#include <stddef.h>
#include <stdio.h>

#include "box64context.h"
#include "elfloader.h"
#include "env.h"
#include "os.h"
#include "pathcoll.h"

extern int box64_is32bits;
extern box64context_t* my_context;
extern box64env_t box64env;

static inline void xta64_load_env_variables(void) {
  LoadEnvVariables();
  if (!box64env.is_avx_overridden) {
    box64env.avx = 2;
  }
}

static inline elfheader_t* xta64_load_and_check_elf_header(FILE* f, const char* name, int exec) {
  static int fallback_added = 0;
  if (!fallback_added && my_context != NULL) {
    fallback_added = 1;
    const char* fallback =
        box64_is32bits ? "/mnt/asl/opt/xta64/x86lib" : "/mnt/asl/opt/xta64/x64lib";
    const char* fallback_dir =
        box64_is32bits ? "/mnt/asl/opt/xta64/x86lib/" : "/mnt/asl/opt/xta64/x64lib/";
    if (FileExist(fallback, 0) && !FindInCollection(fallback_dir, &my_context->box64_ld_lib)) {
      AddPath(fallback, &my_context->box64_ld_lib, 1);
    }
  }
  return LoadAndCheckElfHeader(f, name, exec);
}

#define LoadEnvVariables() xta64_load_env_variables()
#define LoadAndCheckElfHeader(f, name, exec) xta64_load_and_check_elf_header((f), (name), (exec))
