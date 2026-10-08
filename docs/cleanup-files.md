# 必须删除与替换的清单

[review](architecture-review.md) · [模块](module-layout.md) · [交付](implementation-review.md)

**下面是实施完成时必须不存在的源码路径/抽象，不是已经删除的声明。没有兼容过渡或数据迁移。旧 APK 解包产生的应用数据通过卸载重装移除，不编写目录迁移、扫描、启动清理或兼容复用逻辑。**

| 删除/替换范围 | 目标 |
|---|---|
| workers 表、WorkerRow、统一 Ledger、parent_worker_id/process_kind/request_id/host_binding 字段 | [两类进程与角色记录](process-records.md)、SystemDao/SandboxDao |
| WorkerBindings、bindWorkerLocal/killWorker/markWorker*/stopContainerWorkers 等通用管理方法 | SystemManager/SandboxManager；SupervisorCoordinator 跨家族编排 |
| SpawnParams/RoleConfig 全角色联合、WorkerIdentity/WorkerInfo/WorkerLease 及AIDL生成物 | 分类型启动/ID/Info、SentryDescription/GoferDescription、GoferBinding/ExecutorBinding/ExecutorSnapshot |
| listWorkers/killWorker、通用 childBindings/releaseChild、混合 endpoint 集合 | listSystems/listSandboxes、分类型停止/子引用/释放 |
| AddressSpaceInfo/GoferInfo/AttachResult、资源引导中的重复身份与出生参数 | GoferBinding/ExecutorBinding/ExecutorReady与角色专属Bootstrap，原共享布局不变 |
| workers/ 与 com.github.rosetta.workers、core/pkg/workers/、bind/workers_android_arm64.go | [目标模块布局](module-layout.md)，Go角色对象改名并重新生成绑定 |
| 对旧路径的Gradle/Manifest/KSP/app/runsc/脚本/测试引用、旧构建输出 | 一次整体替换；无别名/桥接/旧包壳 |
| IWorkerRegistry、registerSystem/registerSandbox、自注册 | Supervisor 权威启动记录与实际绑定 |
| 默认 guest 人为子 user namespace、boot.mapEntries、Android ID 的 SetUIDMap/SetGIDMap、额外子 ns inode 初始化、100000/65536 人为区间 | 按已批准的 [身份扩展计划](guest-identity-review.md)使用虚拟初始域与 Sentry 的 guest 元数据扩展；guest 自己 clone/unshare 的原虚拟子 namespace 实现保留 |
| ISystem/ISandbox 通用包装、无类型 role()、活进程身份重设 | Service直接返回固定角色的专用endpoint |
| MemoryProbeService/Manifest/专用组件路径、IMemoryProbe、per-sentry probe Client/集合 | Sandbox ProbeRole/IProbe；全局一次操作，sandboxes/probes |
| prepared/cancel、executor/probe混载或跨容器池、提前装载全部原生库 | 固定角色、单次attach、原池与按需原生装载 |
| core/pkg/supervisor、Supervisor Go导出、purgeNativeCache回流 | Kotlin/Room与死亡后的生命周期清理 |
| core/third_party/godbus、本地replace、ReplyFinalizer、godbus-local-patch.md | 上游godbus标准回复与FD所有权 |
| 新增 GetFileMetadata/UpdateFileMetadata/GetFileXattr/SetFileXattr/RemoveFileXattr、LISAFS 自定义模型与生成物、Gofer DB/元数据 Provider、GoferBootstrap/initialize | 上游协议与原文件服务；Sentry 的可选树外元数据扩展 |
| 分散的 FileIDMapper、XattrProvider 存储、xattr_overlay/独立 ACL 表、宿主 xattr fallback/真实元数据写入路径、过期拆分 review 文档 | [Sentry 树外元数据扩展与同库 schema](file-metadata-storage.md)，无旧接口、双写或迁移；tmpfs 继续原 VFS |
| core/pkg/cache/server.go 的 IntrospectionXML 内联拼接、docs 内手工维护的配置副本 | [唯一 Go mobile assets XML](assets-layout.md)，运行时经 assets API 读取到内存 |
| 业务层直接调用 assets API/embed.FS、选择后端的分支、分散的资源路径/加载辅助逻辑 | 统一 Resources 抽象，由 ResourceManager 管理后端；解析与业务缓存仍在消费类 |
| 其他内联 Go 的 XML/文本配置资源及运行时宿主资源 fallback | 独立 assets 文件；逐项核对，原 systrap 生成执行代码保留上游形态，不纳入本轮资源改造 |
| systemruntime/runtime_arm64.go 的 Prepare/Bundle、宿主解包辅助逻辑及 Sentry.Boot 调用 | assets API 运行时读取，资源在独立 guest tmpfs 装载并只读发布 |
| 分散的资源挂载、loader 重命名、运行时 ld 别名、旧 ELF/binfmt/库搜索路径 | assets 原树单点挂载 /sys/kernel/x64loader，box64 与真实 glibc 文件名保持原样；只在 guest sysfs 内准备节点 |
| /var/cache/x64loader 的自动 tmpfs、mkdir/权限设置与保留挂载检查 | 普通 rootfs 路径；缓存持久性与权限遵循底层 rootfs/用户声明的 OCI 挂载 |
| <dataDir>/files/system-runtime、.system-runtime-*、loader/lib/licenses 的只读宿主 bind 与相关源项 | 无宿主载荷副本；只在 guest VFS 挂载内存资源节点 |
| ROSETTA_X64LOADER_DIR → os.Open、adb push 真实 loader 载荷目录、Prepare 测试及宿主资源目录预期 | 删除目录入口，保留 standalone 测试并使用同源 go:embed；APK assets API 另行验证 |
| 文档中“assets 解包到应用目录”“系统资源只读宿主绑定”等供给描述 | [assets-only 资源契约](runtime-assets.md)，不得以测试/临时/unlink 自动豁免 |
| rootfs.go 中根 overlay/tmpfs 上层、root 复制写入/副本回退、依赖上层的启动写入和旧测试预期 | rootfs 直接 Gofer；[assets API → 内存 blob/独立 guest 资源 tmpfs](runtime-assets.md)，装载后只读；独立 tmpfs 与 synthetic mountpoint 沿上游，宿主拒绝则失败 |
| 旧 Cache2、旧 Snapshot/Changed 订阅接口、旧 Binder/JNA 缓存、guest 缓存目录 | native D-Bus Ledger/CacheUpdated 配置同步、Load/Store 内容与辅助 Remove；保留完整账本回复与增量推送的必要次序 |
| 全量JSON checkpoint、格式编号、同步落盘、Load复制临时文件 | 不可变多块包、共享DB元数据、后台落盘与原FD |
| 独立 CacheConfiguration 对象/接口方案、旧 SandboxControl 名称/路径 | 统一 ExecutorControl 对象与接口；Tgkill、DeliverMappingFd、CacheUpdated 共用一个控制客户端，无别名 |
| 独立fdcourier、pipe降级、单字节标记、第三个引导FD | 已有native D-Bus与原mmap顺序 |
| SourcePage整页快照、全量逐字比较、1ms观察线程、额外内核/MM通知或写入协调 | Box64等级局部一致性与执行端范围失效 |
| 产品逐调用计时、全局诊断登记/转储 | 独立测量工具；产品仅保留必要执行机制 |
| cache-redesign-review.md、worker-lifecycle.md、host-tty-compatibility.md、重复cleanup-audit.md、过时systrap-upstream.diff及旧链接 | 单一目标目录；历史源码diff仅作审计产物 |

完整检查包含源码、schema、生成接口、APK/Manifest、脚本和全部产品文档。第三方原版源码与必要运行证据保留；systrap差分按 [审计规范](systrap-audit.md) 随实际交付生成，不作为目标正文。
