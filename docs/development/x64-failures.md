# gVisor x64 诊断矩阵

[Box64 测试与诊断说明](x64-validation.md) · [验收契约](validation.md)

本表只属于 debug APK `2929164aba77ae2896acaa801c9d08b934274a4023543f50e4405bf43faec205` 的既有诊断。gVisor 原版 256 目标，186 通过、70 未通过；其中 16 项达到整目标 600 秒上限。**它不作为 x64 验收标准，不是待清零的验收清单；x64 验收使用 Box64 官方测试集。**

“完成”包括原版通过、失败和自行跳过的终态；缺失项不计通过。“包含已确认缺口”不表示同一目标里的其他失败或超时已经全部归因。来源依据见[分类说明](x64-validation.md#已核实的边界)。

| 目标 | 完成 / 原始子项 | 结果 | 已核实事实或定位状态 |
|---|---:|---|---|
| access_test | 19 / 19 | 失败 | raw faccessat 缺失；faccessat2 三项通过 |
| aio_test | 14 / 14 | 失败 | Box64 将 ARM64 的 io_setup 编号 0 当成未实现；全部 SetupContext 返回 ENOSYS |
| arch_prctl_test | 0 / 2 | 失败 | 缺少 arch_prctl libc 导出 |
| cgroup2_test | 32 / 86 | 超时 | PermChecksUseOpenTimeCreds 的 raw setresuid 返回 ENOSYS；子线程提前返回、主线程永久等待 Notify |
| cgroup_test | 17 / 56 | 超时 | 未定位，含未完成子项 |
| chown_test | 29 / 29 | 失败 | raw setresuid/setresgid 缺失；身份切换失败后出现连带权限断言 |
| exceptions_test | 14 / 14 | 失败 | Box64 的默认信号处理把 SIGSEGV/SIGTRAP 转为 abort；除零和浮点状态另受模拟策略影响，未全部归因 |
| exec_binary_test | 41 / 41 | 失败 | Box64 对 p_align=0 的 ELF 发生对齐下溢并尝试映射零地址；错误 ELF 的 exec 返回语义也被用户态装载器改变，其他差异仍需定位 |
| exec_test | 19 / 67 | 超时 | Box64 注入 5 个环境变量，Basic 系列退出码各多 50；后续超时仍需定位 |
| fadvise64_test | 4 / 4 | 失败 | 缺少 raw fadvise64 |
| fcntl_test | 56 / 95 | 超时 | 2 项 flags 转换加 O_LARGEFILE；14 项 raw fcntl 包装固定返回 0；后续多进程锁测试超时仍需定位 |
| fifo_test | 6 / 6 | 失败 | raw timer_create 返回 ENOSYS |
| flock_test | 34 / 34 | 失败 | 两项阻塞测试的 timer_create 辅助调用返回 ENOSYS；其余 32 项通过 |
| fork_test | 13 / 24 | 超时 | 未定位，含未完成子项 |
| fpsig_fork_test | 1 / 2 | 失败 | 与已知 MXCSR 信号缺陷吻合；提前中止 |
| fpsig_mut_test | 1 / 1 | 失败 | Box64 信号处理保留旧 XMM，返回时恢复旧快照；与处理器入口及修改 fpstate 的两处断言吻合 |
| fpsig_nested_test | 1 / 1 | 失败 | Box64 信号入口未清空模拟 XMM，与两层入口仍看到原值的断言吻合 |
| getdents_test | 13 / 36 | 失败 | 旧 getdents 转换提前结束；TooLargeSize 在 Box64 内按 2 GiB 参数 alloca，目标提前中止 |
| host_pty_test | 3 / 3 | 失败 | Termios2 真实宿主错误 |
| inotify_test | 77 / 77 | 失败 | Exec 的可执行文件格式预读额外产生 open/read/close，实际 9 个事件而原版预期 3 个；其余 76 项通过 |
| iouring_test | 26 / 26 | 失败 | 实验功能保持关闭 |
| keys_test | 32 / 32 | 失败 | raw keyctl 缺失，实际返回 ENOSYS |
| kill_test | 12 / 12 | 失败 | ChildDropsPrivsCannotKill 的 rt_sigqueueinfo 缺失；其余 11 项通过 |
| link_test | 23 / 23 | 失败 | 两个子项分别在 raw linkat/fchdir 得到 ENOSYS；其余 21 项通过 |
| mlock_test | 20 / 20 | 失败 | 缺少 raw mlock2 |
| mmap_test | 15 / 119 | 失败 | 在已接受不支持的 48 TiB MapFixed64 中止；其余 104 项未完成 |
| mount_fd_test | 33 / 33 | 失败 | raw fsopen/fsconfig/fsmount/fspick 缺失，实际返回 ENOSYS |
| mount_test | 105 / 110 | 超时 | 未定位，含未完成子项 |
| mq_test | 19 / 19 | 失败 | 唯一失败在 raw setresuid 得到 ENOSYS |
| msgqueue_test | 36 / 36 | 失败 | 唯一失败在 raw setresuid 得到 ENOSYS |
| open_test | 16 / 37 | 失败 | Fault 传入 NULL；Box64 的 open 包装先在用户态解析路径，未将坏指针交给内核返回 EFAULT |
| openat2_test | 28 / 50 | 失败 | 缺少 raw openat2；还包含未完成子项 |
| pidfd_test | 32 / 34 | 超时 | raw pidfd_open 的编号 434 被误接为 fchmodat，clone3 等入口缺失；末尾启动竞态超时仍需定位 |
| pipe_test | 160 / 160 | 失败 | Box64 的 F_GETFL 转换加入 O_LARGEFILE，4 项 Flags 断言出现额外 32768 |
| posix_acl_test | 111 / 111 | 失败 | 部分 raw xattr 缺失 |
| ppoll_test | 9 / 9 | 失败 | raw ppoll 缺失，全部返回 ENOSYS |
| prctl_setuid_test | 4 / 6 | 超时 | 未定位，含未完成子项 |
| prctl_test | 13 / 13 | 失败 | TaggedAddrCtrl 直接转发 ARM64；OrphansReparentedToSubreaper 使用的原版 Go helper 在 Box64 raw clone TLS 路径启动失败；其他差异不合并归因 |
| priority_test | 19 / 19 | 失败 | 4 项 ioprio_get 辅助调用返回 ENOSYS；其余 15 项通过 |
| proc_pid_smaps_test | 4 / 4 | 失败 | Box64 的 mprotect 为 PROT_WRITE 显式加入 PROT_READ，smaps 因而显示 rd |
| proc_pid_uid_gid_map_test | 22 / 22 | 失败 | 子进程报 double free 并以 SIGABRT 退出，与已核实的 Box64 libc clone 回调重复释放吻合 |
| proc_test | 81 / 146 | 超时 | Box64 未统一改写 thread-self/PID exe、ARM64 auxv 与模拟环境；虚构 cpuinfo 返回可写 FD；flags 和末尾等待等差异仍需定位 |
| processes_test | 1 / 5 | 超时 | 未定位，含未完成子项 |
| ptrace_test | 11 / 36 | 超时 | 未定位，含未完成子项 |
| rtsignal_test | 4 / 4 | 失败 | 3 项 raw rt_sigqueueinfo 缺失；另一项通过 |
| seccomp_test | 21 / 21 | 失败 | Box64 忽略 x64 seccomp 调用 |
| semaphore_test | 30 / 30 | 失败 | SEM_STAT/SEM_STAT_ANY 的包装未回写转换结果；权限子项另受 raw setresuid 缺失影响 |
| setns_test | 9 / 9 | 失败 | 四项 clone 子进程报 double free 并以 SIGABRT 退出，与 Box64 回调重复释放吻合；其余 5 项通过 |
| sigaction_test | 7 / 7 | 失败 | Box64 普通信号的 rt_sigaction 包装忽略错误 sigsetsize，返回成功而非 EINVAL |
| sigaltstack_test | 5 / 5 | 失败 | 禁用栈仍返回 init_stack；不完整判断当前栈及禁止在栈上修改；递归信号帧未检查备用栈下界，WalksOffBottom 未按预期终止 |
| signalfd_test | 3 / 18 | 失败 | 缺少 sigqueue libc 导出；后续子项未完成 |
| sigreturn_test | 2 / 2 | 失败 | BadHandler 应以 SIGSEGV 退出，Box64 默认信号包装却调用 abort，实际为 SIGABRT；另一项通过 |
| socket_bind_to_device_distribution_test | 12 / 16 | 超时 | 未定位，含未完成子项 |
| socket_inet_loopback_isolated_test | 12 / 166 | 超时 | 未定位，含未完成子项 |
| socket_inet_loopback_test | 502 / 535 | 超时 | 未定位，含未完成子项 |
| socket_ip_tcp_generic_loopback_test | 792 / 792 | 失败 | TCPCork 首次失败、暖态通过；见诊断说明 |
| socket_netlink_netfilter_test | 251 / 251 | 失败 | nftables 保持关闭 |
| socket_unix_pair_test | 0 / 889 | 超时 | 首项 5000 次 fork 竞态超时；后续 888 项未执行 |
| splice_test | 29 / 29 | 失败 | raw timer_create 返回 ENOSYS |
| sticky_test | 5 / 5 | 失败 | raw setresuid/setresgid 缺失，身份切换失败 |
| sync_test | 5 / 5 | 失败 | raw sync 缺失 |
| syslog_test | 2 / 2 | 失败 | raw syslog 缺失 |
| sysret_test | 3 / 3 | 失败 | PTRACE_SETREGSET 未转换 x64 寄存器布局 |
| timers_test | 12 / 14 | 失败 | raw timer_create 缺失；仍有未完成子项 |
| truncate_test | 11 / 11 | 失败 | raw truncate 缺失 |
| uidgid_test | 12 / 12 | 失败 | raw setresuid/setresgid 缺失 |
| vfork_test | 4 / 4 | 失败 | Box64 明确用普通 fork 实现 vfork，3 项父进程应等待的断言失败 |
| vsyscall_test | 1 / 1 | 失败 | Box64 用地址跳转桥模拟 vsyscall，未提供真实 [vsyscall] 映射；唯一失败是原版 /proc/self/maps 的可见性断言 |
| wait_test | 9 / 64 | 超时 | 未定位，含未完成子项 |
| xattr_test | 46 / 46 | 失败 | XattrWithOPath 的 raw fsetxattr/fgetxattr/fremovexattr 缺失；其余 44 项通过、1 项原版跳过 |
