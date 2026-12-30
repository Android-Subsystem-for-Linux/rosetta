# 验收结果

[文档目录](../README.md) · [验收契约](../testing/validation.md) · [一致性套件](../testing/conformance.md) · [执行成本](shim.md) · [GPU 基准](gpu.md) · [桌面实测](desktop.md) · [编解码实测](codec.md) · [术语表](../guide/glossary.md)

**本页汇总各验收域当前最新有效轮次的实测结果与覆盖边界。** ARM64 gVisor 基线通过 **255/259** 项（461/465 分片、14,231 测试体，与真机参考轮逐项零回退）；Box64 官方测试通过 **34/34** 项；`02eb7304` 完成 API 36 `16 KB Page Size` 模拟器全链路验证（`box64 --arch all` 57/58、定向 `upstream` 14/15 + `mmap_test` 119/120、Wine 11.16 无图形 E2E 全通）及 Redmi 4 KiB 真机零回退验证；Wine 11.16 图形 E2E 在 Mali-G76 真机经 `builtin:panvk-bifrost` 零拷贝全通。

---

## 现行验证轮次与总览

### 验证产物与设备条件

| 轮次 | 源码提交 | 产物与摘要（SHA-256） | 设备与条件 |
|---|---|---|---|
| **ARM64 gVisor 基线** | `9c7e988c` | debug APK `dd5d1d56…bbe80` · 测试 APK `647ec72f…7b38` | API 36 ARM64 模拟器（8 vCPU，4 KiB 页，Jobs2，dexopt `verify`） |
| **真机基线与 `ntsync`** | `afea9562` | debug APK `4c3baf26…0687` · 测试 APK `647ec72f…7b38` | Redmi 22101317C（API 34，8 核，4 KiB 页，dexopt `verify`） |
| **Box64 官方套件** | `5a489d7d` | debug APK `42378000…b35f` · 测试 APK `3a1fe337…e79e` | API 36 ARM64 模拟器（8 vCPU，4 KiB 页，dexopt `verify`） |
| **16 KiB 双页兼容与 4 KiB 回归** | `02eb7304` | debug APK（同提交产物） | API 36 `16 KB Page Size` 模拟器（4 vCPU，Linux 6.6.66，`PAGE_SIZE=16384`，正确性验证）+ Redmi 22101317C（`PAGE_SIZE=4096`，39 位 VA） |
| **Wine 11.16 图形 E2E** | `3480e833` | debug APK `c3e4e172…ae8b` | Honor YAL-AL10（Kirin 980 / Mali-G76，API 29，`builtin:panvk-bifrost` 与 `system` 双驱动） |
| **Wine `/dev/xta64` 探针** | `c5edb743` | debug APK（同提交产物） | Honor YAL-AL10（Kirin 980 / Mali-G76 Vulkan 1.1.0，API 29） |
| **decorfs 专项** | `a6b5b823` | debug APK `20c2de03…998b1` | 空数据安装与挂载验证（另含 `3c79312b` 时期 VFS / checkpoint 12/12 定点基线） |

模拟器结果只证明正确性，不代表真机性能。

### 各域验证结果一览

