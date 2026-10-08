# 身份与能力边界

[总览](target-architecture.md) · [类型](process-roles.md) · [AIDL](aidl-architecture.md)

**Supervisor 创建权威启动记录，System 与 Sandbox 的身份类型不能互换。**

```mermaid
flowchart LR
    S["SystemId / SystemLaunch<br/>SystemDao"] --> SM["SystemManager"]
    SM --> SS["SystemService → 唯一 System 角色"]
    B["SandboxId / SandboxLaunch<br/>SandboxDao"] --> BM["SandboxManager"]
    BM --> BS["SandboxService → 唯一 Sandbox 角色"]
```

| 信息 | 权威 |
|---|---|
| 角色、所有者、出生配置 | Supervisor 专属记录；活进程不可重设 |
| 组件与 endpoint | 本家族管理器发起的实际 AMS 绑定 |
| System 实际出生 | 可信角色描述的 process_token；和记录/组件匹配 |
| Sandbox Ready PID/TID/容量 | 执行协商与诊断，不是授权或认养来源 |
| 死亡与组件释放 | 原实例 Binder 死亡；解绑、空闲或超时不能代替死亡确认 |
| executor 认养 | 存活可信 sentry 持有的原 ExecutorBinding 和同一个 Binder |

SystemId/SandboxId 是 Android 宿主出生身份，guest PID/task 是 gVisor 身份。空闲 stub 只是原 executor 暂无 guest 使用者；角色、SandboxId、所属 sentry 和容器始终不变。

[Guest 身份与统一元数据](guest-identity-review.md)按已批准目标实施：虚拟初始 namespace 仅属于本 sentry 的 gVisor Kernel，不授予真实 Android root；DB 中的 guest UID/GID 与 ACL 不参与 Binder/AMS 授权。实际文件操作仍受 Android UID、SELinux 和 isolated 边界约束。

```mermaid
flowchart TB
    Sup["Supervisor"] --> S["System / sentry"]
    Sup --> G["System / gofer"]
    Sup --> E["Sandbox / executor"]
    Sup --> P["Sandbox / probe"]
    S --> H["本容器 ISentryHost"]
    S <-->|"原共享协议 + 本容器 D-Bus"| E
    Sup -->|"固定测试 FD"| P
```

| 角色 | 获得的能力 |
|---|---|
| sentry | 本容器子实例申请/退出上报；已验证内存后端；自己子实例的重要绑定；直接访问共享 DB 的树外元数据扩展 |
| gofer | 固定文件源、上游 LISAFS；无全局管理 Binder |
| gpu | 具体 GPU 功能另行裁定 |
| executor | 仅执行引导 FD、原 systrap、本容器控制/缓存 D-Bus |
| probe | 仅固定测试 FD，无 guest、缓存或管理引用 |

Sandbox 的两种角色均不接收 Supervisor/Registry/HostPlatform/ISentryHost，不自注册。停止 Sandbox 只调用原 endpoint 的自终止方法，不根据它自报的 PID 杀其他进程。恢复不能把新进程、不同 Binder 或不同角色当成原实例。

缓存是本容器可丢弃数据，可信服务不执行收到的机器码。Android isolated 隔离是主要边界，不增加逐访存指针校验；附加 seccomp 的功能和性能影响单独 review。
