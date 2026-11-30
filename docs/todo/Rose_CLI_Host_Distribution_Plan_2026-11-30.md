# Rose CLI 合并与三平台交付方案

- 日期：2026-11-30
- 代码审查基准：[`7c312de32d086fe8039814ad078b364fae798341`](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/7c312de32d086fe8039814ad078b364fae798341)
- 状态：待实施的独立方案；本次仅记录设计，不代表功能已经实现或验收通过。
- 审查依据：前期针对现有 Go CLI、Android Provider/资产读取和 Gradle/测试链路的代码审查，以及三项子代理审查的汇总结论。

## 设计原则

- 只合并宿主 CLI 入口，不合并无关的业务模块。
- 保持现有 runsc 和 Docker 转发的协议、功能与行为。
- 宿主工具与 guest 资源完全独立，只复用底层 Asset → ProxyFD 工具函数。
- 按资产目录自动禁用压缩，不维护具体文件名单。
- 不引入不必要的配置项、兼容层、抽象接口或新的 AIDL。

## 一、最终交付形态

### 1. 统一 CLI

```bash
rose --device <serial> runsc ...
rose --device <serial> docker ...

rose --device phone runsc list
rose --device phone runsc run --bundle ./bundle demo
rose --device phone runsc exec demo -- /bin/sh
rose --device phone docker
```

Docker 转发启动后，仍使用原版 Docker CLI：

```bash
docker --context rosetta ps
docker --context rosetta run --rm alpine echo hello
```

`rose docker` 是现有 `pier` 的替代，不是重新实现 Docker CLI。

删除独立的 `runsc` 和 `pier` 可执行程序，不保留兼容入口或别名。保留作为上游运行时名称、协议名称和测试套件名称的 runsc，不进行全仓库盲目替换。

### 2. 平台矩阵

| 平台 | 架构 | 首版交付 |
| --- | --- | --- |
| macOS | arm64 | 是 |
| macOS | amd64 | 否 |
| Linux | amd64 | 是 |
| Linux | arm64 | 否 |
| Windows | amd64 | 是 |
| Windows | arm64 | 否 |

Mac 仅支持 arm64 已确认。Linux、Windows 首版仅支持 amd64 是建议矩阵，尚待用户明确确认；不能把未确认的架构选择当作已批准的发布要求。

三个目标平台都必须实际运行 `runsc` 和 `docker`，不能仅以交叉编译通过作为验收。

宿主机仍依赖现有 adb；使用 Docker 转发时，Docker CLI 仍由用户自行安装。既有 runsc 的 Unix socket 专用模式不因合并而另行扩展出 Windows 专用协议，相关平台边界需在文档中说明。

### 3. APK 资产结构

```text
assets/
├── mnt/
│   ├── mainfest.json
│   └── files/
│       ├── sysroot/
│       ├── xta64/
│       └── docker/
└── host/
    ├── darwin-arm64/
    │   └── rose
    ├── linux-amd64/
    │   └── rose
    └── windows-amd64/
        └── rose
```

每个 APK 都包含目标矩阵的全部产物，不受 APK 构建机器的操作系统和 CPU 架构影响。Windows 二进制在 APK 内也命名为 `rose`，下载时保存为 `rose.exe`。

`host/` 与 `mnt/` 同级，是独立的宿主资产树。它不进入 `mnt/mainfest.json`，不进入 standalone 的 Go embed 资源，不通过 `/mnt/asl/` 暴露给 guest。

## 二、整体架构

```text
Host
  rose (解析全局 --device)
    ├── runsc (原 runsc 实现)
    │     └── gRPC / adb reverse
    │           └── Android RunscEdgeProvider /attach
    └── docker (原 pier 实现)
          └── HTTP/2 CONNECT / adb forward
                └── Android Engine (原有 Docker 隧道)

宿主 adb content read
    └── Android RunscEdgeProvider /host
          └── 独立 ProxyFD → assets/host/

guest 挂载资源
    └── SupervisorAssetFiles → assets/mnt/files/
          （现有缓存、映射探测及回退）
```

