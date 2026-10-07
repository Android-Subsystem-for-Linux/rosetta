# DBT 执行

[总览](target-architecture.md) · [缓存 FD](cache-fd.md) · [验收](acceptance.md)

**执行线程立即执行或翻译；缓存后台只减少冷翻译。**

```mermaid
flowchart TB
    Task["guest task"] --> Ready{"本地代码已准备？"}
    Ready -->|"是"| Run["直接执行 / 链接"]
    Ready -->|"否"| Compile["本地纯 Rust 翻译"]
    Compile --> Arena["本地代码发布"]
    Arena --> Run
    Compile -."可丢弃任务".-> Cache["原生缓存线程<br/>合批 / 预取 / 解码"]
    Cache <-->|"已有 D-Bus：Fetch / Publish / Remove"| S["sentry"]
    Cache --> Prepared["后台准备的发射物"]
    Prepared --> Arena
```

执行端 try_lock 失败即按 miss 编译，不等 RPC、索引写者、文件读取或落盘。缓存线程有工作才唤醒；调用超时 100ms，发布合批最多等 4ms，Fetch 优先。初始准入至少 16 条源码指令，最终按 release 的导入/编译收益调整。

```mermaid
sequenceDiagram
    participant T as guest task
    participant W as 原生执行线程
    participant Q as 原 systrap 共享队列
    participant K as gVisor dispatcher
    T->>W: 完整 guest 现场
    W->>W: 普通指令 / 热链
    W->>Q: syscall / 故障 / 调度交接
    Q->>K: 原消息、寄存器与 futex
    K-->>Q: 原结果与恢复请求
    Q-->>W: 恢复同 context 或迁移 task
```

task 与原生线程解绑。完整 GPR/Q/NZCV/TLS 和逻辑 PC/SP/LR/故障地址保持透明；TPIDR_EL0 和宿主 TLS 留给 ART/Go。硬件 SP 使用窗口内实际地址，访存使用 B + guest 逻辑地址；不新增逐访存指针范围检查。

```mermaid
stateDiagram-v2
    state "稳定且保护成功" as Clean
    state "源码已变化" as Dirty
    state "可变代码，入口局部核对" as Checked
    [*] --> Clean: 新译 / 导入，恢复保护
    Clean --> Clean: 热链直接运行
    Clean --> Dirty: 写故障 / IC / 映射或权限变化
    Dirty --> Clean: 范围失效，按需重译
    Dirty --> Checked: 不宜保护或持续可变
    Checked --> Dirty: 当前块变化
    Checked --> Checked: 直连和循环回边经过局部核对
```

正确性对标 Box64 默认机制。恢复 context/syscall 只核对恢复块；ISB 撤销下一入口所在源码页及直连前驱，防止跳转继续命中同页旧目标。范围失效用源码页索引，覆盖别名；未影响入口时保留跳转提示。保留安全轮询点（有界中断出口）与在用代码回收；不保证任意异步外部改写立即发现，不做全量扫描或 1ms 源码观察线程。

```mermaid
flowchart TB
    Group["同一源码分组的准备块"] --> Check["逐块核对当前源码 / 恢复保护"]
    Check --> Batch["最多 64 块 / 1MiB"]
    Batch --> RW["代码写入时不可执行"]
    RW --> Index["建立完整故障索引"]
    Index --> Sync["W^X 发布与跨核 I-cache 同步"]
    Sync --> Entry["开放入口与直接链接"]
```

不直接执行磁盘包；载入后填入本进程所需地址。批次摊薄同步，直连只指向此前准备的块；保留轮询预算和前驱撤销规则。重复初始化沿用进程 logger。

```mermaid
flowchart LR
    Enter["进入循环：计算 B + guest 基址"] --> Keep["结果留在寄存器"]
    Keep --> Use["访存直接复用"]
    Use --> Back["循环末尾跳回"]
    Back --> Use
    Update["基址修改指令"] --> Mirror["同步更新保存结果"]
    Mirror --> Use
```

“回边保钉”指循环末尾跳回后继续复用已计算基址。编译时证明路径状态一致；不能保持时重新计算，不新增每轮判断。调用端准备返回入口，返回端直接复用；源码失效后，下一次入场清除旧提示。继续优化间接出口、寄存器存取、内联与硬件寻址合并；a64dbt 只读参考，正确性独立核对。

| 原生边界 | 目标约束 |
|---|---|
| Rust | 单 crate，isa/translate 禁 unsafe；原生效果集中 arena::mem、abi::shm、runtime::{asm,signal,sys} |
| Android API | 优先 ndk 0.9；未封装 API 复用 ndk-sys 0.6，再缺失才从 NDK 头文件 bindgen |
| 绑定与日志 | 宿主对象用 UniFFI/gomobile；android_logger 0.14 + log 0.4 |
| 执行契约 | 原 systrap 布局、协议和调度；目标 ISA/HWCAP、PIC/重定位、完整独占语义、异常恢复 |
| gVisor 接入 | 最小补丁分别提交；binfmt/xattr 具体实现留在树外，bug 优先隔离在 a64shim |
| 禁止扩展 | 不添加内核/MM通知、systrap 写入协调或替代协议；必要扩展先核对用户态方案并取得明确授权 |

Sandbox 是不可信 guest 的独占宿主，不获得管理 Binder。Android isolated 隔离是主要安全边界，功能和性能优先；附加 seccomp 单独确定，不得影响运行功能或热路径。
