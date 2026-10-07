# 目标删除范围

[交付要求](implementation-review.md) · [接口](aidl-architecture.md)

| 删除范围 | 收敛后的目标 |
|---|---|
| IWorkerRegistry、registerSystem/registerSandbox、Worker 的 register | Supervisor 自己管理启动记录与绑定引用，无反向自注册能力 |
| ISandbox.identity、身份重设与 initialize 中身份副本 | Sandbox 只有运行资源；权威身份在可信管理端 |
| ISystem.role、无类型角色转换、活进程重新选择角色 | SystemService 固定角色，直接返回角色 endpoint |
| 把初始化当认养的调用、重复配置启动身份 | 一次资源初始化；重连只接回管理通道 |
| prepare/cancelPreparedAddressSpace、探测耦合到 Sandbox | 独立 MemoryProbe 工具 |
| per-sentry MemoryProbe Client、集合、open/close/cancel、父 Worker 绑定 | 唯一全局任务中的局部绑定与结果 |
| MemoryProbe 对 a64shim/Go/UniFFI 的调用与绑定 | 现有 JNA 直接调用系统 libc |
| core/pkg/supervisor、Supervisor Go 导出与生成残留、purgeNativeCache 回流 | Kotlin/Room 状态机与生命周期清理 |
| core/third_party/godbus、本地 replace、ReplyFinalizer、godbus-local-patch.md | 上游 godbus，标准回复与 FD 生命周期 |
| Cache2、Snapshot/Changed/revision、旧 Binder/JNA 缓存、guest 缓存目录 | Fetch/Publish/Remove 原生 D-Bus |
| 可变整页缓存、JSON checkpoint、格式编号、同步落盘、Fetch 重写临时文件 | 不可变多块包、现有 DB 元数据、后台持久化与原 FD |
| 独立 fdcourier、pipe 降级、单字节标记、第三个引导 FD | 单一原生 D-Bus 连接与原 mmap 顺序 |
| SourcePage 全页快照、全量比较、1ms 观察线程、内存投影缓存 | 局部一致性、页保护与范围失效 |
| 发布构建逐调用计时、全局诊断登记/转储 | 仅必要执行机制；独立诊断工具记录测量 |
| 过时目标文档、旧接口适配、旧数据迁移 | 唯一目标正文；卸载重装；无旧版本分支 |

原始 systrap 协议代码、只读研究源码和必要运行证据不属于非目标实现。生成目录中的废弃接口也必须移除，不能只删除源 AIDL。
