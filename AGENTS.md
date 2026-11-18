# 仓库协作约定

本文件约束在这个仓库里工作的人与自动化代理，`CLAUDE.md` 是指向它的符号链接。架构背景见 [docs/architecture/overview.md](docs/architecture/overview.md)。

## 0. 按读者区分

第 1～7 节是项目约定，所有读者都遵守；第 8 节是只约束 GPT 模型的工作护栏。

- **Claude 模型**：未经用户明确允许，不得启动子代理（subagent）、后台代理或多代理工作流；调研、审查和实现都由当前会话串行完成。第 8 节不适用，其余按工程判断执行。
- **GPT 模型**：遵守全部条款；第 8 节的护栏优先于自身的默认工作习惯。
- 获准使用子代理时，主代理负责整合与验收；并行修改先划清文件归属，不让多个代理同时改同一处代码。

## 1. 工作方式

### 工程原则

- 以已经落地的成熟工程为参照，说明适用条件和差异；设计必须可实现、职责清楚、易于维护。Rosetta 2 等未公开的内部实现不凭猜测补齐。
- 正确性、性能与可维护性共同决定方案。接近原生是目标，但不能成为过度设计、正确性妥协或不公平对照的理由；既有优化同样接受简化、撤回与重新验证。
- 不做过度防御式编程。额外的校验、同步、状态、副本、包装和回退必须对应明确的契约或实际问题，并说明必要性与成本；能在构造或发布时解决的，不放进执行热路径。已有的冗余机制应删除，不以继续加校验代替解决设计问题。
- 诚实研究、主动尝试有依据的创造性方案，允许选择激进路线并犯可纠正的错误。
- 构建统一由 Gradle 与各语言自己的构建系统完成：构建系统能做的事不另写 sh/py 脚本，生成物由构建产生、不随源码提交，设备测试统一经 `./gradlew device` 运行。
- 架构调整先出方案，经用户 review 后实施，并同步全部相关文档。
- 允许破坏性重构。部署方式是卸载重装、从空数据开始：不写数据迁移、旧接口/旧表适配或旧目录清理。已移除的 System/Sandbox、isolated、probe、内存降级等机制不得恢复。
- 不做向后兼容。所有组件同一次构建同时发布：proto 删字段直接重新编号，不写 `reserved`；改接口时直接改全部调用方，不留旧参数、旧名字、别名或“未知值按旧行为处理”的回退，未知或非法值一律报错。
- 跨语言共享的契约只定义一处：Protobuf schema 只在 `proto/`；`filesystem/` 的存储布局只归 Go 的 decorfs；`supervisor.db` 与 `cache.db` 各自由独立的 Room 数据库定义和执行 SQL。

### 仓库卫生

- 新增文件先确认真实职责与固定位置。源码、构建中间产物、实验与日志分别归位；实验和日志放在被忽略的 `tests/build/reports/` 等目录。
- 报告与交接目录（`tests/build/reports/`、`.tools/handoffs/`）只保存文本证据、产物指纹（SHA-256、源码提交、构建命令）和压缩后的原始发射物；不复制 cargo target、CMake/Gradle 中间目录、AVD 或系统镜像、APK、测试可执行文件。实验期间为复用而冻结的二进制在结论写定后删除，结论以 SHA 绑定。
- 临时 `CARGO_TARGET_DIR`、worktree、模拟器副本与 `/tmp` 下的实验目录在实验结束时删除；同一仓库的实验复用已有构建目录（如仓库根的 `target/`），不为每轮实验新建。

### 框架与应用的职责边界

