# 仓库协作约定

- 只服务单个类的实现逻辑放在该类内部；不单拆文件，不写非工具性质的顶层函数。

- 优先构建和验证 arm64;客体指令经纯 Rust DBT 翻译,在 AMS 管理的 Sandbox/executor 原生线程执行。x64 须取得用户明确授权。
- `core` 负责 Go 与 gVisor 接入，目标 `processes` 模块负责 Android Service 进程，`a64shim` 负责直接原生交互。
- Go mobile 已有 API 沿用上游；`github.com/AndroidGoLab/ndk` 作为 Go mobile 尚未覆盖的 NDK API 补充，不要求替换 Go mobile 已有调用。不自行编写 cgo 封装，不 fork 该库；已授权用 cgo 读取设备 API 级别并启动时缓存。
- `a64shim` 的外部声明由 bindgen 生成,宿主对象接口由 UniFFI/gomobile 生成。Binder 传代理引用,不传原生堆指针。
- `isa`/`translate` 禁止 unsafe;原生效果集中在 `arena::mem`、`abi::shm`、`runtime::{asm,signal,sys}`。`a64dbt` 只读参考,须独立核对正确性。
- gVisor 接入补丁保持最小，并分别提交；`binfmt` 与 `xattr` 的具体实现放在 gVisor 树外。
- x64loader 的 Go mobile 产品运行时载荷只能从 APK assets API 读取；禁止主动解包/复制为宿主文件或从副本目录读取。运行资源用内存 blob/独立 guest tmpfs 提供，装载后只读、随容器 Kernel 回收，不恢复 rootfs COW 上层。允许必要的宿主挂载点/文件操作；禁止的是将 assets 内容另复制成宿主资源文件，不是禁止一切宿主写入。非 Go mobile 程序/测试获准使用编译时 go:embed 的同源资源，删除 ROSETTA_X64LOADER_DIR/os.Open 目录入口；其他测试/兼容不得自设例外；任何冲突立即报告并取得用户确认。本轮不审议或改变 MemoryFile 后端降级。资源方案纳入 docs/target-review.md 一次总 review，不顺带实施存储变更。 旧 APK 的解包应用数据通过卸载重装移除，不编写目录迁移、扫描或启动清理。
- Introspection XML、文本配置等外部资源保持独立文件与单一资源源目录：Go mobile 产品经 APK assets API 读取，非 Go mobile 程序/测试经编译时 go:embed 读取同源文件；不手工内联内容，不用环境变量/宿主目录 fallback。构建或入口明确选择后端，不用 GOOS 或资源读取错误猜测；不把 standalone embed 验证当作 APK assets API 验证。systrap 生成执行代码保留上游形态，不纳入配置/载荷 Resources 改造。 assets 资源统一由 core/assets 的 Resources 抽象与 ResourceManager 管理；业务层只访问抽象，不识别或直接引用 mobile/embed 后端，后端选择与初始化集中在构建/入口层。
- 宿主文件虚拟元数据由 Sentry 的可选树外扩展直接访问共享 DB；LISAFS 消息、布局、编解码与协商保留上游，不新增元数据 RPC。树内仅条件性接入钩子：扩展缺席执行原逻辑，扩展报错不回退到真实宿主元数据写入；修订方案与全部具体钩子/构建/资源边界集中在 docs/target-review.md，由用户一次总 review；未知证据缺口不得自动视为授权。
- 文件元数据 inode 生命周期对齐 Samba/fakeroot：以 container/dev/ino 关联，确认创建重置旧记录，hardlink 共享，最后删除/覆盖成功后退役，打开 FD 保留内存状态。宿主绕过 Gofer 删除重建保留同类限制；不为此增加 generation/btime 检验框架、标记、内核通知、轮询、逐 I/O 查询或进程 abort。
- 在 AMS 创建的进程中由 a64shim 复刻原版 systrap 的执行环境，让 sentry 尽量沿用原版代码，bug 优先隔离在 a64shim。DBT 缓存一致性由执行端承担；不添加内核通知、systrap 写入协调或替代协议。考虑任何内核或 systrap 功能扩展前，必须先认真核对能否在用户态实现；若仍认为必要，先向用户提交具体依据与方案，取得明确授权后才能修改。不得以“可选接口”“树外协调”或重命名绕过此边界。
- 沿用上游 systrap 的消息与寄存器布局，不自建替代协议。
- Supervisor 是唯一产品 FGS。组件选择仅在 Kotlin;Go/Rust 不理解 Android 进程槽位。sentry 分别持有到 gofer 与 executor（含空闲 stub）的重要绑定。
- System/Sandbox 使用独立 ID、启动类型、封闭角色集合、管理器、DAO 与进程表；不以统一 Worker 领域路由。空闲 stub 属于原 sentry，仍占 Sandbox 组件，初始上限 1；高频借出/归还不写 Room、不调 Binder。
- 目标采用三层抽象：Supervisor 管理 System/Sandbox 进程宿主；System 按需装载 sentry/gofer/未来 GPU，Sandbox 按需装载 executor/probe。每个活进程只装一个固定角色，不保留独立 MemoryProbeService。probe 仅用 JNA/libc 一次性探测并退出，不加载 a64shim、Go 或 UniFFI；executor 仅运行 DBT。两个角色不混载、不互换；不添加 prepared/cancel 地址空间接口。架构方案经用户 review 后实施。
- Supervisor 的启动记录是权威身份来源；活进程的角色、容器归属与启动配置固定。Sandbox 不接收管理/注册 Binder，不自注册；可信 system 角色通过只读描述与既有引用认养，初始化与重连分开。
- 普通文件 MemoryFile/probe 创建优先 O_TMPFILE；明确不支持才在同一 memory-file.lock 的 flock 内清理专用残留、创建并 unlink。Kotlin 复用已有 JNA/libc 的 open/flock/unlink，其他内存架构不变；启动清理不包括旧 assets 目录。匿名文件空间以最终 FD/映射释放为准，不能承诺只重启 Supervisor 即全部回收。
- Kotlin 原生交互优先 Android SDK 公开 API；没有适合的公开接口时使用已授权的 JNA，不访问隐藏 API。
- 本次整体重构期间允许针对性探针试验与编译检查，不运行完整 baseline；完成后统一执行、差分、性能和 baseline 验证。验收 ≥229/255 且逐项零回退。（用户于 2026-10-02 明确放开探针运行。）
- 未经明确要求，不发布或推送第三方分支。

- 本轮按已通过review的目标计划实施并同步产品文档；允许破坏性重构，最终彻底移除旧 Worker 模型与生成残留。部署卸载重装，从空数据开始，不迁移、不保留旧接口/旧表适配。TTY 降级暂不做。

- Kotlin 每个 `.kt` 文件仅一个同名顶层类型；专用实现类型与函数留在所属类内。管理链、DAO、事务、等待使用挂起函数与协程 Mutex；runBlocking 仅限同步 Binder/gomobile/测试入口，进入挂起领域后不再次嵌套。Binder UID/PID 在进入协程前捕获。
- 执行 `./gradlew qualityCheck --warning-mode fail`：Go 使用 golangci-lint，Rust 使用 rustfmt/Clippy，Kotlin 使用 ktlint/detekt/Android Lint。手写源码和 Gradle Kotlin DSL 编译警告须修复；不得用 baseline 或大范围抑制清空质量问题。
