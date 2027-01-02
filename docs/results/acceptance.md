# 验收结果

[文档目录](../README.md) · [验收契约](../testing/validation.md) · [一致性套件](../testing/conformance.md) · [执行成本](shim.md) · [GPU 基准](gpu.md) · [桌面实测](desktop.md) · [Wine 实测](wine.md) · [编解码实测](codec.md) · [术语表](../guide/glossary.md)

**本页汇总各验收域当前最新有效轮次的实测结果和覆盖边界。** 几条核心结论：

- **ARM64 gVisor 系统调用基线**：通过 **255/259** 项（461/465 分片、14,231 个测试体），与真机参考轮逐项对比零回退；
- **Box64 官方测试**：34 项全部通过（**34/34**）；
- **16 KiB 宿主页兼容（提交 `02eb7304`）**：在 API 36 `16 KB Page Size` 模拟器上跑通全链路（`box64 --arch all` 57/58、定向 `upstream` 14/15 + `mmap_test` 119/120、Wine 11.16 无图形 E2E 全通），同时 Redmi 4 KiB 真机零回退；
- **Wine 11.16 图形 E2E**：在 Mali-G76 真机上使用内置 `builtin:panvk-bifrost` 零拷贝跑通全部图形项。

---

## 现行验证轮次与总览

下面先列出各有效验证轮次的源码提交、产物摘要与设备条件，再给出分域结果汇总。

### 验证产物与设备条件

| 轮次 | 源码提交 | 产物与摘要（SHA-256） | 设备与条件 |
|---|---|---|---|
| **ARM64 gVisor 基线** | `9c7e988c` | debug APK `dd5d1d56…bbe80` · 测试 APK `647ec72f…7b38` | API 36 ARM64 模拟器（8 vCPU，4 KiB 页，Jobs2，dexopt `verify`） |
| **真机基线与 `ntsync`** | `afea9562` | debug APK `4c3baf26…0687` · 测试 APK `647ec72f…7b38` | Redmi 22101317C（API 34，8 核，4 KiB 页，dexopt `verify`） |
| **Box64 官方套件** | `5a489d7d` | debug APK `42378000…b35f` · 测试 APK `3a1fe337…e79e` | API 36 ARM64 模拟器（8 vCPU，4 KiB 页，dexopt `verify`） |
| **16 KiB 双页兼容与 4 KiB 回归** | `02eb7304` | debug APK（同提交产物） | API 36 `16 KB Page Size` 模拟器（4 vCPU，Linux 6.6.66，`PAGE_SIZE=16384`，仅验证正确性）+ Redmi 22101317C（`PAGE_SIZE=4096`，39 位 VA） |
| **Wine 11.16 图形 E2E** | `3480e833` | debug APK `c3e4e172…ae8b` | Honor YAL-AL10（Kirin 980 / Mali-G76，API 29，`builtin:panvk-bifrost` 与 `system` 双驱动） |
| **Wine `/dev/xta64` 探针** | `c5edb743` | debug APK（同提交产物） | Honor YAL-AL10（Kirin 980 / Mali-G76 Vulkan 1.1.0，API 29） |
| **decorfs 专项** | `a6b5b823` | debug APK `20c2de03…998b1` | 空数据安装与挂载验证（另含 `3c79312b` 时期 VFS / checkpoint 12/12 定点基线） |

模拟器结果只证明功能正确性，不代表真机性能。

### 各域验证结果一览

