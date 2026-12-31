// 只对 Box64 的 wrapped/wrappedlibc.c 强制包含：将上游 CreateCPUInfoFile 标记为弱符号，
// 防止编译器内联或 TU 内直跳，并由链接参数 -Wl,--wrap=CreateCPUInfoFile 将全部
// /proc/cpuinfo 合成调用重定向到 Rust 导出的 __wrap_CreateCPUInfoFile，与 shim CPUID
// 保持 1:1 一致（不广告未实现的 adx/vaes/randr，按宿主 HWCAP 与 BOX64_AVX=0|1|2 门控）。
void CreateCPUInfoFile(int fd) __attribute__((weak));
