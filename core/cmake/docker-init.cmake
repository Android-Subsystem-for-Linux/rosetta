# docker-init (tini) 是 gVisor guest 内的静态 aarch64 Linux 程序；用 Zig 的 musl 工具链交叉编译。
# musl 1.2.5 从 string.h 移除了非标准 basename 声明，补充 libgen.h；Clang 对无原型函数声明报
# strict-prototypes，放宽以按上游 CMakeLists 的 -Werror 构建。Zig 的 cc 驱动不支持上游链接参数
# -Bsymbolic-functions 与 --no-export-dynamic，链接规则改用静态 RELRO + strip。
set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR aarch64)
find_program(ZIG_EXECUTABLE NAMES zig REQUIRED NO_CMAKE_FIND_ROOT_PATH)
set(CMAKE_C_COMPILER "${ZIG_EXECUTABLE}" cc -target aarch64-linux-musl)
set(CMAKE_C_FLAGS_INIT "-include libgen.h -Wno-strict-prototypes")
set(CMAKE_C_LINK_EXECUTABLE "<CMAKE_C_COMPILER> <FLAGS> -static -s -Wl,-z,relro <OBJECTS> -o <TARGET> <LINK_LIBRARIES>")
