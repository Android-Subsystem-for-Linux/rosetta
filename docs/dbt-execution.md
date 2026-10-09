# DBT 执行与调度

[一致性](dbt-consistency.md) · [优化](dbt-optimization.md) · [systrap](systrap-audit.md)

**Worker/executor执行线程直接运行或翻译；缓存后台只减少冷翻译。仅执行线程按性能优先策略安装附加seccomp。**

```mermaid
flowchart TB
    Task["guest task"] --> Ready{"本地代码已准备？"}
    Ready -->|"是"| Run["直接执行 / 链接"]
    Ready -->|"否"| Compile["本地纯Rust翻译"]
    Compile --> Arena["本地W^X代码发布"]
    Arena --> Run
    Compile -.-> Cache["原生后台缓存线程<br/>合批 / 预取 / 解码"]
    Cache <-->|"已有D-Bus"| S["sentry"]
    Cache --> Prepared["后台准备发射物"]
    Prepared --> Arena
```

执行端try_lock失败即按miss编译，不等RPC、索引写者、读取或落盘。缓存线程有工作才唤醒；默认RPC超时100ms，Store合批最多4ms，Load优先。准入、包格式与并发见 [缓存存储](cache-storage.md)。

```mermaid
sequenceDiagram
    participant T as guest task
    participant E as executor原生线程
    participant Q as 原systrap共享队列
    participant K as gVisor dispatcher
    T->>E: 完整guest现场
    E->>E: 普通指令 / 热链
    E->>Q: syscall / 故障 / 调度交接
    Q->>K: 原消息、寄存器与futex
    K-->>Q: 原结果与恢复请求
    Q-->>E: 恢复context或迁移task
```

task与原生线程解绑；完整GPR/Q/NZCV/TLS和逻辑PC/SP/LR/故障地址保持透明。TPIDR_EL0与宿主TLS留给ART/Go；硬件SP使用窗口实际地址，访存为B+guest逻辑地址，不新增逐访存范围校验。

| 原生边界 | 约束 |
|---|---|
| Rust | 单crate；isa/translate禁unsafe；原生效果集中arena::mem、abi::shm、runtime::{asm,signal,sys} |
| 原生 API | 基础Linux/Android调用复用libc；NDK能力优先ndk 0.9，其次ndk-sys 0.6；已有声明不重生成，确实缺失才扩展现有bindgen |
| 绑定/日志 | UniFFI/gomobile；android_logger 0.14 + log 0.4，进程logger初始化一次 |
| 执行契约 | 原systrap；目标ISA/HWCAP、PIC/重定位、独占语义、异常恢复 |
| 复用 | 同容器旧映射/FD/JIT/返回提示与现场按 [原地址空间释放](executor-reuse.md) 清理 |

安全边界采用[普通应用UID与执行线程seccomp](executor-security.md)，接受隔离下降，功能与性能优先；guest syscall仍走gVisor。gVisor补丁最小、分别提交，binfmt/xattr在树外；不新增内核/MM通知、写入协调或替代协议。
