# 验收结果

[文档目录](../README.md) · [验收契约](../development/validation.md) · [Box64 官方测试](../development/x64-validation.md)

除“新 shim 的 Hosted 验证”外，以下结果都属于旧执行端 a64shim 的 debug APK；产品切换到 shim 后需按[验收契约](../development/validation.md)重新执行。

## 新 shim 的 Hosted 验证

条件：真机（设备序列号 951bc1ce0622）、Cargo release 的独立 Executor 与 x64rt、原 Go Sentry/appfs，单核 `c0` 仅作诊断；不是 APK，也不是性能对照。x64 使用原版 Box64 测试 ELF、参数、动态运行库和参考输出逐项串行执行；普通软件诊断另使用 BusyBox 1.35.0 官方静态 x86_64 musl ELF。

| 范围 | 当前结果 |
|---|---|
| Box64 官方测试 | 当前实现尚不能宣称完整 34 项通过；A64 Linux 库 wrapping 未实现，必须按当前产物重新执行原测试集并保留原退出码与逐字节判定 |
| 普通 x64 软件 | BusyBox shell 的 fork/exec、管道、重定向、sort/uniq、cat、wc、cp/mv、硬/软链接、chmod/touch/stat、find/grep/sed/awk、cmp/rm 与 16 MiB 零数据 sha256sum 工作流 exit 0 且 stderr 为空；内容哈希与独立计算一致。原版 Box64 在该静态 BusyBox shell 输入上以 139 退出，未记作此工作流的对照通过 |
| 进程与线程 | `fork`、`clone`/`clone3`、pthread 创建与 join、10 线程同步、`vfork + execve + wait4` 均通过对应官方或独立探针；`execve` 保留自定义 argv0、环境、FD 与 CLOEXEC；`execveat` 支持绝对路径、cwd 与目录 FD 相对路径，以及 `AT_EMPTY_PATH` 和 `AT_SYMLINK_NOFOLLOW`；最终 symlink 拒绝、空路径缺 flag、非法 flags、原 FD 的 CLOEXEC 和内部 FD 回收均经实际探针验证 |
| 进程与运行库 ABI | `setsid/setpgid/getsid/getpgid/getpgrp`、`getrusage/times/sysinfo/gettimeofday`、`PR_SET_NAME/PR_GET_NAME`、`process_vm_readv/writev` 与 `membarrier(MEMBARRIER_CMD_QUERY)` 通过 |
| 身份与权限 | 同值 UID/GID 设置与查询、`getgroups`、`get/setrlimit`、`capget/capset` 与 `personality` 通过；`setfsuid/setfsgid` 返回 ENOSYS，当前凭据的 `setgroups` 返回 EPERM |
| pidfd 与 waitid | `pidfd_open/getfd/send_signal` 与 `waitid` 通过；子进程 PID、SIGTERM 终止状态及 pidfd 的 `POLLIN|POLLHUP` 事件一致，waitid 同时接入 vfork 运行时栈回收 |
| clone3 进程选项 | 不共享地址空间的 `clone3` 直接交由 Sentry 处理；`CLONE_PIDFD` 的 FD、子进程 exit 42 和 pidfd 事件，以及 `CLONE_PARENT_SETTID|CLONE_CHILD_SETTID` 的父子 TID 写回和 exit 37 通过；线程与 `CLONE_VM|VFORK` 不进入这条直传分支 |
| clone 自定义子栈与 TLS | 无 libc 的静态 x64 探针在 `CLONE_NEWNS` 下分别通过 `clone` 与 `clone3` 创建子进程；两个子任务均在指定新栈上完成实际写栈和 stdout 输出，父任务 `wait4` 核对 PID 与 exit 0。clone3 同时设置 `CLONE_SETTLS`，子任务经 `ARCH_GET_FS` 读回指定 x64 FS；最终 exit 42、stderr 为空。该探针不等于完整上游 `fork_test` 重跑 |
| x64 futex 与 program break | 原版 x86_64 `futex_test` 59/59 通过；同一最终产物按 11、20、8、10、10 个互斥过滤器完成，包含 `PIConcurrency/0` 和 `/1`。独立静态 ELF 探针验证初始 break 来自 x64 主程序页尾、已有映射冲突不覆盖、扩展页可写、收缩再扩展为零页；x64 与 A64 原生运行库不再共用 `brk` |
| YMM 与 XSAVE | 42 项真机测试覆盖双半部算术、32 字节装载/存储及对齐、movemask/VPTEST/VTESTPS/VTESTPD 合并、两种 widening、VZEROUPPER/VZEROALL、广播、跨 lane/半部内排列、插入、提取、立即数 blend、逐 lane 变量移位、重复装载、MOVNT 读写、掩码读写和打包转换。VPERM2F/I128 各 256 个控制字节、VPERMQ/VPERMPD 各 256 个控制字节、VPERMD/VPERMPS 动态索引、变量 VPERMILPS/PD、VINSERT 两个目的半部、MOVDDUP/SHDUP/SLDUP 的实际读取宽度、VBLENDPS/PD 与 VPBLENDD 全部控制字节、VPSLLVD/Q、VPSRLVD/Q 与 VPSRAVD 边界计数、寄存器别名与内存形式通过；广播覆盖 1/2/4/8/16 字节源。逐 BRK 恢复覆盖上述数据路径，计算结果只得到原始或完整 YMM；存储允许合法的 16 字节中间提交，但进入下一条指令前必须完整。XCR0 bit2 的 832 字节 XSAVE 往返、缺省初始化和 XGETBV=7 通过。静态信号探针中 `tgkill` 返回 0，handler 清空整个 YMM0 后 `rt_sigreturn` 逐字节恢复并 exit 40。完整 AVX/AVX2 未宣称完成 |
| 标量浮点转换 | CVTSS2SD/CVTSD2SS 的 legacy 与 VEX 寄存器/内存形式通过。窄化覆盖独立 NaN payload、最近舍入及三种有向舍入、精确 subnormal、上/下溢 MXCSR、未屏蔽 SNaN SIGFPE；所有 BRK 点只得到原始或完整目的、FPCR 与 MXCSR 状态 |
| 打包浮点转换 | CVTDQ2PS/CVTPS2PD/CVTDQ2PD/CVTPD2PS/CVTPD2DQ/CVTTPD2DQ 的 legacy、VEX.128、VEX.256 寄存器/内存形式均通过四种舍入模式；PS2PD 验证 NaN payload 与实际 lane 的 IE，DQ2PS 验证逐 lane inexact，PD2PS 验证 OE/UE，PD2DQ 验证 indefinite、IE/PE。所有 BRK 点只得到原始或完整状态；第二半部未屏蔽 SNaN 也恢复原 Q、FPCR 与 MXCSR |
| 掩码读写 | VMASKMOVPS/PD、VPMASKMOVD/Q 的 128/256 位装载与存储通过交替掩码、目的与掩码同号、全关闭越界地址抑制、窗口末尾单元素访问。装载 BRK 只得到原始或完整状态；存储 BRK 只保留已提交活动 lane，进入下一条指令前全部完成 |
| 调度与 CPU | `sched_set/getaffinity`、`sched_set/getscheduler`、`sched_set/getparam`、priority、`getcpu`、`sched_getattr` 与 `get_robust_list` 通过；`SCHED_OTHER` 下 `sched_rr_get_interval` 返回 EPERM，RR 策略语义尚未覆盖；`rseq` 注册返回 ENOSYS |
| 信号与上下文 | 64 个 disposition、标准 rt 信号帧、嵌套 handler、`rt_sigreturn`、实时信号、`SA_ONSTACK`、`sigaltstack`、`rt_sigpending` 与 `rt_sigsuspend` 通过独立探针；非法 sigreturn 强制 SIGSEGV；exec 后捕获信号重置、忽略信号查询与实际交付保持；`getcontext`/`swapcontext` 和 `pthread_cancel` 官方用例通过 |
| 文件状态标志 | `F_GETFL/F_SETFL` 的 NONBLOCK、内核 LARGEFILE、DIRECTORY 与 FD CLOEXEC 通过独立探针，x64/A64 不同位值双向转换 |
| 映射与 memfd | `memfd_create`、`F_ADD_SEALS/F_GET_SEALS`、sealed 写入 EPERM、只读共享映射、`msync/mincore` 与 `F_GETPIPE_SZ/F_SETPIPE_SZ` 通过 |
| SysV 共享内存 | `shmget/shmat/shmctl(IPC_STAT/IPC_RMID)/shmdt` 的 4 KiB 段读写、attach 计数和完整生命周期通过 |
| SysV 信号量 | `semget/semop/semctl/semtimedop` 的 P/V、GETVAL/SETVAL 和 IPC_RMID 通过 |
| POSIX 消息队列 | `mq_open/mq_close/mq_unlink` 的创建、关闭与删除通过；当前 gVisor 对 `mq_getsetattr/mq_notify/mq_timedsend/mq_timedreceive` 返回 ENOSYS，未记为完整消息队列支持 |
| 内存锁定 | 单页 `mlock/mlock2/munlock` 与 `munlockall` 通过；`mlockall(MCL_CURRENT)` 在当前资源限制下返回 ENOMEM |
| 零拷贝数据路径 | `splice` 的 memfd→pipe 数据与 `tee` 的原始/复制数据通过；`vmsplice` 返回 ENOSYS |
| 定位向量 I/O | `preadv/pwritev` 与 `preadv2/pwritev2` 的多 iovec 非零偏移读写通过，64 位 `pos_l` 与 flags 原样转换 |
| 文件锁 | `flock` 的 open-description 冲突与解锁、`F_OFD_SETLK/F_OFD_GETLK` 的加锁、冲突查询和解锁通过 |
| 现代文件 ABI | `statx`、`copy_file_range`、`faccessat2`、`close_range`、`openat2`（24 字节 `open_how`）、`truncate/ftruncate`、`chown/fchown/lchown/fchownat` 与 `renameat2(flags=0)` 通过；当前 appfs 对 `RENAME_NOREPLACE` 返回 EINVAL，不使用检查后再 rename 的非原子回退 |
| 路径与文件系统信息 | `chdir/fchdir` 后的 cwd 恢复、`statfs/fstatfs` 经 statvfs 返回的 bsize/fsid，以及 `readlink` 目标文本通过；旧 readlink 与 readlinkat 共用实现 |
| 等待与持久化 | `poll/select/ppoll/pselect6` 与 `epoll_create/create1/ctl/wait/pwait` 的真实 pipe 可读事件通过，包括 epoll 12/16 字节布局转换；`eventfd` 计数、`signalfd` 信号、`timerfd` 到期通过；`fallocate` 的尺寸扩展、`fsync/fdatasync/syncfs/sync_file_range/fadvise64` 通过；`readahead` 在当前 appfs 返回 EINVAL |
| FIFO | `mknod/mknodat` 在 guest tmpfs 创建 FIFO 及非阻塞读写通过；宿主 appfs 的 FIFO 创建返回 EACCES 的既有策略保持不变 |
| inotify | 旧 `inotify_init`、`inotify_add_watch/inotify_rm_watch` 通过；guest tmpfs 的 `IN_CREATE` 事件包含正确 wd、mask 与文件名 |
| 传统与 POSIX 定时器 | `setitimer/getitimer` 的真实 SIGALRM、`alarm` 设置/取消、`clock_getres`、`time` 与 `timer_create/settime/gettime/getoverrun/delete` 通过；A64 缺失的旧 alarm/time 分别用 getitimer+setitimer 和 gettimeofday 等价转换 |
| 旧文件时间接口 | `utime` 的秒级时间、`utimes/futimesat` 的微秒到纳秒转换及 NULL 当前时间语义通过；统一经 `utimensat` 实现 |
| Socket | UNIX socketpair、`sendto/recvfrom`、`sendmsg/recvmsg`、`shutdown`、`bind/listen/connect/accept`、`SO_RCVTIMEO` 与 `getsockname` 通过；IPv4 loopback TCP/UDP 与 `accept4(SOCK_CLOEXEC)` 通过；stream 的合法部分读取按原语义保留 |
| 长时间运行 | 5000 次 `getpid` 与 100 次信号交付/返回通过；A64 dispatcher 不再逐次累积废弃栈帧 |
| 持久 Artifact 缓存 | 同一 dataDir 的 Cache 重建后按入口、完整 Source/deferred 命中，不同入口、Target、源码和延迟记录不误命中；Hosted Code 重建发布缓存产物，重载 NOP/RET Artifact 实际执行到 Return。损坏负载删除、跨组同键按 rowid 淘汰、单组预算、SQLITE_FULL 新包回滚与 usage 一致、事务 started/written/committed 三点 SIGKILL 后只见完整包、内存 LRU、存储不可用时内存复用与线程停止均通过。两个独立 Hosted 进程复用同一 dataDir 时，test01 第二次运行实际命中 509 个 Artifact，16 MiB SHA-256 命中 327 个，退出和输出保持正确。无普通绝对数据地址依赖 Artifact 已在新页实际执行，绝对 JMP/CALL、LR、本地 RET 续点、ADR/ADRP 和 LDR literal 均按新基址得到正确结果；同一 A64 gtest 列表的冷/暖两轮也通过。普通绝对内存地址的重定位和多块 bundle 仍未实现 |
| 未覆盖 | 完整 AVX/AVX2、更多 XSAVE 扩展、完整 Linux syscall/信号/生命周期、普通绝对内存地址的重定位、真机 Worker/UniFFI 产品接缝、A64 baseline、x64 gVisor 诊断和分层性能 |

