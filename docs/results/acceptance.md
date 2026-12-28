# 验收结果

[文档目录](../README.md) · [验收契约](../testing/validation.md) · [Box64 官方测试](../testing/x64-validation.md) · [文件系统性能](filesystem.md) · [图形与桌面实测](graphics-and-desktop.md) · [音频实测](audio.md) · [术语表](../guide/glossary.md)

**`9c7e988c` 的 debug APK 在 API 36 ARM64 模拟器上通过 255/259 个基线目标。** 全量通过 254 项，五个未通过目标以同一安装产物分别完整复验，`sigstop_test` 单跑通过；与 Redmi 参考轮相比，目标、分片与测试体三层零回退。API 36 模拟器上的 Box64 官方测试在 `5a489d7d` 通过 34/34 项。

## 产物与验证范围

| 轮次 | 源码提交 | 产品 APK SHA-256 | 测试 APK / CLI SHA-256 | 设备与条件 |
|---|---|---|---|---|
| ARM64 验收轮 | `9c7e988c10bb6dbca0103a53ad397633e919b9c1` | debug `dd5d1d563226a45ba5445cad1c7baeceb551982857166747fee2a3a2c6cbbe80` | 测试 APK 同真机参考轮（`647ec72f…7b38`）；CLI 见下表注 | API 36 ARM64 模拟器，8 个 vCPU，4 KiB 页，Jobs2，dexopt 为 `verify` |
| 真机参考轮 | `afea9562c9f4a8b56d5919cd4b8e3cc61183a062` | debug `4c3baf26eec753f9907ba040d2ce3aba84c5848fc795e1b8777b86d14f2c0687` | 测试 APK `647ec72f0f960c56fbc3cd85f19d66f9defea8a264b4dbc257d11ac1773a7b38` | Redmi 22101317C，API 34，8 核，4 KiB 页，dexopt `verify`；ARM64 基线与 ntsync 同一安装产物 |
| Box64 模拟器轮 | `5a489d7dac8a84a678e0c57ff04ddb7ae7bb5caa` | debug `423780009a1d08a27d802d479be1c9d7a5529ca7410da00134663f94ba98b35f` | 测试 APK `3a1fe33740f81adfaea152bbbd0dacdab36dd0c5ad445e3903b17da32092e79e` | API 36 ARM64 模拟器，8 个 vCPU，4 KiB 页，dexopt 为 `verify` |
| decorfs 专项 | `a6b5b823fff674656c68393ce89e8e4aff358888` | `20c2de0301414e451a3d42ec4fd486bf07d72fd69441d08693e73cddee2998b1` | — | 空数据安装与挂载专项 |
| 较早专项 | 基点 `3c79312bfdc0a6653c152647baf320d8c7017a4a` + 工作树补丁（SHA-256 `7d355f81360ba591effd17f3c91765432ddba181c4b932443a873a71adf2735e`） | `b5681a20efc108400ed5fce8f42292ba2f5ee1f8b757237049a097a1769e2575` | — | A64 checkpoint/restore、跨容器属主与 decorfs VFS 定点 |
| 16 KiB 宿主页专项 | 当前双页大小实现工作树（debug APK） | — | — | API 36 ARM64 `16 KB Page Size` 模拟器（4 vCPU，Linux 6.6.66，`PAGE_SIZE=16384`，无头 SwiftShader；仅用于正确性验证） |
| 4 KiB 真机回归 | 当前双页大小实现工作树（debug APK 原位升级） | — | — | Redmi 22101317C（高通 SM4375，39 位 VA，Android 14，`PAGE_SIZE=4096`） |

- **历史验收 CLI（macOS `runsc`）**：SHA-256 `eb90ca7db3de2c31e5e55a7467f51b8b01847bd51df1863651301ab8b48480b5`（现已统一由 Fat APE `devtools` 承接）。
- 模拟器结果用于判断正确性。真机性能及独立 Hosted 的构建条件见[文件系统成本](filesystem.md)，不把独立入口的性能当作 APK 启动成本。

## 验证一览

