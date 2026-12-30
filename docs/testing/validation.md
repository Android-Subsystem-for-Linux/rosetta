# 验收契约

[文档目录](../README.md) · [测试索引](overview.md) · [一致性套件](conformance.md) · [测量方法](performance.md) · [验收结果](../results/acceptance.md)

**一组改动完成后，用同一份安装产物完成 ARM64 gVisor baseline、改动相关定点检查与必要分层性能复测；涉及 x86/x64 或 Wine 时同步验收对应官方套件。** 本页只定义通过标准，具体执行协议见[一致性套件](conformance.md)，现行实测见[验收结果](../results/acceptance.md)。单项成绩不能替代同一产物的完整验收。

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
| **ARM64 gVisor baseline** | 固定 release 全部原版 arm64 ELF、Jobs2、沿用上游分片与时限；在 API 36（4 KiB / 16 KiB 宿主页）验证并与现行 **255/259** 基线经 `upstream-compare` 核对 target / shard / GTest body 三层零回退（另在 API 29 做 4 KiB 兼容核验）；`freeze.json` 绑定 APK/CLI/ELF 指纹与 dexopt 状态 | [gVisor 上游测试](conformance.md#gvisor-上游系统调用测试) |
| **Linux x86 / x64（Box64 + Box32）** | 与产品同提交的 Box64（34 项）+ Box32（24 项）官方测试集，经真实 binfmt / APK assets / Sentry / 执行端执行；退出码 0 且 stdout 逐字节匹配参考输出（gVisor x64 仅作主动诊断，不设 baseline 门槛） | [Box64 官方测试集](conformance.md#box64-官方测试集与-wine-验证) |
| **Wine ARM64EC / WoW64** | 构建期 `pe_audit` 通过 + 真机 `wine-probe` 通过 + 参考 Wine 11 容器 `asl-wine-selftest` 通过 | [Wine 仿真器验证](conformance.md#wine-arm64ec--wow64-仿真器验证) |
| **Linux `/dev/ntsync`** | 官方 Linux `ntsync` selftests 完整 TAP 覆盖（保留 `/proc/self/ns/time` skip）+ 补充契约测试 + Go 状态/竞态单测 | [Linux ntsync 测试](conformance.md#linux-ntsync-设备测试) |

## 定点验证清单

改动触及哪个领域，须在真实 AMS/OCI 链路上覆盖对应检查项（独立原生测试不替代完整 APK 链路）。

### 核心框架与进程

| 领域 | 必须覆盖 |
|---|---|
| Employee 与 512 槽位清单 | `process_manifest.bzl` 生成的 512 槽清单与 ID/Launch/Manager/Service 完整链路；全角色普通应用 UID、merged manifest 无 `isolated` 字段；多角色槽位争抢原子互斥 |
| 角色框架与生命周期 | 一进程一固定角色、重复绑定返回原引用、Supervisor 不加载 Go/Rust；并发启动、初始化失败/取消/超时、Binder 确认死亡后才释槽、Supervisor 重启认养与父死子停级联回收 |
| 空闲 stub 复用池 | 仅限本 Sentry 复用，按 `ceil(peak / 2)`（1–8，45 s / 90 s 回收）保留原 Employee ID/Binder；超上限归还即退役；借还零 Room/Binder 写操作 |
| 协程与 Room | `lifecycleScope` 为根、锁内无 Binder/I/O/等待；阻塞 RPC 走 `@BinderService` `suspend fun`，不占 Binder 线程 |
| 宿主 DevTools / Provider | API 29 / 36 shell 冷启动（`StartSupervisor`）、共享绑定与死绑重绑、业务 `Start` 前后断线、token 与 reverse 回收、并发 CLI、二进制 stdio 与断连取消 |
| 原生参数与异步边界 | 同源 Protobuf 引导；`framework/binder`（`TX_CANCEL`）/`gobind`/Tokio UniFFI 取消穿透与 FD 零泄漏；部分交接失败全回收 |

### 执行与用户态内核

| 领域 | 必须覆盖 |
|---|---|
| DBT 与 `platform/asl` | 完整 GPR/Q/NZCV/FPCR/TLS 与故障 PC；ART/Go/信号共存；W^X、I-cache、自修改代码、迁移与中断；`contracts/abi/go/hosted` 亲和门铃与映射顺序一致 |
| 4 KiB / 16 KiB 双宿主页 | 16 KiB 宿主透明运行 4 KiB 客体页（`AT_PAGESZ=4096`、`ProtectIfMapped`、子页 PTE/`AliasPool`/Soft-MMU/故障恢复）且 4 KiB 宿主零回退，见[子页虚拟化](../subsystems/execution/subpage-virtualization.md) |
| memfd、映射 FD 与信号 pipe | 跨 Employee 共享映射写回/扩缩/futex/fork/淘汰重交付；API 29 / 36 Binder FD 交接、目标线程自绑定、进程强杀、写满合并恢复与 PID/TID 复用，见[信号端点契约](../subsystems/ipc/executor-channel.md#执行端信号-pipe) |
| 进程显示名与退役 | ARM64/x64 fork/exec/leader `PR_SET_NAME` 正确反映至宿主 comm（普通线程与 `CLONE_VM` 不抢名）；最终退役先撤销终止端点、再等原 Binder 死亡、最后回收共享分配 |
| seccomp 与 DBT 缓存 | 选定策略安装成功后才发布 TID、复用不叠加、ART/辅助线程不安装；`runtime::cache::` 覆盖跨实例可见、半索引截断、两代轮换、坏包回退与 `code_cache` 清空重建 |
| 宿主兼容与运行期资产 | API 29 / 36 下 `statx`/`membarrier`/零 flags I/O 回退与 TTY 真实错误；`AssetSlices` 16 KiB 直映与同源 embed 下 `/mnt/asl` 只读枚举一致 |
| 宿主文件系统 | 见下方[宿主文件系统验收](#宿主文件系统验收) |

### 扩展子系统

| 领域 | 必须覆盖 |
|---|---|
| 图形与桌面 | Tier 1 HWC `DEVICE` 直扫与 Tier 2 EGL 降级对照、三大原生桌面与显示客户端层、2D/3D/Vulkan 与 `graphics` 9 项回归、空闲零 VSYNC 与 60 s 空闲自愈，见[图形架构](../subsystems/graphics/architecture.md) |
| 视频编解码与摄像头 | `CodecService` `/dev/video32` 解码、`/dev/video33` 编码与 VA-API 零拷贝；`CameraService` 零开镜列举、确定性 CPU/HW 选路与 `camera` FGS 租约（停流 0 ms 熄灯） |
| 音频 | 按需单例空闲零唤醒、`asl_output` AAudio MMAP Exclusive/Fast Track 与多流混音、`asl_input` 实时权限门禁与 `microphone` FGS 租约（停录 0 ms 熄灯、不干涉 `monitor`） |
| 蓝牙、USB 与 vTPM 2.0 | 蓝牙单例拉起/回收、`ScanArbiter`、GATT/RFCOMM/L2CAP 与 `neverForLocation`；USB 内置 `UsbHostSession`、`O_RDONLY` 零弹窗列举、`O_RDWR` 单飞弹窗授权（`connectedDevice` FGS）与热插拔 uevent；vTPM `/dev/tpm{0,rm0}`、TEE 加密（匿名销毁/具名保留）与热 checkpoint/restore |
| 宿主加速推理 | `InferenceService` 与 `split_inference{,_qnn,_neuropilot}`（缺包显式报错）、原版 `tritonclient[grpc]`、通用 `dev.asl.Shm1` 零拷贝与防 `SIGBUS`、双容器隔离与 LMK 重建 |

## 宿主文件系统验收

decorfs 存储与并发协议见[decorfs 内部实现](../subsystems/decorfs/internals.md)。测试须在真实 App UID 与 App 数据目录执行（不替代真实 Employee 与原版 ELF 夹具）。

| 领域 | 必须覆盖 |
|---|---|
| 桶锁与并发观察 | 256 桶哈希一致与按需桶 FD 释放；API 29 / 36 多进程 SH/EX、写者重叠重读、死写者奇数序号补偶、首次 l2s 先于桶锁、多桶升序加锁 |
| 共享身份与 VFS 缓存 | `l2sConverting`/`l2sConvertSeq` 并发竞争；不同挂载指向同 inode 同桶同对象；`Shared` 逐级核对、`Exclusive` 正/负 dentry/元数据/dirents/xattr 缓存与 `attrEpoch` 跨挂载感知 |
| 临时权限、数据句柄与发布 | API 29 / 36 `O_PATH`/已删除 FD/`dac` 恢复；追加写单 inode 协调、`PWrite`、`F_SETFL`、失败写不扩大小；跨实例扩容/压缩、换代中断重开、后置能力清除与 unlink 后原 FD/mmap 生存 |
| Scrub 与新建快路径 | Quick Scrub 与全量 Scrub 覆盖死租约补偶、`l2s.intent` 崩溃恢复、`AFM2` v3 完整 32-bit CRC32C 与 `uint32 Gen` 回绕、`m.new`/`dac` 恢复、孤儿清理与桶表压缩；默认 `0:0` 无旧槽新建零 `flock` |

## 性能与验收边界

- **性能验收**：按[测量方法](performance.md)分层报告，另记录首次 Employee 出生、空闲 stub 命中、退出回收耗时及线程数、PSS 与 FD；seccomp 成本须以开/关对照测量。
- **不覆盖范围**：不做 72 小时稳定性验证；不支持的宿主页大小（如 64 KiB）与 TTY 降级不在验收范围内；x64 独立建立验收集合，不转记 ARM64 成绩。

| 已知未定位问题 | 现象 |
|---|---|
| TCP 端点复用 | `socket_inet_loopback_isolated_test` 的 `TCPLinger2TimeoutAfterClose/ListenV4MappedAny_ConnectV4Any` 曾在独立复核中偶现：关闭旧客户端、等待 6 秒并重绑原端口后，第二次 connect 返回 `ECONNREFUSED`（[原测试](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/linux/socket_inet_loopback_isolated.cc#L242)）。完整 baseline 未复现，根因未定位。 |
