# 目标交付清理清单

[计划](architecture-review.md) · [模块](module-layout.md) · [步骤](implementation-review.md)

**交付时下列旧源码、抽象与生成输出必须不存在。清单定义目标，不宣称实现已删除。卸载重装清空应用数据，不做迁移或兼容壳。**

| 必须删除 / 替换 | 目标 |
|---|---|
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
| 旧启动内存/命名残留目标文档、三层/两类管理链/isolated为主安全边界的正文 | [Worker目标](target-architecture.md)、[内存](memory-files.md)、[安全](executor-security.md)；旧文件直接删除，无日记/重定向页 |
| 新缓存协议的旧别名、独立CacheConfiguration/SandboxControl、配置FD/JSON、目录由Load夹带 | Ledger/CacheUpdated、Load/Store/Remove；统一ExecutorControl三方法 |
| godbus本地replace/fork、私有ReplyFinalizer/FD courier/pipe framing | 上游公开godbus/zbus API与标准UNIX_FD |
| 资源Prepare/Bundle、system-runtime宿主目录/bind、ROSETTA_X64LOADER_DIR/os.Open fallback、分散静态资源挂载/loader改名 | Resources → 内存/只读guest资源tmpfs，原树挂/sys/kernel/x64loader，绝无assets宿主副本 |
| /var/cache/x64loader的专用tmpfs/自动mkdir/权限绕行 | 普通rootfs路径，用户声明的OCI挂载按原行为 |
| 根overlay/COW/权限失败副本、Gofer元数据DB/RPC、LISAFS自定义协议、旧xattr_overlay/分散store | 原Gofer根 + Sentry可选树外file_inodes/file_xattrs；nil原逻辑、错误不写宿主 |
| SourcePage整页快照、1ms源码轮询、全量逐字比对、额外内核/MM通知/写入协调 | Box64默认等级的执行端局部核对与范围失效 |
| 产品逐调用计时、临时诊断API/全局登记、探针APK | 独立测量工具；最终产品只留必要机制 |

第三方上游本身的 isolated/worker/磁盘后端术语不删改；只清理产品接入和生成残留。JNA 为 UniFFI 保留，AndroidGoLab/ndk 的补充规则保留；不因删probe而删除正常原生能力。

检查覆盖手写源码、Room schema、AIDL/Parcelable、gomobile/UniFFI、KSP与merged manifest、APK依赖、脚本/UI/runsc和所有文档。无旧包兼容层、旧表复制、接口版本编号或应用目录迁移。审计/运行产物留在独立证据目录，不充当目标正文。