改动限于宿主 CLI、宿主资产打包、Provider 下载入口及相关调用方。Sentry、Worker 进程树、Docker Engine、gVisor 内核与 guest 挂载架构保持现状。

## 三、Go CLI 代码组织

### 1. 目录调整

```text
core/cmd/
├── rose/
│   ├── main.go
│   └── main_test.go
└── internal/
    ├── adb/
    ├── runsc/
    │   ├── main.go
    │   ├── command_line.go
    │   ├── command_*.go
    │   └── *_test.go
    └── docker/
        ├── main.go
        ├── listener_unix.go
        ├── listener_windows.go
        └── *_test.go
```

| 模块 | 职责 |
| --- | --- |
| `cmd/rose` | 根层参数解析、二级命令分派 |
| `internal/runsc` | 原 runsc 的全部实现 |
| `internal/docker` | 原 pier 的全部实现 |
| `internal/adb` | 保持现有共享 adb 工具包 |

两个业务包分别提供入口：

```go
func Run(args []string, serial string) int
```

根命令解析完成后直接调用对应包，只有生产入口 `cmd/rose/main.go` 调用 `os.Exit()`。现有测试 helper 的独立进程退出方式按测试需要保留。

不引入 Cobra 等 CLI 框架，不新增公共命令接口，不新增 `internal/version` 包。

### 2. 参数归属

| 参数 | 所属层级 |
| --- | --- |
| `--device` | rose |
| `--network` | rose runsc |
| `--version` | rose runsc |
| `--bundle` | 对应 runsc 具体命令 |
| `--socket` | rose docker |
| `--context` | rose docker |

继续使用 Go 标准库 `flag.FlagSet`。根层解析到第一个非选项参数时停止，由对应业务包继续处理剩余 argv。显式传入空设备序列号仍按现有语义报错。

| 调用方式 | 预期行为 |
| --- | --- |
| `rose --device phone runsc list` | 正常执行 |
| `rose runsc --device phone list` | 报错 |
| `rose docker --device phone` | 报错 |
| `rose --network none runsc list` | 报错 |
| `rose runsc --network none run demo` | 正常执行 |
| `rose runsc exec demo -- app --device guest` | 原样传递 guest 参数 |
| `rose runsc --version` | 保留原有版本输出 |
| `rose --help` | 显示根命令帮助 |

不能扫描整个 argv 查找或禁止 `--device`，否则会破坏 guest 参数；guest 的 `--help`、空字符串等参数也必须保持原样。

设备选择规则保持现状：显式 `--device` → `ANDROID_SERIAL` → adb 默认选择。继续使用已有 adb Resolve 逻辑固定设备序列号。根入口不提前连接 adb，保证帮助、版本、`runsc spec` 等本地命令可离线执行。

保留原有退出码语义：帮助成功为 0，参数解析错误为 2，本地或传输失败为 1，guest 命令退出码照常透传。

### 3. 保留 runsc 现有行为

除移除 runsc 自己的 `--device` 外，不调整其他参数、位置规则、默认值及输出格式。

- 保留 gRPC 协议、启动握手、adb reverse 的创建与清理、Supervisor 启动和重绑机制。
- 保留原有 90 秒 bootstrap 和业务请求开始后不重放的语义。
- 保留容器生命周期、退出码、二进制 stdin/stdout/stderr。
- 保留本地文件、OCI bundle、checkpoint、profile、trace 等功能。
- 保留 `runsc --version` 的现有输出、VCS revision 与 dirty 信息，以及 `flags` 的 runsc 参数语义。
- 保持 Linux guest 信号编号，不将宿主 Windows 信号编号直接当成 guest 信号。
- 继续用 `path` 处理 guest POSIX 路径、`filepath` 处理宿主路径。不能在 Windows 上用 `filepath` 改写 Android 路径或存入 SentryRole 的不透明 bundle 路径。

代码依据：[command_line.go](../../core/cmd/runsc/command_line.go)、[main.go](../../core/cmd/runsc/main.go)、[command_info.go](../../core/cmd/runsc/command_info.go)、[adb.go](../../core/cmd/internal/adb/adb.go)。这些路径对应审查基准，完成迁移后更新正式文档中的引用。

