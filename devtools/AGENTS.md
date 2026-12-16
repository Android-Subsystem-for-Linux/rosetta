# devtools 的约定

本文件是 `devtools/cli/`（宿主命令行，Cosmopolitan Python + `uv` 纯 Python 单文件 Fat APE）与 `devtools/android/`（Android 接入库）的模块规则，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 定位与交付

- 宿主命令行（`devtools runsc`、`devtools docker` 与 `devtools display`）位于 `devtools/cli/`，由 Bazel（`//devtools/cli:devtools`）经 `//bazel/rules:cosmo_python.bzl` 将固定版本的 `metaist/cosmo-python` 底座、运行时纯 Python 第三方库、Protobuf 生成代码与 `devtools_cli` 源码确定性重打包为单一双架构（`x86_64` + `aarch64`）跨平台（macOS / Linux / Windows）Fat APE；Android 库 `//devtools/android` 提供 CLI 接入 Provider、`DevToolsEdge` 会话与基于 `ContentProvider.call` + `@BinderService` 的跨进程扩展点机制（`DevToolsExtensionPoint` / `DevToolsExtensions`），App 打包时将 `//devtools/cli:devtools` 作为 APK 的 `assets/host/devtools`（Deflate 压缩）。
- `assets/host/devtools` 不进入 `assets/mnt.erofs`、`go:embed` 或 guest 的 `/mnt/asl/`；`//runtime/core/android` 不感知宿主 CLI。
- `DevToolsProvider`（包 `com.github.rosetta.devtools`）运行在 `:supervisor` 进程（`android:process=":supervisor"`），复用唯一 FGS 生命周期避免 Android 14+ Cached App Freezer 冻结，同时不依赖 Hilt、不访问 WorkerTree/Room 或 Supervisor 私有作用域，仅经 `SupervisorConnector` 与公开 `Supervisor`/`SentryControl`/`ExecSessionControl` 接口使用管理能力；`//framework/worker/runtime` 不感知 `devtools`。只服务 `/host/devtools`、`/attach/<端口>/<令牌>` 与 `/help`，不保留旧的按平台分目录下载路径。
- `devtools/android/src/main/kotlin/com/github/rosetta/devtools/` 只放 CLI 接入与跨进程扩展点基础设施：`DevToolsProvider`（运行于 `:supervisor` 进程的 ContentProvider，不依赖 Hilt，负责资产下载、`/help`、会话接入与同 UID `call()` 扩展注册）、`SupervisorConnector`（共享 Supervisor `flags=0` 绑定、100 ms 暖探测与冷启动重连）、`DevToolsSession`（一条认证 `DevToolsEdge` gRPC 流）、`DevToolsCommand`（把 gRPC 命令映射为公开 Binder RPC 与已注册扩展点调用）、`DevToolsExtensionPoint`/`DevToolsExtensionRegistry`/`DevToolsExtensions`（基于 unstable `ContentProviderClient.call`、`IBinder.linkToDeath` 与 `ContentObserver` 重启补注册的同 UID 跨进程扩展点机制，零清单新增与零反向依赖）、`DisplayExtension`（首个 `@BinderService` 扩展点）、`RunscFormatter` 与 `RunscStdio`（本次命令的管道）。
- 只依赖 `//framework/binder/runtime`（KSP 插件 `//framework/binder/ksp`）、`//framework/worker/runtime`、`//runtime/core/android` 的公开契约与 `//contracts/proto:proto_jvm`（向消费方导出），不引用 App、Go 绑定或 Supervisor 内部对象。Provider 的清单条目由本模块 `src/main/AndroidManifest.xml` 合并，`/help` 文本在 `src/main/res/values*/strings.xml`。

## 运行时结构

- 入口位于 `devtools/cli/src/devtools_cli/__main__.py`：打包期在 APE `/zip/.args` 写入 `-I` / `-m` / `devtools_cli`（启用 Isolated 模式，隔绝宿主机 `PYTHONPATH`/`PYTHONHOME` 与用户级 site-packages，保留 `ANDROID_SERIAL`/`PATH`/`HOME`）；进程最早期设置 `PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION=python` 与 `MULTIDICT_NO_EXTENSIONS=1`、忽略 `SIGPIPE`，并显式运行于 `asyncio.SelectorEventLoop(selectors.PollSelector())`（Linux / macOS / Windows 三端统一经 Cosmopolitan `poll()` 调度）。
- 跨三端（macOS / Linux / Windows）Cosmopolitan Python 约定：
  - `cosmo-python` 的 `os.name` 恒为 `"posix"`、`sys.platform` 为编译期静态值，**禁止**用 `sys.platform == "win32"` 或 `os.name == "nt"` 判定 Windows；统一通过 `platform_util.is_windows()` 读取 `os.uname().sysname`；
  - `adb` / `docker` 子进程统一经 `subprocess_util.py` 的 `asyncio.create_subprocess_exec` 启动，显式指定 `stdin=subprocess.DEVNULL`（避免 `adb shell -T content read` 抢读父进程 `devtools runsc` 的 stdin），并支持超时强杀与取消中断；
  - gRPC 服务端（`session.py`）基于 `grpclib.server.Server` 直接继承生成的 `DevToolsEdgeBase`，不手写 5 字节 gRPC 分帧或状态码编码；`devtools docker` 隧道池（`h2_connect.py`）复用 `grpclib` 依赖树中的 `h2.connection.H2Connection` + `asyncio` `StreamReader`/`StreamWriter` 实现 RFC 9113 §8.5 `CONNECT` 多路复用与双向半关闭；
  - Windows 命名管道（`npipe_win.py`）使用 `ctypes.CDLL("kernel32.dll")` 与 `ctypes.CDLL("advapi32.dll")`（经 Cosmopolitan `cosmo_dlopen`/`cosmo_dltramp` 自动转换 SysV → MS x64 ABI），以 `D:P(A;;GA;;;OW)` 限制仅当前拥有者访问；**禁止**用第二次 `GetLastError()` 判断异步状态，统一读取 `OVERLAPPED.Internal` 内核写入的 `NTSTATUS` 并以 `WaitForMultipleObjects` + 0 字节 `WriteFile` 半关闭经 `asyncio.to_thread` 接入事件循环。
