# xta64 是 gVisor guest 内的 aarch64 Linux glibc 程序；用 Zig 的 clang 驱动交叉编译。
# glibc 版本取运行时载荷 glibc 2.44 能够满足的较低基线，产物不依赖构建主机的系统库。
set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR aarch64)
find_program(ZIG_EXECUTABLE NAMES zig REQUIRED NO_CMAKE_FIND_ROOT_PATH)
set(CMAKE_C_COMPILER "${ZIG_EXECUTABLE}" cc -target aarch64-linux-gnu.2.38)
set(CMAKE_ASM_COMPILER "${ZIG_EXECUTABLE}" cc -target aarch64-linux-gnu.2.38)
# Box64 的 build_info.c 使用 __DATE__；构建驱动以 SOURCE_DATE_EPOCH 固定它。
set(CMAKE_C_FLAGS_INIT "-Wno-date-time")
