# x64：SIMD 向量数据路径

[x64 前端](overview.md) · [术语表](../../guide/glossary.md)

SIMD 是一条指令处理多个数据元素的方式，元素称为 lane。shim 将已支持的 x64 向量操作映射到 A64 NEON；256 位操作分成两个 128 位半部。下面的实现清单不等于完整 AVX/AVX2 支持。

XMM 是 128 位向量寄存器，YMM 是 256 位寄存器；VEX 是相关指令的编码前缀。widening 表示扩宽元素，movemask 将元素的符号位收集成整数掩码，shuffle/permute 表示重排元素。

```mermaid
flowchart LR
    Y["256 位 YMM 输入"] --> L["低 128 位：原生 V0–15"]
    Y --> H["高 128 位：Frame 保存"]
    L --> N["NEON 分半计算"]
    H --> N
    N --> R["按指令规则提交结果"]
```

## x64 SIMD 数据路径

x64 的 XMM0–15 固定驻留在原生 V0–15，YMM0–15 的高 128 位持久保存在 Frame.q16–31，不把整套 YMM 长期装入另一组原生寄存器。V16–31 供 x64 发射器暂用；宽操作分别计算两个半部，Q28–31 保存已用 XMM 原值，Q24–27 保存待提交的高半部结果，恢复记录只发布原始或完整状态。A64 仍装入、保存和恢复全部 32 个 Q；两种 ISA 复用现有入退场分支，没有新增向量缓存或寄存器副本。

