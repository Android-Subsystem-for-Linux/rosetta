# systrap 接入约束与审计

[文档目录](../README.md)

**在AMS创建的Worker原生线程中复刻上游执行环境；消息、寄存器、Context、队列、futex与dispatcher保持原协议。**

```mermaid
flowchart LR
    K["gVisor sentry"] --> O["上游systrap布局 / 调度"]
    O --> H["必要AMS宿主接缝"]
    H --> E["Worker / executor / a64shim"]
    E --> O
    E --> Filter["执行线程自行安装附加seccomp"]
```

| 范围 | 目标边界 |
|---|---|
| 消息 / Context / 寄存器 / 队列 | 原上游布局，与arm64 handler核对；无替代协议 |
| 出生 / 线程 / 死亡 | Kotlin统一Worker管理，角色原生线程和必要hosted接缝 |
| memfd | 原memutil/pgalloc语义；无产品后端选择、普通文件降级或探测钩子 |
| stub复用 | 原unmap/context引用与available语义，固定所属sentry/platform，idle上限4 |
| 调度快速路径 | Sentry允许原有自适应控制器选择轮询/休眠；hosted DBT有界等待200µs，原生stub构造保留原20µs。单CPU仍关闭快速路径，空闲按原监视机制休眠；不改变线程数量、消息或布局 |
| 映射FD | hosted按现有File/DataFD登记资源，必要时确认关联；稳定命中本地表，原mmap参数与futex次序；[详细契约](../ipc/mapping-files.md) |
| 中断 | 执行进程代办原tgkill参数/errno，PID不成为管理权限 |
| DBT一致性 | 执行端页保护、局部复核、范围失效；无内核/MM通知或写入协调 |
| 附加过滤 | runtime::sys负责a64-exec线程过滤；不改上游stub过滤、SIGSYS虚拟化或共享布局 |
| 功能扩展 | 先核对用户态方案，必要内核/systrap扩展须另获明确授权 |

普通应用UID只改变进程权限条件，不能把gVisor原生stub的过滤直接装到有Rust翻译/ART的整个Worker。guest SVC继续由DBT交给gVisor，附加seccomp不承担syscall虚拟化。

```mermaid
flowchart LR
    U["固定上游源码"] --> ABI["布局 / 寄存器 / 队列 / futex"]
    R["实际交付源码"] --> ABI
    ABI --> D["逐项diff<br/>必要AMS接缝 / 元数据钩子 / 独立Android兼容"]
    D --> P["原协议定点 / 真实OCI"]
    P --> V["绑定确切源码与产物的验收证据"]
```

核对上游与交付的systrap树、Release/unmap、context最后引用、池关闭、FD次序、死亡唤醒和线程启动闸。bug优先隔离在a64shim；复用不增加共享字段、reset RPC、业务ACK或写入协调。

清理仅撤销专属memfd降级接入及其生成物，不回退必要AMS/DBT接入、树外binfmt/元数据钩子或独立statx/membarrier/hostfd兼容（按统一hostcompat框架收口）。上游pgalloc/memutil通用能力保留；不能把上游DiskBackedFile选项当作本产品补丁删除。

gVisor接入最小、单独提交；LISAFS消息/布局/编解码/协商与所选上游一致。源码diff与执行结果保存在独立审计产物，不将源码快照和阶段日记放入目标文档。

文件关联回收的区间记录只读取既有hosted mmap/munmap结果，维护FD引用使用量，不驱动源码失效、guest写入协调或原调度。不向gVisor文件提供者新增接口或通知；对象引用只稳定身份，实际FD由冷路径dup固定。来源复用限定在映射页列明的提供者和一致性条件。
