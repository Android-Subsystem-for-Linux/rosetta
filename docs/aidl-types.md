# Worker AIDL 类型契约

[接口](aidl-architecture.md) · [Role框架](worker-role-framework.md) · [Supervisor记录](process-records.md)

**共同传输表达固定Worker身份；角色参数与业务接口由RoleFactory自己适配，没有中央角色枚举或参数/endpoint联合类型。**

```mermaid
flowchart LR
    Args["Role的Arguments<br/>Parcelable值"] --> Launch["WorkerLaunch / RoleKey / WorkerId"]
    Launch --> D["WorkerDescription"]
    D --> C["WorkerConnection<br/>标准业务Binder"]
    C --> Role["Factory.asInterface"]
    Role --> Typed["类型明确的ISentry/IGofer/IExecutor绑定"]
```

## 出生与连接

| 类型 | 字段与完整含义 |
|---|---|
| WorkerId | value：字符串，一次进程出生的唯一ID |
| RoleKey | value：字符串，由Role实现声明的稳定ID，不使用混淆类名 |
| WorkerLaunch | id：WorkerId；role：RoleKey；arguments：该角色的Parcelable值对象 |
| SentryRole.Arguments | containerId、specJson：字符串 |
| GoferRole.Arguments | ownerSentryId：WorkerId |
| ExecutorRole.Arguments | ownerSentryId：WorkerId；nativeThreads：有符号32位整数 |
| WorkerDescription | launch：WorkerLaunch；instanceToken：固定出生字符串；pid/uid：有符号32位整数 |
| WorkerConnection | description：WorkerDescription；roleEndpoint：标准Android Binder接口引用 |
| WorkerRef | launch：WorkerLaunch；component：组件名字符串；service：IWorker管理引用；instanceToken：固定出生字符串 |

RoleFactoryRegistry按RoleKey查已缓存Factory；在进程创建/连接边界匹配参数类型。框架内部处理标准Binder传输，Factory.asInterface将它适配为专属AIDL类型；业务代码不进行role字符串/裸Binder命令分派。

固定描述和原Binder用于生命周期匹配；PID/UID/出生令牌不作为恶意同UID代码的安全凭证。arguments不包含资源FD、Binder或原生指针，资源由角色接口交付。参数快照的存储只属于Supervisor，不要求Role懂Room。

## 角色资源与结果

| 类型 | 字段 / 用途 |
|---|---|
| SentryBootstrap | cacheRoot、dbFile：字符串；ISentryHost作为单独接口参数；无后端探测 |
| ExecutorBootstrap | 原stub边界、队列/Context/栈布局、MemoryFile标识/偏移、容量、HWCAP和调度；不重复管理身份 |
| ExecutorReady | capacity：有符号64位整数，非负逻辑容量；pid/syscallTid：有符号32位整数 |
| MountSpec | path：字符串；readOnly：布尔值；hostUDS/hostFifo：字符串 |
| MountResult | fd：ParcelFileDescriptor；isFile：布尔值 |
| SentryState | 状态、退出码、已协商容量；无MemoryBackend |
| GoferBinding | worker：WorkerRef；service：IGofer；唯一子引用 |
| ExecutorBinding | worker：WorkerRef；service：IExecutor；ready：ExecutorReady |
| ExecutorSnapshot | binding：ExecutorBinding；usage：Active/Cleaning/Idle/Retiring |
| SentryChildren | gofer：可空GoferBinding；executors：ExecutorSnapshot数组 |
| WorkerInfo | id：WorkerId；role：RoleKey；component/状态/归属摘要；可空executor usage |

出生线程配置固定，专属Bootstrap不重配。createThread/startThread的sysmsgId传输为有符号64位整数，取值限原无符号32位共享栈ID；createThread返回有符号32位TID，startThread返回void。memory/control均为ParcelFileDescriptor。

绑定与快照仍是当前容器业务契约，新增角色可有自己的专属接口/返回值；共同WorkerConnection无需添加它的分支。usage按需查询，不逐次写Room，不参加出生与认养授权。FD/Binder不入启动快照或DB，不传原生堆指针。
