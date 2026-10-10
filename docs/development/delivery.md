# 开发、交付与清理

[文档目录](../README.md)

架构变更先通过[统一架构入口](../architecture/overview.md)完成 review。部署卸载重装、从空数据创建，不做数据迁移、旧接口/旧表适配或应用目录启动清理。接口、schema 与行为以各专题为准。

```mermaid
flowchart LR
    Contract["契约 / 架构 review"] --> Implement["实现 / 编译 / 定点"]
    Implement --> Quality["质量门 / 冷生成 / 清理"]
    Quality --> Freeze["卸载重装 / 冻结实际产物"]
    Freeze --> Verify["真实 Worker / 差分 / 性能"]
    Verify --> Baseline["失败项 / 完整255"]
```

| 阶段 | 交付检查 |
|---|---|
| 契约 | [RoleFactory](../workers/roles.md)、[AIDL](../ipc/binder.md)、[出生记录](../storage/database.md#worker-出生记录)保持类型明确；未知资源或宿主信息缺口先裁定 |
| 公共生命周期 | [管理链](../workers/management.md)与[恢复/回收](../workers/lifecycle.md)覆盖并发、绑定失败、取消、晚到回调和死亡；仅确认原实例终结后释放组件 |
| 原生接入 | [直接 memfd](../runtime/memory.md)、[线程过滤](../architecture/security.md)、[原协议](../dbt/systrap.md)按所有权与失败路径检查；过滤安装失败返回真实错误 |
| CLI / 绑定 | [RunscEdge gRPC](../ipc/runsc-grpc.md)、[直接类型与批量 PB](../ipc/native-bindings.md)；协议源只在顶层 proto，OCI/数据库 JSON 保留；[具体实施范围](protobuf.md) |
| 宿主与元数据 | [hostcompat](../compatibility/host.md)集中兼容；[可选元数据钩子](../storage/metadata/extension.md)保留 nil 上游路径和真实 I/O 错误 |
| 构建与清理 | 重新生成 Proto/gRPC、Room/AIDL/gomobile/UniFFI/KSP/manifest；KSP 保留原 manifest.out 生成链，SPI 使用标准 AutoService/kapt 打包；冷构建不依赖旧输出；[qualityCheck](quality.md)零手写源码与 Gradle 编译警告 |
| 最终验证 | 绑定确切源码/APK/库/ELF、系统和原始输入，执行[验收](validation.md)；至少229/255、历史原231与上一冻结通过集合逐项对照 |

开发阶段允许编译与定点诊断，完整 baseline 在整体改造完成后统一运行。gVisor 最小接入单独提交，区分必要 AMS/DBT 接缝、元数据钩子与宿主兼容；不因普通 UID 或 memfd 重构扩展上游协议。原生效果保留在既定 Rust 边界，Go mobile 已有 API 沿用上游，AndroidGoLab/ndk 只补充缺失 NDK 能力。

## 原生发布构建

| 产物 | Debug | Release |
|---|---|---|
| gomobile libgojni.so | 保留调试信息 | Go linker 使用 `-s -w`，不携带 DWARF 调试信息和普通符号表 |
| a64shim liba64shim.so / 静态库 | Cargo dev，保留调试信息 | Cargo release，`debug = 0`、`strip = "debuginfo"`；静态库交付时由 NDK `strip --strip-debug` 清除预编译依赖的调试段；普通符号表保留 |

Go 两种变体均使用 arm64、API 26、rosetta_mobile_assets 和 16KiB ELF 对齐。a64shim 继续由 CMake/Corrosion 按 Android 变体选择 Cargo dev/release；AGP 的 RelWithDebInfo 名称不改变上述 Rust release 配置。JNI 导出、Go 运行时栈回溯数据及 UniFFI 元数据属于运行/绑定所需内容，正常保留。consumer ProGuard 继续从 gomobile AAR 提取，JNA 保留其官方建议的 consumer 规则。

## 清理检查

交付检查覆盖手写源码、schema、AIDL/Parcelable、gomobile/UniFFI、KSP/merged manifest、APK依赖、app/runsc/脚本/测试和文档。以下产品机制与生成残留不得存在：

| 必须删除 / 替换 | 目标 |
|---|---|
| runsc 自定义帧常量/读写/NUL argv；独立 RunscEdgeService/Gateway 或旧 spawn/registry 协议 | 当前 Supervisor 内 RunscEdge + CLI 的 RunscEdge.Attach 双向 gRPC，不恢复旧管理链 |
| Boot JSON 外壳、State JSON、临时 exec Process JSON、挂载 JSON/MountSpec/MountResult、ExecutorUsage JSON | Boot/State 直接类型；集合单源 PB，MountDelivery 使用原 PB 对象 + PFD；保留 OCI/DB/CLI 展示 JSON |
| Go ExecutorConfig、Kotlin Bootstrap/Ready 镜像字段、UniFFI 同字段 record、逐字段配置转换/就绪 getter | 同源 ExecutorBootstrap/ExecutorReady，Go/JVM/Rust 生成；Binder 只包装原 PB 对象与真实 FD |
| processes/、com.github.rosetta.processes；旧settings/Gradle/import/Manifest/runsc引用和构建输出 | workers/、com.github.rosetta.workers；冷生成 |
| SystemService/SandboxService、SystemManager/SandboxManager、两组ServiceGroup | 一个WorkerService/WorkerManager/WorkerServiceGroup，统一普通组件池 |
| SystemId/SandboxId、SystemLaunch/SandboxLaunch、SystemRole/SandboxRole、SystemInfo/SandboxInfo | WorkerId/WorkerLaunch、类型明确的角色/endpoint和WorkerInfo |
| systems/sandboxes/probes表、两类DAO/实体/schema与listSystems/listSandboxes/stopSystem/stopSandbox | Supervisor的workers/出生快照与容器关系；Role无存储要求，统一枚举和停止 |
| annotations RosettaProcess.isolated、KSP解析/ProcessGroup字段/isolatedProcess输出、isolated测试和生成manifest | count/name普通Service生成；无isolated相关能力 |
| Sandbox ProbeRole、IProbe、MemoryProbeService/IMemoryProbe遗留、启动/取消/复用probe操作 | 产品没有probe角色或探测服务 |
| HostPlatform/IHostPlatform、HostPlatformProxy、resolveMemoryBackend、所有Binder/gomobile代理 | Sentry直接创建memfd；无平台选择RPC |
| MemoryFiles.kt、MemoryFilesTest/HostPlatformTest及仅测试旧降级的夹具/组件 | 真实普通Worker共享memfd与失败回收测试 |
| MemoryBackend、backendKnown/diskBacked、memoryRoot/memoryLock；SentryBootstrap/State/JSON/导出中的后端字段 | 一个固定memfd路径；没有后端标志或兼容类型 |
| Host.backingFile磁盘分支、namedBackingFile/cleanMemoryResiduals/anonymousFileUnsupported、O_TMPFILE/CreateTemp/unlink/flock/启动扫描 | 原memfd + pgalloc；没有专用临时目录/锁/清理器 |
| 只为memfd降级添加的gVisor接入和状态生成物 | 逐项撤销；原pgalloc/memutil通用实现和独立Android兼容保留 |
| Rust SharedMemory.create/set_prot缓存payload、Go ASharedMemory_getSize/create/setProt/ashmem专用实现与测试 | sealed memfd payload；普通FD容量查询；Load仍返回offset/length |
| core/pkg/system/{sentry,gofer}命名与对应生成引用 | core/pkg/roles/{sentry,gofer}；原角色对象，不恢复Go Worker管理模型 |
| IWorkerRegistry、自注册、WorkerLease、万能execute/JSON命令、旧parent_worker_id/process_kind/request_id配置袋 | Supervisor固定出生值快照、IWorker共同生命周期、Role自己的类型明确业务 |
| WorkerRoles创建when、WorkerKind中央枚举、sealed角色Launch/Endpoint联合、数据库按角色恢复的when、手写SPI名单 | RoleFactory接口/RoleFactoryRegistry/真实Role，AutoService注册Factory；删Role.Runtime中间层；Supervisor通用出生快照，业务DB可选 |
| prepared/cancel、跨容器/跨角色复用活进程、全部原生库预加载 | 一个固定角色；原stub仅在本sentry复用 |
| 旧启动内存/命名残留目标文档、三层/两类管理链/isolated为主安全边界的正文 | [Worker目标](../architecture/overview.md)、[内存](../runtime/memory.md)、[安全](../architecture/security.md)；旧文件直接删除，无日记/重定向页 |
| 新缓存协议的旧别名、独立CacheConfiguration/SandboxControl、配置FD/JSON、目录由Load夹带 | Ledger/CachesUpdated、Load/Store/Remove；统一ExecutorControl的Tgkill/CachesUpdated/FilesUpdated |
| godbus本地replace/fork、私有ReplyFinalizer/FD courier/pipe framing | 上游公开godbus/zbus API与标准UNIX_FD |
| 资源Prepare/Bundle、system-runtime宿主目录/bind、ROSETTA_X64LOADER_DIR/os.Open fallback、分散静态资源挂载/loader改名 | Resources → 内存/只读guest资源tmpfs，原树挂/sys/kernel/x64loader，绝无assets宿主副本 |
| /var/cache/x64loader的专用tmpfs/自动mkdir/权限绕行 | 普通rootfs路径，用户声明的OCI挂载按原行为 |
| 根overlay/COW/权限失败副本、Gofer元数据DB/RPC、LISAFS自定义协议、旧xattr_overlay/分散store | 原Gofer根 + Sentry可选树外file_inodes/file_xattrs；nil原逻辑、错误不写宿主 |
| SourcePage整页快照、1ms源码轮询、全量逐字比对、额外内核/MM通知/写入协调 | Box64默认等级的执行端局部核对与范围失效 |
| 产品逐调用计时、临时诊断API/全局登记、探针APK | 独立测量工具；最终产品只留必要机制 |

第三方上游本身的 isolated/worker/磁盘后端术语不删改；只清理产品接入和生成残留。JNA 为 UniFFI 保留，AndroidGoLab/ndk 的补充规则保留；不因删probe而删除正常原生能力。

禁止的资源副本包括 Prepare/Bundle、Sentry.Boot 解包调用、system-runtime 目录/bind 与环境变量目录 fallback；Introspection XML 只有一份独立资源。sysmsg 的生成执行代码保持上游形态，不纳入 Resources 改造。不编写旧 assets 或 memfd 目录迁移/扫描/启动清理。

审计与运行结果放在独立证据目录，产品文档只维护目标契约，不保存阶段日记、旧版重定向页或未完成状态记录。TTY、48TiB MapFixed、关闭的实验功能与 x64 授权遵循[架构边界](../architecture/overview.md)。

缓存/映射优化的修改与清理范围见[专项方案](slow-cases.md#具体修改范围)：删除每连接全表基线、DeliverMappingFd/待用槽和inode合并实际FD，保留缓存自己的Feed/Ledger及内容别名语义；两业务不强行共用状态机。空闲 stub 上限为4；定点通过后冻结新产物，重跑失败项与完整baseline。
