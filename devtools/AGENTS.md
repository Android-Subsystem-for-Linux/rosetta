# devtools 的约定

本文件是 `devtools/python/common/`（跨宿主包共享的平台检测、ADB 与 HTTP/2 `CONNECT` 传输底座）、`devtools/python/cli/`（宿主命令行，Cosmopolitan Python + `uv` 纯 Python 单文件 Fat APE）与 `devtools/kotlin/`（Android 接入库）的模块规则，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 定位与交付

- 宿主命令行（`devtools runsc`、`devtools docker` 与 `devtools display`）位于 `devtools/python/cli/`，由 Bazel（`//devtools/python/cli:devtools`）经 `//bazel/rules:cosmo_python.bzl` 将固定版本的 `metaist/cosmo-python` 底座、纯 Python 依赖、Protobuf 生成代码与 `devtools_cli` 源码确定性重打包为单一双架构（`x86_64` + `aarch64`）跨平台（macOS / Linux / Windows）Fat APE；App 打包时将其作为 `assets/host/devtools`（ZIP `STORED`，不二次压缩）打入 APK。
- `assets/host/devtools` 不进入 `assets/core.erofs` / `assets/features/*.erofs`、`go:embed` 或 guest 的 `/mnt/asl/`；`//runtime/core/kotlin` 与 `//framework/process/runtime` 均不感知 `devtools`。
- `//devtools/kotlin`（包 `com.github.asl.devtools`）驻留 `:boss` 进程（复用唯一 FGS 生命周期避免 Android 14+ Cached App Freezer 冻结），不依赖 Hilt，不访问 `EmployeeTree`/Room 或 Boss 私有作用域，仅通过公开 `Boss`/`SentryControl`/`ExecSessionControl` 与已注册 `@BinderService` 扩展点协作。只服务 `/host/devtools`、`/attach/<端口>/<令牌>` 与 `/help`。模块内核心类：
  - `DevToolsProvider`：`:boss` ContentProvider，负责资产下载、`/help`、会话接入与同 UID `call()` 扩展注册；
  - `BossConnector`：共享 `Boss` `flags=0` 绑定、100 ms 暖探测与冷启动重连；
  - `DevToolsSession` / `DevToolsCommand`：认证 `DevToolsEdge` gRPC 流与公开 Binder RPC / 扩展点分派；
  - `DevToolsExtensionPoint` / `DevToolsExtensionRegistry` / `DevToolsExtensions` / `DisplayExtension`：同 UID 跨进程 `@BinderService` 扩展点机制（详见 `docs/subsystems/devtools/protocol.md#跨进程扩展点devtoolsextensionregistry`）；
  - `RunscFormatter` / `RunscStdio`：输出格式化与命令 stdio 管道。
- `//devtools/kotlin` 只依赖 `//framework/{foundation/kotlin,binder/runtime,process/runtime}`（KSP 插件 `//framework/binder/ksp`）、`//contracts/parcel/{hosted,process}`、`//runtime/core/kotlin` 公开契约、`//contracts/proto:proto_jvm`（向消费方导出）与 `@android_maven//:io_grpc_grpc_okhttp`，不引用 App、Go 绑定或 Boss 内部对象。Provider 清单由本模块 `src/main/AndroidManifest.xml` 合并，`/help` 文本在 `src/main/res/values*/strings.xml`。

## 运行时结构

