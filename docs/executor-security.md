# executor 执行线程安全

[总 review](target-review.md) · [能力边界](process-boundaries.md) · [执行](dbt-execution.md) · [验收](acceptance.md)

**性能优先，安全让步。所有Worker共用应用UID；仅给a64-exec-*执行线程增加轻量seccomp，接受隔离下降。**

```mermaid
flowchart TB
    subgraph W["executor Worker · 同一地址空间 / UID / FD表"]
        ART["ART / Binder"]
        Helper["D-Bus / cache / a64-syscall"]
        Guest["guest翻译代码"] --> Exec["a64-exec-*"]
        Exec --> Filter["轻量seccomp"]
    end
    Filter --> Host["Android宿主syscall"]
    Exec --> Queue["原systrap"] --> S["gVisor guest syscall"]
```

ART与辅助线程不安装新增过滤；Android原有策略保留。同UID共享应用权限，seccomp不提供路径、Binder目标或进程内存隔离；DBT/native被攻破后的App数据、其他Worker及跨容器隔离不作保证。[Android应用沙箱](https://source.android.com/docs/security/app-sandbox)、[seccomp边界](https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html)

guest SVC仍由DBT交给gVisor，guest exec/fork/文件/网络功能不使用执行线程的同名宿主调用。不增加逐访存指针校验、代理线程、内核通知或新的syscall虚拟化协议。

## 初始策略：少量危险调用拒绝，其余保留

```mermaid
flowchart LR
    Call["宿主syscall"] --> Arch["核对AArch64"]
    Arch --> Fast["futex等高频必要调用短路ALLOW"]
    Fast --> Rules["少量危险调用拒绝 / 必要PID检查"]
    Rules --> Result["命中拒绝→EPERM<br/>其他→ALLOW"]
```

不从穷举libc/Rust调用的严格允许表起步；新增过滤采用短小拒绝表，系统自带过滤仍可拒绝ALLOW结果。对每个新增检查先说明实际收益和成本，不为纸面隔离扩大规则。

| 初始拒绝 | 理由 |
|---|---|
| execve / execveat | executor不执行宿主程序；guest exec由Sentry实现 |
| clone / clone3（相应ABI的fork/vfork） | 执行线程不创建宿主进程或辅助线程；线程由未加新过滤的管理线程创建 |
| ptrace / process_vm_writev | DBT不需要这些宿主操控能力 |
| process_vm_readv的其他目标PID | 只保留现有同PID源码复制失败后的EFAULT/短读回退 |
| kill/tkill；tgkill的其他目标进程 | 保留原tgkill本进程线程中断；不主动控制其他宿主进程 |

内存/W^X、memfd/已交付FD、信号、futex、时钟、随机数和原生日志按原运行路径工作，不额外按地址/FD/路径细分。初始策略不全面禁止open/ioctl/socket/mount等调用；这些能力仍受Android原策略约束，不能将其宣传为完整宿主沙箱。同PID process_vm_readv也能触及ART内存，不构成guest地址范围隔离。

架构检查拒绝不匹配ABI，拒绝动作使用EPERM，不用USER_NOTIF/TRACE/LOG/SIGSYS模拟。不改变gVisor的guest syscall结果。必要调用被拒绝时按功能/性能优先修规则，不保留无用安全障碍。

## 安装与Rust API

```mermaid
sequenceDiagram
    participant M as 管理线程
    participant E as 新a64-exec线程
    participant S as sentry
    M->>E: 创建原生线程
    E->>E: TLS / 优先级 / altstack / 信号登记
    E->>E: 选定策略需要时，NO_NEW_PRIVS + SECCOMP
    E-->>M: 策略安装成功或明确未启用，再返回可启动TID
    M-->>S: createThread原结果
    S->>M: 原共享栈/Msg初始化，再startThread
    M->>E: 打开原执行闸
```

ExecutionFilter及BPF构造留在runtime::sys的该类型内部；isa/translate无unsafe。Linux/Android基础API和ABI结构优先使用现有libc；NDK公共能力优先ndk，未封装时ndk-sys；只有所需声明在这些crate确实缺失时才扩展现有bindgen，不重复生成已有定义，不手写extern或Go cgo封装。

libc已有prctl、sock_filter、sock_fprog、seccomp_data和主要seccomp常量，可直接用于安装和结构偏移。个别缺失常量先核对现有crate覆盖，再用最小补充；不是重新生成一套NDK绑定。

每个执行线程自己安装，无TSYNC扩散到ART，复用不叠加；上游stub过滤与systrap ABI不改。需要安装的策略若失败，返回真实错误并回收未就绪实例，不能偷偷当成性能降级。已安装过滤不可撤销；策略调整作用于新建Worker/线程。[安装语义](https://man7.org/linux/man-pages/man2/seccomp.2.html)

安装使用SPEC_ALLOW，避免额外触发推测存储绕过缓解及其性能成本；不改变系统已有缓解。旧内核返回EINVAL/ENOSYS时，用prctl安装同一BPF，不跳过过滤。对该额外缓解的取舍遵循性能优先边界。

## 性能决定最终过滤强度

```mermaid
flowchart LR
    A["同产物on/off定点A/B"] --> R{"有可重复性能回退？"}
    R -->|否| Keep["保留轻量过滤"]
    R -->|是| Cut["缩短BPF / 删除参数检查 / 减少规则"]
    Cut --> Test["复测实际负载"]
    Test --> Conflict{"仍与性能目标冲突？"}
    Conflict -->|是| Drop["进一步减弱或取消新增过滤"]
    Conflict -->|否| Keep
    Drop --> Report["明确记录最终策略与安全下降"]
    Keep --> Report
```

不承诺seccomp零成本；核对热计算、futex/迁移、冷译、代码发布、源码故障和最慢case，不能只测零syscall循环。性能冲突时安全规则退让，允许最终产物减弱或不启用新增过滤；不把“必须开启完整过滤”设为验收门槛。

选择是有证据的实现决策，不是运行时故障后静默绕过。构建/验收产物明确实际策略，用户可review过滤内容、耗时与放弃的保护；无需为了性能裁剪反复发起同一授权确认。性能优先也不允许伪造guest结果、降低DBT正确性或掩盖baseline回退。
