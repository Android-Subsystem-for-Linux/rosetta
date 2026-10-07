# 宿主调用兼容

[总览](target-architecture.md) · [修改面](implementation-review.md) · [验收](acceptance.md)

**这是 Android 宿主调用的适配；客体 syscall 和原 LISAFS / systrap 协议继续由 gVisor 提供。**

```mermaid
flowchart TB
    Gofer["gofer 获取已打开 FD 的属性"] --> API{"宿主 API ≥30？"}
    API -->|"是"| Statx["沿用上游 statx"]
    API -->|"否"| Fstat["unix.Fstat"]
    Fstat --> Convert["core Worker 内转换 BasicStats"]
    Statx --> Reply["原 LISAFS 属性响应"]
    Convert --> Reply
```

| statx / fstat 决定 | 目标 |
|---|---|
| 版本读取 | Go 启动时通过 NDK header 的 device API getter 读取并缓存；该项 cgo 为用户授权的例外 |
| 旧系统 | 直接 fstat；不尝试会触发 SIGSYS 的宿主 statx |
| 转换位置 | core 的 gofer Worker；fsgofer 只接入连接级 HostStat 回调 |
| sentry 导入的 stdio | API<30 的 host.NewFD 使用原 fstat 转换；不先调用 statx |
| 有效字段 | mode、nlink、uid/gid、ino、size、blocks/blksize、dev/rdev、atime/mtime/ctime |
| 缺失字段 | 不伪造创建时间，btime 不标记有效 |
| 适配边界 | 原 FD 语义和 LISAFS 布局不变；不使用 SIGSYS 模拟 |

fsgofer 只接入连接级 HostStat 回调；转换在 core，原 LISAFS 数据布局不变。

```mermaid
flowchart TB
    Sync["sentry / 执行端代码同步"] --> Allowed{"宿主 API ≥29？"}
    Allowed -->|"是"| Barrier["探测可用 membarrier 命令"]
    Allowed -->|"否"| Skip["跳过受策略限制的 QUERY"]
    Barrier -->|"执行端命令不可用"| Signal["控制信号同步"]
    Skip --> Signal
```

sentry 原生读取 API 级别，API29 以下沿用平台 capability=false 路径；Rust 使用现有 libc 的系统属性接口，执行端走控制信号同步。Kotlin 不传版本标志，不在旧系统用会触发 SIGSYS 的查询探测。

```mermaid
flowchart LR
    Multi["普通文件后端的 tmpfs 多段写"] --> Flags{"flags=0？"}
    Flags -->|"否"| V2["保留 pwritev2 语义与错误"]
    Flags -->|"是"| Offset{"offset=-1？"}
    Offset -->|"是"| WV["writev：当前位置"]
    Offset -->|"否"| PW["pwritev：指定位置"]
```

零 flags 的多段写使用等价的 pwritev / writev；保留偏移、短写、错误和非零 flags 语义。覆盖跨 iovec 上限、指定/当前位置、pipe 短写和非零 flags；gVisor 补丁单独提交。

sentry 的 host 文件系统也须在调用前选择原 fstat 回退；导入的 stdio 不经过 gofer，不能依赖 ENOSYS。这是独立的最小 gVisor 补丁。
