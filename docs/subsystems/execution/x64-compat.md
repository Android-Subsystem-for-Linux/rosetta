# x86_64 兼容层（xta64、Box64 与 `/dev/shim`）

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [x64 前端](x64-frontend.md) · [精确恢复](recovery.md) · [Box64 官方测试](../../testing/x64-validation.md) · [术语表](../../guide/glossary.md)

**容器里的 x86_64 ELF 由 `/mnt/asl/opt/xta64/boot` 启动。`boot` 由 Box64 兼容层（ELF 装载、动态链接、A64 库 wrapping、Linux ABI、回调、信号与线程）加上本项目的 Rust crate `xta64` 构成，通过内核虚拟设备 `/dev/shim` 把全部 x64 与 A64 指令交给 shim 执行，不使用 Box64 的解释器或 dynarec。**

```mermaid
flowchart TB
    X["容器内 x86_64 ELF"] --> F["Sentry binfmt 识别"]
    F --> B["/mnt/asl/opt/xta64/boot<br/>（decorfs 只读资源挂载）"]
    B --> C["Box64 兼容层（A64 代码）<br/>装载 · 动态链接 · 库 wrapping · ABI"]
    B --> XCode["guest x64 指令流"]
    C -->|"open / ioctl / mmap /dev/shim"| E["executor shim<br/>A64 与 x64 双前端"]
    XCode --> E
    E <-->|"asl 共享协议区与信号"| K["gVisor Sentry"]
```

原版 Box64 成品只作只读的功能与性能对照，不是 shim 的执行回退。

---

## 构建、资源版本与装载适配

`guest/xta64/BUILD.bazel` 直接由 Bazel 编排只读 `@box64_src` 归档源码与 Rust 入口（不依赖或修改上游 `CMakeLists.txt`），与固定版本 A64 glibc 一起打入 APK 的 `/mnt/asl/opt/`：

