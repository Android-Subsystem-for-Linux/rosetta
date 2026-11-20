# x64：浮点运算与处理器状态

[x64 前端](overview.md) · [术语表](../../guide/glossary.md)

默认浮点快速路径优先使用 A64 原生指令，部分异常标志和 NaN 行为与 x86 不同。需要这些语义的程序可关闭对应快速选项；这不表示所有 x87、SSE 或 AVX 指令已经实现。

MXCSR 保存 x64 浮点控制与异常位，FPCR/FPSR 是 A64 对应寄存器。NaN 表示非数值结果，lane 是向量元素；IE/DE/ZE/OE/UE/PE 分别表示无效、非规格化输入、除零、溢出、下溢和精度异常。

```mermaid
flowchart LR
    I["SSE 浮点指令"] --> O{"指令与快速选项"}
    O -->|允许快速处理| F["原生浮点运算"]
    O -->|精确处理| P["运算、结果修正、异常检查"]
    F --> R["提交目的值"]
    P --> M["更新 MXCSR 或交付异常"]
```

## x64 SSE 浮点

SSE 浮点有两条路径。快速路径与原版 Box64 的默认配置（`BOX64_DYNAREC_FASTNAN=1`、`BOX64_DYNAREC_FASTROUND=1`）相同，直接映射为原生 FP 指令：

| x64 指令 | 生成代码 | 与 x86 的差异 | 由哪个选项控制 |
|---|---|---|---|
| ADD/SUB/MUL/DIV SS/SD/PS/PD | 一条 FADD/FSUB/FMUL/FDIV；标量形式另用 INS 保留目的高 lane | 无效运算得到 A64 默认 NaN（正号），x86 为负号 QNaN；MXCSR 异常标志不更新，未屏蔽异常不交付 `#XM` | FASTNAN |
| UCOMIS/COMIS | FCMP / FCMPE 后按 NZCV 写 ZF/PF/CF，清 OF/SF/AF | IE 不并入 MXCSR，未屏蔽 IE 不交付 `#XM` | FASTNAN |
| CVTSI2SS/CVTSI2SD | SCVTF 加一条 INS（目的即左源时） | 结果相同；PE 不并入 MXCSR | FASTROUND 为 1 或 2 |
| CVT(T)SS2SI/CVT(T)SD2SI | 非截断形式先 FRINTI，再 FCVTZS 与四条无分支修正 | 结果相同，NaN 与超范围仍得到 x86 的 indefinite（`0x80000000` 或 `1<<63`）；IE/PE 不并入 MXCSR | FASTROUND 为 1 |
| ROUNDSS/SD/PS/PD | 一条 FRINTN/M/P/Z（立即数模式）或 FRINTI（MXCSR 模式）；标量另用 INS | 结果与 NaN quiet 化相同；PE/IE 不并入 MXCSR | FASTROUND 为 1 |

### 舍入与异常状态

x64 执行期间 FPCR 的 RMode/FZ 始终与 MXCSR 一致：LDMXCSR、FXRSTOR、XRSTOR 写入 MXCSR 时同步 FPCR，进入 x64 时按公开状态的 MXCSR 设置 FPCR，因此快速路径的舍入方向无需逐条设置，转换与 ROUND 的结果值和精确路径相同。异常标志只累计在 FPSR 中，STMXCSR 读出的是最后一次精确路径提交的值；Box64 默认同样不同步（仅 `BOX64_SSE_FLUSHTO0=1` 时在 STMXCSR 合并 FPSR）。

精确路径覆盖其余 SSE 浮点指令（SQRT、MIN/MAX、DPPS、精度转换、打包整数转换、HADD/HSUB/ADDSUB、CMPPS/CMPSS 谓词），以及选项关闭时的上表各项：入口按 MXCSR 设置 FPCR 并清 FPSR 的累计位，按 x86 规则修正 NaN，逐条把 IE/DE/ZE/OE/UE/PE 并入 MXCSR，未屏蔽异常在提交结果前交付 `#XM`。

标量 MIN/MAX 的两个输入都有序时，FCMP 加 FCSEL 已经是 x86 的选择（相等取第二源，含 ±0），也不产生异常；热路径在写目的之前只有 FCMP、B.VS、FCSEL 和 IE 清零四条。任一输入是 NaN 时转到产物尾部的冷路径：按 x86 规则分类 SNaN，未屏蔽 IE 时交付 `#XM`，第二源是 SNaN 时结果取其静默形式，再把 IE 并入 MXCSR 后回到热路径写目的。冷路径沿用热路径的恢复区间，任意原生字被打断都恢复为指令前或指令完成。