- 项目首先是通用执行框架，App 是建立在框架之上的调用方。设计必须有清楚的职责、抽象、生命周期与错误语义。
- 依赖方向只能由 App 指向框架。workers、core 与执行端的运行时库不得依赖 App 模块的业务类、资源或默认业务配置，也不得通过目录约定、资源名或程序名间接耦合 App。业务输入由调用方通过通用契约显式提供；既定 Supervisor 组件和 runsc 接入契约不因这项检查扩大重构。
- workers/core 负责进程、角色、IPC、文件系统与执行机制；App 负责界面、默认选择和业务流程。示例镜像、测试软件及其制备属于调用方或测试工具，不放进 Sentry/decorfs 的启动、挂载或文件操作流程。
- 普通软件必须走已有的 rootfs、文件操作、execve/ELF 装载路径。不得为某个 App 功能或具体测试程序新增专用 Go/Rust 绑定、RPC、路径识别或自动安装入口。
- 设计 API 时先核对能否复用标准机制。确需新增时，明确它服务的通用机制、调用方提供的信息、参数/结果类型、FD/内存所有权、失败及取消语义；调用方更换应用、目录或普通程序时不应要求修改框架。
- 框架化不等于增加无职责的接口、包装层、注册表或配置镜像。抽象必须对应真实共性；机制与业务分离，同一职责只保留一套实现。删除特例时同时清理仅为它存在的绑定、分支、辅助方法、测试与文档。
- 审查与验收核对模块边界、标准路径和设计意图；性能收益与测试通过不豁免 App 耦合或专用捷径。

## 2. 提交

- 一个提交一个主题。标题 `范围: 做了什么`；说明写清原因、改动、验证方式与实际修改范围。
- 只暂存本次要提交的路径，用 `git diff --cached --stat` 核对暂存内容，排除临时文件、日志、缓存与本机路径。
- 提交前运行 `./gradlew qualityCheck --warning-mode fail`。
- gVisor 子模块里的提交用英文、遵循上游风格。

## 3. 架构边界

### gVisor

- 以 gVisor `go` 分支上最新 release 的合并点为基，在子模块的 `appfs-rosetta` 分支上维护补丁。补丁保持最小，按主题分别提交；能在树外实现的（binfmt、xattr/元数据等）放在树外。
- 宿主兼容包 `pkg/hostcompat` 是例外：放在树内，调用点只替换包前缀。
- 上游 Gofer/LISAFS 包保持上游原样，不作为产品文件路径或 decorfs 回退；decorfs 在树外直接实现 VFS。
- 升级流程见 [docs/gvisor/fork.md](docs/gvisor/fork.md)。

### systrap

- `core/pkg/sentry/platform/systrap` 是有意保留的上游副本，只在 hosted 接缝上定制，其余部分贴近上游。轮询与休眠时长允许偏离上游，但必须按运行时测量自适应，不写死新的固定值。用 `./gradlew systrapSync --args='diff'` 审计偏离，用 `merge OLD NEW` 同步上游。
- 消息、寄存器布局、Context、队列、futex 与映射顺序保持上游，不自建替代协议。与原生 stub 的映射 FD 差异用 D-Bus（MappingControl）补齐；中断与强制终止使用线程创建/引导时交付、由 executor 自行绑定线程/进程身份的信号 pipe。
- 执行端在 AMS 创建的 executor 进程里复刻上游 stub 的执行环境，让 Sentry 尽量运行原版代码；bug 优先隔离在执行端。
- DBT 的代码缓存一致性由执行端承担，不添加内核通知、systrap 写入协调或替代协议。
- 考虑任何内核或 systrap 功能扩展前，先核对能否在用户态实现；仍然必要时，向用户提交依据与方案，取得明确授权后才修改。

### 进程与 Worker