## 四、Docker 转发跨平台适配

原 pier 直接依赖 Unix socket。Windows 只需要适配本地监听端点，而不是改造整套转发协议。

### 1. 平台差异

| 项目 | macOS / Linux | Windows |
| --- | --- | --- |
| 本地端点 | Unix socket | Named Pipe |
| 默认地址 | `~/.rosetta/docker.sock` | `\\.\pipe\rosetta-docker` |
| 监听实现 | Go 标准库 | go-winio |
| Docker context | `unix://...` | `npipe:////./pipe/rosetta-docker` |
| `--socket` | 保留 | 保留 |
| `--context` | 保留 | 保留 |

```text
Unix socket (macOS/Linux)     Named Pipe (Windows)
            └───────────────┬───────────────┘
                       rose docker
                            │
                    HTTP/2 CONNECT
                      adb forward
                            │
                  Android Docker Engine
                       docker.sock
```

Docker context 默认仍为 `rosetta`，创建或更新 context，不主动切换 Docker 默认 context。

### 2. 平台代码边界

现有 pier 直接使用 `net.UnixListener`、`net.UnixConn`，并用 `filepath.Abs()` 处理 socket 路径。Windows 命名管道不能按文件系统路径处理。

只把监听器创建、默认路径、Docker context 地址生成及 Unix socket 文件清理等平台相关逻辑拆入 `listener_unix.go` 和 `listener_windows.go`。公共转发逻辑使用标准 `net.Listener`、`net.Conn`，不新增自定义连接接口。明确 Go 的 GOOS/build tag 边界，Android 会匹配 linux build tag，不能破坏现有 Android 端 Go 测试与 lint。

### 3. Windows 半关闭支持

使用 `core/go.mod` 已经间接依赖的 `github.com/Microsoft/go-winio v0.6.4`，改成直接依赖。

```go
winio.ListenPipe(pipePath, &winio.PipeConfig{
    MessageMode:      true,
    InputBufferSize:  65536,
    OutputBufferSize: 65536,
})
```

上面的代码只展示消息模式和缓冲区配置。权限另按下述要求设置。

必须开启消息模式：go-winio 的 `CloseWrite()` 依赖零长度消息表达写方向 EOF；Docker CLI attach 需要在输入结束后继续接收输出。

命名管道权限限定为当前用户，不开放给其他普通用户，也不引入 TCP 监听方案。因为该端点提供完整 Docker API，应按此要求设置和验证安全描述符，不能仅凭默认 ACL 假定权限已满足。

保留已有 HTTP/2 CONNECT 协议和共享 HTTP/2 连接，每个本地客户端一个 stream。设备端已有 `io.Copy(api, r.Body)`、`CloseWrite()` 后继续响应的语义；直接改成 adb TCP 透传会破坏半关闭，因此不修改 Android Engine 隧道。

