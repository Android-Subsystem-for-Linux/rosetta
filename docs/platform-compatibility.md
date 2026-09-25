# systrap 与 Android worker 的兼容边界

| systrap 原版依赖 | 当前接法 | 验证状态 |
| --- | --- | --- |
| `clone` 出独立 stub 地址空间，`ptrace` 管线程 | Android FGS Service 承载 guest；短时控制操作可按需使用 ptrace | 两个 FGS PID 中已完成跨进程共享页、映射和 guest `svc` |
| seccomp `SIGSYS` 拦截 | 一个 worker PID 一个 Gum Stalker；`svc` callout 写回原版 `ThreadContext` | 同上下文续跑、换上下文入口和缓存命中已通过设备探针 |
| `CLONE_FILES` 共享 sentry FD 表 | 控制 RPC 用 cookie/ACK/`SCM_RIGHTS`；`MapFile` 用同 UID 有序 FD socket | 两个 FGS PID 中已验证 |
| stub 的 `SIGCHLD` 帧给出原始 guest PC | Stalker 执行生成代码，异步中断须还原原始 PC 与完整寄存器 | 未完成；见下文 |
| stub 独立 altstack | Rust 原生线程独立 altstack，首次/换上下文用 Linux 信号帧恢复 | shell 与 FGS 入口已验证；guard SP 回退未完成 |

## 仍需决策的两项执行语义

**guard SP。** guest SP 落在可写页起点、下方是保护页时，原生 `svc` 可执行；Gum callout 的第一条 `stp x19, lr, [sp, #-144]!` 会先触发 SIGSEGV。固定版本的公开 `GumExceptor` 回调已在冷/热入口设备探针捕获该异常，原始 SP 与已检查寄存器仍完整。异常回退尚未向 systrap 上报并续跑。普通 syscall 应继续用 callout 直返，避免把每次系统调用都变成信号陷入。

**异步中断与并发代码改写。** 上游 systrap 暂停 stub 时直接得到原始 PC；Gum 信号帧中的 PC 是变换块地址。旧工程使用实时信号、slab→源地址映射和在 Gum 内部区间延期上报，这个方向可参考，但须核验信号打在生成的辅助指令期间时 x16/x17、SP、FP 是否仍代表 guest。公开的 `invalidate_for_thread` 对已停稳线程有效；运行中的单指令自环会使它在块入口持续重试，不能把它当异步中断原语。[Frida Gum 17.17.0 的实现](https://github.com/frida/frida-gum/blob/17.17.0/gum/backend-arm64/gumstalker-arm64.c)显示此行为。可研究“信号只在已标定的安全点取全帧，其他点延期”，或短时 ptrace 单步至安全点；两者都要验证真实性能与完整寄存器。`trust_threshold=-1` 只解决源字节改写检测，并会增加每次块进入的检查，不代替中断。

## 16 KB 宿主页风险

当前上游 arm64 gVisor 的 `hostarch.PageShift` 只有编译期 4 KB 与 64 KB 形态；导入的 systrap 和 Rust 映射路径按 4 KB `MAP_FIXED` 地址、长度及文件偏移运行。Android 15 起存在 16 KB 宿主页设备，[Android 官方要求](https://developer.android.com/guide/practices/page-sizes)原生应用检查这类 `mmap` 对齐。升级 AGP、NDK 与 ELF 对齐只解决装载 `.so` 的一部分，不能让内核接受 4 KB 粒度的固定映射。

可选方向是先以 4 KB Android 环境完成现有 arm64 baseline，再为 16 KB 宿主页设计与验证 gVisor 页大小适配；或立即投入 4 KB guest 子页在 16 KB 宿主页上的内存/权限模拟。前者需要处理“单 Go 二进制”与编译期 `PageShift` 的冲突，后者会增加每次映射、保护和缺页的复杂度。此处未擅自选定实现，16 KB 设备兼容尚未宣称达成。