- SupervisorService 是唯一 FGS，位于 `:supervisor`。workers 的 RunscEdgeProvider 同处该进程，只通过公开 AIDL 工作，不依赖 Supervisor 内部对象或私有作用域。
- content 只触发 gRPC 接入；Provider 与 Mac 经 gRPC 协商 FGS 启动和绑定，由 Mac 执行 `adb shell am start-foreground-service`。Provider 用 Application Context 维护唯一共享绑定，不使用 BIND_AUTO_CREATE，死绑定先解除后重绑。启动重试有总期限；业务 Start 的首次发送是提交边界，之后不重放。
- Supervisor 内部初始化沿用原管理调用的等待，不新增状态 AIDL。命令、参数和 stdio 统一走 gRPC，不在 Provider 复制命令方法，不增加 runsc status 子命令。
- 组件选择只在 Kotlin 里做；Go/Rust 不理解 Worker 槽位。sentry 持有到 executor（含空闲 stub）的重要绑定；宿主文件系统在同一 Sentry 进程内。
- 两层进程抽象：所有角色共享 WorkerId、WorkerLaunch、WorkerManager、WorkerService、组件池与 workers 公共进程表。ServiceLoader 一次加载 `@AutoService(RoleFactory::class)` 注册的实现并缓存为只读 map，Factory 按需创建 Role；Role 持有 Context、参数与作用域，业务可以自行使用 DB，框架不强制 Room/DAO。
- Worker 使用普通应用 UID，每个活进程只装一个固定角色（当前容器使用 sentry/executor），角色不混载、不互换。新角色实现 Role 与公开无参 Factory 并标注 AutoService 即可接入；不维护中央角色枚举、创建用的 `when` 或参数/endpoint 联合类型，不复制进程管理链。不使用 isolated 组件、probe 或内存能力服务；不添加 prepared/cancel 地址空间接口。
- KSP 只生成普通 Service 子类、进程名与索引。统一 WorkerService 组件池上限 512。
- 允许 Worker 进程的预创建、预热与复用池，用于降低 fork 等热路径上的进程出生等待。进程池与补位策略归框架的进程管理，Android 生命周期、AMS 绑定与 Service 细节隔离在读端适配层，业务 Role 不感知池的存在；池的深度、淘汰与上限须有依据并可在压力下回收。
- 空闲 stub 属于原 sentry，仍占 Worker 组件；对标上游 available 列表，不设置额外空闲数量上限，只保留按需创建且清理完成的实例。组件压力与容器关闭沿现有路径回收；高频借出/归还不写 Room、不调 Binder。sentry 只保存 executor 多实例集合。
- Supervisor 的启动记录是生命周期身份的权威来源；活进程的角色、归属与启动配置固定。WorkerService 提供共同的 IWorker 连接/自终止，业务走角色专属接口；executor 不接收全局管理或注册 Binder，也不自注册。认养核对原 Binder、固定描述与出生令牌，初始化与重连分开；PID/UID/令牌不作为防御同 UID 恶意代码的凭证。

### 资源

- assets 资源统一由 `core/assets` 的 Resources 抽象与 ResourceManager 管理；业务层只访问抽象，不识别或直接引用 mobile/embed 后端。后端由构建或入口明确选择，不按 GOOS 或读取错误猜测。
- Go mobile 产品只经 APK assets API 读取运行时载荷（含 xta64），禁止解包或复制成宿主资源文件、禁止从副本目录读取。运行资源用内存 blob 或独立的只读 guest tmpfs 提供，随容器 Kernel 回收，不恢复 rootfs COW 上层。必要的宿主挂载点和文件操作允许；禁止的是把 assets 内容另存为宿主资源文件。
- 非 Go mobile 的程序与测试使用编译时 `go:embed` 的同源资源；不保留 `ROSETTA_X64LOADER_DIR`/`os.Open` 目录入口。standalone 的 embed 验证不能代替 APK assets API 验证。
- Introspection XML、文本配置等外部资源保持独立文件与单一资源源目录，不手工内联，不用环境变量或宿主目录 fallback。
- systrap 生成的执行代码保留上游形态，不纳入 Resources 改造。资源来源不随内存文件或角色重构改变；任何冲突立即报告并取得确认。

### 文件元数据

- 宿主文件由 Sentry 进程内的 decorfs 原生 VFS 实现；宿主 FD 保存真实内容、inode、mode、大小和时间，稀疏 owner、guest xattr、l2s 与恢复信息由 decorfs 存在与 `files/` 同级的 `filesystem/`。没有独立 FileBackend、Gofer 文件进程、LISAFS 文件通道或树内可选后端回退。
- 虚拟所有权/xattr 以真实 dev/ino 关联，不含 container_id；跨容器 hardlink/bind/l2s 共享，容器启停和删除不清文件属性。原 inode 仍由名字、FD 或映射持有时属性继续有效；确认新 inode 创建时重置同 ID 旧记录。宿主绕过 decorfs 的删除重建保留同类限制；不为此增加 generation/btime 检验框架、标记、内核通知、轮询、逐 I/O 查询或进程 abort。

