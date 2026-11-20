# `/dev/shim` 执行接口

[Box64 兼容层](box64.md) · [xta64 与跨 ISA 调用](xta64.md) · [shim 概览](../shim/overview.md) · [代码生成](../shim/codegen.md) · [术语表](../guide/glossary.md)

普通 A64 Linux 程序用 `open`、`ioctl` 和 `mmap` 从 `/dev/shim` 取得一个可直接调用的函数，用它执行 x64 代码。xta64 就是这样的普通程序；shim 不识别它的私有结构、程序名或某段特殊指令。

```mermaid
sequenceDiagram
    participant P as A64 程序
    participant D as Sentry 的 /dev/shim
    participant E as executor 的 shim
    P->>D: open + SHIM_PREPARE_EXECUTION(配置)
    D-->>P: 执行映像 FD（一页只读文件）
    P->>D: mmap(PROT_READ | PROT_EXEC)
    D->>E: 既有 MappingControl.FilesUpdated + mmap，资源种类为执行映像
    loop 运行
        P->>E: 调用映像中的 enter(state)
        E->>E: 执行 x64，跨块衔接
        E-->>P: 事件 + 写回的 x64 状态
    end
```

准备阶段走一次 ioctl 和一次 mmap；之后每次进入、返回都是普通函数调用，不经过 Sentry、ioctl 或 D-Bus。映像经现有的映射文件通道交给 executor，没有新增 D-Bus 方法，见[映射文件](../ipc/mapping-files.md)。

## ioctl 与映像

C 类型和常量由 [`shim/abi/execution.rs`](../../shim/abi/execution.rs) 生成，不手写第二份布局；Sentry 的设备实现使用同源生成的 Go 常量。

| 操作 | 结果 |
|---|---|
| `ioctl(fd, SHIM_PREPARE_EXECUTION, &config)` | 返回一个 `O_CLOEXEC` 的映像 FD；未知命令为 `ENOTTY`，非法配置为 `EINVAL` |
| `mmap(NULL, EXECUTION_IMAGE_SIZE, PROT_READ \| PROT_EXEC, MAP_SHARED, image, 0)` | 映像偏移 `EXECUTION_ENTER` 是 enter 函数，`EXECUTION_RETURN` 是直接调用的返回点；不能取得写权限 |
| `close` / `munmap` | 按普通引用释放；关闭 FD 不影响已有映射，fork 的子进程继承映射 |

`ExecutionConfig` 在建立时固定：