另有固定 CPU7、Cargo release 的独立库测试：890 个真机执行测试中 806 项通过、84 项按文档条件 ignored、0 失败，含上述 YMM、XSAVE、BRK 恢复、持久缓存与全部其它指令/运行时测试。本轮使用 `--no-emission` 做完整 correctness 回归，仍执行全部产物结构断言，但不记作全量逐指令反汇编；该结果不依赖 Hosted 或 APK，也不构成产品性能结论。

这些结果只说明上述输入在独立 Hosted 环境成立，不能折算为普通软件全集或产品验收完成。原始 stdout、退出码、参考 diff 和产物 SHA-256 保存在被忽略的 `tests/build/reports/`，文档不链接实验中间物。

## ARM64 baseline

条件：自有 API36 模拟器（ARM64、4 KiB、8 CPU）；源码提交 2e97f60；debug APK；`tests/upstream` 原版 256 目标，Jobs2，按上游目标/分片时限。模拟器只证明正确性与时限，不是性能结果。

| 项目 | 结果 |
|---|---|
| 目标 | 256 个中 252 通过：有上游声明的 251 个通过 247 个，无声明的 5 个补充诊断全部通过 |
| 覆盖 | 462 个分片、14,044 个活动子项全部有终态；零超时 |
| 回退 | 历史 231、240、250、252 项通过集合逐项零回退 |
| 失败 | host_pty（Termios2 宿主权限）、iouring（实验功能关闭）、mmap（48 TiB MapFixed64 超出窗口）、socket_netlink_netfilter（nftables 关闭），共 279 个失败子项；均为[已知限制](../architecture/overview.md#已知限制)，没有转为通过 |

sigstop_test 五项共用上游 300 秒预算，实际 284.9 秒；第四项（100 线程 × 10 次 fork）占大部分时间，余量约 15 秒，不能视为性能问题已解决。同一 ELF 在同 App UID 下原生运行只需数秒。

## 定点验证

| 验证 | 条件 | 结果 |
|---|---|---|
| stub 复用与生命周期 | 真机、API26、API36；记录于 3759551 | 各 5 项，共 15 项通过；六个空闲实例保留，三轮复用全部原 Worker ID/Binder |
| 组件压力 | 同上 | 测试数据库占满 512 个组件预留（不启动 512 个进程）；回收六个 idle 后可创建另一容器，原 active 继续运行与暂停/恢复 |
| 清理与错误 | 同上 | 容器删除后原 Binder 全部死亡，无容器/Worker 残留；失败 exec 重试、停止 idle 后替换、失败 init 回收通过 |
| executor 最终退役 | API26/API36 模拟器与真机；记录于 3ff56cc | Go 定点每设备 700 个顶层测试，共 2,100 次；Android 定点 22 项（真实 Binder 重要绑定、原实例死亡、池满/压力退役、失败引导、空闲复用、管理停止后继续执行）；同一 APK 完整 baseline 252/256、零超时 |
| Mac runsc 接入 | API26/API36 模拟器；记录于 4ffce98 | 冷启动、暖 Binder 复用、并发 CLI、exec/信号、Supervisor 进程死亡后的管理恢复通过；空输入、17 字节、1 MiB 二进制逐字节一致，stdout/stderr 分离，Exit=37；8 MiB 输入背压时可取消；产品 Provider 注入 SDK 回调验证共享绑定、断连、死绑定重绑、迟到回调、拒绝与空 Binder；注入一次启动 ACK 丢失后两条流只发送一次业务 Start；连续 20 次 CLI 后 FD 数与 reverse 无增长 |

API26 没有 SDK 的 `onNullBinding` 回调，该错误路径直接调用产品自身 override 验证。

## x64：Box64 官方测试

条件：[测量设备](../development/performance.md#条件)；源码提交 2e97f60；debug APK；`tests/box64/runner.py`，Box64 上游提交 e2345d73 的 34 项 Linux x64 测试，每项独立容器、顺序执行。

| 项目 | 结果 |
|---|---|
| 完整集合 | 34/34 通过；同机原生 Box64 对照 34/34 通过 |
| 重复 | 重点六项各五对复测；全部 128 次执行原退出码为 0、stdout 逐字节匹配上游参考 |
| 回收 | 结束后容器与物理 Worker 无残留 |