- 入口位于 `devtools/python/cli/src/devtools_cli/__main__.py`：打包期在 APE `/zip/.args` 写入 `-I` / `-m` / `devtools_cli`（启用 Isolated 模式，隔绝宿主机 `PYTHONPATH`/`PYTHONHOME` 与用户级 site-packages，保留 `ANDROID_SERIAL`/`PATH`/`HOME`）；进程最早期设置 `PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION=python` 与 `MULTIDICT_NO_EXTENSIONS=1`、忽略 `SIGPIPE`，并显式运行于 `asyncio.SelectorEventLoop(selectors.PollSelector())`（Linux / macOS / Windows 三端统一经 Cosmopolitan `poll()` 调度）。
- 跨三端（macOS / Linux / Windows）Cosmopolitan Python 约定：
  - `cosmo-python` 的 `os.name` 恒为 `"posix"`、`sys.platform` 为编译期静态值，**禁止**用 `sys.platform == "win32"` 或 `os.name == "nt"` 判定 Windows；统一通过 `devtools_common.platform.is_windows()` 读取 `os.uname().sysname`；
  - 共享基础能力统一放在 `devtools/python/common/src/devtools_common/`（`platform.py`、`duration.py`、`subprocess_util.py`、`adb_core.py`、`adb_sync.py`、`adb_async.py`、`h2_connect.py`、`docker_tunnel.py`），供 `devtools/python/cli` 与 `tests/device` 复用；其中 `adb_sync.AdbClient` 原生支持多 APK Split 安装（`apk_paths`、`apk_path` 取 `base.apk`、`installed_sha256` 多包确定性组合哈希与 `install_multiple`）；事件循环入口统一经 `platform.run_poll` / `asyncio.Runner(loop_factory=new_poll_event_loop)` 驱动；`adb` / `docker` 异步子进程统一经 `devtools_common.subprocess_util` 启动，显式指定 `stdin=subprocess.DEVNULL`（避免 `adb shell -T content read` 抢读父进程 `devtools runsc` 的 stdin），并支持超时强杀与取消中断；
  - gRPC 服务端（`session.py`）基于 `grpclib.server.Server` 直接继承生成的 `DevToolsEdgeBase`，不手写 5 字节 gRPC 分帧或状态码编码；`devtools docker`、`devtools runsc port-forward` 与 `tests/device` 的 Docker 客户端统一复用 `devtools_common.h2_connect.H2ConnectPool` 与 `devtools_common.docker_tunnel`（`TunnelForward`/`StreamLocalConn`/`ActiveConns`/`relay_docker_conn`/`LoopbackDockerBridge`）实现 RFC 9113 §8.5 `CONNECT` 多路复用、连接生命周期追踪、断线自动重建与双向半关闭；
  - Windows 命名管道（`npipe_win.py`）使用 `ctypes.CDLL("kernel32.dll")` 与 `ctypes.CDLL("advapi32.dll")`（经 Cosmopolitan `cosmo_dlopen`/`cosmo_dltramp` 自动转换 SysV → MS x64 ABI），以 `D:P(A;;GA;;;OW)` 限制仅当前拥有者访问；**禁止**用第二次 `GetLastError()` 判断异步状态，统一读取 `OVERLAPPED.Internal` 内核写入的 `NTSTATUS` 并以 `WaitForMultipleObjects` + 0 字节 `WriteFile` 半关闭经 `asyncio.to_thread` 接入事件循环。
- 业务源码在 `devtools/python/cli/src/devtools_cli/`：基于 `click` + `click_go.py`（`allow_interspersed_args=False` 停止于首个位置参数、单横杠长选项归一化、保留 guest 参数原样透传）组织 `devtools` → `runsc`/`docker`/`display` → 子命令三层结构；含 OCI/`SandboxOptions`（`google.protobuf.text_format.Parse`）、`statefile`（`hmac`/`hashlib.sha256`）、`adb` 封装、基于 `prometheus-client`（`prometheus_client.parser.text_string_to_metric_families`）的指标合并与 `asyncio` `MetricServer` 以及 `commands/` 下的 `docker`、`display` 与全部 `runsc` 子命令。

## 依赖与协议