### 内存

- 动态 MemoryFile 直接使用普通 memfd，创建失败返回错误；没有普通文件降级、后端选择、探测或专用目录/锁/残留清理。
- DBT 持久缓存由 executor 进程内的 Kotlin Room 独占 `databases/cache.db` 的 schema、SQL 与连接，使用 Android 系统 SQLite，供同一 App 的 executor 按源码与编译条件复用。Rust 负责 Artifact 编解码、校验和进程内索引，缓存线程经同进程 UniFFI 回调交换 BLOB。执行线程只查有界内存索引，磁盘访问全部在后台。Room 在同一短事务内发布完整包、淘汰并更新共享用量，按索引管理预算并限制主库与日志增长。
- 不删除上游 pgalloc 的通用能力，也不删除独立的 Android statx/membarrier/I/O 兼容。
- 内存以最后一个 FD/映射释放为准；不承诺只重启 Supervisor 就能全部回收。

### 安全与性能

- 性能第一。安全模型接受普通应用 UID 的权限共享与隔离下降；不宣称等同 isolated，也不承诺 native 被攻破后保护 App 数据或跨容器隔离。
- 只给 `a64-exec-*` 执行线程安装轻量 seccomp（少量危险调用的拒绝表）；ART/Binder、D-Bus/cache/syscall 辅助线程不装新增过滤。guest syscall 仍由 DBT/gVisor 处理。
- 过滤策略按性能测量决定，可以减弱或取消，但必须明确报告。选定的策略安装成功后才发布可启动的 TID；安装失败不伪装成性能降级；线程复用不叠加过滤。
- 保留仅限同 PID 的 `process_vm_readv` 源码读取故障回退。
- DBT 不做逐访存安全检查（对标 Box64）；窗口保护带只用于把 guest 越界访存报告为 SIGSEGV。

## 4. 模块规则

- 所有语言：只服务单个类的实现逻辑放在该类内部，不单拆文件，不写非工具性质的顶层函数。
- 生产代码和测试代码都控制单文件体量，不把不同职责或不断增加的指令族堆在一个文件中。文件开始膨胀时先按真实职责拆分，再继续加功能；保留清楚的入口和单一状态所有权，不用无职责包装类、转发层或重复状态换取表面行数下降。大型类型可以把关联实现按职责组织为模块，不因此另造一套对象或管理链。

### 日常维护

修改代码时先确认职责归属、调用方和现有测试，再决定改哪里；不在旁边复制一套实现。以下规则用于新增和修改的代码，触及的旧问题一并清理，不以历史遗留为由继续扩散。

- 注释只解释代码表达不了的原因、不变量和外部契约。删掉不影响理解的注释直接删除；不写针对假想审查者的反驳句、规则复述、历史演变或“尚未接入/仍须落实”的进度。未完成能力用明确的错误和文档的能力边界表达。
- 同一概念跨 Rust、Go、Kotlin 使用同一个名字。函数超过 80 行先按职责拆分；文件超过 600 行时，新增职责前必须拆分。纯表格、译码表等确需例外的，就地写明原因。不建只有转发、空标记或少量 `mod` 声明的文件。
- 每个 `unsafe` 块紧邻 `// SAFETY:` 说明依赖的前提，每个公开 `unsafe fn` 写 `# Safety` 文档。`unsafe` 的允许范围按模块精确控制，不用模块级 allow 覆盖整棵测试或示例子树。
- 错误信息带定位所需的实际值，如地址、指令编码、寄存器、FD、ISA 和对象 ID；同一 crate 的错误与日志统一语言。Go 的 `_ = f()`、Kotlin 的 `runCatching` 只用于确实无需处理的收尾，其他错误必须传播或记录并说明继续运行的依据。
- 能在构造、编译或发布时确定的条件只在那里检查，不在入场、分派或逐指令路径重复校验。锁中毒和致命错误的处理策略全仓库各自保持一致。
- 新增依赖必须与当次实现直接相关；已明确的 x64 依赖按交接清单保留，不为减少依赖清单而删除。无消费者的字段、空模块和整模块 `dead_code` allow 不提交。能力清单用于核对完整性与交接，不是添加无用途占位的理由。
- 测试断言可观察行为与独立预期，不断言写死的说明文字，也不复制被测实现。按魔法编号分支的期望模型改为有名字的用例结构；修改行为时同步修正矛盾的旧断言。
- 子进程重入、超时等待、默认 Target、机器码字提取等测试脚手架集中复用；测试路径用 `module_path!()` 等派生，不复制硬编码字符串。每个 `#[ignore]` 必须注明能运行它的命令，工具索引提供入口。
- NDK/SDK 定位由 Gradle 提供，构建产物解析、adb 推送与取回只在 `tools/device` 实现一份。设备序列号和 CPU 掩码显式传入；工具不得用文本替换修改源码后执行。
- `#[expect]`、`@Suppress`、`//nolint` 必须写具体原因；同一原因重复三次以上时，提升到适当的模块级声明一次，不在每个位置复制。