| 字段 | 取值 |
|---|---|
| `isa` | `EXECUTION_ISA_X64` |
| `nan_mode` | 0 精确、1 原生（A64 NaN 规则） |
| `round_mode` | 0 精确、1 原生、2 只有整数转浮点用原生规则；原生规则的边界行为见[浮点契约](../shim/x64/floating-point.md) |
| `bridge_cache` | 0，或调用方提供的 `ExecutionBridgeCache` 的地址，见[直接调用](#直接调用-a64-函数) |

一个地址空间只有一组编译条件：映射第二个配置不同的映像会以 `EINVAL` 失败；exec 之后的新地址空间可以使用另一配置。入口身份来自映射本身：把映像的字节复制到普通内存只得到 UDF，执行时收到 `SIGILL`。

## 调用与状态

enter 是 AAPCS64 函数 `ExecutionEvent enter(const ExecutionStateView* state)`：按调用约定保存被调用方保存的寄存器、栈、线程指针和 FPCR，从 `state` 读入 x64 状态，从 RIP 开始执行，遇到需要调用方处理的事件时写回状态并返回。

| 视图 | 内容 |
|---|---|
| `ExecutionRegisters` | 16 个 GPR（x86 编码顺序）、RFLAGS、RIP、XMM0–15 与 YMM 高半部 |
| `ExecutionSegments` | FS、GS 基址 |
| `ExecutionFloatingPoint` | FCW/FSW/完整 FTW/FOP、选择子、MXCSR、FIP/FDP、ST(i) 的 80 位值（栈为空时是 MMi） |

三段分别给出地址，调用方可以直接使用已有的寄存器存储，调用期间保持可读写。并发 fork 可暂时撤销执行端映射。读入阶段发生缺页时保留 A64 调用参数，重新进入后仍能读取同一视图。写回阶段发生缺页时，执行端暂存原 x64 现场及待处理事件，使用 Sentry 的普通缺页路径建立映射。下次认领能匹配同一调用的 Context 后完成写回，期间可以迁移执行线程。

| 事件 | RIP 与 detail |
|---|---|
| `Retry` | 缺页或异步信号已按 Linux 语义交付给调用方的线程；用写回的状态再次调用 |
| `Syscall` | 越过 SYSCALL，RCX/R11 已按 SYSCALL 更新 |
| `Breakpoint` | 越过 INT3 |
| `Interrupt` | 指向 INT n；`detail` 低 8 位为向量、接着 8 位为指令长度 |
| `GeneralProtection`、`DivideError` | 指向故障指令 |
| `FloatingPoint` | 指向故障指令；`detail` 是 Linux `FPE_*` |
| `Unsupported` | shim 尚未实现的指令；没有另一个执行引擎回退 |

**调用方的 A64 信号处理器开始运行前，公开状态已写回。** 写回未完成时使用 enter 返回约定中的易失寄存器 x16 识别同一次调用，恢复时同时核对 Context 槽。调用方若另有私有状态副本，要在自己的信号处理器里同步。见 [xta64 的做法](xta64.md#浮点状态与信号)。

## 直接调用 A64 函数

调用方可以在 `bridge_cache` 中登记“x64 INT3 地址 → A64 函数 → x64 续点”。x64 执行到已登记地址上不带前缀的 INT3（单字节 CC）时，shim 不返回，而是按 AAPCS64 调用该函数：整数/指针参数 RDI、RSI、RDX、RCX、R8、R9 对应 x0–x5，浮点参数 XMM0–7 就是 V0–V7（x64 的 XMM0–15 驻留在原生 V0–15）；返回后 x0/x1 写入 RAX/RDX，浮点返回值已在 XMM0，然后从续点继续。目标函数可以进行系统调用或再次调用 enter；外层现场保存在 A64 栈上，返回时恢复。

| 规则 | 内容 |
|---|---|
| 槽位 | `EXECUTION_BRIDGE_SLOTS` 个，从 `(pc >> 2) & (SLOTS - 1)` 起线性探测至多 `EXECUTION_BRIDGE_PROBES` 项；`pc = 0` 表示空槽 |
| 发布 | 先写 `target`、`continuation`，再以 release 存储写 `pc`；shim 以 acquire 读取 |
| 失效 | 目标函数或 INT3 地址失效前清除对应条目；未命中时照常返回 `Breakpoint` |
| 页 | shim 可以按编译时探测到的槽生成代码，并去掉这些槽所在页的宿主写权限，之后的写入以写故障发现、重新编译。缓存宜按页对齐并独占所在页：与其他数据共页时那些数据的写入也会写故障，一页的写故障达到预算后不再折叠 |
| 续点 | 必须是一条 near RET（C3）。shim 返回时直接弹出 x64 栈顶的返回地址并转移；返回地址不低于 2^47、读取栈顶故障或走 Rust 回退路径时才从续点执行，由这条 RET 照常处理（非 canonical 时报告 #GP） |
| 签名 | 只登记全部参数都在寄存器中、返回值在 RAX/RDX 或 XMM0 的函数；可变参数、栈上参数、结构体与 x87 返回值由调用方处理 `Breakpoint`。浮点返回时 RAX/RDX 取 x0/x1 的任意值，SysV 中它们由调用方保存 |

## 实现位置

| 部分 | 代码 |
|---|---|
| 设备与映像 | `core/pkg/sentry/extensions/shim/`：ioctl 校验配置，建立一页 memfd，写入配置后只交出只读映射；映射经 FilesUpdated 带上资源种类 `EXECUTION_RESOURCE_IMAGE` |
| 映像导入 | `shim/src/runtime/files/execution.rs` 读取配置；`AddressSpace` 按映射偏移给出入口，并核对一个地址空间只有一组配置、直接调用缓存位于窗口内 |
| 入口与切换 | 前端把入口编译成切换出口；`runtime::gate` 与 `bridge.S` 在同一原生调用内完成进入、返回和直接调用，见 [xta64 与跨 ISA 调用](xta64.md) |
