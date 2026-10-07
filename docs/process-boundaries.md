# 进程身份与权限

[总览](target-architecture.md) · [AIDL](aidl-architecture.md) · [生命周期](worker-lifecycle.md)

**Supervisor 的启动记录决定逻辑身份，目标进程不能注册、替换或扩大自己的权限。**

```mermaid
flowchart LR
    Spec["Supervisor 创建启动描述<br/>launchId / role / container / parent / role config"] --> AMS["AMS 创建并绑定进程"]
    AMS --> Fixed["首次启动冻结配置<br/>整个进程生命周期不变"]
    Fixed --> Endpoint["固定角色的 Binder endpoint"]
    Endpoint --> Runtime["初始化运行资源"]
    Runtime --> End["死亡后才能回收组件<br/>下一次启动使用新 launchId"]
```

逻辑身份是启动描述中的角色、归属与启动实例；PID/UID 是 AMS 创建进程后产生的运行属性。Intent 参数不是系统自动实施的不可变约束：首次配置必须冻结，活进程遇到不同启动描述必须拒绝，不能覆盖已有配置。

| 信息 | 权威来源 / 使用规则 |
|---|---|
| 角色、容器、父进程、启动实例 | Supervisor 自己创建的记录；不接受目标进程重定义 |
| 组件与 Binder 关联 | Supervisor 发起的 AMS 绑定及其返回的 endpoint |
| Sandbox 自报 PID/TID/容量 | 原执行协议协商或诊断数据；不用于授予管理权限、更改归属或选择要杀的其他宿主进程 |
| 活着 / 已死 | 绑定与 Binder 死亡事实；不能靠进程自报状态提前回收槽位 |
| 认养 | 可信 system 的固定启动描述与实际存活引用；Sandbox 的引用由可信 sentry 接续 |

```mermaid
flowchart TB
    Sup["Supervisor · 管理权限"] --> S["sentry · 仅本容器 ISentryHost"]
    Sup --> G["gofer · 固定文件服务"]
    Sup --> W["Sandbox · 接收执行参数 / FD"]
    S --> Data["给 Sandbox 的数据能力<br/>共享队列 + 本容器 D-Bus + 所需 FD"]
    Data --> W
    W --> Guest["运行不可信 guest"]
```

| 进程拿到的能力 | 范围 |
|---|---|
| UI / runsc | 公开容器管理接口 |
| sentry | 本容器的子 Worker 创建、退出上报；全局内存后端查询；其子进程重要绑定 |
| gofer | 固定挂载与 xattr 服务；不拿全局管理 Binder |
| GPU | 未来按图形协议发放所需数据能力；不默认给 Sandbox 全局 GPU 管理接口 |
| Sandbox | 自身执行 endpoint、引导 FD、原版 systrap、当前容器缓存连接；无 Supervisor/Registry/HostPlatform Binder |
| MemoryProbe | 一个固定测试 FD；无管理、缓存、文件路径或 guest 能力 |

初始化不重复身份参数；认养只重连管理关系，不重新设置角色、归属、配置、内存后端或执行实例。销毁 Sandbox 依靠停止执行、撤销重要绑定和 Binder 死亡，不根据其自报 UID/PID 走可信进程的 kill 路径。

缓存来自不可信执行端，只是本容器可丢弃的数据；可信服务不执行缓存机器码。输入按协议限额和 FD 范围处理，不增加每次 guest 访存的指针范围校验。Android isolated 隔离是主要边界；附加 seccomp 不得影响功能和性能，需单独确定。