参考：[go-winio v0.6.4 pipe.go](https://github.com/microsoft/go-winio/blob/v0.6.4/pipe.go)、[现有 pier](../../core/cmd/pier/main.go)、[Engine 隧道](../../core/pkg/engine/tunnel.go)。

### 4. 退出和连接清理

原 pier 在客户端不继续读取时，`io.Copy()` 可能阻塞在本地连接写入，导致取消后等待客户端 goroutine 退出一直无法完成。

复用已有 `portForward.relay()` 的取消模式：

```go
context.AfterFunc(ctx, func() {
    _ = conn.Close()
})
```

将回调绑定到本地连接生命周期，正常结束时撤销。退出时取消连接生命周期、关闭 listener、等待转发任务退出，最后移除本进程创建的 adb forward。

不增加连接管理器或后台守护程序。强制杀死进程无法保证执行清理，这是正常进程生命周期限制。

## 五、RunscEdgeProvider 接口调整

### 1. URI 契约

authority 保持 `com.github.rosetta.app.runsc`。

```text
content://com.github.rosetta.app.runsc/attach/<port>/<token>
content://com.github.rosetta.app.runsc/host/<platform>/rose
```

| 路径 | 用途 | 返回值 |
| --- | --- | --- |
| `/attach/<port>/<token>` | runsc 接入引导 | AttachResult Protobuf |
| `/host/<platform>/rose` | 获取宿主 CLI | 二进制原始字节 |

曾在 API 36 模拟器验证 authority 携带端口的形式不可用（例如 `Could not find provider: media:1234`）。不再考虑该形式，也不保留旧 query 参数形式。

### 2. attach 分支

```diff
- /attach?port=12345&token=abcd
+ /attach/12345/abcd
```

Go 客户端同步更新 URI 构造，继续通过 `adb shell -T content read --uri ...` 获取原始响应，stdout 与 stderr 分离，保持 token 脱敏及现有错误处理。

保持现有端口范围、token 校验、权限校验和启动流程。拒绝旧 query 格式、非法十进制端口、空 token、多余路径段及 query 参数。路径解析需关注 Android Uri.pathSegments 会忽略空路径段，按约定拒绝非规范路径，而不是仅依赖段数。

attach 分支继续通过 `AttachResult` 表达接入成功或失败，不修改 protobuf 定义。

### 3. host 分支

```text
/host/darwin-arm64/rose → assets/host/darwin-arm64/rose
```

只接受合法的平台路径段及固定文件名 `rose`，拒绝路径穿越、多余路径段等非法输入。

Provider 不维护平台白名单。满足路径格式且对应资产存在即可，增加平台只需调整构建矩阵。

保留现有权限边界：只读模式 `r`、manifest 的 `DUMP` 权限、应用自身/shell UID（2000）/root 的调用者校验。权限校验放在业务分派和协程执行之前。

host 下载不依赖 SupervisorService。它只启动承载 Provider 的进程，不主动启动 FGS、不绑定 Supervisor、不启动 Engine、不创建 gRPC 会话。

### 4. 错误处理隔离

现有 Provider 会把 attach 异常序列化为 `AttachResult.error`。host 分支必须位于该异常捕获范围之外，否则下载失败时会把 protobuf 错误内容写入二进制。

| 情况 | 处理 |
| --- | --- |
| attach 参数或接入失败 | `AttachResult.error` |
| host 资产不存在 | `FileNotFoundException` |
| host ProxyFD 创建失败 | 文件异常 |
| 未知路由 | `FileNotFoundException` |
| 非法读取权限 | 拒绝访问 |

不修改 `ISupervisor`，不新增 AIDL。

代码依据：[RunscEdgeProvider.kt](../../core/src/main/kotlin/com/github/rosetta/core/RunscEdgeProvider.kt)。

## 六、资产读取实现

guest 资源映射和宿主工具下载是两个独立功能，不建立共同的业务资产管理类。

```text
SupervisorAssetFiles               RunscEdgeProvider
  assets/mnt/files/                  assets/host/
  缓存 master FD                     每次独立打开
  dup / mmap 探测                    不缓存 / 不探测 mmap
  暂存回退                            不暂存
           └────────────┬─────────────┘
                IOUtils.openAssetProxyFd()
                 APK Asset → ProxyFD
```

### 1. IOUtils.kt

新增一个无状态工具函数：

```kotlin
fun openAssetProxyFd(
    context: Context,
    path: String,
): ParcelFileDescriptor
```

该函数只负责：

1. 调用 `context.assets.openFd(path)`。
2. 通过现有 `IOUtils.openProxyFd()` 创建只读代理。
3. 使用 asset 的长度和 `startOffset` 实现有边界的 `Os.pread()`，不得读到相邻 APK 内容。
4. 代理释放时关闭底层 AssetFileDescriptor。
5. 创建失败时释放已经打开的 FD，并保留现有错误转换语义。

将现有 SupervisorAssetFiles 中的 AssetCallback 和创建资产代理 FD 的底层逻辑移到这里。共享已有 ProxyFD handler 机制。

工具函数不关心资产目录的业务归属，不负责缓存、mmap 探测、暂存、协程或业务生命周期。

### 2. SupervisorAssetFiles.kt

保留原类和原构造函数：

```kotlin
internal class SupervisorAssetFiles(
    private val context: Context,
    private val scope: CoroutineScope,
)
```

原来的资产代理打开调用替换成：

```kotlin
IOUtils.openAssetProxyFd(context, "$ROOT/$name")
```

| 现有机制 | 是否修改 |
| --- | --- |
| 固定资源根 `mnt/files` | 否 |
| 固定暂存目录 `asset-fd` | 否 |
| FD 缓存、并发创建去重 | 否 |
| master FD 与 `dup()` | 否 |
| MAP_SHARED 探测 | 否 |
| AppFuse 不可用时的暂存回退 | 否 |
| WorkerTree 调用方式 | 否 |

保留现有 mmap 能力探测和回退的 errno 范围，保留暂存文件打开后 unlink 的方式。压缩 asset 的 openFd 失败仍按现有语义处理，不能借本次改动悄悄扩大 guest 回退范围。

不修改 WorkerTree.kt。

### 3. RunscEdgeProvider.kt

host 分支直接调用：

```kotlin
IOUtils.openAssetProxyFd(
    application,
    "host/$platform/rose",
)
```

每次调用都新建独立的 ProxyFD，读取结束后释放。不新增资产管理类，不缓存 FD，不新增暂存目录，不探测 mmap。

这是因为下载只需要顺序读取文件，不要求共享 inode 或 mmap。若缓存 master FD 再 `dup()`，多个 FD 会共享同一个 open file description 的文件偏移；Android `content read` 使用顺序读取，导致第二次读取 EOF，或多个并发下载互相干扰。不能用 `lseek` 重置共享偏移解决并发问题。

兼容性边界：如果设备连只读 ProxyFD 都无法创建，host 下载会失败。本方案不为 host 引入 guest 的暂存回退；在设备验收中检查实际 ROM 兼容性。

### 4. 从计划中移除的设计

不实现 AssetFiles 泛化类、`root`/ `staging` 构造参数、`openFresh()` 方法、`host-asset-fd` 暂存目录，以及第二套资产缓存和生命周期管理。

代码依据：[SupervisorAssetFiles.kt](../../core/src/main/kotlin/com/github/rosetta/core/SupervisorAssetFiles.kt)、[IOUtils.kt](../../core/src/main/kotlin/com/github/rosetta/core/IOUtils.kt)。

## 七、Gradle 构建与 APK 打包

### 1. 构建任务

删除 `:core:buildRunsc` 和 `:core:buildPier`，新增：

| 任务 | 职责 |
| --- | --- |
| `:core:buildRose` | 当前开发宿主使用的 rose |
| `:core:buildRoseDarwinArm64` | 编译 macOS arm64 |
| `:core:buildRoseLinuxAmd64` | 编译 Linux amd64 |
| `:core:buildRoseWindowsAmd64` | 编译 Windows amd64 |
| `:core:stageHostAssets` | 汇集 APK 宿主资产 |

目标矩阵注册任务，复用同一份 Gradle 构建逻辑，继续使用已有 `GoExec`：

```bash
CGO_ENABLED=0 GOOS=<目标系统> GOARCH=<目标架构> \
  go build -trimpath -buildvcs=auto -ldflags="-s -w" \
  -o <output> ./cmd/rose
```

保留已有 VCS 版本信息生成机制。宿主 CLI 构建只依赖实际需要的 Go 生成物（包括 proto），不依赖 Box64、sysroot、tini 等 guest 资产。

`buildRose` 复用当前平台对应的构建产物，不重复编译同一程序。现有开发工具从 `core/build/bin/rose` 获取本机构建，Windows 使用 `core/build/bin/rose.exe`。该本机构建入口与 APK 发布目标矩阵是不同职责，不把开发宿主架构误当作 APK 发布矩阵。

目标是跨平台发布 CLI，不扩大到适配整个 Gradle/Android 开发环境在 Windows 原生构建。

### 2. 独立的宿主资产构建链

```text
buildRoseDarwinArm64 ─┐
buildRoseLinuxAmd64 ──┼─ stageHostAssets ── host/
buildRoseWindowsAmd64 ┘                       │
                                             ├─ APK assets
stageRuntimeAssets ────────────────── mnt/ ─┘
```

`stageHostAssets` 使用项目已有的 `GeneratedDirectory` 任务类型，生成：

```text
core/build/generated/hostAssets/host/
```

通过 AGP 的 `variant.sources.assets.addGeneratedSourceDirectory()` 注册生成目录。

不改变 RuntimeAssets 的职责，不把宿主产物交给 stageRuntimeAssets；现有 RuntimeAssets 会将 generated 输入放入 `mnt/files`，这会错误地将宿主二进制暴露给 guest。

### 3. 目录级不压缩规则

**凡是进入 assets/host/ 的文件，一律不压缩。**

| 目录 | 处理方式 |
| --- | --- |
| `assets/mnt/files/` | 沿用现有不压缩规则 |
| `assets/host/` | 整棵子树自动不压缩 |
| 其他 assets | 保持现有规则 |

复用 app 当前针对 `mnt/files` 的目录处理机制，将 `host` 加入目录根约定。现有 AGP 配置使用 merged assets 产物 provider 计算 noCompress；沿用该任务依赖关系，不在配置阶段提前扫描尚未生成的目录。

若 AGP 接口必须接受具体路径，由现有机制自动展开目录成员；配置和维护层面只有目录根规则，绝不手工维护文件名单。

后续增加任何平台、任何文件、任何嵌套层级，只要放入 `host/`，即自动以 ZIP STORED 方式进入 APK。不新增配置开关，不允许目标平台被静默跳过。以最终 APK ZIP entry 的压缩方法为验收依据，而非仅检查 Gradle 配置。

代码依据：[core/build.gradle.kts](../../core/build.gradle.kts)、[app/build.gradle.kts](../../app/build.gradle.kts)。

## 八、现有调用方迁移

### 1. Gradle 与质量检查

根 build.gradle.kts 的 device 任务依赖从 `:core:buildRunsc` 改为 `:core:buildRose`。core/build.gradle.kts 的 hostCommands 覆盖新的 `cmd/rose` 和内部包。

现有 goTest、GoLint、generateGoProto、generateGoSources 等任务随路径迁移调整，保持已有质量检查体系；不另建构建框架。

### 2. tools/device

统一调用形式：

```diff
- runsc --device SERIAL COMMAND ...
+ rose --device SERIAL runsc COMMAND ...
```

| 文件 | 修改内容 |
| --- | --- |
| `gotest.go` | 测试包路径、CLI 路径、环境变量 |
| `a64bench.go` | 执行入口、CLI 指纹 |
| `box64.go` | CTest launcher 状态、执行与清理 |
| `box64bench*.go` | 执行、测量、清理、摘要 |
| `upstream.go` | CLI 路径、freeze 与报告 |
| `upstream_shard.go` | 执行、超时、异常清理 |
| `upstream_compare.go` | 报告字段与完整性校验 |
| `upstream_test.go` | 报告与比较测试 fixture |
| `main.go` | 对应命令帮助说明 |

在 tools/device 内集中处理 rose 二进制路径和 runsc 参数前缀，不让每个 benchmark 重复拼接。原 `RUNSC_ANDROID_DEVICE`、`RUNSC_ANDROID_CLI`、`RUNSC_ANDROID_ROOTFS` 调整为对应的 `ROSE_ANDROID_*`，生产方、消费方、测试 fixture 一起迁移。

原 `./gradlew device --args='runsc ...'` 可保留，因为 runsc 表示测试套件名称，不是旧 CLI 兼容入口。`GVISOR_RUNTIME=runsc` 等上游语义保留。

### 3. 测试报告字段

| 原字段 | 新字段 |
| --- | --- |
| `runsc` | `cli` |
| `runsc_sha256` | `cli_sha256` |
| Go 字段 `Runsc` | `CLI` |

freeze、summary 中的 cli 仍记录 CLI 二进制摘要；Box64 launcher 状态中的 cli 仍记录本机二进制路径。只改命名，不改变原有含义。

新报告读取时必须检查 CLI 指纹存在且有效；不能因旧报告中的两个缺失字段都反序列化为空字符串而误判一致。同步检查 freeze、summary、identity 以及 sameTargetInputs、verifyRun 等生产/读取链路。

新版报告读取器不增加旧字段 fallback，历史报告保持原样。若需要新版比较器读取旧基线，先明确迁移报告副本，不能因格式升级丢弃历史零回归依据。

### 4. 正式文档

实施时同步更新 README、docs/architecture/modules.md、docs/development/building.md、docs/guide/running.md、docs/engine/overview.md、docs/ipc/runsc-control.md、docs/ipc/runsc-grpc.md、docs/ipc/runsc-stream.md、docs/runtime/assets.md，以及实际受影响的测试说明。删除旧独立 CLI 调用示例，不改动仍表示 guest/upstream runsc 的名称。

## 九、宿主工具下载方式

不需要独立下载服务器，也不需要手动从 APK 解压。

### macOS

```bash
adb -s "$SERIAL" shell -T content read \
  --uri content://com.github.rosetta.app.runsc/host/darwin-arm64/rose \
  > rose

chmod +x rose
./rose runsc --version
```

### Linux

```bash
adb -s "$SERIAL" shell -T content read \
  --uri content://com.github.rosetta.app.runsc/host/linux-amd64/rose \
  > rose

chmod +x rose
./rose runsc --version
```

### Windows

```powershell
cmd.exe /d /c "adb -s SERIAL shell -T content read --uri content://com.github.rosetta.app.runsc/host/windows-amd64/rose > rose.exe"

.\rose.exe runsc --version
```

Windows 使用 cmd.exe 进行重定向，以兼容旧版 PowerShell，避免将二进制输出当作文本处理。继续使用 `shell -T`，不将 stderr 合入文件。

上面是最简获取方式。正式文档应使用临时文件下载，检查结果后替换本机 rose。已有观察表明 `content read` 退出码不能可靠证明成功；非空也不能排除中断造成的截断。正式发布测试使用 APK 原件的长度和 SHA-256 验证下载完整性。

不增加下载器、checksum endpoint、自动更新或版本协商协议。

## 十、测试与验收

不能将交叉编译成功当作三平台支持验收。

### CLI 参数与行为

- [ ] 根层 --device 正确解析，错位参数被拒绝。
- [ ] guest argv、空参数、Unicode、二进制 stdio 不变。
- [ ] 原有 runsc 单元测试和集成测试无回退。
- [ ] 帮助及版本查询不依赖 adb。

### 三平台构建与运行

- [ ] 三平台正式二进制交叉编译成功。
- [ ] 在三个目标系统实际运行对应 CLI。
- [ ] Windows 原生路径与 adb 调用正常。
- [ ] Windows 普通用户可使用 Docker named pipe。
- [ ] Docker stdin EOF 后仍可完整接收输出。
- [ ] 取消转发后无连接挂死，正常释放 adb forward。

Windows 测试需修正现有测试脚手架的两项平台依赖：fake adb 是 `#!/bin/sh` 脚本，改为 Go 测试 helper 生成 adb/adb.exe；现有 `Process.Signal(os.Interrupt)` 在 Windows 不可直接工作，改用 Windows console process group 和 `CTRL_BREAK_EVENT`（CREATE_NEW_PROCESS_GROUP、共享 console）。只改测试脚手架，不将测试专用逻辑放入生产实现。

现有 Ubuntu CI 可进行交叉构建。目标系统上的原生测试需要相应运行环境，不能用 `go test -c` 或交叉编译替代实际执行。保留原有集成测试设备、rootfs 及 CLI 传参入口。

### APK 资产

- [ ] Debug、Release APK 均包含全部目标平台 rose。
- [ ] 验证 Mach-O、ELF、PE 格式及目标架构。
- [ ] host 子树全部为 ZIP STORED。
- [ ] 新增任意嵌套 host 文件自动不压缩。
- [ ] host 不进入 guest 资源树、执行清单或 Go embed。

### Provider 与 FD

- [ ] 普通 adb shell 可读取三个平台产物。
- [ ] 连续、并发下载的长度和 SHA-256 与 APK 原件一致。
- [ ] 重复下载无 FD 泄漏。
- [ ] 非法路径、权限、模式被拒绝。
- [ ] 下载失败不输出 protobuf 内容。
- [ ] 下载不触发 FGS 或 Engine 启动。
- [ ] 新 attach URI 通过原有冷启动、热启动、重连测试。
- [ ] 现有 guest 资源缓存、共享映射及 fallback 行为不变。

### 工程回归

- [ ] 所有 tools/device 调用及异常清理完成迁移。
- [ ] 报告字段生产和读取保持一致。
- [ ] 旧格式报告不会被误判为有效新报告。
- [ ] clean 构建及增量构建通过。
- [ ] `./gradlew qualityCheck --warning-mode fail` 通过。
- [ ] 无独立 runsc/pier 构建入口或过时调用示例。

测试集中保护协议、文件描述符生命周期、并发、跨平台行为与产物打包等真实风险；复用现有用例，不为每个命令复制帮助文本或同义报错断言。

## 十一、明确不修改的内容

| 模块 | 处理 |
| --- | --- |
| WorkerTree.kt | 不修改 |
| SupervisorService.kt | 不修改 |
| RunscSession.kt | 不修改 |
| RunscCommand.kt | 不修改 |
| AIDL | 不修改 |
| Protobuf schema | 不修改 |
| Android Docker Engine | 不修改 |
| Android HTTP/2 隧道 | 不修改 |
| RuntimeAssets | 不修改 |
| guest 挂载机制 | 不修改 |
| SupervisorAssetFiles 的业务机制 | 不修改 |
| Provider authority | 不修改 |
| gVisor、shim、xta64 | 不修改 |

## 十二、实施顺序

| 阶段 | 工作 |
| --- | --- |
| 1 | 合并 CLI 入口、移动原有业务包 |
| 2 | 完成 Windows Docker 端点适配 |
| 3 | 提取底层 Asset ProxyFD 工具函数 |
| 4 | 修改 Provider 两条 URI 路由 |
| 5 | 建立三平台构建任务及 host 资产目录 |
| 6 | 迁移 tools/device、报告、测试与文档 |
| 7 | 执行三平台原生测试及 Android 设备验收 |

作为完整功能交付，不让中间状态破坏仓库现有构建和测试入口。实施前根据最新源码核对审查基准以来的相关变化；本计划不授权修改无关代码。

## 十三、最终设计决策汇总

| 项目 | 方案 |
| --- | --- |
| CLI 名称 | `rose` |
| 二级命令 | `runsc`、`docker` |
| 全局设备参数 | 仅 rose 一级拥有 |
| 旧 CLI 兼容 | 不提供 |
| 发布平台 | macOS arm64、Linux amd64、Windows amd64（建议矩阵；Linux/Windows 待确认） |
| Windows Docker | Named Pipe |
| Docker 隧道协议 | 保持 HTTP/2 CONNECT |
| 宿主资产根目录 | `assets/host/` |
| 资产压缩 | host 整棵子树自动不压缩 |
| 宿主资产下载 | 每次独立 ProxyFD |
| guest 资产管理 | 保留 SupervisorAssetFiles |
| 底层复用 | `IOUtils.openAssetProxyFd()` |
| 宿主资产缓存 | 无 |
| 宿主资产暂存 | 无 |
| attach URI | `/attach/<port>/<token>` |
| AIDL / Protobuf 变更 | 无 |

只在真正具有相同语义的位置复用代码。CLI 合并只发生在入口层，资产复用只发生在底层 FD 创建层；其余业务独立。

前期交叉编译检查针对旧 runsc 与 pier，并非合并后的 rose；合并后的实际三平台运行结果、Windows 原生管道与 ACL 行为、不同 Android ROM 的 host ProxyFD 读取兼容性，都按第十节实施验收。方案不把这些未执行的验证记作通过。