| 指令 | 数据语义与发射 |
|---|---|
| MOVDQA/MOVDQU、MOVAPS/MOVUPS、MOVAPD/MOVUPD | 完整 128 位寄存器复制或访存；带 A 的形式检查 16 字节对齐，其余允许未对齐 |
| MOVD、MOVQ | GPR/XMM 与 32/64 位内存之间搬运；写 XMM 时清零传输宽度以上的位，写 32 位 GPR 时清零高 32 位；XMM 间 MOVQ 也清零高 64 位 |
| PAND/PANDN/POR/PXOR 及 AND/ANDN/OR/XOR 的 PS/PD 形式 | 位运算，寄存器形式对应一条 NEON；PANDN 是左操作数取反后与右操作数相与 |
| PADDB/W/D/Q、PSUBB/W/D/Q | 按 8/16/32/64 位 lane 做模加减，寄存器形式对应一条 NEON，不产生跨 lane 进位 |
| PMULLW/D、PMULHW/HUW、PMULDQ/UDQ、PMADDWD | 低位乘积对应一条 MUL；高位乘积用两条扩宽乘法加 UZP2；偶数 32 位元素先选位再扩宽乘法；有符号 16 位乘加用两条 SMULL 加 ADDP |
| PSLLW/D/Q、PSRLW/D/Q、PSRAW/D | 各 lane 共用完整低 64 位计数，立即数保留全部 8 位；逻辑移位超宽归零，算术右移超宽按符号填充。有效非零立即数对应一条 NEON，变量计数先限幅再 USHL/SSHL |
| PSLLDQ、PSRLDQ | 按字节移动整个 XMM；零计数不发射数据指令，1–15 字节用零向量与 EXT，至少 16 字节归零 |
| PCMPEQB/W/D/Q、PCMPGTB/W/D/Q | 逐元素相等或有符号大于比较，真为全 1、假为全 0；对应 CMEQ/CMGT，不修改 RFLAGS。Q 形式分别属于 SSE4.1 和 SSE4.2 |
| PUNPCKL/H BW、WD、DQ、QDQ | 交错排列两输入的低半或高半元素，对应一条 ZIP1/ZIP2 |
| PMOVMSKB、MOVMSKPS/PD | 将各字节、32 位或 64 位元素的最高位压成 GPR 掩码，高位清零；7/5/4 条原生指令，无常量池或 helper |
| PSHUFD、PSHUFLW/HW | 完整保留源数据中未重排的部分；立即数在编译时选择复制、广播、REV/EXT 或 DUP/INS 序列 |
| 已映射的 VEX lane-wise 形式 | VEX.128 复用对应 128 位语义并清零目的 YMM 高半部；VEX.256 分别计算低/高半部，movemask 与 VPTEST 合并两个半部结果，widening 按实际源宽度选择原 XMM 切片 |
| VBROADCASTSS/SD/F128、VPBROADCASTB/W/D/Q、VBROADCASTI128 | 从原 XMM 最低元素或等宽内存广播；F/I128 只接受 VEX.256 内存形式并复制完整 128 位。内存读取后的恢复使用捕获值，不重新读取 guest 内存 |
| VPERM2F/I128、VINSERTF/I128、VEXTRACTF/I128 | 按立即数选择原始左右源及半部；VPERM2 支持逐半部清零，VINSERT 保留另一个左源半部，VEXTRACT 写 XMM 时清零其 YMM 高半部。均要求 VEX.L=1 |
| VPERMQ、VPERMPD | 从原始 256 位源选择四个 64 位元素；先固定两个源半部，再按立即数组装目的，支持内存源和源目的同号 |
| VPERMD、VPERMPS | 动态索引的低 3 位选择完整 256 位源中的 dword；索引乘 0x04040404 并加 0x03020100 得到 TBL 字节索引，两个连续表寄存器包含原始源半部 |
| 变量 VPERMILPS、VPERMILPD | PS 按每个 dword 索引低 2 位、PD 按每个 qword 索引 bit1 在对应 128 位半部内选择；单寄存器 TBL 使用原始源，VEX.128 清零目的高半部，VEX.256 独立选择两个半部 |
| PBLENDW、VBLENDPS、VBLENDPD、VPBLENDD | 按 16/32/64 位 lane 生成选择掩码；256 位上半部使用控制字节的对应部分，执行与冷恢复共享同一移位后的控制 |
| VPSLLVD/Q、VPSRLVD/Q、VPSRAVD | 每个 dword/qword 使用独立无符号计数；先限幅再用 USHL/SSHL，qword 计数先饱和窄化避免大值被当成负位移。逻辑移位超宽归零，VPSRAVD 超宽按 31 位计数保留符号 |
| CVTSS2SD、CVTSD2SS | 标量精度转换保留左源其它 lane 和 NaN payload；SNaN quiet 化并置 IE。窄化使用真实 MXCSR 舍入方向和原生 FP 状态，原 PC 恢复入口 FPCR，合并后的目的与 MXCSR 由同一 FpResult 完成记录发布 |
| CVTDQ2PS、CVTPS2PD、CVTDQ2PD、CVTPD2PS | 分别用 SCVTF、FCVTL(2)、SXTL(2)+SCVTF、FCVTN(2)实现打包转换。PS2PD/DQ2PD 的 256 位上半部读取原 XMM 高 64 位；内存第二段已经位于低 lane，不重复取高 lane。PD2PS 只保留两个目的 dword 并清零其余部分。两半部 FP 状态合并后在最终 PC 发布，故障出口恢复保存的 Q 与入口 FPCR |
| CVTPS2DQ、CVTTPS2DQ、CVTPD2DQ、CVTTPD2DQ | 逐 lane 按 MXCSR 或截断语义转换到有符号 dword；NaN、超范围和 SNaN 使用 0x80000000 indefinite 并置 IE，合法非精确结果置 PE。宽形式跨两个半部累计状态，只在最终 PC 提交一次 MXCSR |
| MOVDDUP、MOVSHDUP、MOVSLDUP | 分别重复低 qword、奇数 dword 和偶数 dword；DUP 与 TRN1/TRN2 保持每个 128 位半部独立。DDUP 每半部只读取 64 位，另外两种读取 128 位，VEX.128 清零 YMM 高半部 |
| MOVNTPS、MOVNTPD、MOVNTDQ、MOVNTDQA | MOVNT 存储只接受内存目的，MOVNTDQA 只接受对齐内存源；按 16/32 字节对齐读写，当前使用普通 LDR/STR，没有非临时缓存访问的专用优化，也不由此提供 x86 TSO 顺序。256 位存储由两个 16 字节提交组成，进入下一条指令前必须完整 |
| VMASKMOVPS/PD、VPMASKMOVD/Q | 按元素符号位决定读写；关闭 lane 连地址生成和权限检查都不执行，开启 lane 使用真实 LDR/STR 及既有故障恢复。装载先组装暂存向量，存储允许按 lane 部分提交，进入下一条指令前完成全部活动 lane |
| VPTEST、VTESTPS、VTESTPD | 按位计算 ZF=(left&right)==0 与 CF=(~left&right)==0；256 位形式合并两个 128 位半部，保留其它非算术 RFLAGS 和恢复语义 |

