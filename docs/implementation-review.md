# 实施顺序与检查点

[总 review](target-review.md) · [类型](aidl-types.md) · [清理](cleanup-files.md) · [验收](acceptance.md)

**review 后实施以下完整目标，结束时只有一套 Worker 架构。开发阶段不跑完整 baseline；最终卸载重装统一验收。**

```mermaid
flowchart LR
    C["契约 / Room / AIDL"] --> W["WorkerService / 角色 / 管理"]
    W --> L["认养 / 退出 / stub"]
    L --> M["直接 memfd / 清兼容"]
    M --> S["执行线程过滤"]
    S --> Q["质量 / 冷生成 / 清理"]
    Q --> F["卸载重装 / 冻结产物"]
    F --> A["差分 / 性能 / baseline"]
```

| 顺序 | 修改范围 | 必须通过的阶段检查 |
|---|---|---|
| 1 | workers模块/package；WorkerId/RoleKey与共同Launch/Connection；IWorker与角色AIDL；Factory参数KSerializer、Supervisor JSON出生快照/关系schema | 空库创建/重开与JSON参数恢复、FK、统一组件冲突、公共行/角色行原子创建与删除；不持久化Parcel，无旧类型适配 |
| 2 | WorkerService、Role/RoleFactory接口/RoleFactoryRegistry；Google AutoService注册Factory、ServiceLoader加载全部Factory；KSP普通组件生成 | 一进程固定角色；重复绑定返回原引用；不同launch拒绝；Factory枚举不装native，选定Role按需加载；无中央创建/参数/endpoint分派；manifest无isolated字段 |
| 3 | WorkerManager 共同生命周期、SupervisorCoordinator、ISentryHost、app/runsc/UI/测试 | 并发启动、资源不足、绑定失败、初始化失败、取消/晚到回调；Mutex不包Binder/I/O/等待；无嵌套runBlocking |
| 4 | 原重要绑定、同步释放所有者绑定、oneway IWorker停止、认养/BOOT_COUNT、退出回放、删除、idle上限/压力回收 | 新Supervisor接续原sentry及子实例；活/空闲executor保留；先解绑避免AUTO_CREATE重生，原实例死亡才复用组件；失去sentry全部回收 |
| 5 | Host直接memfd、Sentry引导参数简化；删除HostPlatform/MemoryFiles/probe、普通文件创建/扫描/锁 | API26/36普通Worker的Binder/SCM_RIGHTS共享映射、扩容、futex、tmpfs、fork、最终引用释放；错误不转磁盘 |
| 6 | Rust缓存payload恢复sealed memfd；Go缓存容量查询统一普通FD；去掉ASharedMemory/ashmem分支 | seal拒写/扩缩、零长度、范围/短读、pending/disk Load原FD、取消/断线、64轮FD不增长；Ledger/CacheUpdated契约不变 |
| 7 | runtime::sys::ExecutionFilter；执行线程初始化后的安装点与失败回收 | 选定策略成功安装或明确不启用后才返回TID；辅助/ART线程不受新增过滤；初始exec/clone/ptrace/跨PID拒绝与同PID回退验证；性能冲突削减规则 |
| 8 | Go角色路径/绑定、全部生成物与旧包/表/服务/文档清理；gVisor最小差分审计 | 冷构建无旧输出依赖；无降级源码/生成接口；pgalloc/memutil保留上游通用逻辑；qualityCheck零警告 |
| 9 | 实际产品路径、差分、资源/性能、失败项与全255 | 同一冻结安装产物；至少229 PASS、历史通过项零回退；最慢case与新增过滤性能成本明确报告 |

## 文件与依赖边界

| 位置 | 目标修改 |
|---|---|
| processes/、settings/Gradle/Manifest/imports/runsc | 改为 workers/ 和 com.github.rosetta.workers；重新生成，不保留旧包壳 |
| annotations / ksp | 删除 isolated 参数、解析、manifest输出和相关测试；保留普通Service子类/索引生成与冲突校验 |
| Worker角色层 | 各Role同名文件，真实Role带Context/参数；内部公开无参Factory标注AutoService，Arguments/Binder与私有实现在类内；不强制DB依赖 |
| core/pkg/system/{sentry,gofer} | 改为 core/pkg/roles/{sentry,gofer}；Go只理解角色/宿主代理，不理解Android槽位 |
| core/pkg/hosted/host/host.go | 删除平台代理、MemoryBackend状态、样本、目录/锁/清理函数；普通memfd创建原pgalloc对象，Host保留地址空间和连接职责 |
| core/bind、proxy、Sentry初始化/重连/state | 删除所有探测/后端参数与导出接口；重新gomobile生成 |
| a64shim runtime::sys | 一个完成后sealed的memfd payload实现；ExecutionFilter及原生调用留在允许的sys边界，不手写Go cgo |
| core/pkg/cache/file_size* | 普通FD容量检查共用实现，删除ashmem专用查询/测试，不改变Load逻辑长度 |
| 第三方 / 依赖 | 不fork godbus/NDK；仅移除不再使用的sharedmem/probe依赖；UniFFI需要的JNA保留 |
| 资源 / 元数据 | Resources、只读guest资源tmpfs、Sentry树外DB扩展和LISAFS原协议保留；不顺带改存储或协议 |

gVisor 接入单独提交，明确解释每个必要 diff。取消 memfd 降级不自动授权重写 systrap、启用真实 ptrace stub 或删除独立 Android/Linux 宿主兼容。若发现额外补丁只服务降级，逐项撤销并生成差分证据；不制造不存在的补丁清理成绩。

[统一宿主兼容](host-compatibility-framework.md)按总 review 契约实施：树内 hostcompat 收口 Android/Linux 同名调用，迁入现有兼容并删除分散门禁，接入 [openat2](openat2-compatibility-review.md)；保留原 raw 调用约束、I/O 优化与能力对象。按专题定点验证、独立提交和重新冻结顺序交付。

```mermaid
flowchart LR
    Native["源码/规则定点"] --> AMS["真实普通Worker产品路径"]
    AMS --> Failure["失败/取消/恢复/回收"]
    Failure --> Diff["完整CPU现场/信号/SMC差分"]
    Diff --> Perf["过滤、池、缓存、最慢case"]
    Perf --> Frozen["最终性能裁定策略 / 同一APK与库"]
    Frozen --> All["全255 / 固定600s Jobs2"]
```

部署卸载重装，从空数据开始；自动备份不恢复旧表/目录。不编写旧memfd临时目录或assets目录扫描、迁移、清理适配。统计不扩大超时、不跳子项；TTY/48TiB/实验功能按既定边界，x64另获授权。
