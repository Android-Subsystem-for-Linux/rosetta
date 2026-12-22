# 验收契约

[文档目录](../README.md) · [上游测试接入](upstream-tests.md) · [测试](overview.md) · [验收结果](../results/acceptance.md) · [术语表](../guide/glossary.md)

**一组改动完成后，用同一份安装产物验证 ARM64 gVisor baseline、相关定点功能和分层性能；涉及 x64 时另验证 Box64 官方测试集。** 普通 ARM64 优化不自动排入 x64 测试；开发过程中使用编译、单元测试和定点测试。本页只定义要验证什么，结果见[验收结果](../results/acceptance.md)。同一产物贯穿各项验证，单项成绩不能替代完整验收。

```mermaid
flowchart TB
    F["冻结产物与输入"] --> A["ARM64 全量回归"]
    F --> T["改动相关的定点验证"]
    F --> X["涉及 x64：官方测试"]
    A --> R["逐项零回退与覆盖核对"]
    T --> R
    X --> R
    R --> P["涉及性能：完整负载对照"]
```

## ARM64 baseline

| 项目 | 要求 |
|---|---|
| 输入 | 固定 release 的全部原版 arm64 ELF（数量见 [tests/upstream](../../tests/upstream/README.md)），不修改 ELF、子项或循环次数 |
| 设备 | API 36、4 KiB 页；arm64/API 29 另做兼容验证 |
| 参数 | Jobs2；超时、分片与隔离按固定上游 release 声明，覆盖全部子项与分片；见[时限规则](upstream-tests.md#超时口径) |
| 结果 | 以全量及同产物完整单跑的验收集合与上一轮逐 target、shard、GTest body 比较，所有原通过项零回退且没有覆盖缺口；参考目标/shard 已失败也保护其中的原通过 body。`bazel run //tests/device -- upstream-compare …` 强制要求 `--reference-run`，并按 `tests/upstream/reference/pass-sets.json` 检查历史目标集合；历史下限为 229 项通过 |
| 绑定 | `freeze.json` 记录 APK、测试 APK、runsc、ELF 指纹、dexopt 状态与设备环境 |

运行器核对分片配置、实际截止时间、原子项索引、单 Kernel 或逐 body 独立 Kernel、完整覆盖和原始退出码；旧的统一 600 秒记录不能通过验收。运行方法见 [tests/upstream](../../tests/upstream/README.md)。

## x64 验收

x64 验收使用与当前成品对应的 **Box64 官方测试集**，经现有 binfmt、APK assets API、Sentry 与执行端执行。测试输入、参数、所需库、环境变量及参考输出以固定上游提交为准；退出成功且 stdout 按上游规则匹配参考输出才通过。范围与运行方法见 [Box64 官方测试](x64-validation.md)，失败归属见 [x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)。

**gVisor 的 syscall 测试不作为 x64 验收标准，不纳入默认验收或自动队列。** 保留 `upstream --arch x86_64` 的主动诊断能力，已有结果只作诊断资料，不要求达到 ARM64 的通过率、通过集合或 229 项下限，入口见 [x64 诊断](upstream-tests.md#x64-诊断)。每份新产物仍须满足 ARM64 零回退。原生 DBT 探针和性能报告独立记录，不折算为 Box64 测试通过。

## 定点验证清单

改动涉及哪个领域，就覆盖对应的检查：

| 领域 | 必须覆盖 |
|---|---|
| Employee / KSP | 512 组件池、ID/Launch/Manager/Service 的完整链路；所有工种使用普通应用 UID；merged manifest 没有 isolated 字段；不同工种争抢同一槽位时原子互斥 |
| 工种 | 一个进程一个固定工种；重复绑定返回原引用；不同 launch 被拒绝；Boss 不加载 Go/Rust；新工种只加 Trade 与 Factory 即可被发现、启动、停止、恢复 |
| 生命周期 | 并发启动、初始化失败、取消、晚到回调与超时；Binder 确认死亡后才释放组件；Boss 更替后的认养；失去 sentry 时级联回收；停止期间保持重要绑定，原 Binder 死亡后解绑，无 AMS 替代进程 |
| 空闲 stub | 只在本 sentry 复用，按自适应目标 `ceil(peak / 2)`（下限 1、上限 8，45 s / 90 s 空闲回收）保留并按原 Employee ID/Binder 复用；超出目标归还时立即退役；借出与归还不写 Room、不调 Binder |
| 宿主 DevTools / Provider | API 29 / API 36 shell 冷启动（gRPC `StartBoss` 拉起 FGS）、`:boss` 共享绑定与死绑定重绑、迟到回调、初始化失败；业务 `Start` 首次发送前后断线边界；非法引导/Start、token、专用 reverse 回收、并发 CLI；空参数/EOF、二进制 stdio、背压、退出排空、断连取消 |
| 原生参数与异步边界 | 集合与引导消息使用同源 Protobuf；`framework/binder`（`BinderReplyRouter` / `TX_CANCEL`） / `gobind`（JNA + 双向 `context.Context` ↔ `suspend` + `AppGlobals.cleaner`） / Tokio UniFFI 取消穿透与 FD 零泄漏；FD 缺项、重复或部分交接失败时全部回收 |
| 协程 / Room | `lifecycleScope` 为根；EmployeeManager 共用父 Job；锁内没有 Binder、I/O 或等待；阻塞 Binder RPC 走 `@BinderService` `suspend fun`，不占 Binder 线程 |
| memfd | 跨 Employee 共享映射的写回、扩缩、futex、fork 与回收；创建失败直接报错 |
| 执行端信号 | API 29 / API 36 的 Binder FD 交接；目标线程自绑定、进程强杀绑定；写满合并后恢复、并发关闭、PID/TID 复用、绑定线程退出后强杀；见[信号端点契约](../subsystems/ipc/executor-channel.md#执行端信号-pipe) |
| 进程显示名 | ARM64/x64 的 fork、成功/失败 exec、leader PR_SET_NAME 与 procfs comm 写入；普通线程、vfork/CLONE_VM 不夺取代表名；idle/同 PID 复用、恢复与 Boss 认养。真机比较 host comm/cmdline 与原 AMS 组件身份 |
| executor 最终退役 | 先撤销原实例的终止端点，再等原 Binder 死亡，最后回收共享分配；真实重要绑定、关闭/压力、失败引导、空闲复用及管理停止回归见[退役契约](../subsystems/process/lifecycle.md#空闲-executor-复用池) |
| seccomp | 选定策略安装成功后才发布 TID；复用不叠加；ART/Binder 与辅助线程不安装；实际规则与拒绝行为记录在报告里 |
| DBT 缓存 | 格式、预算与崩溃处理只由[持久缓存的文件](../subsystems/execution/cache-and-coherence.md#持久缓存的文件)定义。shim 库测试 `runtime::cache::` 验证跨实例可见、半个索引项截断、两代轮换与上一代命中的前移、坏包按未命中处理、目录不可用与清空后重建、按相对身份重定位。APK 验证跨 executor 和容器复用、`code_cache` 清理后持久包可读。进程退出后只复用已提交的完整包 |
| 映射 FD | 同数字 RO→RW、同 inode 不同权限、DBT 别名、失败的 mmap、`MAP_FIXED` 与部分 unmap、闲置淘汰后重新交付 |
| DBT / `platform/asl` | 完整 GPR/Q/NZCV/FPCR/TLS 与故障 PC；ART/Go/信号共存；独占语义、W^X、I-cache、自修改代码、迁移、中断与回收；`contracts/abi/go/hosted` 亲和门铃与映射顺序单源一致 |
| 宿主兼容 | statx/membarrier/零 flags I/O 回退在 API 29 与 36 的实际路径；TTY 保留真实错误 |
| 宿主文件系统 | [完整 decorfs 验收](#宿主文件系统验收) |
| 运行期资产 | APK assets API 与同源 embed 分别验证。Sentry 可枚举完整资源目录，容器中 `/mnt/asl` 与源资源根共享 inode，资源保持只读。见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| 图形、桌面与视频编解码 | Tier 1 `ASurfaceControl` HWC `DEVICE` 直出与 Tier 2 `NativeEglPresenter` 降级对比、三大原生桌面与前台显示客户端层（`runtime/display/{kotlin,rust}/client`）、2D/3D/Vulkan 渲染、`CodecTrade` `/dev/video32` 解码与 `/dev/video33` 编码及 VA-API 零拷贝、空闲零 VSYNC 唤醒与 60 s 空闲退出自愈，见[显示架构](../subsystems/display/architecture.md)、[硬件视频编解码](../subsystems/media/codec.md)与[图形与桌面渲染实测](../results/graphics-and-desktop.md) |
| 摄像头与音频 | `CameraTrade` 静态零开镜列举、`/dev/video0..N` 确定性 CPU/HW 选路与 `camera` FGS 租约（停流 0 ms 熄灯）；按需单例 `AudioTrade` 空闲零唤醒、`asl_output` AAudio MMAP Exclusive/Fast Track 与多流混音、`asl_input` 麦克风权限实时门禁与 `microphone` FGS 租约（停录 0 ms 熄灯、不干涉 `asl_output.monitor`），见[摄像头](../subsystems/media/camera.md)、[音频](../subsystems/media/audio.md)与[音频实测](../results/audio.md) |
| 蓝牙与虚拟 TPM 2.0 | `BluetoothTrade` 按需单例拉起/回收、多容器 `ScanArbiter` 限频、BLE GATT / RFCOMM / L2CAP CoC 与 `neverForLocation` 权限刷新；`TpmTrade` `/dev/tpm0` + `/dev/tpmrm0` RM 句柄自动回收、AndroidKeyStore 静态加密（匿名槽随 `docker rm` 销毁、具名槽保留）及热 checkpoint/restore（含 `--leave-running` 与跨容器多次恢复），见[虚拟蓝牙](../subsystems/devices/bluetooth.md)与[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |

独立的原生测试不能代替真实的 AMS/OCI 链路。

## 宿主文件系统验收

decorfs 的协议见[存储布局、并发、Scrub 与实现](../subsystems/decorfs/internals.md)。

| 领域 | 必须覆盖 |
|---|---|
| 桶与 FD | 编号 000～255、独立进程哈希一致、同桶碰撞与同桶去重；每实例最多 256 个按需桶 FD，Close 释放 |
| 内核/本地锁 | API29/API36 目录指定 flags；真实多进程 SH/EX、第一读者退出仍持锁、最后读者及 SIGKILL 释放；同一 FD 本地读者不提前解锁 |
| 只读观察 | 与另一实例的写者重叠时在 SH 下重读并读到其提交；写者死在 EX 内留下的奇数序号由下一次共享租约或 Quick Scrub 补齐 |
| 加锁顺序 | 首次 l2s 转换先于桶锁，多桶按编号升序取得 |
| 首次转换 | 与普通 unlink/rename、另一次 link、临时权限调整竞争；通过 `l2sConverting`/`l2sConvertSeq` 协调无锁删除与改名 |
| 共享身份 | 不同容器、不同挂载路径、hardlink/bind/固定 FD 指向同 inode 时同桶同对象；没有根归属 |
| 缓存与重验 | `Shared` 挂载逐级核对外部变更；`Exclusive` 挂载缓存正/负 dentry、元数据、dirents 与 xattr，并经 `attrEpoch` 感知跨挂载/跨容器修改 |
| 临时权限 | API29/API36 上的 O_PATH、目录、已删除的 FD、l2s 移动、撤回与并发；`dac` 撤销记录由 Quick Scrub 恢复 |
| 数据句柄 | 追加写对齐单 inode 协调语义，PWrite 不移动 guest 描述偏移，F_SETFL 切换追加；失败写入不扩大观察到的文件大小；FIFO/socket 的连续传输不使用定位 I/O |
| 属性表发布 | 跨实例扩容与压缩保留已有槽，换代中断后按当前路径重开，显式同步作用于当前代；另一实例后置设置的文件能力可被写入者清除 |
| 原语义 | 原生/模拟链接混用、rename 覆盖与 exchange、最后模拟名字删除、原 FD/mmap 及真实硬链接继续生存 |
| Quick Scrub 与全量 Scrub | 死租约补偶、残留 `m.new` 与 `dac` 恢复、卡死 `l2sConverting` 清理、孤儿 l2s 承载对象删除、漂移/缺失 `links` 修复、死槽剪枝、能力计数重算与桶表压缩 |
| 新建与属性 | 默认 `0:0` 无旧槽路径零 `flock`；存在旧槽或非默认 owner 时在子桶 EX 内重置并写入 |
| 原功能 | 原 FD 所有权、readonly、真实宿主错误、私有目录保护、所有权/xattr/capability、普通数据路径 |
| 性能 | 真机记录名字吞吐、创建/删除、目录枚举、写入能力检查与 `Exclusive`/`Shared` VFS 延迟及采样条件 |

还要覆盖真实宿主 bind 与 App 域夹具。宿主属性定点测试显式配置操作所需的 guest capabilities；UID 0 不等于已经拥有 CAP_CHOWN，测试夹具授予必要能力，不借验证修改产品默认权限。

decorfs 原生 socket 测试在 App UID 的 run-as 调试环境及 App 数据目录执行；shell_data_file 的 SELinux 策略可能拒绝创建 sock_file，不能据此判断产品能力。原生调试域验证不替代真实 Employee/App 域测试；宿主 UDS 还须经原版 ELF 与 App 夹具验证。

## 性能

按[测量方法](performance.md)分层报告；另报告首次 Employee 出生、空闲 stub 命中、退出回收各自的耗时，以及线程数、PSS 与 FD。seccomp 的成本用开/关对照测量，覆盖热计算、futex、迁移与冷翻译；零 syscall 的热循环测不出过滤成本。

## 限制

不做 72 小时稳定性验证。未支持的页大小和 TTY 降级不在验收范围内，遇到时如实报告。x64 单独建立验收集合，不转记 ARM64 成绩。

| 已知未定位问题 | 现象 |
|---|---|
| TCP 端点复用 | `socket_inet_loopback_isolated_test` 的 `TCPLinger2TimeoutAfterClose/ListenV4MappedAny_ConnectV4Any` 曾在独立复核中失败：关闭旧客户端、等待 6 秒、重绑原端口后，第二次 connect 返回 `ECONNREFUSED`（[原测试](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/linux/socket_inet_loopback_isolated.cc#L242)）。完整 baseline 未复现，根因未定位 |