### 掩码与重排

掩码发射先用 USHR 提取符号位，再以 USRA 逐级归并两个 64 位组中的位，最后提取并拼接两个低字节。立即数重排的源与目的相同时，原始输入保留在源寄存器或 V16 中，逐 PC 恢复记录随实际位置更新；不会从部分改写的目的再次求值。寄存器上的纯操作可在冷恢复中完成，内存源仍以一次完整 128 位读取成功为提交边界，即使控制字只选用其中一个元素也不缩减读取宽度。

### 移位与乘法的临时结果

变量移位经 UMOV 提取低 64 位，用 LSR 与 CBZ 判断是否超出 lane 宽度，限幅后 DUP 为 NEON 计数。CBZ 不修改 NZCV，所用指令也不修改 FPSR；因此之前整数运算的快条件和延迟标志记录保持有效。有效计数的寄存器路径左移 5 条、右移 6 条，超宽计数各多 1 条，不含访存与入退场。冷恢复始终读取原始数据和原始计数，不能用已限幅的临时值替代。

[Intel 指令手册](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2b-manual.pdf#page=449)规定内存计数源读取 128 位、只用低 64 位计算；读取成功后的恢复不再取内存。

乘法的中间积保存在 V17/V18，原输入和内存读取值 V16 保持到最终写回；寄存器形式的中断可恢复到原指令，内存形式在读取成功后仍按捕获输入完成。高位乘积与乘加各 3 条数据指令；偶数 32 位乘法通常 3 条，同源时共用一次选位、为 2 条。PMULDQ/PMULUDQ 只乘第 0 和第 2 个 32 位元素，但内存源仍完整读取 128 位。

PMADDWD 按 32 位回绕，两个输入的相邻 16 位元素均为 0x8000 时输出 0x80000000，不做饱和处理；语义见[Intel PMADDWD](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2b-manual.pdf#page=304)。

### 状态、访存与能力边界

上述整数与位操作不改变 RFLAGS、A64 FPCR/FPSR 或 x64 MXCSR。未映射的浮点算术、SSE/AVX/AVX2、MMX 与 x87 形式明确报未实现，不借解释器或外部 helper 回退；当前集合不等于完整 AVX/AVX2。数据通路采用与[Box64 的 NEON 整数发射](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/arm64/dynarec_arm64_660f.c)相同的直接指令映射原则，代码与状态管理由 shim 独立实现。

运算的内存源先读入临时 V16，读取成功后，恢复记录可从捕获值完成向量计算和写回，不重新读取 guest 内存；故障时旧 XMM 保持不变。非 VEX 的整寄存器 load（MOVSS/MOVSD/MOVAPS/MOVUPS/MOVDQA 等）直接写目的，故障规则与全宽 GPR load 相同，见[访存](../codegen.md#访存)。内存目的使用一条普通 STR，跨页时的部分写入与普通 MOV 相同（见[普通 store 的提交](control.md#压栈与普通-store-的提交)），不把 128 位普通访存声明为原子操作。地址窗口、canonical 地址、FS/GS 与地址大小沿已有机制处理，内存序见[x64 内存序](memory.md#x64-内存序)。

[Intel 的传统 SSE 异常规则](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf#page=63)要求本节 128 位整数运算的内存源按 16 字节对齐；对齐错误在访存前交付#GP。MOVDQU 等允许未对齐的形式不加此限制。[MOVD/MOVQ](https://cdrdv2-public.intel.com/868141/253667-089-sdm-vol-2b.pdf)的位宽与高位清零按实际编码处理，不依赖译码库的助记符猜测。寄存器单指令发射不代表整程序性能；向量访存仍承担地址适配和故障恢复所需的成本。