### 执行端（Rust）

产品执行端是 `shim`；x64 兼容层是顶层 Rust crate `xta64`，与 `shim` 平级并同属仓库根的 Cargo workspace。旧执行端 a64shim 只在 git 历史中保留作参照。

- 用 Rust 独立实现 A64/x64 译码后的分析、转换、发射、状态恢复与运行时机制，生成满足虚拟 TPIDR、地址窗口和 syscall 虚拟化契约的最终 A64 指令。Box64、QEMU、Frida、DynamoRIO 与 git 历史中的旧 a64shim 只提供研究和工程参照。
- **xta64 的兼容层可以且应当由 Box64 源码构建**：保留其 ELF 装载器、动态符号解析、A64 库 wrapping、ABI、回调、信号和线程实现；不构建或链接 Box64 的解释器、dynarec 或私有执行入口。xta64 自己的逻辑用 Rust 实现，Box64 的源码清单、宏与链接设置仍只由它的 CMakeLists 维护。xta64 经 `/dev/shim` 的执行映像入口把所有 x64 执行交给 shim，Box64 的 `Run` 只在这个入口上实现，不作为 shim 的回退。shim 只认识公开的执行接口，不识别 `x64emu_t`、Box64 的 bridge 布局或程序名。原版 Box64 子模块保持只读，完整原版仍用于功能与性能对照，不得关闭功能、缩减输入或静默回退。
- 跨语言接口由生成器从契约源派生：`/dev/shim` 的执行接口只在 `shim/abi/execution.rs` 定义，C 头文件与 Go 常量由它生成；兼容层私有结构与公开状态的对应由 xta64 的 Rust 编译期断言保证；Box64 的类型与函数由 bindgen 从真实头文件和翻译单元生成，Rust 导出给 Box64 的 C 符号由 cbindgen 生成并在 Box64 的编译单元里核对；信号包装的签名由 interop 头与 bindgen 从定义生成的同名 C 函数共同约束；不手写第二份 FFI 结构或导入表。
- shim 承担完整框架运行能力：mimalloc 分配器、android_logger/log 日志、zbus 控制通信、UniFFI 语言接口、NDK/Linux 基础 API、Artifact 序列化与持久复用。
- 全局分配器统一使用 mimalloc，不限定 Android；日志和 NDK 等确有平台语义的能力才按目标平台配置。架构专属指令族归对应前端，运行时测试通过统一入口组织；不为外观统一增加无职责层级。
- 源码、操作、解码、发射与恢复层禁止 `unsafe`；原生效果只在 `runtime`。
- 每项设计说明职责、生命周期、正确性及性能依据，并对照成熟 DBT 与旧遗产的实际机制、生成代码和完整运行成本。
- 新实现与实验放在 `shim/`、`xta64/` 或独立验证目录；不恢复旧 a64shim 的模块、接入代码或架构候选。
- 优先构建和验证 arm64。shim 的 x64 前端直接译码 x86_64 并生成 A64，不依赖 Box64 的 dynarec；原版 Box64 只作功能与性能对照，不能冒充 shim 的 x64 能力。
- 原生基础 API 优先复用 libc/rustix，NDK API 优先 ndk/ndk-sys；只有缺失的声明才扩展现有 bindgen，不重复生成已有定义。Rust/C 的跨语言绑定由 bindgen/cbindgen 生成，对宿主语言的接口由 UniFFI 生成。Binder 传代理引用，不传原生堆指针。
- `build.rs` 的编译器指纹决定磁盘缓存 group：新增或移动发射器相关源码时，确认它们仍被指纹覆盖；只服务测试的代码放在 `tests` 目录，不进入指纹。
- 热路径改动必须有能逐条检查翻译结果并实际执行的设备探针。
- 同级仓库 `../a64dbt` 只作只读参考，正确性须独立核对。