| 验证项 | 结果 | 实际覆盖 |
|---|---|---|
| ARM64 baseline | 255/259 | 全部原版目标，Jobs2，沿用上游分片与时限 |
| ARM64 ntsync（真机） | Linux 原测 12 项通过、1 项跳过，补充契约 5/5 | 原测保留时间命名空间跳过项，TAP 覆盖完整，性能探针返回一条结果 |
| Box64 官方测试 | 34/34 | 原测试件、参数、环境与逐字节输出比较，串行独立容器 |
| decorfs 目录和挂载 | 通过（decorfs 专项） | 空数据安装后在应用数据根目录创建 `decorfs/state`，guest 挂载类型为 `decorfs`，原 rootfs 可执行 |
| runsc checkpoint/restore | 6/6 | 分别保存前台和分离容器，检查两种恢复模式、stdio、退出清理与缺失镜像 |
| A64 checkpoint/restore | 4/4（较早专项） | 接续执行、leave-running、镜像提交失败、损坏镜像及失败回收 |
| 跨容器文件所有权 | 1/1（较早专项） | 两个容器及后续新容器共享同一 inode 的 owner，容器删除不清属性 |
| decorfs Go 包 | API 26、36 通过 | 跨实例换表与 fsync、已换代映射释放、创建与恢复并发、更换所有者清除文件能力，以及原有桶、名字和 FD 用例 |
| decorfs VFS 定点 | 12/12（较早专项） | App UID 与 App 数据目录下运行；包含宿主 UDS/FIFO、目录快照、追加 flags、改名及 unlink 后 mmap |
| 持久翻译缓存 | 7/7 | 设备上的 shim 库测试 `runtime::cache::`（YAL-AL10，Android 10）：跨实例可见、半个索引项截断、两代轮换、坏包、不可用目录、目录清空后重建、重定位 |
| Wine `/dev/xta64` 探针（`wine-probe`） | 通过（YAL-AL10，`c5edb743`） | `<设备序列号>`（Kirin 980 / Mali-G76 Vulkan 1.1.0，API 29）：`packed=10000 rounds (314 ns/roundtrip), doorbell, smc, wow64 ok` |
| Wine 11 容器 E2E（`wine`，`Honor 20 Pro / YAL-AL10`） | 双驱动零拷贝全部通过（`exit=0`，`failed_checks=[]`） | debug APK `c3e4e172d992842ac68c2d961f6a5d21db2da8d54f46c780fe9528fa63edae8b`，Kirin 980 / Mali-G76，Android 10 / API 29，Hangover `11.16` + `/dev/ntsync`（`rosetta-wine:latest` 含 `VKD3D_DISABLE_EXTENSIONS=VK_KHR_maintenance7`）：`builtin:panvk-bifrost`（零拷贝 `AndroidAhb`，Vulkan `1.3.368`，106 扩展）双架构 `x64`/`x86` 全过 `wine_runtime`/`ntsync_sync`/`winevulkan`/`dxvk_d3d9`（DXVK `3.2.1` 3 档 `create_hr=0x00000000`）/`dxvk_d3d11`（`rgba=[51,102,153,255]`）/`vkd3d_d3d12`（VKD3D-Proton `3.2` `create_hr=0x00000000`）/`gecko_mshtml`/`mono`/`smoke`；`system`（Vulkan `1.1.97`，33 扩展）双架构全过基础项与 `gecko_mshtml`/`mono`/`smoke`，DXVK `1.10.3`/VKD3D 按低版本/缺特征干净跳过 |
| 质量与构建 | 通过（统一 Bazel 质量门） | 该历史轮次构建门禁通过；现行唯一质量门见[质量检查](../development/quality.md) |
| 宿主加速推理（`InferenceService`） | 通过（Redmi 22101317C，待补录提交 SHA 与 APK 指纹） | 高通 SM4375（骁龙 4 Gen 1 / Hexagon v66 cDSP，Android 14）：`split_inference` + `split_inference_qnn` + `split_inference_neuropilot` 联合安装，全量 E2E、压测与隔离用例通过（`NeuroPilotBackendProvider` 缺库跳过、`QnnBackendProvider` 解包 7 个 Skel 并检出无 HTP v68+ 后干净回退 `BACKEND_NNAPI`/`BACKEND_CPU`） |
| 16 KiB 宿主页兼容与 4 KiB 回归 | 通过（API 36 16 KiB 模拟器 + Redmi 22101317C 4 KiB，debug APK） | 16 KiB 下 `syscall` 17/17、`queue` 16,390 轮、`go` 27/27、`shim` 988 通过（0 项 16 KiB 失败）、`box64` 57/58（x64 34/34）、定向 `upstream` 14/15 + `mmap_test` 119/120、Wine 11.16 无图形 E2E 全通（含 Mono 与 Gecko）；4 KiB 真机 `shim` 988/34 x64 等全套零回退，详见[16 KiB 宿主页兼容验证](#16-kib-宿主页兼容验证) |

Go 定点测试采用同源 embed 资源；真实产品测试走 APK assets 与既定启动、执行路径。API 36 普通 shell 创建宿主 UDS/FIFO 时返回 EACCES。API 26、29 的 userdebug 镜像以 root 通过宿主 UDS/FIFO 与挂载测试，API 36 的完整基线另经测试 APK 运行真实 App 域夹具。

## ARM64 baseline

采用 gVisor `release-20261109.0` 的原 ELF 和[上游执行策略](../testing/upstream-tests.md)。每个上游分片单独计时，使用显式 timeout 或目标 size 对应的 Bazel 默认时限。

| 层次 | 结果 |
|---|---|
| 目标 | 255/259，其中上游声明目标 250/254，补充诊断 5/5 |
| 分片 | 461/465，覆盖与时限策略通过核验 |
| 历史目标集合 | 231、240、250、252 项通过集合均无缺失、无回退 |
| 完整参考比较 | 相对 Redmi 上的 `afea9562`，255 个通过目标、461 个通过分片和 14,231 个通过测试体逐项一致 |

API 36 模拟器与参考轮的 259 份枚举清单逐项相同，共 14,554 个枚举项。测试 APK 执行 7 个夹具和隔离目标，Mac runsc 执行其余 252 个目标。比较器核对了两轮的 ELF、rootfs 输入、分片成员及原始预算。

| 已知失败目标 | 当前失败 |
|---|---|
| `host_pty_test` | `HostPtyTest.Termios2` 的宿主 ioctl 返回 EACCES；另两项通过 |
| `iouring_test` | 26 项，`io_uring_setup` 返回 ENOSYS |
| `mmap_test` | `MMapTest.MapFixed64` 请求地址超出执行窗口；其余分片通过 |
| `socket_netlink_netfilter_test` | 267 项，NETLINK_NETFILTER 返回 EPROTONOSUPPORT |

## Box64 官方测试

Box64 v0.4.4 的原版 CTest 清单 34 项全部通过，所有 guest 均 exit 0，stdout 与原参考逐字节一致。输入、环境和判定脚本取自[产品固定的上游提交](../subsystems/execution/x64-compat.md#构建资源版本与装载适配)。

实际路径为 Mac runsc → Provider → Supervisor → Employee，普通 x64 ELF 经 rootfs、xta64 与 shim 执行；xta64 资源来自 APK assets。覆盖动态装载、C++ 线程、fork、contexts、longjmp、信号、x87、SSE/SSE4.2、AVX、AES、SHA、XSAVE 和 MMX。测试结束后容器清理检查通过。

## x64 gVisor 诊断

完整诊断使用 `1e30cbca8ce75292d921d0473c3a4b196738a84e` 的 debug APK，SHA-256 `29e608967e90acda50f351de4fd284246777ba45aab024a670ed7cc7ae637cf7`。API36.1 ARM64 模拟器，8 vCPU，4 KiB，dexopt `verify`，Jobs2，沿用原版 ELF、辅助输入、分片及上游时限（[执行口径](../testing/upstream-tests.md#x64-诊断)）。

| 层次 | 结果 |
|---|---|
| 目标 | **191/256**，56 个失败、9 个超时。上游声明目标 187/251，补充诊断 4/5 |
| 分片 | 367/462，81 个失败、14 个超时 |
| 与上轮比较 | `epoll_test`、`futex_test` 新通过。通过测试体 13,052 个，新增 28 个。`wait_test` 因写回缺页回退 1 个分片、6 个测试体，同包定点复跑 64/64 |
| 修复后定点 | `21352a27` debug APK，SHA-256 `1475c32ba7a69d4af32fe046c14cfbe3ef52c8cf2d184fee52cb23a63b5fac2c`。`proc`、`sigstop`、Unix socket 和 `wait` 定点通过，`exceptions_test` 仍失败 |

| 范围 | 已核对的失败原因 |
|---|---|
| 原始系统调用 | Box64 分派缺少 `setresuid`、`setresgid`、`timer_create`、`openat2`、`clone3` 等项。`io_setup` 的 AArch64 号为 0，被当作空表项，`aio_test` 14 项全失败 |
| 超时 | 14 个超时分片中，10 个伴随 libc `clone` 回调收尾时重复释放 x64 状态，涉及 `fcntl`、`fork`、`mount`、`prctl_setuid`、`proc`。`cgroup2` 的 `setresuid` 失败使通知未发出，`pidfd` 的 `clone3` 失败使后台线程未停止。另两片停在 `mmap` 的不可执行页和 `ptrace` 的单步用例 |
| ELF、文件与信号 | `arch_prctl`、`sigqueue` 的 libc 符号未解析。Box64 将零对齐的 ELF 段映射到地址 0，还会给空环境的 exec 子进程加入变量。旧式 `getdents` 转换丢目录项。部分信号用例继承旧浮点状态或以 SIGABRT 终止 |
| 执行端与信号 | 并发 fork 暂时撤销页映射，引发执行状态读写缺页。修复后经 Sentry 补页重试。`HLT`、`IN`、`FWAIT` 的异常已交给 Box64，默认信号处理仍转为 SIGABRT。默认 `FASTNAN` 跳过未屏蔽的 SSE 异常 |
| 产品共有边界 | 宿主 PTY ioctl 返回 EACCES，`io_uring_setup` 返回 ENOSYS，NETLINK_NETFILTER 返回 EPROTONOSUPPORT，48 TiB 固定映射超出地址窗口 |
| 容器收尾 | 设备日志记录 14 次 Sentry panic：回收时绑定表已无对应 executor，原 Binder 仍存活；整轮结束后容器列表为空（未记录进一步释放时序） |

## 16 KiB 宿主页兼容验证

以下结果用于验证 4 KiB / 16 KiB 双兼容正确性与 4 KiB 零回退（均为 debug APK；API 36 模拟器结果只证明正确性，不代表真机性能）：

| 设备与条件 | 套件 | 结果 | 覆盖与说明 |
|---|---|---|---|
| API 36 ARM64 模拟器（`PAGE_SIZE=16384`，4 vCPU，debug APK） | `syscall` / `queue` / `wine-probe` / `hosted` / APK `runsc` | 全部通过 | `syscall` 17/17（含 16 KiB `ProtocolAlign` 与 `ProtectIfMapped`）、`queue` 16,390 轮跨回绕、`wine-probe` `exit=0`、`hosted` 与 APK 冷/热容器 `AT_PAGESZ=4096`、`FORK_OK` |
| API 36 ARM64 模拟器（`PAGE_SIZE=16384`，debug APK） | Android `go` | **27/27 通过** | 含 `asl_test`、`host_test`、`hostfonts_test`、`decorfs_test`、`boot_test` 及全部 16 KiB `pgalloc`/`mm`/`vdso`/`phase_cache` 单测 |
| API 36 ARM64 模拟器（`PAGE_SIZE=16384`，debug APK） | `shim` 原生库测试 | **988 通过**（10 既有失败 / 35 忽略） | 0 项 16 KiB 独有失败；含平坦 PTE、`AliasPool`、`DEOPT_THRESHOLD=24`、块首快慢分流与 A64 块级 `SP` 缓存用例，与 4 KiB 真机逐项一致 |
| API 36 ARM64 模拟器（`PAGE_SIZE=16384`，debug APK） | `box64 --arch all` | **57/58 通过** | 64 位 **34/34**、32 位 **23/24**（仅既有 `fork_32bits` 与 4 KiB 表现一致） |
| API 36 ARM64 模拟器（`PAGE_SIZE=16384`，debug APK） | 定向 gVisor `upstream`（15 项） | **14/15 全通** + `mmap_test` 119/120 | `munmap`、`mremap`、`madvise`、`mincore`、`msync`、`fork`、`brk`、`sigaction`、`sigaltstack`、`pread64`、`futex`、`truncate`、`clock_gettime`、`vdso_clock_gettime` 全通；`mmap_test` 仅既有 48 TiB `MapFixed64` 超窗口失败 |
| API 36 ARM64 模拟器（`PAGE_SIZE=16384`，debug APK，`dev.asl.graphics=false` + `Xvfb :99`） | Wine 11.16（Hangover）容器 E2E | **无图形全通**（`exit=0`） | `/dev/ntsync`、`asl.xtajit64.dll`、`asl.xtajit.dll`、`smoke_{x64,x86}`、`wine_runtime`、`ntsync_sync`、`gecko_mshtml`（x64/x86）与 `mono_{x64,x86}`（CLR 4.0 SEH/GC/Sync）全部通过；图形项（`winevulkan`/`dxvk`/`vkd3d_d3d12`）因模拟器仅提供 SwiftShader 而跳过 |
| Redmi 22101317C（`PAGE_SIZE=4096`，39 位 VA，debug APK 原位升级） | 4 KiB 回归套件 | 全部通过、零回退 | `syscall`、`queue`（16,390 轮）、`wine-probe`、APK `runsc`（320 GiB 守卫窗口）、`box64 --arch 64`（**34/34**）、`shim`（**988 通过** / 10 既有失败 / 35 忽略）与 Wine 11.16 无图形链路均与 16 KiB 逐项一致 |

## 文件系统与恢复的可观察行为

| 场景 | 验证结果 |
|---|---|
| 保存后恢复 | 原容器按约定退出，恢复输出准确接续保存点，无缺失或重复 |
| leave-running | 暂停容器保存后仍暂停，恢复运行正常结束；同一镜像可恢复两次 |
| 镜像提交失败 | 已存在目标保持不变，原 guest 继续运行 |
| 损坏镜像 | 恢复返回错误，新 Sentry 和 Employee 回收，后续有效镜像仍可恢复 |
| 共享属性 | 后续容器看到原 inode 的 guest owner，真实宿主 inode 与宿主 UID/GID 不变 |
| 提交发布 | 旧写者延迟发布不掩盖后续事务；提交与发布之间中断不会把恢复记录隐藏为“空” |
| 数据与目录句柄 | 失败写入不扩大缓存大小，重复清理不关闭复用 FD，独立目录描述保持各自快照和偏移 |

追加写按 Gofer Shared 的单 inode 协调范围验证，不把跨 Sentry 或宿主外部写者的原子追加列为通过项。其他使用边界见 [decorfs](../subsystems/decorfs/overview.md#需要知道的限制)。

## 覆盖边界

| 范围 | 限制 |
|---|---|
| 上游基线版本 | `3rdparty/gvisor` 与 `bazel/overlays/remote_deps.MODULE.bazel:500-509`（`@gvisor_upstream_tests` / `//tests/upstream:policy_json`）已升级至 `release-20261214.0`；上表 ARM64 baseline 结果仍采自 `release-20261109.0`，尚未在新基线上重跑全量验收 |
| 平台与构建 | 产品完整结果覆盖 API 36 模拟器的 debug APK，不能替代 API 29 真机或 release APK 的完整验收（最低支持版本已收敛至 API 29，见[构建](../development/building.md)） |
| 16 KiB 宿主页真机与性能 | 当前 16 KiB 验收在 API 36 ARM64 模拟器（debug APK）完成功能正确性闭环；16 KiB 物理真机（如 16 KB 模式设备）上的全量 259 项 ARM64 baseline、release APK 端到端性能对照与 Wine Vulkan/DXVK/VKD3D-Proton 图形项尚待补测 |
| 尚未采录的较新测试集与 NPU 硬件 | 4 KiB 下的 Box32 32 位 24 项完整档案尚未单独归档到上表；`InferenceService` 真实 `BACKEND_QNN` HTP 加速、`BACKEND_NEUROPILOT` 加速及 EPContext 缓存基准尚待骁龙 8 Gen 1+（HTP v68+）与联发科天玑真机补测；Wine 11 容器 E2E 已在 `YAL-AL10`（Mali-G76，`builtin:panvk-bifrost` Vulkan `1.3.368` DXVK `3.2.1` + VKD3D-Proton `3.2` 与 `system` Vulkan `1.1.97`）通过，原厂 Vulkan 1.3+ 驱动实测仍待补测 |
| 独立执行专项 | x64 checkpoint、bridge 发射和完整 shim 真机库测试不在这份产物的验证集合中 |
| 其他平台故障语义 | SP 对齐故障的地址随宿主内核实现而异，独立测试核对同一次内核递送的原始地址与 guest 地址的换算。A64 非对齐跨页写在故障前可能部分提交，原生与翻译执行分别核对可写前缀 |
| 普通软件全集 | 未穷尽验收集合之外的软件和 Linux 生命周期组合 |
| x64 gVisor | [全量与定点诊断](#x64-gvisor-诊断)各自绑定所用 APK |
