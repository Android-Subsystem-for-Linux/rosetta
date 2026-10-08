# 宿主调用兼容

[总览](target-architecture.md) · [修改面](implementation-review.md) · [验收](acceptance.md)

**这是 Android 宿主调用的适配；客体 syscall 和原 LISAFS / systrap 协议继续由 gVisor 提供。**

Guest 身份与统一 DB 元数据目标已采纳；[完整后端契约](guest-identity-review.md)按已批准的总 review 实施。原 hostsyscall.Statx 仍返回真实宿主属性，Sentry 的可选树外扩展在 VFS 侧组合 DB 的 guest 元数据，Gofer 回复保持真实宿主属性；不能让此兼容入口全局返回虚拟 UID/mode。

```mermaid
flowchart TB
    FD["gVisor 获取宿主 FD 属性"] --> Android{"GOOS=android？"}
    Android -->|"否"| Original["保留原调用与回退行为"]
    Android -->|"是"| API{"缓存的设备 API ≥30？"}
    API -->|"否"| Fstat["Fstatat + AT_EMPTY_PATH"]
    API -->|"是"| Statx["unix.Statx"]
    Statx --> Result{"返回结果"}
    Result -->|"ENOSYS"| Fstat
    Result -->|"其他错误"| Error["原样返回 errno"]
    Result -->|"成功"| Reply["原属性协议响应"]
    Fstat --> Convert["gVisor 转换 BasicStats"]
    Convert --> Reply
```

| 宿主 FD 属性查询 | 目标 |
|---|---|
| 版本读取 | gVisor 的 hostos Android 实现启动时通过 NDK header 读取并缓存；该项 cgo 为用户授权的例外 |
| 旧系统 | 直接 descriptor-relative fstatat；不尝试会触发 SIGSYS 的宿主 statx |
| 转换位置 | gVisor hostsyscall 的 FD 属性兼容入口；fsgofer 仅沿原格式转换 |
| sentry 导入的 stdio | host 文件系统复用同一属性入口；导入真实终端时使用已有 IsTTY 选项 |
| 有效字段 | mode、nlink、uid/gid、ino、size、blocks/blksize、dev/rdev、atime/mtime/ctime |
| 缺失字段 | 不伪造创建时间，btime 不标记有效 |
| 适配边界 | 原 FD 语义和 LISAFS 布局不变；不使用 SIGSYS 模拟 |

host、fsgofer、directfs 与文件大小刷新复用 gVisor hostsyscall 的同一入口，原 LISAFS 布局不变。Android API≥30 允许调用后，内核返回 ENOSYS 时仍回退 descriptor-relative fstatat；其他 errno 原样返回。

```mermaid
flowchart LR
    Guard["Android：缓存的调用许可"] --> Probe["原 syscall / hostmm.Probe"]
    Guard -->|"禁止"| Fallback["原回退 / HostMemBarrier 空状态"]
    Probe -->|"支持"| Use["原能力接口与执行路径"]
    Probe -->|"ENOSYS"| Fallback
```

SDK 只判断 Android 平台调用许可，不代表内核实现了功能。版本读取留在 Android 源文件；native 平台保持原调用路径，不生成统一 APILevel 对象。membarrier 直接接回原 hostmm.Probe；执行平台与调用者不重复判断 SDK。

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
    Multi["Android 宿主的多段读 / 写"] --> Flags{"flags=0？"}
    Flags -->|"否"| V2["保留 preadv2 / pwritev2 语义与错误"]
    Flags -->|"是"| Offset{"offset=-1？"}
    Offset -->|"是"| WV["readv / writev：当前位置"]
    Offset -->|"否"| PW["preadv / pwritev：指定位置"]
```

Android 宿主零 flags 的多段 I/O 使用等价的 preadv/readv 或 pwritev/writev；其他平台保持原路径。保留偏移、短读写、EOF、错误和非零 flags 语义。gVisor 修改先 review，再单独提交。

sentry 导入的 stdio 不经过 gofer，也须在调用前选择兼容路径，不能等待旧系统用 SIGSYS 拒绝调用。

版本门禁依据：[Android 10 allowlist](https://android.googlesource.com/platform/bionic/+/android-10.0.0_r1/libc/SECCOMP_WHITELIST_COMMON.TXT)、[Android 11 syscall 定义](https://android.googlesource.com/platform/bionic/+/android-11.0.0_r1/libc/SYSCALLS.TXT)。门禁只判断平台策略，不能替代内核能力和 errno 处理。

TTY 降级暂不实施；终端沿现有宿主路径，保留真实错误，不修改 SELinux 或伪造 ioctl 结果。