UCOMIS/COMIS 之后紧随的 ADC/SBB 用一条 CSET 从 FCMP 的 NZCV 取 CF（LT，即 N≠V），不经条件分支；比较结果随机时分支会频繁误预测。

### 设置快速选项

在 OCI 的 `process.env` 中设置以下变量；xta64 的 Box64 兼容层也会读取 rcfile 配置。

| 变量 | 接受值 | 作用 |
|---|---|---|
| `BOX64_DYNAREC_FASTNAN` | 0 / 1（默认） | 关闭 / 开启上表的算术与比较快速路径 |
| `BOX64_DYNAREC_FASTROUND` | 0 / 1（默认）/ 2 | 精确处理 / 开启转换与舍入快速路径 / 只让整数转浮点走快速路径 |

xta64 取得执行映像时把 Box64 已解析的这两个设置作为 `nan_mode`/`round_mode` 交给 [/dev/shim](../../x64/execution-device.md)，越界值使 ioctl 以 `EINVAL` 失败。这里使用 Box64 的同名配置，不调用它的 dynarec。

配置在一个地址空间内不变，x64 产物按它编译；executor 复用给配置不同的地址空间时撤销全部 x64 产物。持久缓存只按 attach 时的编译条件（Box64 默认值）分组，非默认选项下的 x64 产物只在进程内复用。Box64 rcfile 按库设置的选项（dynarec 的 `BOX64DRENV`）不区分，整个进程使用主程序的设置。

上游 CTest 清单对 `sse_intrinsics`、`avx_intrinsics`、`x87` 等测试设置了这些变量，验收运行器把清单的 `ENVIRONMENT` 属性作为 guest 环境传入（`BOX64_LD_LIBRARY_PATH` 除外，guest 内固定为 `/box64/x64lib`），因此官方测试在与 Box64 相同的设置下运行。

检查 STMXCSR 标志、解除 MXCSR 异常屏蔽或依赖 NaN 符号的程序，应核对快速选项是否符合自身要求。局部指令数量不能代表完整程序的性能，测量结果见[普通程序成本](../../results/shim.md)。

## x64 系统与 FP 状态

| 指令或状态 | 当前契约 |
|---|---|
| `CPUID` | 报告当前实际实现的厂商、基础 SSE/SSE2 等特性；不声明 AVX、XSAVE、RDTSCP、CET 或 MPX。未知叶返回零，不能把该模型当成完整硬件 CPUID |
| `RDTSC` | 与 Box64 默认 ARM64 路径及 Sentry/vDSO 使用同一 `CNTVCT_EL0` 计数域，只写 EDX:EAX，不改变 RFLAGS |
| `PAUSE`（`F3 90`） | 自旋等待提示，发射 A64 `YIELD`（与 Box64 默认 `dynarec_pause=1` 一致）。不是 NOP 的别名：漏掉它会让自旋等待退化为忙等，且带 `F3` 的其它形式仍须按具体编码区分，例如下表的 ENDBR64 |
| `ENDBR64`、禁用 CET 时的 `RDSSPD/RDSSPQ` | 按当前不暴露 CET 的特性模型执行为 NOP；RDSSP 保持目的寄存器，不伪造 shadow-stack 状态。INCSSP 和真正的 CET 切换未实现 |
| `FXSAVE/FXRSTOR` | 支持 512 字节、16 字节对齐映像及全部 XMM0–15；无 REX.W 时使用 32 位 FIP/FDP 和 FCS/FDS，REX.W 时使用 64 位 FIP/FDP。内部保留完整 x87 标签、环境、寄存器槽和 MXCSR |
| `WAIT/FWAIT` | 以 x87 控制字屏蔽状态字里的异常位。若仍有挂起异常，在该指令的 RIP 交付浮点异常，并按 Linux x86 的优先级选择 `si_code` |

例如，`FLDCW` 解除除零屏蔽后，先前记入状态字的除零异常会在后续 `FWAIT` 交付。指令语义和信号分类分别见 [Intel 指令手册](https://cdrdv2-public.intel.com/929356/334569-093-sdm-vol-2d.pdf) 与 [Linux x86 FPU 异常处理](https://github.com/torvalds/linux/blob/v6.12/arch/x86/kernel/fpu/core.c#L798-L834)。

FXSAVE 逐段提交内存，FXRSTOR 逐段提交已读取的寄存器状态；后续访存故障保留原 PC，全部成功才进入下一条。MXCSR 保留位在恢复任何状态前交付 `#GP`，当前掩码为 `0x0000ffbf`。FXSAVE 不写软件可用的 464–511 字节及映像中的保留槽。x87 运算已覆盖当前前端支持的指令族；未映射的形式明确报未实现，保存/恢复能力不等于完整 x87 覆盖。
