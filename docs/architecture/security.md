# executor 执行线程安全

[文档目录](../README.md) · [术语表](../guide/glossary.md)

Rosetta 的 Worker 共用普通应用 UID。seccomp 是限制宿主系统调用的 Linux 机制，本项目只给 `a64-exec-*` 执行线程安装轻量过滤；它不能隔离同 UID 的文件、Binder 或进程内存。

```mermaid
flowchart TB
    subgraph W["executor Worker"]
        ART["ART / Binder"]
        Helper["D-Bus / 缓存 / syscall 辅助线程"]
        Guest["guest翻译代码"] --> Exec["a64-exec-*"]
        Exec --> Filter["轻量seccomp"]
    end
    Filter --> Host["Android宿主syscall"]
    Exec --> Queue["原systrap"] --> S["gVisor guest syscall"]
```

ART 与辅助线程不安装新增过滤；持久缓存以普通应用 UID 读写，源码与编译条件用于正确性匹配，不构成容器间的安全凭证。Android 原有策略保留。同 UID 共享应用权限，seccomp 不提供路径、Binder 目标或进程内存隔离；DBT/native 被攻破后的 App 数据、其他 Worker 及跨容器隔离不作保证。

[Android 应用沙箱](https://source.android.com/docs/security/app-sandbox)、[seccomp 边界](https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html)

guest SVC 仍由 DBT 交给 gVisor，guest exec/fork/文件/网络功能不使用执行线程的同名宿主调用。不增加逐访存指针校验、代理线程、内核通知或新的 syscall 虚拟化协议。

## 当前策略：少量危险调用拒绝，其余保留

```mermaid
flowchart LR
    Call["宿主syscall"] --> Arch["核对AArch64"]
    Arch --> Fast["futex等高频必要调用短路ALLOW"]
    Fast --> Rules["少量危险调用拒绝 / 必要PID检查"]
    Rules --> Result["命中拒绝→EPERM<br/>其他→ALLOW"]
```

不从穷举 libc/Rust 调用的严格允许表起步；新增过滤采用短小拒绝表，系统自带过滤仍可拒绝 ALLOW 结果。对每个新增检查先说明实际收益和成本，不为纸面隔离扩大规则。

| 拒绝调用 | 理由 |
|---|---|
| execve / execveat | executor 不执行宿主程序；guest exec 由 Sentry 实现 |
| clone / clone3（相应 ABI 的 fork/vfork） | 执行线程不创建宿主进程或辅助线程；线程由未加新过滤的管理线程创建 |
| ptrace / process_vm_writev | DBT 不需要这些宿主操控能力 |
| process_vm_readv 的其他目标 PID | 只允许同 PID 的冷取码；读取失败或短读交给取指故障处理 |
| kill/tkill；tgkill 的其他目标进程 | 保留原 tgkill 本进程线程中断；不主动控制其他宿主进程 |

内存/W^X、memfd/已交付 FD、信号、futex、时钟、随机数和原生日志按原运行路径工作，不额外按地址/FD/路径细分。当前策略不全面禁止 open/ioctl/socket/mount 等调用；这些能力仍受 Android 原策略约束，不能将其宣传为完整宿主沙箱。同 PID process_vm_readv 也能触及 ART 内存，不构成 guest 地址范围隔离。

架构检查拒绝不匹配 ABI，拒绝动作使用 EPERM，不用 USER_NOTIF/TRACE/LOG/SIGSYS 模拟。不改变 gVisor 的 guest syscall 结果。必要调用被拒绝时按功能/性能优先修规则，不保留无用安全障碍。

## 安装与Rust API

```mermaid
sequenceDiagram
    participant M as 管理线程
    participant E as 新a64-exec线程
    participant S as sentry
    M->>E: 创建原生线程
    E->>E: TLS / 优先级 / altstack / 信号登记
    E->>E: NO_NEW_PRIVS + SECCOMP
    E-->>M: 策略安装成功，再返回可启动TID
    M-->>S: createThread原结果
    S->>M: 原共享栈/Msg初始化，再startThread
    M->>E: 打开原执行闸
```

过滤器及 BPF 构造只在执行端的 runtime 层（shim 的 `runtime::filter`），源码、解码与发射层无 unsafe。Linux/Android 基础 API 和 ABI 结构优先使用现有 libc；NDK 公共能力优先 ndk，未封装时 ndk-sys；只有所需声明在这些 crate 确实缺失时才扩展现有 bindgen，不重复生成已有定义，不手写 extern 或 Go cgo 封装。

libc 已有 prctl、sock_filter、sock_fprog、seccomp_data 和主要 seccomp 常量，可直接用于安装和结构偏移。个别缺失常量先核对现有 crate 覆盖，再用最小补充；不是重新生成一套 NDK 绑定。

每个执行线程自己安装，无 TSYNC 扩散到 ART，复用不叠加；上游 stub 过滤与 systrap ABI 不改。需要安装的策略若失败，返回真实错误并回收未就绪实例，不能偷偷当成性能降级。已安装过滤不可撤销；策略调整作用于新建 Worker/线程。[安装语义](https://man7.org/linux/man-pages/man2/seccomp.2.html)

安装使用 SPEC_ALLOW，避免额外触发推测存储绕过缓解及其性能成本；不改变系统已有缓解。旧内核返回 EINVAL/ENOSYS 时，用 prctl 安装同一 BPF，不跳过过滤。对该额外缓解的取舍遵循性能优先边界。

## 性能边界

当前产品启用上述轻量过滤，只装在 `a64-exec-*`，复用不叠加。安装失败返回真实错误，不能静默变成关闭过滤。探针可以单独做 on/off 对照，生产策略不是运行时故障回退。

性能冲突时可依据实测减弱或取消新增过滤，并明确报告安全下降。验证覆盖热计算、futex/迁移、冷翻译、源码故障和最慢 case；零 syscall 循环不能证明过滤零成本。安全让步不允许改变 guest 结果或掩盖 baseline 回归。
