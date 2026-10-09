# 仓库协作约定

- 严格按用户明确批准的范围实施。若需要扩大范围，必须先向用户报备具体模块/文件、必要性、影响与最小方案，取得确认后再修改；不能以顺带重构、构建修复、测试通过或总体计划获批代替扩项授权。尤其不得借业务重构改变 KSP 生成机制、构建链或依赖架构。提交前明确汇报全部实际修改范围，commit 描述逐项列出，不用宽泛标题掩盖额外改动。

- 只服务单个类的实现逻辑放在该类内部；不单拆文件，不写非工具性质的顶层函数。

- 优先构建和验证 arm64;客体指令经纯 Rust DBT 翻译,在 AMS 管理的 Worker/executor 原生线程执行。x64 须取得用户明确授权。
- `core` 负责 Go 与 gVisor 接入，目标 `workers` 模块负责 Android Service 进程，`a64shim` 负责直接原生交互。
- Go mobile 已有 API 沿用上游；`github.com/AndroidGoLab/ndk` 作为 Go mobile 尚未覆盖的 NDK API 补充，不要求替换 Go mobile 已有调用。不自行编写 cgo 封装，不 fork 该库；已授权用 cgo 读取设备 API 级别并启动时缓存。
- `a64shim` 原生基础 API 优先复用 libc，NDK API 优先 ndk/ndk-sys；仅缺失声明才扩展现有 bindgen，不重复生成已有定义,宿主对象接口由 UniFFI/gomobile 生成。Binder 传代理引用,不传原生堆指针。
- `isa`/`translate` 禁止 unsafe;原生效果集中在 `arena::mem`、`abi::shm`、`runtime::{asm,signal,sys}`。`a64dbt` 只读参考,须独立核对正确性。
- gVisor 接入补丁保持最小，并分别提交；`binfmt` 与 `xattr` 的具体实现放在 gVisor 树外。
- x64loader 的 Go mobile 产品运行时载荷只能从 APK assets API 读取；禁止主动解包/复制为宿主文件或从副本目录读取。运行资源用内存 blob/独立 guest tmpfs 提供，装载后只读、随容器 Kernel 回收，不恢复 rootfs COW 上层。允许必要的宿主挂载点/文件操作；禁止的是将 assets 内容另复制成宿主资源文件，不是禁止一切宿主写入。非 Go mobile 程序/测试获准使用编译时 go:embed 的同源资源，删除 ROSETTA_X64LOADER_DIR/os.Open 目录入口；其他测试/兼容不得自设例外；任何冲突立即报告并取得用户确认。资源来源不随内存文件或角色重构改变，任何冲突纳入 docs/architecture/overview.md 总 review，不顺带实施未经确认的存储变更。 旧 APK 的解包应用数据通过卸载重装移除，不编写目录迁移、扫描或启动清理。
- Introspection XML、文本配置等外部资源保持独立文件与单一资源源目录：Go mobile 产品经 APK assets API 读取，非 Go mobile 程序/测试经编译时 go:embed 读取同源文件；不手工内联内容，不用环境变量/宿主目录 fallback。构建或入口明确选择后端，不用 GOOS 或资源读取错误猜测；不把 standalone embed 验证当作 APK assets API 验证。systrap 生成执行代码保留上游形态，不纳入配置/载荷 Resources 改造。 assets 资源统一由 core/assets 的 Resources 抽象与 ResourceManager 管理；业务层只访问抽象，不识别或直接引用 mobile/embed 后端，后端选择与初始化集中在构建/入口层。
- 宿主文件虚拟元数据由 Sentry 的可选树外扩展直接访问共享 DB；LISAFS 消息、布局、编解码与协商保留上游，不新增元数据 RPC。树内仅条件性接入钩子：扩展缺席执行原逻辑，扩展报错不回退到真实宿主元数据写入；修订方案与全部具体钩子/构建/资源边界集中在 docs/architecture/overview.md，由用户一次总 review；未知证据缺口不得自动视为授权。
- 文件元数据 inode 生命周期对齐 Samba/fakeroot：以 container/dev/ino 关联，确认创建重置旧记录，hardlink 共享，最后删除/覆盖成功后退役，打开 FD 保留内存状态。宿主绕过 Gofer 删除重建保留同类限制；不为此增加 generation/btime 检验框架、标记、内核通知、轮询、逐 I/O 查询或进程 abort。
- 在 AMS 创建的进程中由 a64shim 复刻原版 systrap 的执行环境，让 sentry 尽量沿用原版代码，bug 优先隔离在 a64shim。DBT 缓存一致性由执行端承担；不添加内核通知、systrap 写入协调或替代协议。考虑任何内核或 systrap 功能扩展前，必须先认真核对能否在用户态实现；若仍认为必要，先向用户提交具体依据与方案，取得明确授权后才能修改。不得以“可选接口”“树外协调”或重命名绕过此边界。
- 沿用上游 systrap 的消息与寄存器布局，不自建替代协议。
- Supervisor 是唯一产品 FGS。组件选择仅在 Kotlin;Go/Rust 不理解 Android 进程槽位。sentry 分别持有到 gofer 与 executor（含空闲 stub）的重要绑定。
- Supervisor/Worker 采用两层进程抽象；所有角色共享 WorkerId、WorkerLaunch、WorkerManager、WorkerService、组件池及 workers 公共进程表；ServiceLoader一次加载AutoService注册的RoleFactory接口实现并缓存为只读map，Factory按需创建真实Role；Role持有Context/参数/作用域，业务可自行使用DB，框架不强制Room/DAO。Supervisor保存公共出生快照。空闲 stub 属于原 sentry，仍占 Worker 组件，初始上限 1；高频借出/归还不写 Room、不调 Binder。sentry 的 gofer 为单个可空引用，executor 为实际多实例集合。
- Worker 使用普通应用 UID，每个活进程只装一个固定角色：sentry/gofer/executor，后续GPU通过实现Role及其公开无参Factory，标注AutoService(RoleFactory::class)接入，不维护中央角色枚举、创建 when 或参数/endpoint 联合类型，不复制进程管理链。角色不混载、不互换；不使用 isolated 组件、probe 或内存能力服务。KSP 只生成普通 Service 子类、进程名与索引，删除 isolated 参数/输出。架构方案经用户 review 后实施，不添加 prepared/cancel 地址空间接口。
- Supervisor 的启动记录是生命周期身份的权威来源；活进程角色、归属和启动配置固定。WorkerService 提供共同 IWorker 连接/自终止，业务通过专属角色接口；executor 不接收全局管理/注册 Binder，不自注册。认养核对原 Binder、固定描述与出生令牌，初始化与重连分开；PID/UID/令牌不作恶意同 UID 代码的安全凭证。
- 动态 MemoryFile 直接使用普通 memfd，创建失败返回错误；无普通文件 FD 降级、后端选择、探测、专用目录/锁/残留清理。缓存 Store 内容使用完成后 sealed memfd，Load 返回已有原 FD 与 offset/length；不使用 ASharedMemory/ashmem 适配。只撤销产品降级接入，不删除上游 pgalloc 通用能力或独立 Android statx/membarrier/I/O 兼容。内存以最后 FD/映射释放为准，不能承诺只重启 Supervisor 即全部回收。
- 安全模型接受普通应用 UID 的权限共享与安全性下降；只给 a64-exec-* 执行线程增加轻量 seccomp，性能优先于安全，初始少量危险调用拒绝表，ART/Binder、D-Bus/cache/a64-syscall 辅助线程不安装新增过滤。guest syscall 仍由 DBT/gVisor 提供；不宣称等同 isolated 或在 native 逃逸后保护 App 数据/跨容器。最终策略按性能测量决定，可以减弱或取消新增过滤，必须明确报告；选定需要安装的策略成功后才发布可启动 TID，安装失败不伪装成性能降级，复用不叠加。统一 WorkerService 组件池上限512。保留仅同 PID 的 process_vm_readv 源码故障回退。
- Kotlin 原生交互优先 Android SDK 公开 API；没有适合的公开接口时使用已授权的 JNA，不访问隐藏 API。
- Android 模块的 compileSdk 与应用 targetSdk 统一为 37，minSdk 保持 26；三者在 gradle.properties 集中声明，通过 providers.gradleProperty 读取。SupervisorService 与 WorkerService 均继承 ComponentService，以 lifecycleScope 为生命周期根；WorkerManager 直接使用父 Scope 的 Job，不另建管理器 Job。确需独立关闭的子作用域必须显式挂到父 Job；同步 Binder/gomobile 桥接不剥离父 Job。
- 架构 review 前只修订文档，不实施或运行 baseline。开发期间允许针对性诊断测试与编译检查；整体完成后统一执行、差分、性能和 baseline 验证。验收 ≥229/255，原231通过项与上一冻结通过集合逐项零回退，绑定同一安装产物与输入。
- 未经明确要求，不发布或推送第三方分支。

- 目标方案由用户 review 后实施并同步全部产品文档；允许破坏性重构，彻底移除 System/Sandbox、isolated、probe、内存降级及生成残留，不恢复旧 Worker 管理代码。部署卸载重装，从空数据开始，不迁移、不保留旧接口/旧表适配。TTY 降级暂不做。

- Kotlin 每个 `.kt` 文件仅一个同名顶层类型；专用实现类型与函数留在所属类内。管理链、DAO、事务、等待使用挂起函数与协程 Mutex；runBlocking 仅限同步 Binder/gomobile/测试入口，进入挂起领域后不再次嵌套。Binder UID/PID 在进入协程前捕获。Parcelable仅用于IPC，不将Parcel字节持久化；Worker参数由Factory提供KSerializer，通过kotlinx.serialization保存为JSON。
- 执行 `./gradlew qualityCheck --warning-mode fail`：Go 使用 golangci-lint，Rust 使用 rustfmt/Clippy，Kotlin 使用 ktlint/detekt/Android Lint。手写源码和 Gradle Kotlin DSL 编译警告须修复；不得用 baseline 或大范围抑制清空质量问题。
