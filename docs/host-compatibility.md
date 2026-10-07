# 宿主调用兼容

[总览](target-architecture.md) · [修改面](implementation-review.md) · [验收](acceptance.md)

**这是 Android 宿主调用的适配；客体 syscall 和原 LISAFS / systrap 协议继续由 gVisor 提供。**

```mermaid
flowchart TB
    FD["gVisor 获取宿主 FD 属性"] --> Android{"GOOS=android？"}
    Android -->|"否"| Original["保留原调用与回退行为"]
    Android -->|"是"| API{"缓存的设备 API ≥30？"}
    API -->|"否"| Fstat["unix.Fstat"]
    API -->|"是"| Statx["unix.Statx"]
    Statx --> Result{"返回结果"}
    Result -->|"ENOSYS"| Fstat
    Result -->|"其他错误"| Error["原样返回 errno"]
    Result -->|"成功"| Reply["原属性协议响应"]
    Fstat --> Convert["gVisor 转换 BasicStats"]
    Convert --> Reply
```

| statx / fstat 决定 | 目标 |
|---|---|
| 版本读取 | gVisor 的 hostos 包在启动时通过 NDK header 的 device API getter 读取并缓存；该项 cgo 为用户授权的例外 |
| 旧系统 | 直接 fstat；不尝试会触发 SIGSYS 的宿主 statx |
| 转换位置 | gVisor fsgofer；不注入树外回调 |
| sentry 导入的 stdio | gVisor host 文件系统按平台策略自动选择原 fstat 转换；NewFD 无额外选项 |
| 有效字段 | mode、nlink、uid/gid、ino、size、blocks/blksize、dev/rdev、atime/mtime/ctime |
| 缺失字段 | 不伪造创建时间，btime 不标记有效 |
| 适配边界 | 原 FD 语义和 LISAFS 布局不变；不使用 SIGSYS 模拟 |

平台选择与转换都在 gVisor；原 LISAFS 数据布局不变。API≥30 允许调用后，内核返回 ENOSYS 时仍回退 fstat，其他 errno 原样返回。Linux 等其他宿主保持原行为。

```mermaid
flowchart LR
    Interface["统一 APILevel 抽象"] --> Android["Android 实现<br/>本机 SDK level"]
    Interface --> Native["Linux / native 实现<br/>本机 kernel version"]
    Android --> Policy["启动时生成 SyscallPolicy"]
    Native --> Policy
    Policy --> Cached["StatxAllowed / MembarrierAllowed<br/>热路径只读缓存字段"]
```

各平台的 API level 由自己的实现解释，不跨平台比较版本值。通用层不暴露 Android API getter；Android 内部只读一次 NDK，native 平台复用缓存的 KernelVersion，并保留原系统调用及能力协商行为。接口分派仅在启动时生成策略，不进入调用热路径。


```mermaid
flowchart TB
    Sync["sentry / 执行端代码同步"] --> Allowed{"宿主 API ≥29？"}
    Allowed -->|"是"| Barrier["探测可用 membarrier 命令"]
    Allowed -->|"否"| Skip["跳过受策略限制的 QUERY"]
    Barrier -->|"执行端命令不可用"| Signal["控制信号同步"]
    Skip --> Signal
```

sentry 复用 gVisor 缓存的 API 级别，API29 以下沿用平台 capability=false 路径；Rust 使用现有 libc 的系统属性接口，执行端走控制信号同步。Kotlin 不传版本标志，不在旧系统用会触发 SIGSYS 的查询探测。

```mermaid
flowchart LR
    Multi["Android 宿主的多段写"] --> Flags{"flags=0？"}
    Flags -->|"否"| V2["保留 pwritev2 语义与错误"]
    Flags -->|"是"| Offset{"offset=-1？"}
    Offset -->|"是"| WV["writev：当前位置"]
    Offset -->|"否"| PW["pwritev：指定位置"]
```

Android 宿主零 flags 的多段写使用等价的 pwritev / writev；其他平台保持原 pwritev2 路径。保留偏移、短写、错误和非零 flags 语义。覆盖跨 iovec 上限、指定/当前位置、pipe 短写和非零 flags；gVisor 补丁单独提交。

sentry 的 host 文件系统也须在调用前选择原 fstat 回退；导入的 stdio 不经过 gofer，不能依赖 ENOSYS。这些属于面向上游的 Android 宿主平台兼容修复，不是 Rosetta 功能扩展。

版本门禁依据：[Android 10 allowlist](https://android.googlesource.com/platform/bionic/+/android-10.0.0_r1/libc/SECCOMP_WHITELIST_COMMON.TXT)、[Android 11 syscall 定义](https://android.googlesource.com/platform/bionic/+/android-11.0.0_r1/libc/SYSCALLS.TXT)。门禁只判断平台策略，不能替代内核能力和 errno 处理。