- 业务源码在 `devtools/cli/src/devtools_cli/`：基于 `click` + `click_go.py`（`allow_interspersed_args=False` 停止于首个位置参数、单横杠长选项归一化、保留 guest 参数原样透传）组织 `devtools` → `runsc`/`docker`/`display` → 子命令三层结构；含 OCI/`SandboxOptions`（`google.protobuf.text_format.Parse`）、`statefile`（`hmac`/`hashlib.sha256`）、`adb` 封装、基于 `prometheus-client`（`prometheus_client.parser.text_string_to_metric_families`）的指标合并与 `asyncio` `MetricServer` 以及 `commands/` 下的 `docker`、`display` 与全部 `runsc` 子命令。

## 依赖与协议

- 底座运行库 `@cosmo_python` 在 `MODULE.bazel` 经 `remote_deps.file` 固定版本（摘要持久化在 `MODULE.bazel.lock`）。打包规则 `cosmo_python_binary`（`bazel/rules/cosmo_python.bzl` + `pack_cosmo_ape.py`）原样保留前部 APE ELF 二进制前缀，精简 `pip`/`ensurepip`/`idlelib`/`tkinter`/`test`/`config-3.*`/`terminfo` 等不需要的标准库条目，调用底座自身将 `.py` 预编译为版本匹配的 `.pyc`，写入 `/zip/.args` 并以固定时间戳、字典序和 `ZIP_DEFLATED` 级别 9 写出确定性 ZIP，同时校验 `zipfile.testzip()`。
- Python 依赖由 `devtools/cli/pyproject.toml` 与 `devtools/cli/uv.lock` 声明，经 Bzlmod 扩展 `//bazel/rules:uv_lock.bzl`（`@devtools_py`）离线封闭解析下载并校验 SHA-256（Action 阶段零网络访问，完全兼容 RBE 与 `--config=local`）。扩展精确筛选纯 Python `*-py3-none-any.whl`（运行时包含 `protobuf>=7.37.0,<8`、`grpclib`、`h2`/`hpack`/`hyperframe`/`multidict`、`click`、`prometheus-client`），`//bazel/lint:no_duplicate_deps` 禁止缺失纯 Python wheel 及 `grpcio`/`grpcio-tools`/`pywin32`/重复 `protoc`/`buf`。
- Protobuf schema 单源来自 `contracts/proto/`（`rosetta/devtools/edge.proto`）；`devtools/cli/rules.bzl` 保留 `gvisor_descriptor` 从只读 `3rdparty/gvisor` 提取 `SandboxOptions` 原始描述符，单次调用工作区唯一预编译 `@protobuf//:protoc` 并挂载 `grpclib.plugin.main`（`--plugin=protoc-gen-grpclib_python`），一次在 Bazel 输出树生成全部 `*_pb2.py`、`*_pb2.pyi` 与 `*_grpc.py`（`DevToolsEdgeBase`/`DevToolsEdgeStub`），零落盘源码树。
- `DevToolsEdge.Attach` 是 h2c 上的 gRPC 双向流：`session.py` 直接在 `grpclib.server.Server` 上完成 `x-rosetta-token` 鉴权（`UNAUTHENTICATED`/`ABORTED`/`ALREADY_EXISTS`）、90 秒共享引导期限、冷启动 `StartSupervisor` → `SupervisorStartResult` 握手、提交 `Start` 后对端 TCP FIN 立即非零退出与 16 KiB 异步 stdin 泵；`adb reverse` 与 `adb forward` 均由 `finally` 精确清理自身建立的隧道。

## 质量与测试

- `bazel test //devtools/cli/...` 直接执行两项门禁：
  - `//devtools/cli:typecheck_test`：基于 `uv.lock` 中纯 Python `mypy`（`--strict`）与 `types-protobuf` 离线检查全部 `devtools/cli/src/devtools_cli/` 与 `devtools/cli/tests/devtools_cli_tests/` 源码及生成的 `*_pb2.pyi`/`*_grpc.py`；
  - `//devtools/cli:devtools_host_test`：将测试入口 `devtools/cli/tests/devtools_cli_tests/` 经同一 `cosmo_python_binary` 链路打包为 `devtools-tests` Fat APE 在宿主执行（测试脚本注入恶意 `PYTHONPATH` 验证 `-I` 隔离），使用生成的 `DevToolsEdgeStub` 环回验证 `EdgeSession` 状态机与 `Display` 载荷，并覆盖 Click 三层 Go `flag` 解析（含 `display open/close`）、OCI/`SandboxOptions`、`statefile`、异步子进程/Unix socket/`SIGINT`、`H2ConnectPool` 多路复用半关闭、`prometheus-client` 合并冲突检测与 `MetricServer` 503 保护。
- 涉及真实 Android 设备的端到端路径（Attach 引导、端口转发、Docker 隧道）由 `tests/devtools` 经 `bazel run --config=local //tools/device -- runsc ...` 在真机验证。
