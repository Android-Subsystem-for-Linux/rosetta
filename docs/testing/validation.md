# 验收契约

[文档目录](../README.md) · [测试索引](overview.md) · [一致性套件](conformance.md) · [测量方法](performance.md) · [验收结果](../results/acceptance.md)

**一组改动完成后，必须用同一份安装产物跑完三件事：ARM64 gVisor 基线、与改动相关的定点检查，以及必要的分层性能复测；涉及 x86/x64 或 Wine 时，同步验收对应的官方套件。** 本页只规定通过门槛，具体跑法见[一致性套件](conformance.md)，最新实测见[验收结果](../results/acceptance.md)。单项测试通过不能替代同一份产物的完整验收。

```mermaid
flowchart TB
    F["冻结同一份 APK · CLI · 测试输入"] --> A["ARM64 gVisor 全量回归"]
    F --> T["改动相关定点验收清单"]
    F --> X["涉及 x86/x64/Wine：Box64/Box32 与 Wine 套件"]
    A & T & X --> R["逐项零回退与完整覆盖核对"]
    R --> P["涉及性能：真机完整负载对照"]
```

## 基线与兼容验收门槛

| 套件 | 通过门槛与绑定要求 | 详细协议 |
|---|---|---|
| **ARM64 gVisor baseline** | 使用固定 release 的全部原版 arm64 ELF，在 Jobs2 并发下沿用上游分片和时限。必须在 API 36（4 KiB 和 16 KiB 宿主页）跑完，并与现行 **255/259** 基线通过 `upstream-compare` 核对 target、shard、GTest body 三层零回退；同时在 API 29 做 4 KiB 兼容核验。`freeze.json` 必须绑定本次的 APK、CLI、ELF 指纹和 dexopt 状态 | [gVisor 上游测试](conformance.md#gvisor-上游系统调用测试) |
| **Linux x86 / x64（Box64 + Box32）** | 使用与产品同一提交构建的 Box64（34 项）和 Box32（24 项）官方测试集，走真实 binfmt、APK assets、Sentry 与执行端完整链路；必须退出码为 0 且 stdout 逐字节匹配参考输出（gVisor x64 只做主动诊断，不设 baseline 门槛） | [Box64 官方测试集](conformance.md#box64-官方测试集与-wine-验证) |
| **Wine ARM64EC / WoW64** | 三道全通：构建期 `pe_audit` 通过 + 真机 `wine-probe` 通过 + 参考 Wine 11 容器 `asl-wine-selftest` 通过 | [Wine 仿真器验证](conformance.md#wine-arm64ec--wow64-仿真器验证) |
| **Linux `/dev/ntsync`** | 官方 Linux `ntsync` selftests 达成完整 TAP 覆盖（保留 `/proc/self/ns/time` skip），并同时通过补充契约测试与 Go 侧状态/竞态单测 | [Linux ntsync 测试](conformance.md#linux-ntsync-设备测试) |

## 定点验证清单

改动碰到哪个领域，就必须在真实的 Android AMS / OCI 完整链路上覆盖对应检查项；独立原生小测试不能替代完整 APK 链路。

### 核心框架与进程

| 领域 | 必须覆盖 |
|---|---|
| Employee 与 512 槽位清单 | `process_manifest.bzl` 生成的 512 槽清单，以及 ID/Launch/Manager/Service 完整链路；所有 Employee 都运行在普通应用 UID 下，merged manifest 中不能出现 `isolated` 字段；多 Employee 并发抢槽必须原子互斥 |
| 进程框架与生命周期 | 一个进程只绑一个固定 `EmployeeType`，重复绑定返回原引用；Supervisor 不加载 Go 或 Rust 原生库；覆盖并发启动、初始化失败/取消/超时、等 Binder 确认死亡后才释放槽位、Supervisor 重启认养，以及父进程退出时级联停止并回收子进程 |
| 空闲 stub 复用池 | 只在本 Sentry 内部复用，按 `ceil(peak / 2)`（1–8，45 s / 90 s 回收）保留原 Employee ID 与 Binder；超出上限归还时直接退役；借出和归还过程零 Room / Binder 写操作 |
| 协程与 Room | 以 `lifecycleScope` 为协程根，持锁期间不做 Binder 调用、I/O 或等待；阻塞 RPC 统一走 `@BinderService` `suspend fun`，不阻塞 Binder 线程 |
| 宿主 DevTools / Provider | API 29 与 API 36 下的 shell 冷启动（`StartSupervisor`）、共享绑定与断连重绑、业务 `Start` 前后断线、token 与 reverse 端口回收、并发 CLI、二进制 stdio，以及断连自动取消 |
| 原生参数与异步边界 | 同源 Protobuf 引导参数；`framework/binder`（`TX_CANCEL`）、`gobind` 与 Tokio UniFFI 取消信号一路穿透且 FD 零泄漏；部分交接失败时全部回滚回收 |

### 执行与用户态内核

| 领域 | 必须覆盖 |
|---|---|
| DBT 与 `platform/asl` | 完整的 GPR / Q / NZCV / FPCR / TLS 状态与故障 PC 还原；与 ART、Go 和信号处理共存；W^X、I-cache、自修改代码、线程迁移与中断；`contracts/abi/go/hosted` 亲和门铃与内存映射顺序一致 |
| 4 KiB / 16 KiB 双宿主页 | 16 KiB 宿主页上透明运行 4 KiB 客体页（`AT_PAGESZ=4096`、`ProtectIfMapped`、子页 PTE、`AliasPool`、Soft-MMU 与故障恢复），同时保证 4 KiB 宿主零回退，见[子页虚拟化](../subsystems/execution/subpage-virtualization.md) |
| memfd、映射 FD 与信号 pipe | 跨 Employee 共享映射的写回、扩缩、futex、fork 与淘汰重交付；API 29 / 36 下的 Binder FD 交接、目标线程自绑定、进程强杀、pipe 写满后合并恢复以及 PID/TID 复用，见[信号端点契约](../subsystems/ipc/executor-channel.md#执行端信号-pipe) |
| 进程显示名与退役 | ARM64 与 x64 的 fork、exec 和 leader `PR_SET_NAME` 正确同步到宿主 comm（普通线程和 `CLONE_VM` 不抢主名）；最终退役按顺序先撤销终止端点、再等原 Binder 确认死亡、最后回收共享分配 |
| seccomp 与 DBT 缓存 | 选定的 seccomp 策略安装成功后才发布 TID，进程复用时不重复叠加，ART 和辅助线程不安装；`runtime::cache::` 覆盖跨实例可见、半索引截断、两代轮换、坏包自动退回以及清空 `code_cache` 后重建 |
| 宿主兼容与运行期资产 | API 29 / 36 下 `statx`、`membarrier`、零 flags I/O 的兼容退回以及 TTY 真实报错；`AssetSlices` 16 KiB 内存直映与同源 embed 下的 `/mnt/asl` 只读目录枚举完全一致 |
| 宿主文件系统 | 见下方[宿主文件系统验收](#宿主文件系统验收) |

### 扩展子系统

| 领域 | 必须覆盖 |
|---|---|
| 图形与桌面 | Tier 1 HWC `DEVICE` 直扫与 Tier 2 EGL 降级对照、三大原生桌面与显示客户端层、2D/3D/Vulkan 与 `graphics` 9 项回归、空闲零 VSYNC 与 60 s 空闲自愈，见[图形架构](../subsystems/graphics/architecture.md) |
| 视频编解码与摄像头 | `CodecService` 的 `/dev/video32` 硬解、`/dev/video33` 硬编与 VA-API 零拷贝；`CameraService` 不打开摄像头即可列举设备、确定性 CPU/HW 选路，以及 `camera` 前台服务（FGS）租约——停流后 0 ms 立即释放服务并熄灭隐私灯 |
| 音频 | 按需单例空闲零唤醒、`asl_output` 的 AAudio MMAP Exclusive / Fast Track 与多流混音、`asl_input` 实时录音权限门禁与 `microphone` FGS 租约（停录后 0 ms 立即熄灯，且不干涉 `monitor` 环回流） |
| 蓝牙、USB 与 vTPM 2.0 | 蓝牙单例按需拉起与回收、`ScanArbiter`、GATT/RFCOMM/L2CAP 与 `neverForLocation`；USB 内置 `UsbHostSession`、`O_RDONLY` 只读列举不弹权限框、`O_RDWR` 读写打开时合并为单次弹窗授权（`connectedDevice` FGS）与热插拔 uevent；vTPM 的 `/dev/tpm{0,rm0}`、TEE 加密（匿名容器销毁、具名容器保留）以及热 checkpoint/restore |
| 宿主加速推理 | `InferenceService` 与 `split_inference{,_qnn,_neuropilot}`（缺少分包时显式报错）、原版 `tritonclient[grpc]`、通用 `dev.asl.Shm1` 零拷贝与防 `SIGBUS`、双容器隔离以及 LMK 杀进程后自动重建 |

## 宿主文件系统验收

decorfs 的存储布局与并发协议见[decorfs 内部实现](../subsystems/decorfs/internals.md)。所有测试必须在真实的 App UID 和 App 数据目录下跑（不能用来替代真实 Employee 与原版 ELF 夹具）。

| 领域 | 必须覆盖 |
|---|---|
| 桶锁与并发观察 | 256 桶哈希一致与按需释放桶 FD；API 29 / 36 多进程 SH/EX 锁、写者重叠时读者自动重读、死写者留下的奇数序号自动补偶、首次 `l2s` 先于桶锁，以及多桶按升序加锁防死锁 |
| 共享身份与 VFS 缓存 | `l2sConverting` / `l2sConvertSeq` 并发竞争；不同挂载指向同一 inode 时落到同一桶、同一对象；`Shared` 挂载逐级核对，`Exclusive` 挂载缓存正/负 dentry、元数据、dirents 和 xattr，且通过 `attrEpoch` 跨挂载感知变化 |
| 临时权限、数据句柄与发布 | API 29 / 36 的 `O_PATH`、已删除 FD 与 `dac` 权限恢复；追加写的单 inode 协调、`PWrite`、`F_SETFL`，以及写入失败时不扩大文件大小；跨实例扩容/压缩、换代中途中断后重开、写后清除特权能力，以及 `unlink` 后已打开的 FD 和 mmap 继续存活 |
| Scrub 与新建快路径 | Quick Scrub 与全量 Scrub 覆盖死租约补偶、`l2s.intent` 崩溃恢复、`AFM2` v3 完整 32-bit CRC32C 与 `uint32 Gen` 回绕、`m.new`/`dac` 恢复、孤儿清理与桶表压缩；默认属主 `0:0` 且无旧槽时，新建文件走零 `flock` 快路径 |

## 性能与验收边界

- **性能验收**：按[测量方法](performance.md)分层出具报告，另外记录首次 Employee 启动、命中空闲 stub、退出回收耗时，以及线程数、PSS 和 FD 占用；seccomp 成本必须通过开/关对照实测。
- **不在验收范围内**：不做 72 小时超长稳定性测试；不支持的宿主页大小（如 64 KiB）和 TTY 降级不纳入验收；x64 单独建立自己的验收集合，不把 ARM64 成绩折算成 x64 成绩。

| 已知未定位问题 | 现象 |
|---|---|
| TCP 端点复用 | `socket_inet_loopback_isolated_test` 的 `TCPLinger2TimeoutAfterClose/ListenV4MappedAny_ConnectV4Any` 曾在独立复核中偶发失败：关闭旧客户端、等待 6 秒并重绑原端口后，第二次 `connect` 返回 `ECONNREFUSED`（[原测试](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/linux/socket_inet_loopback_isolated.cc#L242)）。完整 baseline 中未复现，根因尚未定位。 |
