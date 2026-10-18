# 隔离测试的执行边界

[验收结果](validation.md) · [测试接入](upstream-tests.md) · [Mac CLI](../ipc/runsc-grpc.md)

**隔离测试由 Android 测试运行器复用公开 AIDL；每个子项仍创建全新的容器和 Kernel。Mac CLI 单独验证启动、协议、stdio 和取消。** 这样把反复启动 shell 命令的成本与 guest 的 syscall 正确性分开。

## 为什么需要分层

每个隔离子项都需要创建新 Kernel。重复启动外部 shell JVM 的成本会累计消耗目标预算，因此隔离目标复用一次 instrumentation 内的公开 AIDL 连接；Mac CLI 的功能与启动成本独立验证。

同一 debug 产物的 API36 模拟器启动诊断：

| 当前绝对成本 | 中位数 | 方法 |
|---|---:|---|
| 完整 `runsc list` | 1.05秒 | 8次暖管理连接，无 guest 执行 |
| 其中的 `content call` | 0.96秒 | 在真实 CLI 的 ADB 调用边界计时；包含在上一行中 |
| `content call` 立即拒绝非法端口 | 0.96秒 | 5次；不建立会话，不创建容器 |
| 普通 `adb shell true` | 18毫秒 | 5次 |
| 暖 `am start-foreground-service` | 27毫秒 | 5次，原 Service 保持存活 |

设备的 `/system/bin/content` 调用 `app_process` 启动 Java 命令进程；普通 `am` 则转给原生 `cmd activity`。暖 Binder 不能免除每次 shell content 的 ART 启动。这个成本属于 CLI 引导层，不能归到 DBT 或 guest syscall。

这些数据只用于定位模拟器的测试预算问题，**不是手机性能结论**。输入与产物见[复现附录](measurements.json)。

## 执行结构

```mermaid
flowchart TB
    R["Mac 上游运行器<br/>固定 ELF / OCI / 子项清单"] --> A["一次 Android instrumentation"]
    A --> T["隔离测试运行器<br/>公开 AIDL / 最多两个活动 Kernel"]
    T --> S["Supervisor"]
    S --> K["每子项新容器、新 Kernel<br/>同上游 shard 的子项共用时限"]
    K --> O["原始 stdout / stderr / 退出码<br/>完整覆盖与冻结结果"]
    R --> C["普通目标：Mac CLI 原执行链"]
    V["独立 CLI 验证"] --> P["content / gRPC / AIDL<br/>冷暖启动、并发、stdio、取消与故障"]
```

| 验证对象 | 入口与约束 |
|---|---|
| 上游声明隔离的目标 | `cgroup_test`、`proc_isolated_test`、`socket_inet_loopback_isolated_test`；按原声明每子项新Kernel，Jobs2 |
| 外部宿主夹具 | 原 PTY/UDS/FIFO 测试继续在 App 域运行，复用同一份通用 guest 执行逻辑 |
| 其余上游目标 | 继续由Mac CLI执行；全部分片数来自固定release配置 |
| Mac CLI | API26/API36 原产品集成测试；增加连续命令验证，单独报告启动成本 |

验收按[上游超时口径](upstream-tests.md#超时口径)为每次目标/分片执行设置时限；同 shard 内包含每个 Kernel 的创建、运行、输出和删除，不为单个子项重新计时。预算由Mac运行器解析上游后随测试输入传入，Android不另设默认时限。每个分片获得许可时开始计时，同分片内顺序创建和运行隔离子项。

隔离目标使用这一验收入口，**不证明 CLI 启动已经变快**。CLI 的实际启动成本继续单独保留；每份结果都绑定实际入口和冻结产物，定点通过不能替代完整验收。

## 实现边界

| 文件范围 | 职责 |
|---|---|
| App 的 Android 测试代码 | UpstreamTarget管理分片许可、截止时间与覆盖；UpstreamGuest统一执行和回收，宿主夹具与隔离运行器复用公开AIDL、退出监听与输出管道 |
| `tests/upstream/case_config.py` 与测试 | 统一选择测试入口、传递既有 OCI、冻结输入、汇总原始结果；保持固定隔离与分片规则 |
| 相关文档 | 同步实际执行图、计时边界和验收结果 |

当前运行器使用协程和两个分片许可；每个分片单独启动上游预算，包含清单复核、创建、执行和收尾，取消会关闭本次 FD、删除本次容器并等待收尾。沿用既有OCI输入与公开AIDL。运行器仅存在于测试APK，生产的Go/Rust绑定、RPC、FGS、Worker和构建机制保持原设计。

CLI超时先发SIGTERM，给现有清理路径一个有界收尾机会，再在确实不退出时SIGKILL；结果仍记超时，收尾时间不能改为测试通过。SIGKILL不能执行CLI的finally，不能保证自动移除adbd中的reverse；回收仅作用于本次拥有的映射，不使用remove-all。

外部夹具和隔离阶段先完成，再启动 CLI 阶段；运行中的容器之间不插入 instrumentation。原始 ELF、参数、子项、跳过规则和参考输出保持上游。

测试绑定Supervisor前，按App正常入口显式启动既定前台服务，再以普通绑定取得公开AIDL。服务的started生命周期覆盖不同测试类之间的解绑与重绑，避免仅靠自动绑定创建的服务在前一类结束时销毁。测试结束释放自己的绑定，前台服务仍沿用产品生命周期；不改变Worker启动方式或系统后台策略。

## 日志与验证

每次执行记录独立容器ID及创建、start调用、等待退出、删除、输出排空的时间。等待退出包含系统调用与调度，不能当作纯DBT执行耗时。宿主汇总同时核对独立ID、并发峰值、原始ELF与完整子项覆盖。


1. 原完整隔离目标166项、cgroup目标与外部夹具定点验证；检查Jobs2、独立Kernel、截止时间与FD/容器回收。
2. API26/API36复验既有CLI集成与连续命令；其启动成本不计作DBT性能改善。
3. 完整 `qualityCheck`，冻结测试APK、产品APK、CLI与输入。
4. 重跑全部256项；通过集合、覆盖与子项终态对照原冻结252项。新的定点通过不能替代完整验收。
