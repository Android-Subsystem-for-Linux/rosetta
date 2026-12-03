// 只对 Box64 的 os/sysinfo.c 强制包含：readCpuinfo 在设置 BOX64_SYSINFO_CACHED 之前
// 调用 popen("lscpu", "r")，纯 x86-64 rootfs 下 /bin/sh 与 lscpu 经 binfmt 重入 xta64
// 会无限递归。调用 popen 前先设置缓存标记避免子进程再次执行 lscpu，readCpuinfo 随后
// 在 fallback 路径写入实际探测值。
// 先于系统头文件生效，必须与 sysinfo.c 首行的特性宏一致。
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>

static inline FILE* xta64_sysinfo_popen(const char* command, const char* type)
{
    setenv("BOX64_SYSINFO_CACHED", "1", 1);
    return popen(command, type);
}

#define popen(command, type) xta64_sysinfo_popen((command), (type))
