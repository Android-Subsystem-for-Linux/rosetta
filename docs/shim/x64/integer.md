# x64：整数、部分寄存器与字符串

[x64 前端](overview.md) · [术语表](../../guide/glossary.md)

x64 的低位寄存器写入、条件搬移和字符串操作各有不同的提交规则。这里按可观察行为说明这些规则；RFLAGS 的保存与恢复见[精确恢复](../recovery.md)。

```mermaid
flowchart LR
    I["取得原输入"] --> M{"需要读取内存？"}
    M -->|是| L["真实读取，故障保留旧目的"]
    M -->|否| C["整数计算"]
    L --> C
    C --> W["按位宽写回目的与标志"]
```

## x64 部分寄存器与整数

| 写入形式 | 状态效果 |
|---|---|
| AL–R15B、AX–R15W | 只替换低 8/16 位，保留其余位 |
| AH/CH/DH/BH | 替换 RAX/RCX/RDX/RBX 的位 8–15；有效 REX 前缀下对应编码是 SPL/BPL/SIL/DIL |
| EAX–R15D | 写低 32 位并清零高 32 位 |
| MOVZX/MOVSX、MOVSXD | 按源宽度零扩展或符号扩展，再按目标宽度提交；寄存器到 32/64 位目标直接用一条 UBFX/SBFX，16 位目标额外 BFI 保留高位 |

### 算术与访存提交

ADD/SUB/CMP、AND/OR/XOR/TEST 支持 8/16/32/64 位的寄存器、立即数和内存操作数。共享 Binary 用 Operand 描述两个输入，目的标记为寄存器或左侧内存，内存地址只记录一处；A64 的立即数与 SP 快路仍直接发射。8/16 位先将左操作数移到 W 寄存器高端，右操作数移位并入 ALU 指令，使 NZCV 直接表达窄运算的符号、零、进位和溢出；结果右移归位后写入目标。AND/TEST 用 ANDS，OR/XOR 再 TST。中间阶段由整数完成记录恢复，不能将尚未右移的结果当成已提交值。

内存 ALU 先按旧寄存器计算有效地址并捕获另一个输入，再执行一次真实读取。读源成功以后，恢复表使用捕获的值完成运算和寄存器写回，不重读 guest 内存。内存目的使用普通 LDR/STR，不加围栏（见[x64 内存序](memory.md#x64-内存序)），不使用原子 RMW 来代替非 LOCK 指令；CMP/TEST 只读，不要求写权限。跨页写先用同值字节探测确认两端可写，见[读改写的提交](control.md#压栈与普通-store-的提交)。

写内存的指令在实际 store 成功前保留原 PC 与原延迟标志记录，成功后才提交新标志；读内存的运算在读取成功前保留旧目的；全宽 MOV 与 POP 直接写目的，见[访存](../codegen.md#访存)。BinaryCompletion 的输入位置可以指向捕获寄存器或已经恢复的当前 Frame，因此同片段前缀已修改的寄存器不会被入口快照覆盖。整数计算与 NZCV 快条件继续共用原发射器。

### 延迟标志记录

延迟记录只有三个运算值和 tag 四个字；tag 区分运算族、8/16/32/64 位宽度和 CF/ZF 局部改写。各运算值的含义由指令族决定，宽度外的无关高位不参与计算。逻辑运算未定义的 AF 在物化时取零。

32/64 位逻辑运算保存结果与运算类型，标志求值不需要的记录槽可以保留旧值；加减仍保存必要的左右输入。恢复按实际输入位置解释完成记录，内存读取失败时保留旧延迟状态。具体临时寄存器选择属于发射器实现，不构成跨产物契约。

### 位计数与条件搬移

POPCNT、BSF、BSR 的 ZF 取决于源是否为零；LZCNT/TZCNT 的 ZF 取决于计数结果是否为零。当前 BSF/BSR 在零源时保留原目的值，不能用这个目的值或内部计数结果判断 ZF。指令语义见 [Intel 指令手册](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf)。

CMOV 的内存源在条件真假两条路径上都必须读取；32 位形式即使条件为假也清除目的高 32 位，16 位形式保留其余位。依据见 [Intel SDM 的 CMOVcc 定义](https://cdrdv2-public.intel.com/868140/253666-089-sdm-vol-2a.pdf#page=277)。

已知且可由单一 NZCV 条件表示的寄存器形式直接使用 CSEL；内存形式先以 CSET 捕获条件，再读取真实源，地址形成和访存保持 NZCV。任意入口或组合条件沿同一延迟标志求值路径捕获布尔值。读取故障保留本指令开始时的目的值；读取成功后，恢复布局从捕获条件、已读值和旧目的值完成选择并前进到下一条，不能重读内存或重新执行前序指令。CMOV 不改写 RFLAGS 或延迟记录。SETcc 在同样的条件下用一条 CSET 求值，再以一条字节合并或存储写回，不经条件分支。

### 字符串与编码边界

MOVS、LODS、CMPS 的源地址保留 FS/GS 段前缀，STOS、SCAS 和字符串目的地址仍使用 ES 的零基址；依据见 [Intel SDM 的字符串地址定义](https://cdrdv2-public.intel.com/868140/253666-089-sdm-vol-2a.pdf#page=299)。

32 位地址形式先截断 RSI/ESI 的偏移，再加完整的 64 位 FS/GS 基址；指针更新与恢复仍保存偏移，不把段基址写进 RSI/RDI。字符串复用普通地址生成和真实读取，段选择在编译时确定，没有执行期段分派；RCX 为零的 REP 在取源地址之前结束。迭代与故障恢复规则见[精确异常与恢复](../recovery.md#精确异常与恢复)。

无 REX.W 的 MOVSXD 按 32 位复制处理；66 的寄存器形式按 16 位复制。66+MOVSXD 内存形式因 Intel 与 AMD 的实际读取宽度不同而明确报 Unsupported。66 的同宽 MOVZX/MOVSX 仍读取真实 16 位源并保留目的高位，不省略可能故障的访存；编码依据见[Intel XED](https://raw.githubusercontent.com/intelxed/xed/main/datafiles/xed-isa.txt)。
