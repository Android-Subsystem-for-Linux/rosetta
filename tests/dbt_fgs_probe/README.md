# DBT 产品执行路径探针

本 APK 仅用于诊断，两个 Service 在不同 AMS 进程内调用同一产品 Engine、原版 systrap 队列及寄存器协议。产品仍只有 Supervisor 是 FGS。探针要求 arm64、4 KiB Android。2026-10-02 已在 API 36 arm64 模拟器完成 A/B × 三种信号次序六轮，每轮 113 个差分案例通过，四个 SM3/SM4 案例因 HWCAP 缺失跳过；不代表完整 ISA、baseline 或性能已验收。

编译：`./gradlew :app:assembleDebug :tests:dbt_fgs_probe:assembleDebug`。用户于 2026-10-02 明确允许现在安装与运行针对性探针，暂不运行完整 baseline；实际结果另行留存，不能从编译成功推断通过。

`signal_order` 接受三个值：`rust_only`、`go_before` 和 `go_after`。旧的 `load_go=true` 等价于 `go_before`。后加载模式先安装 Rust 的信号处理器，再装载并调用 Go 导出入口，确保 Go 已完成初始化；每种 Go 模式都在 DBT 前后检查真实空指针 SIGSEGV 恢复和 SIGUSR2 通知，并在执行期间并发分配与 GC。SIGUSR1 留给 ART。所有模式还并发运行 ART 分配、异常与 GC 活动，完成日志带加载次序和真实 PID。

功能检查包括：失败 mmap 的 FD 顺序、EINTR 后接收原 FD、同现场 syscall 续跑、不同 ContextID 交接、完整现场、取指/栈故障、虚拟 TLS、独占压力、迁移、代码别名、发布同步及 remap。另检查无通知的后继改写在任务重取后撤销旧直连。最后停止两个正在零 syscall 循环的真实线程并拒绝重启，分别记录 stop_ns 和 interrupt_ns。差分矩阵比较全部 GPR/FPSIMD、标志、访存和故障语义，HWCAP 缺项单列。

`cross_process=true` 时绑定另一个 Service，仅让它担任写入方。通过 Binder 复制 memfd，远端 pwrite 返回真实 PID，原生侧要求 PID 与执行方不同。覆盖无通知改写运行循环、dirty 独占内部回边，两处 EXEC 别名都须更新。此诊断检验产品 Engine，尚不能替代生产 sentry 和全部 MM 写入的完整集成。内核通知和写入协调接口均已删除，gVisor 已直接 reset 到它们之前。

`instruction_sync` 关闭周期源码观察以排除异步兜底：先预热旧后继，guest 发布 entered 并等待 ready，写入者改码后再发布 ready。NOP 对照应保持旧值，ISB 必须取得新值，核对完整现场；跨进程模式同样执行。仅诊断 feature 提供观察暂停，不改产品共享 ABI 或 Binder 接口。2026-10-03 的六轮 A/B × 三种信号次序均通过，结果在 instruction-sync。

运行并留存结果：

```sh
python3 tests/dbt_fgs_probe/run_probe.py --serial emulator-5562 \
  --output .tools/dbt-probe-new-run --install --roles A B \
  --orders rust_only go_before go_after --cross-process
```

输出目录必须是新目录。脚本仅运行诊断 APK，保留 APK、库哈希、设备信息、每轮 logcat 和结果；唯一 run_id 避免旧日志误判，默认每轮超时 60 秒。两进程按轮次顺序运行，避免某一轮结束时退出进程干扰另一轮的远端写入方。原生库在初始化时先预留连续窗口，信号安装仍遵循 signal_order。

最新 probe-007 六轮还覆盖未知动态/跨页独占、全部 GPR/Q 压力与 25 个动态取指故障；仅说明当前模拟器行为，不能据此证明敏感硬件上的独占进展。通用路径仍有辅助访存，继续完善。

`lifecycle_guest.S` 是无 libc 的真实 OCI 输入：默认打印并退出，`spin` 保持零 syscall 循环，`fork` 执行 clone/wait4。使用 NDK arm64 clang 的 `-nostdlib -static -Wl,-e,_start -Wl,-z,max-page-size=4096` 编译。通过产品 CLI 的 run/exec/pause/resume/kill/delete 验证，非上游 baseline；probe-006 保存本轮配置和原始结果。CLI 的 exec 使用已有 IContainer.exec 对象接口，stdin EOF 关闭 guest 写端后仍监听客户端断开。

撤回协调器和环境配置后的最新生命周期证据在 `.tools/handoffs/01a0d6a4-history/lifecycle-final/`：35 秒无门铃后分别在 running/paused 状态杀掉 Supervisor，AMS 的 sticky FGS 重启须保留三个原 worker PID；之后验证控制操作和回收。连续 Exec 的 FD 数未增长，四类进程死亡及 clone/wait4 通过。最初在临时启动豁免内通过的结果不能证明后台恢复，日志保留该差异。它不替代 72 小时与最终 baseline。

统一执行时三种信号次序须分别在 A/B 两个进程运行，保存 APK/ELF 哈希、原始 logcat、进程与页大小信息，并要求全部功能检查通过。APK 每次完成后结束所在诊断进程，下一次从新进程验证安装次序；长稳验证须使用最终持续工作负载，不能把一次性探针计为 72 小时稳定性。