| 验证域 | 结果 | 核心覆盖 |
|---|---|---|
| **ARM64 gVisor baseline** | **255/259** | 全部原版目标（461/465 分片、14,231 个测试体），Jobs2 并发，与 Redmi 真机参考轮三层零回退 |
| **ARM64 `ntsync`（真机）** | **12/12 + 5/5** | Linux 原版测试 12 通过 / 1 skip（时间命名空间），TAP 覆盖完整；补充契约 5/5 全通 |
| **Box64 / Box32 官方测试** | **34/34**（4 KiB）· **57/58**（16 KiB） | 使用原版测试件与参数，串行独立容器执行，输出逐字节匹配（16 KiB 含 Box64 34/34 与 Box32 23/24） |
| **16 KiB 宿主页与 4 KiB 回归** | **全通 / 零回退** | 详见[16 KiB 宿主页兼容验证](#16-kib-宿主页兼容验证) |
| **Wine `/dev/xta64` 探针** | **通过** | Honor YAL-AL10：`packed=10000 rounds (314 ns/roundtrip), doorbell, smc, wow64 ok` |
| **Wine 11.16 图形 E2E（Mali-G76）** | **双驱动全通**（`exit=0`） | `builtin:panvk-bifrost`（Vulkan `1.3.368`，106 扩展，`AndroidAhb` 零拷贝）：`x64` / `x86` 双架构全过 `wine_runtime`、`ntsync_sync`、`winevulkan`、`dxvk_d3d9`（DXVK 3.2.1）、`dxvk_d3d11`（`rgba=[51,102,153,255]`）、`vkd3d_d3d12`（VKD3D-Proton 3.2）、`gecko_mshtml`、`mono` 与 `smoke`。`system` 驱动（Vulkan `1.1.97`）全过基础项与 Mono/Gecko，DXVK 与 VKD3D 按特性检测干净跳过 |
| **Wine 32 位商业游戏（Redmi 真机）** | **D3D8 / OpenGL 双路径可玩（Release）** | Redmi 22101317C（Adreno 619，`builtin:turnip` Vulkan `1.3.359` + `asl.xtajit.dll`）：魔兽争霸 III 1.24e 全屏 `2306×1080`，D3D8（D8VK `2.7.1`）主菜单 `25.3–26.7` / 对战 `22.6–22.9 FPS`，OpenGL（X11 + Mesa Zink）`17.9–18.5` / `16.4–16.7 FPS`，自动 `20 ms` Shared 音频零欠载，`asl_test` `19/19 PASS`，Box64 `test32` 精确通过，详见[Wine 真机实测](wine.md) |
| **宿主加速推理（`InferenceService`）** | **通过** | Redmi 22101317C（SM4375 / Hexagon v66，API 34）：联合安装 `split_inference` + `qnn` + `neuropilot`，跑通原版 Triton 客户端、`/dev/shm` 零拷贝、双容器隔离与压测（本机无 HTP v68+，自动退回 `BACKEND_NNAPI` / `BACKEND_CPU`） |
| **runsc checkpoint / restore** | **6/6** | 前台与分离容器保存/恢复、`--leave-running`、stdio 与退出码还原、损坏镜像报错与失败回收 |
| **decorfs 存储与 VFS** | **通过**（API 29/36 + VFS 12/12） | 空数据创建 `decorfs/state`、跨容器共享 inode 属主、跨实例换表与并发恢复、宿主 UDS/FIFO、改名与 `unlink` 后 mmap 存活 |
| **SHC3 持久翻译缓存** | **7/7** | Honor YAL-AL10（API 29）`runtime::cache::`：跨实例可见、半索引截断、两代轮换、坏包自动退回、清空重建与重定位 |
| **统一静态与打包门禁** | **通过** | `bazel test --build_tests_only //...`（含 ELF 16 KiB / PE / APK / AAB / 布局 DAG 审计），见[质量检查](../development/quality.md) |

---

## ARM64 baseline

**本节验证 4 KiB 宿主页上的 ARM64 gVisor 全量系统调用兼容性。** 全量并发通过 254 项，同安装产物单跑复验通过 `sigstop_test`，合计 **255/259**，与 Redmi 真机参考轮逐项零回退；剩下的 4 个失败全部属于已明确的宿主权限或产品边界，没有未知回归。

条件：API 36 ARM64 模拟器（8 vCPU，4 KiB 页），`9c7e988c` debug APK，使用 gVisor `release-20261109.0` 原版 ELF 与[上游执行协议](../testing/conformance.md#gvisor-上游系统调用测试)。

| 维度 | 结果 |
|---|---|
| 目标与分片 | 目标 **255/259**（上游声明 250/254，补充诊断 5/5）；分片 **461/465**；总枚举 14,554 项 |
| 真机参考比对 | 相对 Redmi 22101317C（`afea9562`），255 个通过目标、461 个通过分片和 **14,231 个通过测试体**逐项一致、零回退 |

| 4 个已知失败目标 | 原因 |
|---|---|
| `host_pty_test` | `HostPtyTest.Termios2` 触发宿主 ioctl 返回 `EACCES`（另 2 项通过）；产品不做 TTY 降级 |
| `iouring_test` | 26 项，`io_uring_setup` 返回 `ENOSYS`（默认关闭） |
| `mmap_test` | `MMapTest.MapFixed64` 请求 48 TiB 地址，超出 312 GiB 可用地址窗口（其余分片全通） |
| `socket_netlink_netfilter_test` | 267 项，`NETLINK_NETFILTER` 返回 `EPROTONOSUPPORT`（默认关闭） |

---

## Box64 官方测试

**本节用 Box64 原版 CTest 34 项清单验证 4 KiB 宿主页上的 Linux x86_64 兼容层。** 34 项全部通过（**34/34**），退出码均为 0、stdout 与官方参考输出逐字节一致，且退出后没有残留容器。

条件：API 36 ARM64 模拟器（8 vCPU，4 KiB 页），`5a489d7d` debug APK；采用与产品同提交的 Box64 v0.4.4 原版 34 项清单，经真实 `devtools` → `Supervisor` → `Employee` 完整路径执行，资源全部来自 APK assets。

- **覆盖范围**：动态装载、C++ 线程、fork、上下文切换、longjmp、信号、x87、SSE–SSE4.2、AVX、AES、SHA、XSAVE 与 MMX。

---

## 16 KiB 宿主页兼容验证

**本节检验 16 KiB 宿主页设备能否透明运行 4 KiB 客体程序，以及这套改动是否影响了传统 4 KiB 真机。** 结论：API 36 `16 KB Page Size` 模拟器上无图形功能全链路跑通，Redmi 4 KiB 真机逐项零回退；短板是 16 KiB 物理真机性能与硬件图形项尚未补测。

条件：提交 `02eb7304` debug APK；在 API 36 ARM64 `16 KB Page Size` 模拟器（4 vCPU，Linux 6.6.66，`PAGE_SIZE=16384`，无头 SwiftShader，仅验证正确性）和 Redmi 22101317C（`PAGE_SIZE=4096`，39 位 VA）上做双页对照与回归。完整机制见[4 KiB / 16 KiB 子页虚拟化](../subsystems/execution/subpage-virtualization.md)。

| 环境 | 套件 | 结果 | 覆盖与说明 |
|---|---|---|---|
| API 36 模拟器（`PAGE_SIZE=16384`） | `syscall` / `queue` / `wine-probe` / `hosted` / APK `runsc` | **全通** | `syscall` 17/17（含 16 KiB `ProtocolAlign` 与 `ProtectIfMapped`）、`queue` 16,390 轮、`wine-probe` `exit=0`、`AT_PAGESZ=4096`、`FORK_OK` |
| API 36 模拟器（`PAGE_SIZE=16384`） | Android `go` 单测 | **27/27** | `asl`、`host`、`hostfonts`、`decorfs`、`boot` 以及 16 KiB `pgalloc`/`mm`/`vdso`/`phase_cache` |
| API 36 模拟器（`PAGE_SIZE=16384`） | `shim` 原生库测试 | **988 通过** | 0 项 16 KiB 独有失败（10 项既有失败 / 35 项忽略，与 4 KiB 真机逐项一致） |
| API 36 模拟器（`PAGE_SIZE=16384`） | `box64 --arch all` | **57/58** | 64 位 **34/34**、32 位 **23/24**（仅既有 `fork_32bits` 与 4 KiB 表现一致） |
| API 36 模拟器（`PAGE_SIZE=16384`） | 定向 gVisor `upstream`（15 项） | **14/15** + `mmap_test` 119/120 | `munmap`、`mremap`、`madvise`、`mincore`、`msync`、`fork`、`brk`、`sigaction`、`sigaltstack`、`pread64`、`futex`、`truncate`、`clock_gettime`、`vdso_clock_gettime` 全通；`mmap_test` 仅 48 TiB `MapFixed64` 超窗口 |
| API 36 模拟器（`PAGE_SIZE=16384`） | Wine 11.16（无图形 + `Xvfb`） | **无图形全通**（`exit=0`） | `/dev/ntsync`、`asl.xtajit{64,}.dll`、`smoke_{x64,x86}`、`wine_runtime`、`ntsync_sync`、`gecko_mshtml` 与 `mono_{x64,x86}` 全通；图形项因 SwiftShader 跳过 |
| Redmi 22101317C（`PAGE_SIZE=4096`） | 4 KiB 回归套件 | **零回退** | `syscall`、`queue`（16,390 轮）、`wine-probe`、APK `runsc`、`box64 --arch 64`（34/34）、`shim`（988 通过）与 Wine 11.16 无图形链路逐项一致 |

---

## x64 gVisor 诊断

**本节是主动诊断快照，用来摸清通过 Box64 运行 gVisor 原版 x64 系统调用测试的缺口**（不纳入默认验收门槛，口径见[x64 诊断](../testing/conformance.md#x64-诊断)）。全量通过 **191/256** 个目标（上游声明 187/251，补充诊断 4/5；56 失败、9 超时），覆盖 **367/462** 分片与 **13,052** 个测试体；失败主要集中在 Box64 尚未实现的少数原始系统调用以及并发状态释放问题。

条件：API 36.1 ARM64 模拟器（8 vCPU，4 KiB 页，Jobs2），`1e30cbca` debug APK（SHA-256 `29e60896…37cf7`）。

| 失败类别 | 主要现象与归属 |
|---|---|
| 原始系统调用缺口 | Box64 分派层缺少 `setresuid`、`setresgid`、`timer_create`、`openat2` 和 `clone3`；另外 `io_setup` 在 AArch64 下系统调用号为 0，被误判为空表项导致 `aio_test` 失败 |
| 超时与并发 | 多数超时伴随 libc `clone` 回调收尾时重复释放 x64 状态，或因缺少 `setresuid`/`clone3` 导致等待挂起 |
| ELF / 信号 / 浮点 | `arch_prctl`/`sigqueue` 符号未解析、零对齐段映射与旧式 `getdents` 行为差异；默认开启 `FASTNAN` 会跳过未屏蔽的 SSE 异常 |
| 产品共有边界 | 与 ARM64 相同的 4 项边界（PTY `EACCES`、`io_uring` `ENOSYS`、`NETLINK_NETFILTER`、`48 TiB MAP_FIXED`） |

---

## 覆盖边界

下面列出尚未补齐的测试维度，阅读上述结论时请以此为边界：

| 范围 | 当前边界 |
|---|---|
| 上游基线版本 | `3rdparty/gvisor` 与 `@gvisor_upstream_tests`（`bazel/overlays/remote_deps.MODULE.bazel`）已升至 `release-20261214.0`；上表全量 ARM64 baseline 采自 `release-20261109.0`，尚待在新基线上重跑全量 |
| 平台与构建变体 | 全量基线采自 API 36 模拟器 debug APK，不能替代 API 29 真机或 release APK 的完整验收 |
| 16 KiB 真机与性能 | 16 KiB 验证目前只完成了 API 36 模拟器 debug APK 功能闭环；16 KiB 物理真机的全量 259 项 baseline、release APK 性能对照以及 Wine Vulkan/DXVK/VKD3D 图形项尚待补测 |
| 4 KiB Box32 与 NPU 硬件 | 4 KiB 下的 Box32 24 项完整基线尚待归档；`InferenceService` 在 Redmi 22101317C 的精确提交/APK 摘要，以及真机 `BACKEND_QNN`（HTP v68+）、`BACKEND_NEUROPILOT` 和 EPContext 缓存基准尚待对应硬件补测 |
| Wine 原厂 Vulkan 1.3+ | Wine 11.16 图形 E2E 已在 Mali-G76 上通过 `builtin:panvk-bifrost`（Vulkan `1.3.368`）跑通；手机原厂自带的 Vulkan 1.3+ 驱动实测尚待补测 |
| 普通软件全集 | 未穷尽验收集合之外的软件和 Linux 生命周期组合；文件系统边界另见[decorfs 限制](../subsystems/decorfs/overview.md#需要知道的限制) |