### core（Go）

- `core` 负责 Go 与 gVisor 接入。Go mobile 已有的 API 沿用上游；`github.com/AndroidGoLab/ndk` 只作为 Go mobile 未覆盖的 NDK API 补充，不要求替换已有调用。不自行编写 cgo 封装，不 fork 该库；已授权的 cgo 只有两处：启动时读取并缓存设备 API 级别，以及 Sentry 的 gVisor 日志直接写入 liblog。

### workers 与 app（Kotlin）

- `workers` 负责 Android Service 进程。原生交互优先 Android SDK 公开 API；没有合适的公开接口时使用已授权的 JNA，不访问隐藏 API。
- compileSdk 与 targetSdk 为 37，minSdk 26，三者在 `gradle.properties` 集中声明，通过 `providers.gradleProperty` 读取。
- SupervisorService 与 WorkerService 继承 ComponentService，以 `lifecycleScope` 为生命周期根；WorkerManager 直接使用父 Scope 的 Job，不另建管理器 Job。确需独立关闭的子作用域必须显式挂到父 Job；同步 Binder/gomobile 桥接不剥离父 Job。
- 每个 `.kt` 文件只有一个同名顶层类型。
- 管理链、DAO、事务与等待使用挂起函数与协程 Mutex。`runBlocking` 只用于同步 Binder/gomobile/测试入口，进入挂起领域后不再嵌套。Binder 的 UID/PID 在进入协程前捕获。
- Parcelable 只用于 IPC，不把 Parcel 字节持久化；Worker 参数由 Factory 提供 KSerializer，用 kotlinx.serialization 存为 JSON。

## 5. 质量

- `./gradlew qualityCheck --warning-mode fail`：Go 用 golangci-lint，Rust 用 rustfmt/Clippy，Kotlin 用 ktlint/Android Lint。
- 手写源码与 Gradle Kotlin DSL 的编译警告必须修复；不得用 baseline 文件或大范围抑制清空质量问题，局部例外就地写明原因。
- 生成代码与 `third_party` 不格式化、不手改。

## 6. 测试与验收

