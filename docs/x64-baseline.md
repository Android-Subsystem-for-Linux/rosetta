# x86_64 基线(box64 路线)首轮半成品结果

2026-09-29 晚启动,完成 49/255 后按指示暂停。**36 通过、13 失败(73%)**。

启动前提:fault_sites 去重(80ac6ad)与 ld1/st1 lane 翻译(e49d7e7)落地;否则盒载阶段即 SIGILL/原地踏步,基线无从谈起。

## 失败清单与归类(全部已定位到桶)

| 失败件 | 结果码 | 归类 | 证据 |
| --- | --- | --- | --- |
| arch_prctl_test | rc=134 | box64 段/故障信号仿真局限(GetSetFS 故意触发异常,box64 以 SIGSEGV→SIG_DFL 中止) | 日志 "Unhandled signal caught, aborting" |
| mmap_test(MapFixed64) | rc=134 | box64 地址模型局限(64 位地址探测 vs 39 位 arena) | 同上,MapFixed64 处中止 |
| exceptions_test(Halt) | rc=134 | 同上(故意 hlt 触发异常被中止) | 同上 |
| seccomp_test | rc=134 | **harness 缺配**:需 `GVISOR_PLATFORM_SUPPORT` 环境变量(上游基线 harness 应设置),我们 runner 未给 x86_64 设置;maps 的 [vsyscall] 行是 x86_64 客体正常呈现(arm64 伪造修复不影响) | 日志 "variable does not contain VSYSCALL support information" |
| epoll_test(UnblockWithSignal) | rc=134 | box64 对 pthread_cancel 内部 dlopen(libgcc_s.so.1) 的解析失败 | 日志 "libgcc_s.so.1 must be installed for pthread_cancel to work" |
| capabilities_test | rc=124 | **fork 子进程挂起类**(见下) | 超时 |
| fork_test | rc=124 | 同上 | 超时 |
| socket_abstract_test | rc=124 | 同上 | 超时于 SetSocketRecvBufForceAboveMax |
| concurrency_test | rc=124 | 同上(MultiProcessMultithreaded 挂起;单进程多线程过,24.5s) | 超时 |
| exec_test | rc=124 | 同上(非确定性:另一次 run 曾通过) | 超时 |
| exec_binary_test | rc=124 | 同上(ElfTest.Execute fork+exec 协调挂起) | 超时 |
| exit_test | rc=124 | 同上(首个 fork 子测试) | 超时 |
| close_range_test | rc=124 | **性能型超时**:子测试能过但每个耗 ~256s(并发线程风暴慢路径),整件超时 | 日志子测试 256025ms/447344ms |

## fork 子进程挂起类的定位结论(暂停时状态)

已单项证通:fork、unshare(CLONE_NEWUSER)、子进程 sockopts、/proc/self/status、AutoCapability(prctl PR_CAPBSET_DROP 在我们环境返回失败,gVisor 语义差异,非挂起点)。锁定方向:**box64 对自杀式致命信号的仿真在我们的栈里不致死**——探针实测 `kill(self, SIGABRT)` 返回成功但进程继续执行(x86_64 syscall 号 62；中途曾误用 arm64 的 129,ENOSYS,系探针自残已甄别)。gtest 的 fork 失败路径(child `abort()`)因此在 box64 下挂起,父进程 waitpid 永久等待。该现象非确定性(同一测试不同 run 可过可挂)。

## 暂停时的其他未决项

- 全量基线只完成 49/255;剩余 206 件未跑(socket/tcp/wait 慢件集中在后半)。
- dynarec 缓存目录已接线未压测(缓存写入是否产生跨容器共享问题未知)。
- box64 信号仿真兼容(abort/kill 自杀路径)是后续最大单点;其余桶为 box64 原生局限或 harness 缺配。

## 复工入口

- 续跑:`TEST_ARCH=x86_64 bash tests/upstream/runner.sh`(nohup 脱离 harness 超时限制)。
- 排障工具:拒译指令字日志(在 git 历史 8e9e044 之前的 e49d7e7 中,unsup 限流片段)。
- 已通过的主链路:exec/fork+exec(部分)、alarm(信号)、32bit、hello、aio、mmap 大部分、epoll 大部分。