| 验证域 | 结果 | 核心覆盖 |
|---|---|---|
| **ARM64 gVisor baseline** | **255/259** | 全部原版目标（461/465 分片、14,231 测试体），Jobs2，与 Redmi 参考轮三层零回退 |
| **ARM64 `ntsync`（真机）** | **12/12 + 5/5** | Linux 原测 12 通过 / 1 skip（时间命名空间），TAP 覆盖完整；补充契约 5/5 通过 |
| **Box64 / Box32 官方测试** | **34/34**（4 KiB）· **57/58**（16 KiB） | 原测试件、参数与逐字节输出匹配，串行独立容器（16 KiB 含 Box64 34/34 与 Box32 23/24） |
| **16 KiB 宿主页与 4 KiB 回归** | **全通 / 零回退** | 详见[16 KiB 宿主页兼容验证](#16-kib-宿主页兼容验证) |
| **Wine `/dev/xta64` 探针** | **通过** | Honor YAL-AL10：`packed=10000 rounds (314 ns/roundtrip), doorbell, smc, wow64 ok` |
| **Wine 11.16 图形 E2E（Mali-G76）** | **双驱动全通**（`exit=0`） | `builtin:panvk-bifrost`（Vulkan `1.3.368`，106 扩展，`AndroidAhb` 零拷贝）：`x64`/`x86` 双架构全过 `wine_runtime`、`ntsync_sync`、`winevulkan`、`dxvk_d3d9`（DXVK 3.2.1）、`dxvk_d3d11`（`rgba=[51,102,153,255]`）、`vkd3d_d3d12`（VKD3D-Proton 3.2）、`gecko_mshtml`、`mono`、`smoke`；`system`（Vulkan `1.1.97`）全过基础项与 Mono/Gecko，DXVK/VKD3D 按特征干净跳过 |
| **宿主加速推理（`InferenceService`）** | **通过** | Redmi 22101317C（SM4375 / Hexagon v66，API 34）：`split_inference` + `qnn` + `neuropilot` 联合安装，原版 Triton 客户端、`/dev/shm` 零拷贝、隔离与压测通过（无 HTP v68+ 干净回退 `BACKEND_NNAPI`/`BACKEND_CPU`） |
| **runsc checkpoint / restore** | **6/6** | 前台与分离容器保存/恢复、`--leave-running`、stdio/退出码、损坏镜像与失败回收 |
| **decorfs 存储与 VFS** | **通过**（API 29/36 + VFS 12/12） | 空数据创建 `decorfs/state`、跨容器共享 inode 属主、跨实例换表与并发恢复、宿主 UDS/FIFO、改名与 unlink 后 mmap |
| **SHC3 持久翻译缓存** | **7/7** | Honor YAL-AL10（API 29）`runtime::cache::`：跨实例可见、半索引截断、两代轮换、坏包回退、清空重建与重定位 |
| **统一静态与打包门禁** | **通过** | `bazel test --build_tests_only //...`（含 ELF 16 KiB / PE / APK / AAB / 布局 DAG 审计），见[质量检查](../development/quality.md) |

---

## ARM64 baseline

条件：API 36 ARM64 模拟器（8 vCPU，4 KiB 页），`9c7e988c` debug APK，gVisor `release-20261109.0` 原版 ELF 与[上游执行协议](../testing/conformance.md#gvisor-上游系统调用测试)（全量并发通过 254 项，同安装产物单跑复验通过 `sigstop_test`，合计 255/259）。

| 维度 | 结果 |
|---|---|
| 目标与分片 | 目标 **255/259**（上游声明 250/254，补充诊断 5/5）；分片 **461/465**；总枚举 14,554 项 |
| 真机参考比对 | 相对 Redmi 22101317C（`afea9562`），255 个通过目标、461 个通过分片与 **14,231 个通过测试体**逐项一致、零回退 |

| 4 个已知失败目标 | 原因 |
|---|---|
| `host_pty_test` | `HostPtyTest.Termios2` 宿主 ioctl 返回 `EACCES`（另 2 项通过）；产品不做 TTY 降级 |
| `iouring_test` | 26 项，`io_uring_setup` 返回 `ENOSYS`（默认关闭） |
| `mmap_test` | `MMapTest.MapFixed64` 请求 48 TiB 地址超出 312 GiB 窗口（其余分片全通） |
| `socket_netlink_netfilter_test` | 267 项，`NETLINK_NETFILTER` 返回 `EPROTONOSUPPORT`（默认关闭） |

---

## Box64 官方测试

条件：API 36 ARM64 模拟器（8 vCPU，4 KiB 页），`5a489d7d` debug APK；与产品同提交的 Box64 v0.4.4 原版 CTest 34 项清单，经真实 `devtools` → `Supervisor` → `Employee` 路径运行，资源来自 APK assets。

- **结果**：**34/34 全部通过**（退出码 0，stdout 与原参考逐字节一致，容器清理无残留），覆盖动态装载、C++ 线程、fork、上下文、longjmp、信号、x87、SSE–SSE4.2、AVX、AES、SHA、XSAVE 与 MMX。

---

## 16 KiB 宿主页兼容验证

条件：提交 `02eb7304` debug APK；API 36 ARM64 `16 KB Page Size` 模拟器（4 vCPU，Linux 6.6.66，`PAGE_SIZE=16384`，无头 SwiftShader，仅验证正确性）与 Redmi 22101317C（`PAGE_SIZE=4096`，39 位 VA）原位升级回归。完整机制见[4 KiB / 16 KiB 子页虚拟化](../subsystems/execution/subpage-virtualization.md)。

| 环境 | 套件 | 结果 | 覆盖与说明 |
|---|---|---|---|
| API 36 模拟器（`PAGE_SIZE=16384`） | `syscall` / `queue` / `wine-probe` / `hosted` / APK `runsc` | **全通** | `syscall` 17/17（含 16 KiB `ProtocolAlign` 与 `ProtectIfMapped`）、`queue` 16,390 轮、`wine-probe` `exit=0`、`AT_PAGESZ=4096`、`FORK_OK` |
| API 36 模拟器（`PAGE_SIZE=16384`） | Android `go` 单测 | **27/27** | `asl`、`host`、`hostfonts`、`decorfs`、`boot` 及 16 KiB `pgalloc`/`mm`/`vdso`/`phase_cache` |
| API 36 模拟器（`PAGE_SIZE=16384`） | `shim` 原生库测试 | **988 通过** | 0 项 16 KiB 独有失败（10 既有失败 / 35 忽略，与 4 KiB 真机逐项一致） |
| API 36 模拟器（`PAGE_SIZE=16384`） | `box64 --arch all` | **57/58** | 64 位 **34/34**、32 位 **23/24**（仅既有 `fork_32bits` 与 4 KiB 表现一致） |
| API 36 模拟器（`PAGE_SIZE=16384`） | 定向 gVisor `upstream`（15 项） | **14/15** + `mmap_test` 119/120 | `munmap`、`mremap`、`madvise`、`mincore`、`msync`、`fork`、`brk`、`sigaction`、`sigaltstack`、`pread64`、`futex`、`truncate`、`clock_gettime`、`vdso_clock_gettime` 全通；`mmap_test` 仅 48 TiB `MapFixed64` 超窗口 |
| API 36 模拟器（`PAGE_SIZE=16384`） | Wine 11.16（无图形 + `Xvfb`） | **无图形全通**（`exit=0`） | `/dev/ntsync`、`asl.xtajit{64,}.dll`、`smoke_{x64,x86}`、`wine_runtime`、`ntsync_sync`、`gecko_mshtml` 与 `mono_{x64,x86}` 全通；图形项因 SwiftShader 跳过 |
| Redmi 22101317C（`PAGE_SIZE=4096`） | 4 KiB 回归套件 | **零回退** | `syscall`、`queue`（16,390 轮）、`wine-probe`、APK `runsc`、`box64 --arch 64`（34/34）、`shim`（988 通过）与 Wine 11.16 无图形链路逐项一致 |

---

## x64 gVisor 诊断

主动诊断快照（非验收门槛，口径见[x64 诊断](../testing/conformance.md#x64-诊断)）：API 36.1 ARM64 模拟器（8 vCPU，4 KiB 页，Jobs2），`1e30cbca` debug APK（SHA-256 `29e60896…37cf7`）。

- **全量结果**：目标 **191/256**（上游声明 187/251，补充诊断 4/5；56 失败、9 超时），分片 **367/462**，通过测试体 **13,052**。

| 失败类别 | 主要现象与归属 |
|---|---|
| 原始系统调用缺口 | Box64 分派缺少 `setresuid`/`setresgid`/`timer_create`/`openat2`/`clone3`；`io_setup` AArch64 号为 0 被误判为空表项致 `aio_test` 失败 |
| 超时与并发 | 多数超时伴随 libc `clone` 回调收尾重复释放 x64 状态或缺失 `setresuid`/`clone3` 导致等待挂起 |
| ELF / 信号 / 浮点 | `arch_prctl`/`sigqueue` 符号未解析、零对齐段映射与旧式 `getdents` 差异；默认 `FASTNAN` 跳过未屏蔽 SSE 异常 |
| 产品共有边界 | 同 ARM64 4 项共有边界（PTY `EACCES`、`io_uring` `ENOSYS`、`NETLINK_NETFILTER`、`48 TiB MAP_FIXED`） |

---

## 覆盖边界

| 范围 | 当前边界 |
|---|---|
| 上游基线版本 | `3rdparty/gvisor` 与 `@gvisor_upstream_tests`（`bazel/overlays/remote_deps.MODULE.bazel`）已升至 `release-20261214.0`；上表全量 ARM64 baseline 结果采自 `release-20261109.0`，尚待在新基线上重跑全量 |
| 平台与构建变体 | 全量基线结果采自 API 36 模拟器 debug APK，不能替代 API 29 真机或 release APK 的完整验收 |
| 16 KiB 真机与性能 | 16 KiB 验证目前覆盖 API 36 模拟器 debug APK 功能闭环；16 KiB 物理真机的全量 259 项 baseline、release APK 性能对照与 Wine Vulkan/DXVK/VKD3D 图形项尚待补测 |
| 4 KiB Box32 与 NPU 硬件 | 4 KiB 下 Box32 24 项完整基线尚待归档；`InferenceService` 推理轮次在 Redmi 22101317C 的精确提交/APK 摘要及真机 `BACKEND_QNN`（HTP v68+）/ `BACKEND_NEUROPILOT` / EPContext 缓存基准尚待对应硬件补测 |
| Wine 原厂 Vulkan 1.3+ | Wine 11.16 图形 E2E 已在 Mali-G76 经 `builtin:panvk-bifrost`（Vulkan `1.3.368`）跑通；原厂 Vulkan 1.3+ 驱动实测尚待补测 |
| 普通软件全集 | 未穷尽验收集合之外的软件与 Linux 生命周期组合；文件系统边界另见[decorfs 限制](../subsystems/decorfs/overview.md#需要知道的限制) |