- 开发期间做针对性的诊断测试与编译检查；一组改动全部完成后，统一执行差分、性能与完整 baseline。
- ARM64 baseline：固定 release 的全部 gVisor 上游 syscall 目标（数量见 [tests/upstream](tests/upstream/README.md)），Jobs2。超时、分片与隔离口径对标同一固定 release 的上游声明：显式 timeout 优先，否则按 size 取 Bazel 默认时限，每个上游 shard 分别计时；不统一限制整目标 600 秒，也不为每个 GTest 子项重置预算。冻结实际解析出的目标/分片配置；未对齐的执行器结果只能作诊断。与上一次冻结的通过集合（及历史 231 项通过集合）逐项零回退，至少 229 项通过；结果绑定同一安装产物与输入。不能放宽上游时限、减少子项或用另一轮单跑成绩掩盖失败。
- x64 验收使用与当前 Box64 成品对应的官方测试集，保留原测试件、参数、参考输出和判定规则；不以 gVisor 的 syscall 测试作为 x64 验收标准。保留 x64 gVisor baseline 的主动诊断能力，但不纳入默认验收或自动队列。
- 正在跑 baseline 或容器时不要安装 APK：包管理器会重启应用，所有容器随之终止。设备实验串行执行。
- 性能结论要在真机上得出，并注明 APK 是 debug 还是 release（debuggable 的 Worker 出生约慢一倍）。模拟器只证明正确性。
- 绑定单个 CPU 时，上游 systrap 按 `NumCPU()==1` 永久关闭 Sentry 与 stub 的快速路径。DBT 层的同核对照可以单核；syscall 与整程序结论必须给出多核配置，单核结果只作诊断并注明。
- 所有性能优化分析遵守[性能研究的归因与验收标准](docs/development/performance.md#优化分析的必需证据)：先定位当前产物的完整成本，再用同层实验验证原因和候选；保留覆盖缺口与未归因部分，不以局部提速代替整程序收益，不把尚未找到方案说成已证明的性能下界。
- 性能优化以项目整体实用为验收前提：完整普通程序的可靠性、端到端时间、资源占用与可维护性共同判断。单项基准只用于定位和验证机制；整体不可用或仍有未解决回退时，不得凭漂亮单项宣称优化完成。
- TTY 降级暂不做；真实的宿主错误原样保留。

## 7. 文档

- 文档用中文放在 `docs/`，描述现行设计、接口、性能和限制，不写开发日记、任务状态、review 往返或工具操作过程。
- 开篇先回答读者关心的问题。结构与流程优先画图，职责和数据对比优先用表；术语首次出现要解释，不自创没有定义的抽象名词。
- 架构契约、测量结论和操作说明分开。一个事实只在一处维护，其他页面链接引用；删除过时和重复内容，不堆叠历轮方案与成绩。
- 性能正文只呈现当前版本与原生的对比，写清设备、debug/release、方法、成本和限制；没有原生对照时明确标为当前绝对成本。结果表用一行写明设备、源码提交、debug/release 与方法；原始样本、A/B 与指纹留在被忽略的 `tests/build/reports/`，文档不链接。
- 不把临时调研产物（`.tools/` 或临时目录）作为正式文档依赖。独立诊断明确其性质，不得转记为当前产物的结果。
- 改动行为、接口或边界时，同一提交里更新对应文档。

## 8. GPT 护栏

本节只约束 GPT 模型，补足第 1～7 节之外的工作纪律。

### 范围与授权

- 严格按用户明确批准的范围实施。需要扩大范围时，先报告具体模块/文件、必要性、影响与最小方案，取得确认后再改。顺带重构、构建修复、测试通过或总体计划获批，都不等于扩项授权；尤其不得借业务重构改变 KSP 生成机制、构建链或依赖架构。
- 未知的信息缺口不能当作授权；拿不准会不会越界的改动，先问。
- 未经明确要求，不推送任何分支，也不发布第三方分支。
- 第 3 节的内核与 systrap 扩展边界不得以“可选接口”“树外协调”或重命名绕过；为 App 或具体程序写的专用实现不能改成泛化名字后保留。

### 提交

- GPT 创建或重写提交时，提交说明末尾必须添加 `Co-Authored-By: Codex <codex@openai.com>`。
- 提交前向用户汇报全部实际修改范围，并在提交说明里逐项列出。
- 审查暂存区的全部实际内容：目录归属、复杂度、性能影响与生成物用途，排除验证中间件和无职责的防御机制；未审查不得提交。
- 不得把项目或依赖闭包的文件枚举、目录快照、批量指纹记录伪装成生产源码提交。

### 汇报与验收

- 区分事实、推断和假设；发现错误时承认、说明原因、纠正并复验，不用模糊汇报、推责、隐藏问题或堆叠防御机制回避困难。
- 不以“能用就行”、单个示例跑通、编译成功或少量测试通过代替设计审查与完整性验收；性能收益、测试通过或总体任务批准都不能为 App 耦合、专用捷径或扩大范围提供豁免。
- 执行端的改动不能把可执行指令骨架当成完成，不能为代码量少或尽快交付而省略第 4 节列出的运行能力。
- 不得把“参考”偷换成依赖或集成，不以漂亮局部成绩掩盖整体不可用。