- 底座运行库 `@cosmo_python` 在 `MODULE.bazel` 经 `remote_deps.file` 固定版本（摘要持久化在 `MODULE.bazel.lock`）。打包规则 `cosmo_python_binary`（`bazel/rules/cosmo_python.bzl` + `pack_cosmo_ape.py`）原样保留前部 APE ELF 二进制前缀，精简 `pip`/`ensurepip`/`idlelib`/`tkinter`/`test`/`config-3.*`/`terminfo` 等不需要的标准库条目，调用底座自身将 `.py` 预编译为版本匹配的 `.pyc`，写入 `/zip/.args` 并以固定时间戳、字典序和 `ZIP_DEFLATED` 级别 9 写出确定性 ZIP，同时校验 `zipfile.testzip()`。
- Python 依赖由根 `pyproject.toml`（`uv` Workspace，成员为 `devtools/python/common`、`devtools/python/cli` 与 `tests/device`）与根 `uv.lock` 统一声明和锁定，经 Bzlmod 扩展 `//bazel/rules:uv_lock.bzl`（`@py_deps`）按角色离线封闭解析下载并校验 SHA-256（Action 阶段零网络访问，完全兼容 RBE 与 `--config=local`）：对 `cosmo-python` 分发闭包（`devtools/python/common`、`devtools/python/cli` 及纯 Python `test` 组）严格筛选 `*-py3-none-any.whl` / `*-py2.py3-none-any.whl`（`devtools/python/cli` 运行时仅打包自身闭包：`protobuf>=7.37.1,<8`、`grpclib`、`h2`/`hpack`/`hyperframe`/`multidict`、`click`、`prometheus-client`，不混入 `httpx`/`tabulate` 等 `tests/device` 依赖）；对宿主 CPython 工具链（`tests/device` 与 `mypy` 等 `dev` 组）按执行平台与 ABI 惰性解析原生 wheel（如 `mypy`/`librt`/`ast-serialize`）。`//bazel/lint:no_duplicate_deps` 门禁 `cosmo-python` 闭包纯 Python 约束及 `grpcio`/`grpcio-tools`/`pywin32`/重复 `protoc`/`buf`。
- Protobuf schema 单源来自 `contracts/proto/`（`//contracts/proto:all_protos`，CLI 直接消费 `asl/devtools/edge.proto`、`asl/hosted/bindings.proto` 与 `asl/hosted/trace.proto`）；`devtools/python/cli/rules.bzl` 保留 `gvisor_descriptor` 从只读 `3rdparty/gvisor` 提取 `SandboxOptions` 原始描述符，单次调用工作区唯一预编译 `@protobuf//:protoc` 并挂载 `grpclib.plugin.main`（`--plugin=protoc-gen-grpclib_python`），一次在 Bazel 输出树生成全部 `*_pb2.py`、`*_pb2.pyi` 与 `*_grpc.py`（`DevToolsEdgeBase`/`DevToolsEdgeStub`），零落盘源码树。
- `DevToolsEdge.Attach` 是 h2c 上的 gRPC 双向流：`session.py` 直接在 `grpclib.server.Server` 上完成 `x-asl-token` 鉴权（`UNAUTHENTICATED`/`ABORTED`/`ALREADY_EXISTS`）、90 秒共享引导期限、冷启动 `StartBoss` → `BossStartResult` 握手、提交 `Start` 后对端 TCP FIN 立即非零退出与 16 KiB 异步 stdin 泵；`adb reverse` 与 `adb forward` 均由 `finally` 精确清理自身建立的隧道。

## 质量与测试

- `bazel test //devtools/python/common/... //devtools/python/cli/...` 直接执行门禁：
  - `//devtools/python/common:common_test` 与 `//devtools/python/common:typecheck_test`：在 `cosmo-python` 中以纯 Python `pytest` 验证共享 ADB/子进程/平台/`H2ConnectPool` 底座，并在宿主 CPython `3.14` 中以 `mypy --strict --python-version 3.12` 校验全部公共类型与 `cosmo-python 3.12` 兼容性；
  - `//devtools/python/cli:typecheck_test`：在宿主 CPython `3.14` 中以 `mypy --strict --python-version 3.12` 与 `types-protobuf` 离线检查全部 `devtools/python/cli/src/devtools_cli/` 与 `devtools/python/cli/tests/devtools_cli_tests/` 源码及生成的 `*_pb2.pyi`/`*_grpc.py`；
  - `//devtools/python/cli:devtools_host_test`：将测试入口 `devtools/python/cli/tests/devtools_cli_tests/` 经同一 `cosmo_python_binary` 链路打包为 `devtools-tests` Fat APE 在宿主执行（测试脚本注入恶意 `PYTHONPATH` 验证 `-I` 隔离），使用生成的 `DevToolsEdgeStub` 环回验证 `EdgeSession` 状态机与 `Display` 载荷，并覆盖 Click 三层 Go `flag` 解析（含 `display open/close`）、OCI/`SandboxOptions`、`statefile`、异步子进程/Unix socket/`SIGINT`、`H2ConnectPool` 多路复用半关闭、`prometheus-client` 合并冲突检测与 `MetricServer` 503 保护。
- 涉及真实 Android 设备的端到端路径（Attach 引导、端口转发、Docker 隧道）由 `tests/devtools` 经 `bazel run --config=local //tests/device -- runsc ...` 在真机验证。
