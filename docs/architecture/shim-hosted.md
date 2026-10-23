# shim 的 Hosted 执行

新 `shim` 已能在独立 Android 原生进程中，通过既定引导、共享消息和控制连接运行 A64 Context：真实取码、编译或复用产物、普通 A64 跨产物原生接续、回交 syscall/故障，并停止和回收线程；原始 A64 BusyBox 的完整 shell 和 SHA256 的[同机原生性能对照](../development/performance.md#新-shim-普通程序的完整成本)集中维护在性能说明。当前 APK 仍使用旧 `a64shim`。完整指令、并发源码一致性、持久缓存和产品验收尚未完成，因此不能切换产品。

## 所有权与生命周期

```mermaid
flowchart TB
    E[Executor：对外生命周期] --> J[实际线程句柄与 Start 闸]
    E --> C[控制 socket 取消端与进程终止接收端]
    E --> S[唯一 Arc State]
    J --> S
    S --> A[唯一 AddressSpace 与文件资源表]
    S --> M[原双页 Message 与 OnceLock Queue]
    S --> R[RunControl：本地命令与执行许可]
    S --> B[Code：来源、产物及 Arena]
    B --> X[entries：Executable 强所有权]
    X --> P[唯一 Artifact / Source 与 Arena 映射]
    B --> N[NativeCache：非拥有入口索引]
```

`Executor` 本身承担控制者职责，没有第二层 Controller/Manager。它拥有原生线程的 join、一次性 Start sender、Wake 强引用以及两个服务线程。线程只持 `Arc<State>`，不反向持有 Executor，避免外部引用释放后仍自保活或自 join。State 的 Wake 弱引用列表只服务通知，不拥有线程生命期。

| 对象 | 发布、活期与失败 |
|---|---|
| Attach 的三个 FD | 入口接管 memoryFile、控制 socket、kill FIFO；负值、重复数字、配置失败均释放已交付的独特副本。Go 原件不归 Rust。一个进程只允许一次成功 Attach。 |
| Bootstrap | 只用 `proto/` 生成结构。冷构造使用生成的 Go ABI 核对完整 queue、全部 TC、spinning 区、双页 syscall、线程槽与固定偏移；普通线程不得占 syscall 槽。 |
| 地址容量 | 初次 minimum 为零时申请 256GiB 连续 VA；已有承诺则精确申请该容量。两端另有保护带。申请失败返回实际错误，不降档、重试或提前全局预留；VA 容量不等于 RAM 用量。当前要求 4KiB 宿主页。 |
| syscall 服务 | 先建立实际 R 请求页/RW 回复页并固定，服务线程报告自己的 TID，再返回实际 PID、TID 与容量。请求仍使用上游序号/futex；映射维护请求不变成 guest syscall 的宿主直通。 |
| 控制服务 | Ready 前同步核对 socket 和创建 UID，异步执行 External 认证及实际压力首报；Go 在 Ready 后才打开其端点，构造不能等待认证。FilesUpdated 继续使用原参数与同一资源表。 |
| 执行线程 | Create 从未过滤的调用线程创建 pthread。出生继承屏蔽的 CHLD，在线程内设置 mask、Registration、外部 FIFO、内部 Wake、优先级与单次过滤；过滤成功才返回真实 TID。Create 不读 Msg。 |
| Start | Go 完成原共享栈 R→RW、私有栈和 Msg.Init 之后才打开一次性闸。线程内核对并固定 Queue/Msg，成功回执后才领取 Context。重复、未知、停止后的调用报错。 |
| 基础设施失败 | 固定 executor 角色的服务意外结束或运行失败会真实终止角色，使 Sentry 获得死亡确认；不保留假活 TID，不把请求伪装成成功。通用 ExecutionThread 原语不采用此进程级策略。 |

构造保留 dataDir 作为 Rust 缓存的输入，但当前没有启动 SQLite 服务；依赖存在和输入已接收都不代表持久缓存已实现。UniFFI 已导出 Executor 和既定四个方法；Rust close 与 Drop 共用停止/join，close 不另行导出。Android 对象销毁触发 Drop 的实际路径尚未验收，绑定尚未交付到 Worker；不增加新的 Binder/D-Bus 或测试程序专用入口。

## 暂停、入场与关闭

RunControl 只有一个本地原子命令字，分别表示不可撤销的停止和临时暂停。原 Queue/Message 仅把停止视为退出条件，暂停不使辅助服务退场，也不修改共享协议。映射编辑按以下顺序执行：

```mermaid
sequenceDiagram
    participant S as syscall 服务
    participant R as RunControl
    participant T as 执行线程
    participant A as AddressSpace / Code
    S->>R: 串行编辑，发布 PAUSE
    S->>T: 通知实际 Wake
    T->>T: 精确恢复 Frame / PC
    T->>R: 归还执行读许可
    S->>R: 取得唯一写许可
    S->>A: 编辑映射，包括可能已提交的失败前缀
    S->>A: 清除 native 准入索引，保留产物
    S->>R: 释放写许可，清 PAUSE，唤醒等待者
    T->>R: 重新取得执行许可
    T->>T: 按实际恢复 PC 取码继续
```

暂停等待使用同一个命令字上的本地 futex，状态已变就不会再按旧值睡眠，没有正常路径的周期超时。执行许可覆盖取码、编译和整条 native 链；AS 锁只用于映射或快照，不带入编译、native run、队列等待、RPC 或 join。所有映射结果都在恢复前清除 native 索引：mprotect 或固定映射失败可能已改变前缀，不能只处理成功结果。产物保留，下一次准入重新核对实际权限与字节。地址空间不可继续时，在解除暂停以前先设置不可撤销的停止。

每次从 Rust 真正入场的最后顺序是：确认旧通知 → 检查本地暂停/停止 → 取得真实 TC.Interrupt → native 入口。后面不再清通知。跨产物原生接续保持同一个 Context 和执行许可，目标前缀检查 sticky pending；返回 Rust 后才重新确认通知与权威条件。通知晚于本地检查时由入口检查、目标前缀及精确恢复接住。内部 Interrupted 保留 Context token；已经形成的真实 syscall/故障仍回交。

关闭与 Create/Start 使用同一冷生命周期串行锁。关闭先置停止、取消尚未消费的 Start sender、shutdown 控制端点，再重复原双页/队列的条件唤醒和内部通知，直到实际线程退出后逐一 join。重复唤醒封住 stop 检查与原 FUTEX_WAIT 之间的窗口，仅用于关闭冷路径。Wake 强引用保留到对应 join 后，kill 接收端保留到整个 Executor 退役。无法兑现停止且仍有活读者时真实终止角色，不无限等候，也不释放活线程正在使用的映射。

## 取码与产物复用

AddressSpace 冷取码先核逻辑 EXEC，再用同 PID `process_vm_readv` 读取当前 guest 投影的有界字节。私有 COW 和 EOF 尾部修改由实际映射保留，不用 FD pread、原文件重开或另建别名代替。跨后续空洞/权限边界只保留有效前缀，不提前生成尚未到达的故障；原始不可读 X-only 投影返回明确能力错误，不放宽权限。安全的冷读 API 不要求调用线程登记或放行同步信号。

首字节真实 EFAULT 或不足一条 A64 指令时，冷路径用同一 ExecutionThread 执行本引擎编译的一条 `LDR W0,[X0]`。它使用独立临时 Frame 和相同地址窗口，不另设 Registration、临时 signal handler 或跨 Rust 栈跳转。若读取成功，只用实际得到的四字节继续编译；若实际访存返回 SIGBUS/SIGSEGV，则保留真实 siginfo、地址和故障证据。只接受本次读地址上的真实内存故障，其它 helper 故障是基础设施错误。被控制通知打断时保留原 Context，确认通知并重新检查权威条件。

无逻辑映射/无 EXEC 产生明确的软件取指异常。真实读取的 Data Abort 仅在已知类别下，保留 FSC 并转换成虚拟 IABT；SIGBUS 不伪造 ESR。虚拟 IABT 含 A64 指令长度位，不能当作宿主实际取指 ESR。原 guest Frame 始终保持，临时读码寄存器不导出。异常字段依据 [Linux A64 ESR 定义](https://github.com/torvalds/linux/blob/v6.12/arch/arm64/include/asm/esr.h)，回交分类沿用原 gVisor 的 ESRAccessType。

| 当前复用策略 | 成本与限制 |
|---|---|
| A64 来源收集 | 冷入口先读完整当前页，保留实际入口 PC；入口之前的同页循环体也能沿直接边纳入区域。独占区域按可达 PC 扩取真正需要的页。每次扩取在同一 AS 锁下重读整批实际页，允许代码之间存在空洞；发布 Source 仅包含实际译码的相邻指令段。当前冷区域的地址跨度预算为 16KiB，x64 Hosted 入口尚未实现。 |
| 尚不可取的后继 | 独占活动路径可发布已知子图并记录缺边，未执行的缺页不提前交付；目标变为可读后撤销前缀并重建完整区域。普通区域不为来源/预算外边或新遇 LDXR 登记待补缺边；实际出口按目标资格衔接或冷取码，其它真实 I/O 错误原样返回。 |
| 精确字节复用 | Code 以实际入口 PC 为键；入口可位于来源中部。冷准入逐个实际段核对 READ/EXEC 和精确字节，跳过的数据及空洞权限不参与。原生命中在映射稳定的许可内再次完整比较全部来源段，无临时分配、复制或系统调用；仍没有免读源码的 clean 快路径。 |
| 映射变更 | writer 排空旧执行许可，编辑后清除 native 索引，包含部分提交的错误结果。entries 中的产物仍可保留；恢复后的实际权限与字节核对决定是否重新准入，不因相同权限操作无条件重编译。 |
| Arena | 每实例 64MiB RW/RX 追加代码区。入口撤销不立即复用旧代码空间；尚无区内回收，预算耗尽明确报错。 |
| 控制流 | 按实际 Frame.PC 编译或复用；区域内部直接边原生执行，普通 A64 区外边可通过[固定原生分派](#原生分派与发布同步)接续已准入目标。未命中和必须回交的事件返回 Rust；x64、独占及带缺边产物保持冷退出。 |

热比较是内部原生接口，调用方须保证同步 SIGSEGV/SIGBUS 可交付、现有 runtime 信号处置已安装，以及映射受执行许可或编辑排他权保护。生产调用来自已经完成 `BirthMask::execution` 和 `ExecutionThread` 登记的 native 循环；不在每次命中时查询 mask 或初始化第二套读者。权限和范围检查与冷读共用同一实现，不把可能故障的 guest 内存构造成 Rust slice。

`runtime/asm/source.S` 以 C ABI 进行 16 字节 NEON 精确比较，余量按 4/1 字节处理，不越过段尾；四字节原生 probe 还检查缺边的实际可读性，包括 EOF。它只借 caller-saved 寄存器，不变更栈或 guest Frame。普通 SEGV 的 MAPERR/ACCERR、BUS 的 ADRALN/ADRERR/OBJERR 只有落在四个明确的来源 load PC 才跳到正常失败返回；其后仍走现有撤销、冷读和真实取指故障路径，不跨 Rust 栈跳转。产物字节、其它宿主访问和用户信号沿原处置链。正 `si_code` 也可能属于[异步 MTE 报告](https://www.kernel.org/doc/html/latest/arch/arm64/memory-tagging-extension.html#tag-check-faults)，不能仅凭正值把它当作当前 load 的故障。

直接比较与原冷快照都不是对外部并发写入的原子快照；compare→execute 窗口、执行期间写码及跨 AS 一致性没有因此完成。

## 原生分派与发布同步

符合[普通 A64 衔接条件](shim.md#普通-a64-跨产物衔接)的产物，经固定 `runtime/asm/dispatch.S` 分派器接续。Artifact 只提供相对前缀偏移；运行时地址、源码视图和当前恢复 owner 都由本 Code 管理。

```mermaid
flowchart TD
    E[普通 A64 出口：捕获目标和 LR] --> D[固定 dispatcher]
    D --> I{索引槽与完整 guest PC 匹配}
    I -->|否| R[Rust 冷取码与复用]
    I -->|是| G{完整 Source 段逐字节相等}
    G -->|否或真实读取故障| R
    G -->|是| S[发布进度有变化才执行本核 ISB]
    S --> O[交付唯一 Active owner，恢复工作集]
    O --> P{目标前缀的 sticky pending}
    P -->|有| R
    P -->|无| A[目标 Artifact 的原入口]
```

`Code.entries` 是原生目标的唯一目录强所有者，NativeCache 只是 1024 槽的直接映射索引。槽保存非拥有的原生入口描述（header）指针，header 带完整 guest PC；碰撞覆盖槽不会释放旧产物，PC 不同即未命中。Executable 持有不可变 Artifact、Arena 映射和稳定的原生段表；段表引用 Artifact 原有的 Source 字节，不读取 backing FD，也不建立另一份源码缓存。

只有经过实际 EXEC/Source 核对或新编译发布的入口才准入。映射在整个执行许可内稳定，因此 helper 不逐次查询权限簿；每次命中仍比较目标全部 Source 段，包含不在实际入口之后的依赖。任一段不等或精确读取故障都回到原冷路径，随后按实际 Frame.PC 重验、重建或交付真实取指故障。

| 同步状态 | 唯一职责 |
|---|---|
| Code `revision` | IC 维护推进的逻辑序号。冷入口取得 Source 快照前记录，发布前重验，避免把维护前的快照在维护后发布。 |
| NativeCache publication `epoch` | Arena 完成新机器码 cache 维护并建立强 owner 后 Release 增加，再 Release 发布准入槽。它记录机器码发布，不代表源码未变。 |
| 本次 NativeControl `seen` | 执行线程已做本核 ISB 的发布进度。冷入场读 epoch 后经过入口 ISB；helper 先 Acquire header，再 Acquire epoch，必要时 ISB，只保存此次 ISB 前读到的 epoch。 |

发布先对 Arena 写别名做数据缓存清理，再对执行别名做指令缓存失效。消费者自己的 ISB 处理本核流水线；生成线程的 ISB 不能替另一核完成这一步。已有入口重新准入、索引碰撞或清槽不增加 publication epoch。同步依据见 [Arm 的多线程 JIT 说明](https://developer.arm.com/community/arm-community-blogs/b/architectures-and-processors-blog/posts/caches-self-modifying-code-working-with-threads)。

header、段表和 Source 的活期由 entries 及整个调用的执行许可保证。刷新和 IC 退休先取得 writer、排空所有执行者，再清索引，最后释放改变的 entries owner。查询仍相同的产物继续复用；不为每个命中增减 Arc，也没有与 Code 并行的回收目录。Arena 仍只追加机器码，释放入口 metadata 不回收旧代码空间。

一次原生调用只有一个 Active，其当前 Executable 指针在命中后、进入目标之前更新。helper 暂存部分工作集时位于所有 Artifact 恢复范围之外，控制通知只留下 sticky pending。恢复完整工作集后进入目标前缀；该前缀属于目标 Artifact 的真实入口恢复布局，晚通知由新 owner 恢复。有 pending 时前缀保存目标 PC 和普通 Jump 出口，沿原跳板完整离场；已经形成的调用目标和 LR 不重复执行。helper 未命中则保留 source 原出口，leave 中的通知继续留给下一次 Context 门。

NativeControl 是本次原生调用的栈对象，指针保存在 host 保存帧中，借用实际 pending、共享 Msg、cache 和 Active atomic；Frame 的原宿主返回地址保持不变。回 Rust 后先清 Active，再结束这些借用。衔接不增加 systrap 字段、Sentry 通知协议或第二次翻译。

## Cache 维护与源码变更

DC CVAU/CVAC/CIVAC/ZVA 使用 `B + guest` 地址执行真实原生指令；ZVA 保留自然清零块及权限故障。CTR_EL0/DCZID_EL0 提供真实 cache 几何，Hosted 在冷构造时核对页对齐平移能够保留行与清零块边界。DMB/DSB 原样执行，无额外退场。IC IVAU 成功后交付包含原 Rt 的出口；维护地址从完整 Frame 读取，不另存副本。ISB 执行真实指令后结束片段，接续取码。EL0 的 IC IALLU/IALLUIS 返回 guest SIGILL。

| 事件 | 当前处理 |
|---|---|
| IC 的源码候选 | 按实际行地址及映射的 dev/ino/偏移查找本 AS 的执行别名，再按来源的真实指令段或缺边过滤。查询实际入口附近同一跨度预算内的候选，不扫描全表。Private/COW 各自读真实字节，不共用内容版本；RW 阶段可比较字节，真正入场仍要求 EXEC。 |
| 字节未变或没有缓存 owner | 推进 Code revision，不暂停全部执行者、不删除产物。revision 防止 IC 之前取得的旧快照在 IC 之后才发布，与机器码 publication epoch 分开。 |
| 实际字节改变 | 归还当前执行许可，暂停并通知正在执行的线程；取得 writer 后重新比较，先清 native 索引，再撤销仍然改变的入口。 |
| 入场发现相同 PC 的旧产物改变 | 先排空整条原生链的执行许可并清索引，再撤销和重译，避免最新入口覆盖仍在执行的旧版本。重试与刷新前先检查真实共享中断。 |
| ISB | 当前每片段仍读真实来源，因此结束片段后正常接续；不为每次 ISB 无条件全局暂停。它不证明可以启用免读源码的 clean 快路径。 |

维护指令的真实访存点可以恢复数据故障地址；SIGILL/SIGTRAP 的地址是 guest 指令 PC，不能当作数据地址减窗口基址。IC 已执行但运行时尚未接收出口时，精确恢复仍停在原 IC；重复维护允许重试。相关架构依据见 [Arm 的 cache 维护序列](https://developer.arm.com/community/arm-community-blogs/b/architectures-and-processors-blog/posts/caches-self-modifying-code-implementing-clear-cache)及[多线程自修改代码同步](https://developer.arm.com/community/arm-community-blogs/b/architectures-and-processors-blog/posts/caches-self-modifying-code-working-with-threads)。

原生命中省去了 Rust 完整入退场，仍有完整来源比较、分派工作集和必要的同步成本；未命中保留冷边界。本地写监视、免读源码的快速入口、代码区回收及跨 AS 一致性仍未完成，当前完整成本见[性能说明](../development/performance.md)。不能凭 RO 或 O_RDWR 推导永远不变，也不能把当前 IC 候选处理当作全部并发自修改语义已验收。

Box64 的 [DBGetBlock](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/dynablock.c)区分 clean 与待验证入口；[my_mmap64](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c)对部分共享可写来源设置 NEVERCLEAN。可借鉴条件化验证和本地写保护，不能把 gVisor 抹去 private/COW 信息后的宿主 MAP_SHARED 当作原 guest 来源分类，也不能据此为当前实现背书。

## 验证范围

统一库测试中的 `runtime::tests::hosted` 通过公开 Executor 与独立 Sentry 侧映射驱动，覆盖真实服务、线程出生与关闭、跨 Source 全现场、真实故障和窗口尾页；另以 guest RW alias 修改已执行过的 RX 代码，再运行 DC/IC/DSB/ISB 并接续新代码，重复维护及无 owner 数据页维护均保留正确现场。cache 设备验证还包含原生指令对照、全部 Rt、自然清零块、真实非法地址及逐词 BRK 恢复。这些测试未覆盖完整并发代码发布。

`shim/tools/hosted-tests.sh` 在独立 Go Sentry、Gofer 和 Rust Executor 进程中运行调用方提供的普通 rootfs/ELF，使用原来的 `Kernel.CreateProcess`、MapFile、共享 syscall/Context、D-Bus 和终止 pipe。测试 transport 只替代 Binder 的参数与 FD 交付；不替代装载器或执行器。rootfs 以标准 tar 保留链接和权限。测试进程的 exec 继承 FD 在接收后恢复 CLOEXEC，产品交付契约不变。

原始 A64 BusyBox 的 shell 已完成输出、建目录、写文件、cat、ls 和子程序执行；验收同时核对完整输出、空 stderr、guest 状态与所有角色的真实回收，不能只看 shell 最后一条 `exit 0`。尚无 APK/ART/Binder、全 ISA、完整 baseline 或整套分层性能验收。当前普通程序对照的测量边界见[性能说明](../development/performance.md)。

统一 Hosted 验证还覆盖真实未映射空洞两侧的 LDAXR/STLXR、故障 PC 接续及缺边补映射后的进展。跳过的数据反复修改时，对实际编译发射物核对同一指令来源只发布一次；不以完整现场正确代替缓存工作量验证。新独占区域的逐词 BRK 恢复分别记录独立 PC 边界、较宽的源码状态模型和不可达注入点，不能把三者混成同等精度。

测试二进制、编译条件与证据指纹集中于[复现附录](../development/measurements.json)。功能耗时不能当作完整程序性能。下一阶段验收仍须遵循[性能归因标准](../development/performance.md#优化分析的必需证据)，给出当前产物与同条件原生的完整成本和覆盖缺口。
