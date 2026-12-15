# 取码、持久缓存、跳转表与代码一致性

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [Hosted 执行](hosted.md) · [代码生成](codegen.md) · [术语表](../../guide/glossary.md)

持久缓存命中可以省掉编译，但不能省掉本进程的代码发布和来源核对。已准入的进程内产物通过跳转表直接衔接，直到[失效事件](#源码一致性)撤销其入口。`Artifact` 是编译期产物；落盘时裁剪为不含源码与展开恢复表的 `CachedPackage`（直接复用位置无关且差分打包的紧凑恢复表，经 Zstd L3 + 静态 64 KiB 统一字典压缩）；命中时校验、解压并按需原地重定位后跳过恢复表解码，直接发布为精简的 L1 `Executable`（机器码只存一份在 Arena，主源码段与紧凑恢复表拼在同一块缓冲区，仅在冷故障或中断时才在普通栈上解码恢复），不保存活线程或映射。

```mermaid
flowchart TB
    PC["guest PC 与 ISA"] --> J{"已有准入入口？"}
    J -->|是| Run["执行产物"]
    J -->|否| Read["读取权限与来源字节"]
    Read --> E{"已有可复用产物？"}
    E -->|进程内命中| V["核对来源并准入"]
    E -->|磁盘包命中| P["释锁后解压 · 5 项校验 · 零解码直通 L1"]
    E -->|未命中| B["编译 + 编码恢复表并发布"]
    P --> V
    B --> V
    V --> Run
    B -.-> Q["后台线程批量拉取 · 锁外 Zstd+字典压缩"]
    Q -->|"校验 inode 后目录 flock 批量追加"| R["code_cache/shim 的当前代"]
```

---

## 取码、L1 Arena 与 L2 持久缓存

冷取码先核对逻辑 EXEC，再用同 PID `process_vm_readv` 读取当前 guest 投影的有界字节，保留私有 COW 与 EOF 尾页。首个字真实不可读时，用同一执行线程执行一条本引擎编译的 `LDR W0,[X0]`，以真实 `SIGSEGV`/`SIGBUS` 作为取指故障证据；无映射或无 EXEC 产生软件取指异常（虚拟 IABT）。热比较与取指探针是汇编叶函数（`runtime/core/shim/src/runtime/asm/source.S`），只有其五个来源 load 点允许把 SEGV/BUS 修正为“不可读”返回。

| 策略 | 内容 |
|---|---|
| 区域来源 | 冷入口读取入口所在的完整页（入口之前的同页循环也能纳入）；独占区域按可达 PC 扩取所需的页。跨度上限见[代码区域](codegen.md#控制流与代码区域)；发布的 `Source` 只含实际译码的指令段 |
| 复用键与准入 | `Code.entries` 以 `(入口 PC, ISA)` 为键，A64/x64 产物各有 owner；未准入产物逐段核对 READ/EXEC 与精确字节后再写入原生索引 |
| 缺边 | 独占活动路径可发布已知子图并记录缺边（这里的 deferred 是尚未补齐的区域边，不同于 x64 延迟标志）；缺边可读时撤销并重建。普通区域不登记缺边 |
| L1 Arena 与回收 | 每实例 24 MiB 双映射代码区追加发布。满额或空闲归还（整窗 `munmap`）时取得写许可、排空执行者，清空索引、entries 与已撤销产物，退回分配点至取码探针之后，对未用代码页执行 `fallocate(FALLOC_FL_PUNCH_HOLE \| FALLOC_FL_KEEP_SIZE)`、对未用 owner 与 4 KiB 页 rank 目录页执行 `MADV_DONTNEED`，并唤醒执行线程清空冷恢复 LRU 与执行 `mi_collect(true)` 归还堆页（对应 QEMU `tb_flush`）。满额回收按 `arena_epoch` 合并，整窗 `munmap` 时另解除全部历史跳转表叶映射并清除改写页历史 |

### 持久缓存的文件

持久缓存位于 `<dataDir>/code_cache/shim/<group>/`，由 Rust 直接读写，同一 App 的 executor 共享，不经 Kotlin。每个 group 一个目录，按代保存翻译包，采用 [Bitcask](https://riak.com/assets/bitcask-intro.pdf) 结构：只追加数据文件与索引文件，两代分段淘汰。

```mermaid
flowchart TB
    X["executor A：进程内键表"] -->|"读索引 · pread 单个包"| I1 & I2
    Y["executor B：后台缓存线程"] -->|"持目录 flock 追加写入"| I2
    subgraph Dir["code_cache/shim/&lt;group&gt;/（两代 Bitcask）"]
        L["lock：写者排他 flock"]
        I1["N-1.index / N-1.data<br/>上一代（命中时前移）"]
        I2["N.index / N.data<br/>当前追加代"]
    end
```

| 环节 | 做法 |
|---|---|
| 文件布局 | `<代>.data` 为 24 B 包头（`SHC2` 魔数、负载长度、键，8 字节对齐，单包上限 1 MiB）+ `CachedPackage` 信封（`[xxh3_128(16B) \| codec(1B) \| ...]`：`codec = 0` 原样、`codec = 1` 附 4 B `raw_len` + 无魔数 Zstd L3 静态 64 KiB A64+x64 统一字典帧；原始载荷 `< 128 B` 或压缩后含 4 B `raw_len` 未严格缩小时自动回退 `codec = 0`）；`<代>.index` 每项 32 B（XXH3-128 键、偏移、长度）。`CachedPackage` 不存 `Source`/`Target` 与展开恢复表，直接携带位置无关的差分压缩恢复表与相对偏移重定位表 |
| 打开、查询与写入 | 缓存线程 attach 后读最新两代索引建键表（每包约 40 B 进程内内存，不阻塞 attach），删除更早残留。编译前在 `Code` 锁外 `try_lock` 查键表并 `pread` 单包，立即释锁再校验 XXH3-128、解压、执行 5 项结构校验（`code` 非空且 4 B 对齐、`chain_offset` 合法、`atomic_resumes` 递增且 4 B 对齐、全部 `guest_pc_relocations` 合法并按需原地 patch、`exit_slots` 8 B 对齐且全 0）后跳过恢复表解码直通 L1 `Executable`；未命中先增量读入其他 executor 新追加索引再查一次。≥ 8 条 guest 指令的产物经容量 256 的有界非阻塞队列交付后台线程，每次批量拉取最多 32 条在锁外编码并压缩，再单次目录 `flock` 批量追加到当前代（队满丢弃） |
| 淘汰与崩溃恢复 | 预算 256 MiB / 524,288 包，每代一半（128 MiB / 262,144 包，匹配压缩后 ~500–700 B 单包，满载时键表上限约 20 MiB）；超额时开新一代并删更早代，上一代命中的包按原始磁盘压缩字节零解压零重压透传到当前代。写者中途死亡时 `flock` 自动释放，半个索引项由下一个写者截断；获取 `flock` 后核对 `(st_dev, st_ino)` 与 `nlink > 0`，平台清空 `code_cache` 后自动重建目录并重开新 `lock` 文件保证多 executor 互斥有效 |
| 兼容身份与重定位 | 编译器指纹（含内置静态字典 `runtime/core/shim/src/runtime/cache/dict.zstd`，由 `//tools/shim-cache-dict` 离线训练）与完整 `Target` 决定 group，字典或格式变动自动切换目录、不做旧版兼容；`Source` 按首段基址归一化后与相对入口、deferred 组成包键。跨页重定位平移入口、原子续点、常数出口槽与指令相对数据（MOVZ/MOVK），位置无关恢复表（`CompactLayout` 将 `Location::GuestPc`、`Value::GuestPc` 与 `X64AtomicCompletion.{pc, next_pc}` 全部按相对入口 `i64` 偏移编码，解码以 `checked_add_signed` 校验）无需重定位。普通绝对数据地址仍要求精确 PC |
| 动态代码与折叠豁免 | 曾因来源失效撤销产物的页（JIT 运行时改写代码）、执行映像入口以及含 `Source.reads()`（折叠数据段或 bridge 槽）的产物不查询也不写入持久缓存（对应 Box64 DynaCache 只序列化文件映射）；改写页标记在满额回收时保留，整窗 `munmap`（如 `execve`）时清除 |
| 容错与边界 | 目录不可用时仅记一条警告并继续本地编译。支持无普通绝对数据地址依赖的产物重定位；多块组合缓存未实现 |

实测（Redmi 22101317C / Android 14 / Release `hosted_peer` / `taskset c0` 双大核，`7c7e19f0` `SHC1` 对比 `a6507539` `SHC2`，热启动取 3 轮中位数）：

| 负载 | 旧 `SHC1` 磁盘占用（均长） | 现 `SHC2` 磁盘占用（均长） | 体积缩减 | 热启动 `wait_ms` | `libzstd.so` 解压 CPU |
|---|---|---|---|---|---|
| A64 `speedtest1 --size 2` | 11.82 MiB / 4,254 包（2,881 B） | 3.04 MiB / 4,374 包（696 B） | **-74.3%（单包 4.14×）** | 601.4 → **594.7 ms** | 2.42% |
| x64 `speedtest1 --size 2` | 14.93 MiB / 5,956 包（2,596 B） | 4.15 MiB / 5,958 包（697 B） | **-72.2%（单包 3.72×）** | 1039.7 → **959.3 ms（-7.7%）** | 2.52% |
| A64 `7zz` | 2.01 MiB / 948 包（2,195 B） | 0.53 MiB / 948 包（556 B） | **-73.6%（单包 3.95×）** | 10,935 → **10,905 ms** | — |
| x64 `7zz` | 4.87 MiB / 2,460 包（2,045 B） | 1.32 MiB / 2,460 包（530 B） | **-72.9%（单包 3.86×）** | 13,282 → **13,254 ms** | — |

---

## 原生分派、跳转表与发布同步

```mermaid
flowchart TB
    E["产物出口：恢复规范 bank<br/>目标在寄存器或为常数"] --> C{"编译期常数目标？"}
    C -->|"是"| S{"出口槽已填目标入口？"}
    C -->|"否"| L{"命中每线程查找缓存？"}
    L -->|"是"| A["BR 直跳目标产物入口"]
    L -->|"否"| T{"Frame.tables 根与叶存在？"}
    T -->|"否"| R["写 Frame.pc 与出口类型<br/>完整离场回 Rust 冷取码"]
    T -->|"是"| H{"叶表项入口非 0？"}
    H -->|"否"| R
    S -->|"否（指向离场桩）"| R
    S -->|"是"| A
    H -->|"是"| W["写回本线程查找缓存"]
    W --> A
```

每种 ISA 一张两级**跳转表**（对应 Box64 jump table）：根以 guest PC bit 20–38 索引叶，覆盖整个地址窗口（上限 512 GiB，超出时 attach 返回 `ENOMEM`）；A64 叶按 bit 2–19 索引（2 MiB），x64 叶按 bit 0–19 索引（8 MiB）。根和叶均为匿名私有映射，仅写入过的页占内存，`Code.entries` 仍是唯一强所有者。

| 环节 | 做法与成本 |
|---|---|
| 出口查表与出口槽 | 每个可衔接出口内联查表（各有独立间接分支预测项）。编译期常数目标直接读产物末尾 8 字节出口槽后 `BR`（仅 2 条指令；槽同时携带目标 `Isa` 与可选离场桩，常规出口未准入时指向产物末尾离场桩，折叠单字节 `INT3` 的跨 ISA A64 原始入口槽未准入时写 0）。动态目标先比对每线程查找缓存（A64 7 条指令、x64 6 条），不中再查两级跳转表并写回。查表与未命中离场放在产物末尾，热路径保持顺序紧凑。出口槽是普通数据以 Release 写入，撤销无需指令缓存维护，也不改写 `B` 指令（规避 A64 交叉修改代码的上下文同步要求） |
| 每线程查找缓存 | 每线程每 ISA 16384 项直接映射缓存（每项 16 B：取反 guest PC + 入口，256 KiB 对齐，对应 QEMU `tb_jmp_cache` / FEX L1 查找缓存）。x64 用单条 `BFI` 插入 PC 低 14 位取址，A64 先取 bit 2–15 下标。仅所属线程写表项，其他线程只清 PC 为空值；写回后先 `DMB` 再重读表项，防残留已撤销项。[bridge 直接调用](x64-compat.md#bridge-直接调用)共用同一查找缓存 |
| 准入与重入快路 | `Code` 锁内经代码区写入表项与出口槽；新叶清零后 Release 发布。表项非空时 Rust 入场直接通过代码区登记表复用该产物，不重验字节也不取 AS / Code 锁（syscall 与故障返回大多走此路径）。冷入口区域扫描、L2 查询、编译与恢复表编码均在 `Code` 锁外完成，`Code` 锁内仅重验 `Code.revision` 与写入代码区 |
| 撤销与回收 | CAS 将表项清 0 并把指向它的出口槽改回离场桩，全屏障后清空各线程查找缓存对应项，产物移入已撤销列表。已撤销产物只在写许可排空全部执行者时释放；满额回收用 `MADV_DONTNEED` 清叶与查找缓存；整窗 `munmap` 清零根表并解除全部历史叶映射 |
| 信号恢复与原子续点 | 代码区登记表按起点升序记录产物并附每 4 KiB 逻辑页 16 B 的 rank 目录（前序起点数 + 64 槽位图），按宿主 PC 常数时间定位产物（对应 Box64 `FindDynablockFromNativeAddress`）；x64 原子排他出口据此找回续点产物 |

每次发布机器码对写别名执行 `DC CVAU`、执行别名执行 `IC IVAU` 与 `DSB`；新代码只追加到未执行过的地址，代码区回收复用前排空全部执行者并在 `shim_enter` 执行 `ISB`。

---

## 源码一致性

源码一致性由**失效事件**驱动，执行热路径不再核对来源字节。撤下准入只遍历 `Code.admitted` 登记的已准入产物，不逐一扫描旧地址产物。

| 事件 | 处理 |
|---|---|
| guest `IC IVAU` + `DSB` | `IC IVAU` 执行真实指令并将行地址记入 `Frame` 16 项暂存（满则先回 Rust 交付再重试）；`DSB` 执行真实指令且暂存非空时回 Rust 合并交付，按行地址与映射 dev/ino/偏移查找本 AS 别名，推进 `revision` 并撤销字节确已改变的产物（不暂停其他线程）。`ISB` 原样执行不离场；guest 读 `CTR_EL0` 清除 `DIC` 位 |
| x64 写入受监视页 / 折叠数据页 | 见下方 [x64 自修改代码](#x64-自修改代码)与[折叠的 guest 数据](#折叠的-guest-数据) |
| 改变已有 guest 代码的 `mmap`/`mprotect`/`munmap` | 按[映射编辑顺序](hosted.md#暂停入场与关闭)暂停并排空执行线程，撤下范围内原生准入；仅授予 EXEC 或仅改数据页不暂停 |
| Sentry 代写 guest 缓冲的 syscall（`read`/`pread64`/`getdents64`/`getrandom`/`recvfrom` 及 `readv`/`preadv*`/`recvmsg`/`recvmmsg`/`process_vm_readv`） | Sentry 经自有映射写入不触碰执行端写保护；执行端按 Context ID 在无锁定长槽位 `[AtomicU64; 2]` 记录目标缓冲区间（多缓冲调用记全范围），待该 Context 回到执行线程时若存在监视页则仅对相交监视页撤下准入（折叠数据读取者仅在实际字节变化时撤下）；常规栈/堆 `read` 零误扫 |
| 未经上述事件的外部写入 | 其他进程经共享映射/文件改写代码页或截短越过 EOF 时继续执行旧翻译（与 Box64 及 A64 无缓存维护硬件一致） |

### x64 自修改代码

shim 通过 `Isa::watches_code_writes` 对 x64 启用页写保护发现代码修改：

- **监视与故障处理**：x64 产物来源所在、guest 可写可执行页去掉宿主写权限（准入前先去写再核对字节；映射编辑后重新去写）。执行线程数据中止（WnR 权限故障 `DFSC 0b0011xx`）落在监视页上时由 shim 直接截获（不交 Sentry）：恢复写权限、撤下该页产物准入、推进 `revision` 并在原 store 重试。
- **单指令重试**：若入口在被写页或目录产物依赖该页，只译当前这一条执行（不进目录与持久缓存），下一条查表未命中回 Rust 按新字节重编，同产物自修改立即可见。与 Box64 `hotpage` 解释器不同，shim 无解释器，频繁写入同时执行的页每轮付出一次写故障、两次 `mprotect` 与一次编译。

### 折叠的 guest 数据

入口形态确定的短产物在编译时读取其访问的 guest 数据并折叠为产物常数（`Source.Reads`），覆盖三类入口：x64 单指令 `JMP/CALL [m64]`（PLT 常数地址）、x64 单字节 `INT3`（直接调用缓存槽）以及 A64 四指令 PLT 桩（`ADRP x16; LDR x17, [x16, #o]; ADD x16, x16, #o; BR x17` 的 GOT 项）：

- **可写页与只读页**：非协议可写页先去写（`mprotect` TLB 同步保证旧写入可见）再读取；非协议只读页（如 Full-RELRO `.got.plt`）登记入 `AddressSpace.folded_readonly`，无需 `mprotect`（保留客体写 `SIGSEGV` 语义），在 `mmap`/`mprotect`/`munmap` 映射编辑时按正常代码编辑流程暂停并撤下读取者。
- **折叠结果**：x64 `JMP/CALL [m64]` 与 A64 PLT 直接将 8 字节目标折叠为常数出口槽；单字节 `INT3` 按 bridge 探测顺序读取直接调用缓存槽（未命中亦记录探测过的槽），命中时同时附带跨 ISA A64 常数出口槽。
- **写故障与预算**：可写数据页写入由 `Code.readers` 撤下对应读取者并重试 store；单页写故障达 64 次后停止折叠，映射移除后重置计数。折叠数据的产物不进入持久缓存。实测收益见[执行端实测](../../results/shim.md)。