| 项目 | 契约 |
|---|---|
| 固定基线 | `@box64_src`（`remote_deps.archive`）固定于上游 [v0.4.4](https://github.com/ptitSeb/box64/releases/tag/v0.4.4)（`2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a`）；`@guest_glibc` 固定 Debian ARM64 `glibc 2.44-2`、`libgcc-s1 16.2.0-3`（SHA-256 均锁定在 `MODULE.bazel.lock`） |
| 打包位置 | `//guest/xta64:payload` → `/mnt/asl/opt/xta64/`（`boot`、配置、许可证、`SHA256SUMS`）；`@guest_glibc` → `/mnt/asl/opt/glibc/lib/`（`ld-linux-aarch64.so.1`、`libc.so.6`、`libgcc_s.so.1` 等），见[运行期资产](../kernel/assets-and-rootfs.md) |
| 跨语言生成 | `/dev/shim` ABI 单源位于 [`contracts/abi/shim/src/lib.rs`](../../../contracts/abi/shim/src/lib.rs)（`asl-abi-shim`），C 头文件由 `//tools/xta64-bindings` 派生、Go 常量由 `//tools/abi-codegen` 派生并在 Bazel 输出树生成；Box64 类型/函数由 `bindgen` 生成，Rust 导出符号由 `cbindgen` 生成并双向核对；`isSimpleWrapper` 清单由构建脚本预处理 `wrapper.c`（加 `-DARM64`）生成 |
| ELF 装载适配 | 链接器直接通过 `-Wl,--dynamic-linker=/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1` 与 `-Wl,--disable-new-dtags -Wl,-rpath,...` 写入 `PT_INTERP` 与 `DT_RPATH`，再经 `guest_elf_audit` 硬断言零 `DT_RUNPATH` 与零 `libc++.so*`/`libc++abi.so*` 依赖，保证 Box64 空环境重启 `boot`（`execve`）时无需注入 `LD_LIBRARY_PATH` |

---

## `/dev/shim` 执行接口

普通 A64 Linux 程序通过 `open`、`ioctl` 与 `mmap` 从 `/dev/shim` 取得可直接调用的 `enter(state)` 函数。准备阶段走一次 `ioctl` 和一次 `mmap`；之后进入、返回都是普通函数调用，不经过 Sentry 或 Binder。映像通过现有[映射文件通道](../ipc/executor-channel.md#映射文件协议与闲置缓存)以 `EXECUTION_RESOURCE_IMAGE` 资源种类交付给 executor。

```mermaid
sequenceDiagram
    participant P as A64 程序（如 xta64）
    participant D as Sentry 的 /dev/shim
    participant E as executor 的 shim
    P->>D: open + SHIM_PREPARE_EXECUTION(ExecutionConfig)
    D-->>P: 执行映像 FD（一页只读 memfd）
    P->>D: mmap(PROT_READ | PROT_EXEC)
    D->>E: IExecutor.filesUpdated + mmap（EXECUTION_RESOURCE_IMAGE）
    loop 运行
        P->>E: 调用映像中 EXECUTION_ENTER 处的 enter(state)
        E->>E: 执行 x64，跨块衔接
        E-->>P: ExecutionEvent + 写回的 x64 状态
    end
```

### `ioctl`、配置与状态视图

| 接口 / 结构 | 契约 |
|---|---|
| `SHIM_PREPARE_EXECUTION` | 返回 `O_CLOEXEC` 映像 FD；未知命令 `ENOTTY`，非法配置 `EINVAL`。`mmap` 仅允许 `PROT_READ \| PROT_EXEC`（禁止可写）；映像含 6 个固定偏移入口：`EXECUTION_ENTER`（+0，A64 常规入场）、`EXECUTION_RETURN`（+4，A64 bridge 返回点）、`EXECUTION_SYSCALL_RESTART`（+8，A64 直通 syscall 重启点）、`EXECUTION_SYSCALL_RESUME`（+12，A64 直通 syscall 恢复点）、`EXECUTION_CALL`（+16，A64 反向回调快入场）与 `EXECUTION_CALLBACK_RETURN`（+20，x64 反向回调哨兵返回点）；拷贝字节到普通内存仅得 `UDF`（`SIGILL`）。同一地址空间只允许一组配置（冲突 `EINVAL`），`fork` 继承，`exec` 后可重设 |
| `ExecutionConfig` | `isa = EXECUTION_ISA_X64`；`nan_mode`（0 精确 / 1 原生）；`round_mode`（0 精确 / 1 原生 / 2 仅整数转浮点原生）；`bridge_cache`（0 或 `ExecutionBridgeCache` 地址）；`syscall_map`（512 项 `u16`，`0` 表示禁用、`a64_nr + 1` 表示直通目标 A64 系统调用号，由 Sentry `validConfig` 逐项校验） |
| `ExecutionStateView` | 三段独立地址（`ExecutionRegisters`、`ExecutionSegments`、`ExecutionFloatingPoint`）及 `flags`（`EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL` 逐线程控制直通系统调用开关，如 Box64 SUD 开启时置位；`EXECUTION_VIEW_ZERO_YMM` / `EXECUTION_VIEW_ZERO_X87` 为调用方可选声明入场时 YMM 高半部或 `FTW == 0xffff` 且 MMX 全零）。读入缺页保留 A64 参数重试；写回缺页暂存 x64 现场经 Sentry 建映射后再完成写回 |
| `ExecutionEvent` | `Retry`（缺页/异步信号已交付）、`Syscall`（已越过 `SYSCALL`，RCX/R11 更新）、`Breakpoint`（已越过 `INT3`）、`Interrupt`（指向 `INT n`）、`GeneralProtection`/`DivideError`/`FloatingPoint`（指向故障指令）、`Unsupported`（未实现指令，无回退）、`Returned`（反向回调命中 `EXECUTION_CALLBACK_RETURN`，`detail` 携带 `RAX`） |

**调用方的 A64 信号处理器开始运行前，公开状态必然已写回。**

### 直接调用缓存（`ExecutionBridgeCache`）

调用方可在 `bridge_cache` 中登记“x64 单字节 `INT3` 地址 → A64 目标函数 → x64 续点（必须为 near `RET` `C3`）”：

- `EXECUTION_BRIDGE_SLOTS` 个槽，自 `(pc >> 2) & (SLOTS - 1)` 线性探测至多 `EXECUTION_BRIDGE_PROBES` 项（`pc = 0` 为空槽）；发布先写 `target`/`continuation` 再 release 写 `pc`，shim acquire 读取。
- 仅登记全寄存器传参（`RDI..R9 → x0..x5`、`XMM0..7 → V0..V7`）且返回在 `RAX/RDX` 或 `XMM0` 的函数；可变参数、栈参数、结构体与 x87 返回值走常规 `Breakpoint`。
- 缓存宜按页对齐并独占所在页，以便 shim 编译期[折叠缓存槽](cache-and-coherence.md#折叠的-guest-数据)时避免无关写入触发页写保护故障。

实现位置：设备与映像在 `runtime/core/sentry/pkg/sentry/extensions/shim/`，执行端导入在 `runtime/core/shim/src/runtime/files/execution.rs`，统一纯汇编原生互调层在 `runtime/core/shim/src/runtime/asm/{interwork.S,interwork_entry.S,interwork_callback.S}`，缺页/DIT/非空 x87 栈冷回退在 `runtime/core/shim/src/runtime/gate.rs`。

---

## xta64 执行循环、原生切换与 bridge 直接调用

### xta64 执行循环与信号同步

Box64 唯一执行入口 `Run(emu)` 由 `guest/xta64/src/run.rs` 实现：

```mermaid
flowchart TB
    A["Run(emu) 入口"] --> B["首次：open /dev/shim<br/>ioctl + mmap 执行映像"]
    B --> C["导入 x87 / MMX / MXCSR"]
    C --> D["调用 enter(state) 执行 x64"]
    D --> E["导出 x87 / MMX / MXCSR"]
    E --> F{"ExecutionEvent"}
    F -->|"Syscall"| G["EmuX64Syscall"]
    F -->|"Breakpoint"| H["EmuInt3<br/>库 wrapper 或信号"]
    F -->|"异常 / 未实现"| I["EmitSignal / UnimpOpcode"]
    G & H & I --> C
```

- 首次调用 `Run` 时把 Box64 已解析的 `BOX64_DYNAREC_FASTNAN`/`FASTROUND`、直接调用缓存与 77 项经 `x64syscall.c` 核实的无对齐/无标志转换直通系统调用表（`guest/xta64/src/syscalls.rs`，调试日志或 Wine 模式下全空）传给 `/dev/shim`；公开寄存器视图直接指向 `x64emu_t.regs`（编译期 `offset_of!` 断言布局一致），`ExecutionStateView.flags` 每轮按 `emu->sud_enabled` 同步，x87/MMX/MXCSR 以纯整数就近偶数舍入导入导出（不触碰 guest FPCR/FPSR）。
- `guest/xta64/interop/` 通过强制包含改名头文件零侵入包装 `@box64_src` 下 `src/` 中的 `libtools/signals.c`、`tools/bridge.c`、`os/sysinfo.c` 与 `dynarec/dynarec.c`（不改只读上游源码）：信号处理器在“导入完成至导出完成”窗口触发时先幂等导出公开状态再交 Box64；`FreeBridge` 卸载库前先清缓存；`DynaCall`（`guest/xta64/src/callback.rs`）在常规回调前提下跳过 `EmuRun`/`SigSetJmp`/`PushExit`，直接调用映像的 `EXECUTION_CALL`（`quitonlongjmp`/`need_jmpbuf`/非空 x87 栈等特殊情形原样委托 `xta64_dyna_call`）。

### 统一纯汇编互调层（`interwork`）、直通系统调用与反向回调

全部跨 ISA 原生互调统一经 `Frame.interwork` 首部 8 槽 4 字节分支表进入 `interwork.S` / `interwork_entry.S` / `interwork_callback.S`（DIT 下经 `shim_interwork_dit` 退回 Rust 冷路径 `Gate`），零 Rust 往返：

1. **常规入场与离场（`enter` / `leave`）**：`EXECUTION_ENTER` 与未命中简单缓存（或带前缀）的 `INT3`、状态型 `SYSCALL` 均在纯汇编中完成边界与读写探测、按需内联停放外层 bridge、5 指令 `fpcr_from_mxcsr`（`leave` 与 `callback_return` 同样以 `Frame.mxcsr` 整数换算代替串行 `MRS FPCR`）、8/16/32/64 位 `ADD`/`SUB`/`AND`/`OR`/`XOR`/`INC`/`DEC` 无分支延迟标志物化，并经 `LookupCache` 直跳目标。当调用方置位 `EXECUTION_VIEW_ZERO_YMM` / `EXECUTION_VIEW_ZERO_X87` 且地址空间未编译 256 位 VEX/XSAVE 或 x87/MMX/FXSAVE（`Code.x64_features` 随 `SHC3` 持久化单调锁存）且 `Frame.x64_dirty` 干净时，跳过 256 B `YMM` 高半部与 128 B `x87/MMX` 搬运（`xta64` 仅在 `FTW == 0xffff` 且 `mmx[0..8]` 全零时置 `ZERO_X87`，信号/fork/`EmuInt3` 改写 `ymm` 时撤下 `ZERO_YMM`）。罕见延迟标志、缺页或暂存 IC 非空时无副作用退回 `Gate`。
2. **高频 x64 `SYSCALL` 直达 Sentry**：`interwork_syscall` 用 8 条指令检查 `!(view.flags & DISABLE)` 与 `syscall_map[RAX]`；命中白名单的 77 项系统调用直接离场到 `State::run()`，L1 预写 `ExecutionStateView` 与 288 B A64 栈 `ExecutionCall` 后保持 `Frame` 为 `Isa::X64`，经 `platform/asl` 亲和门铃 `DOORBELL_RUN_AFFINE_RET` 零 `xta64` 往返直接回传 `ret_val`。阻塞迁移或 Checkpoint 恢复至 `EXECUTION_SYSCALL_RESUME` 重载 x64，`SA_RESTART` 恢复至 `EXECUTION_SYSCALL_RESTART`（强制重载 A64 浮点寄存器防 `D8..D15` 污染，推进 `PC += 4` 后重发）。
3. **反向回调直通（`EXECUTION_CALL` / `EXECUTION_CALLBACK_RETURN`）**：`xta64::callback::dyna_call` 经 `EXECUTION_CALL(target_pc, &view)` 在纯汇编内校验 `FTW == 0xffff` 并向 x64 栈压入 `EXECUTION_CALLBACK_RETURN` 哨兵后直跳 x64；x64 `RET` 命中哨兵后校验 `FTW == 0xffff`、写回 `RAX`/`RDX`/`R12..R15`/`XMM0`/`XMM1`/`x87_status`/`mxcsr` 并恢复 A64 调用方现场返回 `ExecutionExit::Returned`；非空 x87 栈（如 `long double` 返回）自动退回 `Gate::leave` 完整导出，回调中途出现 `INT3`/状态型 syscall/缺页时无缝衔接共享 `Run` 循环至 `Returned`。

### bridge 直接调用

xta64 在 `INT3` 慢路径首次遇到 `isSimpleWrapper(w) != 0` 的 bridge 时（日志未打开）将其登记到 `bridge_cache`。此后 x64 执行到该单字节 `INT3` 时不经过 Box64 wrapper，直接经 `interwork.S` 中的 `shim_bridge` 切换至 A64 目标函数并返回：

```mermaid
sequenceDiagram
    participant X as x64 生成码
    participant C as shim_bridge（调用）
    participant F as A64 目标（生成码）
    participant R as shim_bridge（返回）
    X->>C: CALL bridge，INT3 经 Frame.interwork 进入
    C->>C: 查缓存（已折叠则跳至 INTERWORK_BRIDGE_DIRECT），保存 544 B 记录到 A64 栈
    C->>F: 转换参数、LR 指向 EXECUTION_RETURN、直取预载出口槽或查 A64 查找缓存
    F->>R: RET 到映像返回点，进入 INTERWORK_BRIDGE_RETURN
    R->>R: 恢复 x64 现场，x0/x1 → RAX/RDX
    R->>X: 直接弹出 x64 栈顶返回地址并跳回调用方
```

- **低开销现场保存与热路径布局**：在调用方 A64 SP 下保存 544 字节 `ExecutionBridgeRecord`（SysV callee-saved GPR、RFLAGS、FPCR、FS/GS；XMM/YMM 由调用方保存不存入）；A64 `x19–x22` 即 x64 延迟标志记录自然保持；外层 `Frame.execution` 仅在交回 Sentry 或嵌套回调前才转存（`interwork_enter` / `interwork_callback_call` 内联停放或冷路径 `Gate::park`）。非 DIT 下 `EXECUTION_RETURN` 在跳转表直接指向 `shim_interwork_bridge_return`（省略二次间接跳板）；返回未停放时首探测收窄为 96 B 热头部（`+88 B`），经 64 B 对齐的 16 项 L1D 返回缓存（256 B）绕开 256 KiB `LookupCache`；冷停放探测/搬运与返回缓存未命中均外置以保持热路径直落；本线程私有的 `slot.pending` 检查使用普通 `LDR`。
- **浮点环境优化**：`bridge_direct` 由 `Frame.mxcsr` 纯整数换算当前 FPCR 替代串行 `MRS FPCR`；`bridge_return` 未停放热路径直接与 `Frame.execution.resume.fpcr` 比对（简单包装按 AAPCS64 不改 FPCR），同样免除串行 `MRS FPCR`（停放/嵌套冷路径保留 `MRS FPCR`）；FPSR 两侧共用不保存不切换（原每次往返四次读写 FPSR 占 SQLite `speedtest1` bridge 耗时约一半）。
- **编译期折叠与跨 ISA 常数出口槽**：单 `INT3` 及指向 `0xcc` 的经典/CET x64 PLT（`[ENDBR64;] JMP [got]`）在编译期折叠已登记槽，直接从 `Frame::INTERWORK_BRIDGE_DIRECT` 进入跳过探测与二次跳转，并附带指向 A64 目标的跨 ISA 常数出口槽（`ldr x24, =>slot`），已准入时直落 `shim_bridge_call_window` 跳过 A64 `LookupCache`；外层调用离开 `Frame` 后返回（含 checkpoint 恢复场景）先触及三段公开状态首尾页确认可写，再切回 x64，缺页时保留 A64 返回点走常规 Sentry 缺页。

---

## 已知上游边界与失败归属

| 范围 | 当前边界 |
|---|---|
| x64 `clone3` | 固定 Box64 v0.4.4 分派返回 `ENOSYS`，不能用 A64 `clone3` 替代 |
| 信号与 YMM 现场 | 尚未获得通过的完整 YMM 信号现场探针，见[验收覆盖边界](../../results/acceptance.md#覆盖边界) |
| 指令与内存序 | 完整 AVX/AVX2 与 x86 普通访存 TSO 顺序见 [x64 前端](x64-frontend.md) |

失败归属原则：本系统改变了同一 Box64 在普通 ARM64 Linux 上行为的由本系统修复；固定 Box64 兼容层自身缺口只记录边界，不 fork 或修改原版测试；尚未定位的保留失败不计通过。完整程序成本见[执行端实测](../../results/shim.md)。
