# Worker 身份与能力边界

[角色](process-roles.md) · [AIDL](aidl-architecture.md) · [执行线程安全](executor-security.md)

**Supervisor 启动记录是生命周期身份的权威；所有 Worker 使用应用 UID，角色引用不等于内核隔离。**

```mermaid
flowchart LR
    DB["WorkerDao<br/>固定 ID、角色、归属、组件"] --> M["WorkerManager"]
    M --> Bind["实际 AMS 绑定 / 原 IWorker"]
    Bind --> C["WorkerConnection<br/>匹配固定描述与角色 endpoint"]
    C --> Role["唯一角色"]
```

| 信息 | 来源与用途 |
|---|---|
| 角色、归属、出生配置 | Supervisor 事务创建；活进程不可重设 |
| 组件与 endpoint | WorkerManager 发起的实际绑定，不靠自注册 |
| instanceToken | WorkerService 进程出生时固定；辅助区分重建，不授予权限 |
| executor PID/TID/容量 | 原运行协商与诊断，不用于授权、认养或杀其他进程 |
| 组件释放 | 原实例 Binder 死亡和创建操作终态；不靠超时猜测 |
| executor 认养 | 存活 sentry 的原 WorkerRef、原 Binder 与固定 ownerSentryId |

guest PID/task 属于 gVisor；WorkerId 属于一次 Android 进程出生。空闲 stub 的角色、WorkerId、归属、seccomp 与连接始终不变。

```mermaid
flowchart TB
    Sup["Supervisor"] --> S["Worker / sentry"]
    Sup --> G["Worker / gofer"]
    Sup --> E["Worker / executor"]
    S --> H["本容器 ISentryHost"]
    S <-->|"原共享协议 / 本容器 D-Bus"| E
    S <-->|"原 LISAFS / 固定文件源"| G
```

| 角色 | 正常业务交付的能力 |
|---|---|
| sentry | 本容器子实例申请/退出上报、子实例重要绑定、缓存与共享 DB 元数据 |
| gofer | 固定文件源、上游 LISAFS；无全局管理引用或 DB 元数据引导 |
| executor | 一次执行资源、原 systrap、本容器控制/缓存 D-Bus；执行线程附加过滤 |
| gpu | 按具体角色功能交付专属资源，复用共同生命周期 |

不把 ISupervisor/ISentryHost/Registry 传入 executor，不自注册。固定角色不能借普通 Worker 壳修改身份。恢复只接续原引用；停止只终结目标实例，不根据它报告的 PID 操作别的 Worker。

**安全性下降是目标模型的明确边界。** 普通 Worker 继承应用权限；同 UID 检查只限制常规跨应用调用，不能阻挡受攻破的同 UID Worker。seccomp 不能保护同进程 ART 内存或过滤任意 Binder 目标；辅助线程保持正常能力。App 数据、同 UID 进程和跨容器隔离不作 native 逃逸后的保证。[Linux seccomp 边界](https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html)

正常 guest syscall 由 DBT/gVisor 提供虚拟语义；虚拟 root、DB UID/GID/ACL 不授予真实 Android root。真实文件操作仍受应用 UID 和 SELinux 限制。缓存按容器分区是业务组织方式，可信服务不执行收到的机器码；不新增逐访存范围检查或超过既定对标范围的安全框架。
