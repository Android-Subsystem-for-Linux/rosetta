# 验收契约

[文档目录](../README.md) · [上游测试接入](upstream-tests.md) · [测试](overview.md) · [验收结果](../results/acceptance.md) · [术语表](../guide/glossary.md)

**一组改动完成后，用同一份安装产物验证 ARM64 gVisor baseline、相关定点功能与分层性能；涉及 x86/x64 或 Wine 时另验证对应测试集。** 开发过程中使用编译、宿主单测与定点测试，本页只定义验收标准，结果见[验收结果](../results/acceptance.md)。单项成绩不能替代同一产物的完整验收。

```mermaid
flowchart TB
    F["冻结产物与输入"] --> A["ARM64 全量回归"]
    F --> T["改动相关的定点验证"]
    F --> X["涉及 x86/x64/Wine：官方测试与探针"]
    A --> R["逐项零回退与覆盖核对"]
    T --> R
    X --> R
    R --> P["涉及性能：完整负载对照"]
```

## ARM64 baseline

| 项目 | 要求 |
|---|---|
| 输入 | 固定 release 的全部原版 arm64 ELF（见 [tests/upstream](../../tests/upstream/README.md)），不修改 ELF、子项或循环次数。 |
| 设备 | API 36，4 KiB 与 16 KiB 宿主页内核；arm64 / API 29 另做 4 KiB 兼容验证。 |
| 参数 | Jobs2，按上游目标/分片时限与隔离声明完整执行，见[超时口径](upstream-tests.md#超时口径)。 |
| 结果 | 通过数不低于历史下限 **229 项**；经 `//tests/device -- upstream-compare --reference-run ...` 逐 target、shard、GTest body 核对零回退且无覆盖缺口，详见[上游测试接入](upstream-tests.md)。 |
| 绑定 | `freeze.json` 记录 APK、测试 APK、`devtools` CLI、ELF 指纹、dexopt 状态与设备环境。 |

## x64 验收

- **Linux x86 / x64（Box64 + Box32）**：使用与当前成品同一上游提交的 **Box64 64 位（34 项）+ Box32 32 位（24 项）官方测试集**，经现有 binfmt、APK assets API、Sentry 与执行端执行；退出码为 0 且 stdout 按上游规则逐字节匹配参考输出才算通过。详见 [Box64 与 Wine 验证](x64-validation.md)，失败归属见 [x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)。
- **Wine ARM64EC / WoW64 PE**：构建期经 `pe_audit` 审计 `asl.xtajit64.dll` 与 `asl.xtajit.dll`，设备端运行 `//tests/device -- wine-probe` 核对 `/dev/xta64` 快速路径并配合容器冒烟 PE 验证，详见 [Wine 兼容层](../subsystems/execution/wine-compat.md)与 [x64 与 Wine 验证](x64-validation.md#wine-arm64ec--wow64-仿真器验证)。
- **gVisor x64 诊断边界**：gVisor syscall 测试不作为 x64 验收标准，也不要求达到 ARM64 的 229 项下限；`upstream --arch x86_64` 仅保留主动诊断用途，见 [x64 诊断](upstream-tests.md#x64-诊断)。每份新产物仍须满足 ARM64 零回退；原生 DBT 探针与性能跑分不折算为 Box64 通过。

## 定点验证清单

改动涉及哪个领域，就覆盖对应的验证项；独立原生测试不能替代真实的 AMS/OCI 链路。

### 核心框架与进程

| 领域 | 必须覆盖 |
|---|---|
| Employee / KSP | 512 组件池与 ID/Launch/Manager/Service 完整链路；全角色普通应用 UID、merged manifest 无 `isolated` 字段；多角色争抢槽位原子互斥。 |
| 角色框架 | 一进程一固定角色；重复绑定返回原引用；不同 launch 拒绝；Supervisor 不加载 Go/Rust；新增 `EmployeeService` + Factory 即可发现、启动、停止、恢复。 |
| 生命周期 | 并发启动、初始化失败、取消、晚到回调与超时；Binder 确认死亡后才释放组件；Supervisor 更替认养；失去 Sentry 时级联回收；停止期间保持重要绑定，无 AMS 替代进程。 |
| 空闲 stub | 仅在本 Sentry 复用，按自适应目标 `ceil(peak / 2)`（1–8，45 s / 90 s 回收）保留并复用原 Employee ID/Binder；超上限归还即退役；借还零 Room/Binder 写操作。 |
| 协程 / Room | `lifecycleScope` 为根、`EmployeeManager` 共用父 Job；锁内无 Binder/I/O/等待；阻塞 RPC 走 `@BinderService` `suspend fun`，不占 Binder 线程。 |
| 宿主 DevTools / Provider | API 29 / 36 shell 冷启动（`StartSupervisor` 拉起 FGS）、`:supervisor` 共享绑定与死绑重绑、业务 `Start` 前后断线、token 与专用 reverse 回收、并发 CLI、二进制 stdio 与断连取消。 |
| 原生参数与异步边界 | 同源 Protobuf 引导；`framework/binder`（`TX_CANCEL`）/`gobind`（JNA + `context.Context` ↔ `suspend` + `SystemCleaner`）/Tokio UniFFI 取消穿透与 FD 零泄漏；部分交接失败全回收。 |

### 执行与用户态内核

| 领域 | 必须覆盖 |
|---|---|
| DBT / `platform/asl` | 完整 GPR/Q/NZCV/FPCR/TLS 与故障 PC；ART/Go/信号共存；独占语义、W^X、I-cache、自修改代码、迁移、中断与回收；`contracts/abi/go/hosted` 亲和门铃与映射顺序一致。 |
| memfd 与映射 FD | 跨 Employee 共享映射写回、扩缩、futex、fork 与回收；同号 RO→RW、同 inode 不同权限、DBT 别名、`MAP_FIXED`、部分 unmap 与淘汰后重交付。 |
| 执行端信号 | API 29 / 36 Binder FD 交接；目标线程自绑定、进程强杀、写满合并恢复、并发关闭与 PID/TID 复用，见[信号端点契约](../subsystems/ipc/executor-channel.md#执行端信号-pipe)。 |
| 进程显示名 | ARM64/x64 fork、成功/失败 exec、leader `PR_SET_NAME` 与 procfs comm 写入；普通线程与 `vfork`/`CLONE_VM` 不抢代表名；真机核对 host comm/cmdline。 |
| executor 最终退役 | 先撤销终止端点、再等原 Binder 死亡、最后回收共享分配；真实重要绑定与压力回归见[空闲 executor 复用池](../subsystems/process/lifecycle.md#空闲-executor-复用池)。 |
| seccomp | 选定策略安装成功后才发布 TID；复用不叠加；ART/Binder 与辅助线程不安装；报告如实记录规则与拒绝行为。 |
| DBT 缓存 | `runtime::cache::` 库测试覆盖跨实例可见、半索引截断、两代轮换与命中前移、坏包回退、目录清空重建与重定位；APK 覆盖跨容器复用与 `code_cache` 清理后可读，见[持久缓存的文件](../subsystems/execution/cache-and-coherence.md#持久缓存的文件)。 |
| 宿主兼容与运行期资产 | API 29 / 36 下 `statx`/`membarrier`/零 flags I/O 回退与 TTY 真实错误；APK assets API 与同源 embed 下 `/mnt/asl` 完整只读枚举与共享 inode，见[运行期资产](../subsystems/kernel/assets-and-rootfs.md)。 |
| 宿主文件系统 | [完整 decorfs 验收](#宿主文件系统验收)。 |
| NT 同步设备 | `/dev/ntsync` 官方 Linux selftests（完整 TAP 覆盖、保留时间命名空间 skip）、补充契约测试与 Go 状态/竞态测试，见 [NT 同步设备测试](ntsync-validation.md)。 |

### 扩展子系统

| 领域 | 必须覆盖 |
|---|---|
| 显示与桌面 | Tier 1 `ASurfaceControl` HWC `DEVICE` 直扫与 Tier 2 `NativeEglPresenter` 降级对照、三大原生桌面与显示客户端层（`runtime/graphics/{kotlin,rust}/client`）、2D/3D/Vulkan 渲染、空闲零 VSYNC 与 60 s 空闲退出自愈，见[图形架构](../subsystems/graphics/architecture.md)与[图形实测](../results/graphics-and-desktop.md)。 |
| 硬件视频编解码 | `CodecService` `/dev/video32` 解码与 `/dev/video33` 编码及 VA-API 零拷贝通路，见[硬件视频编解码](../subsystems/media/codec.md)。 |
| 摄像头 | `CameraService` 静态零开镜列举、`/dev/video0..N` 确定性 CPU/HW 选路与 `camera` FGS 租约（停流 0 ms 熄灯），见[摄像头](../subsystems/media/camera.md)。 |
| 音频 | 按需单例 `AudioService` 空闲零唤醒、`asl_output` AAudio MMAP Exclusive/Fast Track 与多流混音、`asl_input` 麦克风权限实时门禁与 `microphone` FGS 租约（停录 0 ms 熄灯、不干涉 `monitor`），见[音频](../subsystems/media/audio.md)与[音频实测](../results/audio.md)。 |
| 虚拟蓝牙 | `BluetoothService` 按需单例拉起/回收、多容器 `ScanArbiter` 限频、BLE GATT / RFCOMM / L2CAP CoC 与 `neverForLocation` 权限刷新，见[虚拟蓝牙](../subsystems/devices/bluetooth.md)。 |
| USB 原始设备直通 | `SentryService` 内置 `UsbHostSession`（进程内 `gobind`）、`O_RDONLY` 零弹窗列举、`O_RDWR` 单飞弹窗授权（`connectedDevice` FGS）、内核 `usbdevfs` 异步 URB 与热插拔 sysfs/udev/uevent，见[USB 原始设备直通](../subsystems/devices/usb.md)。 |
| 虚拟 TPM 2.0 | `TpmService` `/dev/tpm0` + `/dev/tpmrm0` RM 句柄自动回收、AndroidKeyStore 静态加密（匿名槽随 `docker rm` 销毁、具名槽保留）及热 checkpoint/restore（含 `--leave-running` 与跨容器多次恢复），见[虚拟 TPM 2.0](../subsystems/devices/tpm.md)。 |
| 宿主加速推理 | `InferenceService` 与 `split_inference{,_qnn,_neuropilot}`（含未安装 `split_inference` 显式报错）、原版 `tritonclient[grpc]` KServe v2 推理、通用 `dev.asl.Shm1` 零拷贝 `/dev/shm` 与防 `SIGBUS`、双容器隔离、模型仓保留与 LMK 重建；入口 `//tests/device -- inference`，见[宿主加速推理](../subsystems/inference/overview.md)。 |

## 宿主文件系统验收

decorfs 的协议见[存储布局、并发、Scrub 与实现](../subsystems/decorfs/internals.md)。

| 领域 | 必须覆盖 |
|---|---|
| 桶与 FD | 编号 000～255、独立进程哈希一致、同桶碰撞与去重；每实例最多 256 个按需桶 FD，Close 释放。 |
| 内核 / 本地锁 | API 29/36 目录 flags；真实多进程 SH/EX、第一读者退出仍持锁、最后读者与 SIGKILL 释放；同 FD 本地读者不提前解锁。 |
| 只读观察与加锁顺序 | 写者重叠时在 SH 下重读已提交数据；死写者奇数序号由下一次共享租约或 Quick Scrub 补偶；首次 l2s 转换先于桶锁，多桶按编号升序取锁。 |
| 首次转换与共享身份 | 与 unlink/rename/link/临时权限调整竞争（经 `l2sConverting`/`l2sConvertSeq` 协调）；不同容器、挂载路径、hardlink/bind 指向同 inode 时同桶同对象。 |
| 缓存与重验 | `Shared` 逐级核对外部变更；`Exclusive` 缓存正/负 dentry、元数据、dirents 与 xattr，并经 `attrEpoch` 感知跨挂载修改。 |
| 临时权限与数据句柄 | API 29/36 下 `O_PATH`/目录/已删除 FD/l2s 移动与 `dac` 撤销恢复；追加写单 inode 协调、`PWrite` 不改偏移、`F_SETFL` 切换、失败写不扩大小、FIFO/socket 不走定位 I/O。 |
| 属性表发布与原语义 | 跨实例扩容/压缩保留槽位、换代中断重开、后置文件能力可被写者清除；原生/模拟链接混用、rename 覆盖/exchange、最后模拟名删除后原 FD/mmap 生存。 |
| Scrub 与新建快路径 | Quick Scrub 与全量 Scrub 覆盖死租约补偶、残留 `m.new`/`dac` 恢复、孤儿清理、`links` 修复与桶表压缩；默认 `0:0` 无旧槽新建零 `flock`。 |
| 性能与原功能 | 真机记录名字吞吐、创建/删除、目录枚举、写入能力检查与 `Exclusive`/`Shared` VFS 延迟；保持原 FD 所有权、readonly、真实宿主错误与私有目录保护。 |

还须覆盖真实宿主 bind 与 App 域夹具。宿主属性定点测试显式授予操作所需 guest capabilities，不修改产品默认权限。原生 socket 测试须在 App UID 调试域及 App 数据目录执行（`shell_data_file` 的 SELinux 策略可能拒绝 `sock_file`），且不替代真实 Employee/App 域与原版 ELF 夹具测试。

## 性能

按[测量方法](performance.md)分层报告，另报告首次 Employee 出生、空闲 stub 命中、退出回收耗时及线程数、PSS 与 FD。seccomp 成本用开/关对照测量，覆盖热计算、futex、迁移与冷翻译。

## 限制

不做 72 小时稳定性验证；不支持的宿主页大小（如 64 KiB）与 TTY 降级不在验收范围内，遇到时如实报告；x64 单独建立验收集合，不转记 ARM64 成绩。

| 已知未定位问题 | 现象 |
|---|---|
| TCP 端点复用 | `socket_inet_loopback_isolated_test` 的 `TCPLinger2TimeoutAfterClose/ListenV4MappedAny_ConnectV4Any` 曾在独立复核中失败：关闭旧客户端、等待 6 秒、重绑原端口后，第二次 connect 返回 `ECONNREFUSED`（[原测试](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/linux/socket_inet_loopback_isolated.cc#L242)）。完整 baseline 未复现，根因未定位。 |
