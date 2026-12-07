# devtools 的约定

本文件是 `devtools/cli/`（宿主命令行，Cosmopolitan Python + `uv` 纯 Python 单文件 Fat APE）与 `devtools/android/`（Android 接入库）的模块规则，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 定位与交付

- 宿主命令行（`devtools runsc` 与 `devtools docker`）位于 `devtools/cli/`，由 Bazel（`//devtools/cli:devtools`）经 `//bazel/rules:cosmo_python.bzl` 将固定版本的 `metaist/cosmo-python` 底座、运行时纯 Python 第三方库、Protobuf 生成代码与 `devtools_cli` 源码确定性重打包为单一双架构（`x86_64` + `aarch64`）跨平台（macOS / Linux / Windows）Fat APE；Android 库 `//devtools/android` 提供 CLI 接入 Provider 与 runsc 会话，App 打包时将 `//devtools/cli:devtools` 作为 APK 的 `assets/host/devtools`（Deflate 压缩）。
- `assets/host/devtools` 不进入 `assets/mnt/`、`go:embed` 或 guest 的 `/mnt/asl/`；`//runtime/core/android` 不感知宿主 CLI。
- `DevToolsProvider`（包 `com.github.rosetta.devtools`）运行在独立极薄的 `:devtools` 进程（`android:process=":devtools"`），不依赖 Hilt、不建立 gRPC、不留后台常驻任务：`/host/devtools` 与 `/help` 仅在 `:devtools` 内响应，不拉起 `:supervisor` 或主进程；`/attach/<端口>/<令牌>` 经 `SupervisorConnector` 与公开 `ISupervisor` 派发至按需命名的顶层 Worker `DevToolsRole`（`RoleKey("devtools")`、名 `devtools:worker`、运行于受 `SupervisorService` `BIND_IMPORTANT` 保活的 `:workerN` 进程，免疫 Android 14+ Cached App Freezer）。只服务 `/host/devtools`、`/attach/<端口>/<令牌>` 与 `/help`，不保留旧的按平台分目录下载路径。
- `DevToolsRole`（`@AutoService(RoleFactory::class)` SPI 自动注册）、`IDevTools.aidl`、会话、命令适配与 stdio 同在 `devtools/android/`，只经 `//framework/worker/runtime` 与 `//runtime/core/android` 的公开 AIDL 使用 `ISupervisor`、`ISentry` 与 `IExecSession`，不访问 WorkerTree、Room 或 Supervisor 的私有作用域；`//framework/worker/runtime` 不感知 `devtools`。

## Android 侧

- `devtools/android/src/main/kotlin/com/github/rosetta/devtools/` 只放 CLI 接入：`DevToolsProvider`（运行于 `:devtools` 进程的极薄 ContentProvider，不依赖 Hilt，负责资产下载、`/help` 与按需派发）、`SupervisorConnector`（共享 Supervisor `flags=0` 绑定与冷启动探测）、`DevToolsRole`（运行于 `:workerN` 的按需顶层 Role，`retainSelf=false`，承载 `IDevTools.attach` 与活跃会话作用域）、`RunscSession`（一条认证 gRPC 流）、`RunscCommand`（把 gRPC 命令映射为公开 AIDL 调用）、`RunscFormatter` 与 `RunscStdio`（本次命令的管道）。
- 只依赖 `//framework/worker/runtime`、`//runtime/core/android` 的公开 AIDL 与 `//contracts/proto:proto_jvm` 的生成类型，不引用 App、Go 绑定或 Supervisor 内部对象。Provider 的清单条目由本模块 `src/main/AndroidManifest.xml` 合并，`IDevTools.aidl` 位于 `src/main/aidl/`，`/help` 文本在 `src/main/res/values*/strings.xml`。

## 运行时结构

- 入口位于 `devtools/cli/src/devtools_cli/__main__.py`：打包期在 APE `/zip/.args` 写入 `-I` / `-m` / `devtools_cli`（启用 Isolated 模式，隔绝宿主机 `PYTHONPATH`/`PYTHONHOME` 与用户级 site-packages，保留 `ANDROID_SERIAL`/`PATH`/`HOME`）；进程最早期设置 `PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION=python` 并忽略 `SIGPIPE`。
- 跨三端（macOS / Linux / Windows）Cosmopolitan Python 约定：
  - `cosmo-python` 的 `os.name` 恒为 `"posix"`、`sys.platform` 为编译期静态值，**禁止**用 `sys.platform == "win32"` 或 `os.name == "nt"` 判定 Windows；统一通过 `platform_util.is_windows()` 读取 `os.uname().sysname`；
  - `adb` / `docker` 子进程统一经 `subprocess_util.py` 启动，显式指定 `stdin=subprocess.DEVNULL`（避免 `adb shell -T content read` 抢读父进程 `devtools runsc` 的 stdin），并支持超时强杀与取消中断；
  - 传输层（`h2_transport.py`）基于 `h2`（`hyper-h2`）sans-I/O 状态机 + 非阻塞 `socket` + `selectors.PollSelector` + 唤醒管道，不依赖 Linux 专有的 `epoll`；
  - Windows 命名管道（`npipe_win.py`）使用 `ctypes.CDLL("kernel32.dll")` 与 `ctypes.CDLL("advapi32.dll")`（经 Cosmopolitan `cosmo_dlopen`/`cosmo_dltramp` 自动转换 SysV → MS x64 ABI），以 `D:P(A;;GA;;;OW)` 限制仅当前拥有者访问；**禁止**用第二次 `GetLastError()` 判断异步状态，统一读取 `OVERLAPPED.Internal` 内核写入的 `NTSTATUS` 并以 `WaitForMultipleObjects` 实现可取消重叠 I/O。
- 业务源码在 `devtools/cli/src/devtools_cli/`：涵盖 Go `flag` 兼容参数解析（`flags.py`）、OCI/`SandboxOptions` 校验（`spec.py`）、`statefile` 读取（`statefile.py`）、h2c gRPC 服务端与状态机（`grpc.py`、`session.py`）、`adb` 封装（`adb.py`）、Prometheus 与 `metric-server`（`prometheus.py`、`metrics.py`）以及 `commands/` 下的 `docker` 与全部 `runsc` 子命令。

## 依赖与协议

- 底座运行库 `@cosmo_python` 在 `MODULE.bazel` 经 `remote_deps.file` 固定版本（摘要持久化在 `MODULE.bazel.lock`）。打包规则 `cosmo_python_binary`（`bazel/rules/cosmo_python.bzl` + `pack_cosmo_ape.py`）原样保留前部 APE ELF 二进制前缀，精简 `pip`/`ensurepip`/`idlelib`/`tkinter`/`test`/`config-3.*`/`terminfo` 等不需要的标准库条目，调用底座自身将 `.py` 预编译为版本匹配的 `.pyc`，写入 `/zip/.args` 并以固定时间戳、字典序和 `ZIP_DEFLATED` 级别 9 写出确定性 ZIP，同时校验 `zipfile.testzip()`。
- Python 依赖由 `devtools/cli/pyproject.toml` 与 `devtools/cli/uv.lock` 声明，经 Bzlmod 扩展 `//bazel/rules:uv_lock.bzl`（`@devtools_py`）离线封闭解析下载并校验 SHA-256（Action 阶段零网络访问，完全兼容 RBE 与 `--config=local`）。所有运行时包及传递依赖**严格限制为纯 Python `*-py3-none-any.whl`**（当前为与 `@protobuf` 33.4 对应的 `protobuf` 6.33.x 以及 `h2` / `hpack` / `hyperframe`），由 `//bazel/lint:no_duplicate_deps` 强制门禁。
- Protobuf schema 单源来自 `contracts/proto/`；`devtools/cli/rules.bzl` 保留 `gvisor_descriptor` 从只读 `3rdparty/gvisor` 提取 `SandboxOptions` 原始描述符，单次调用工作区唯一预编译 `@protobuf//:protoc`（`--descriptor_set_in`、`--python_out`、`--pyi_out`）在 Bazel 输出树生成全部 `*_pb2.py` 与 `*_pb2.pyi`，零落盘源码树，不依赖 `buf` 或外部 protoc 插件。
- `RunscEdge.Attach` 是 h2c 上的 gRPC 双向流：鉴权（`x-rosetta-token`）、5 字节分帧、流控（1 MiB 流 / 4 MiB 连接窗口）、RFC 9113 §8.1 尾部 `RST_STREAM(NO_ERROR)`、90 秒共享引导期限、冷启动 `need_supervisor` 退避重试与 16 KiB stdio 泵由 `h2_transport.py`、`grpc.py`、`session.py` 实现；`adb reverse` 与 `adb forward` 均由 `finally` 精确清理自身建立的隧道。

## 质量与测试

- `bazel test //devtools/cli/...` 直接执行两项门禁：
  - `//devtools/cli:typecheck_test`：基于 `uv.lock` 中纯 Python `mypy`（`--strict`）与 `types-protobuf` 离线检查全部 `src/devtools_cli/` 与 `tests/devtools_cli_tests/` 源码及生成的 `*_pb2.pyi` 类型桩；
  - `//devtools/cli:devtools_host_test`：将测试入口 `devtools/cli/tests/devtools_cli_tests/` 经同一 `cosmo_python_binary` 链路打包为 `devtools-tests` Fat APE 在宿主执行，覆盖 CLI/flag 解析、OCI/`SandboxOptions`、`statefile`、Socket/子进程/Unix socket 安全清理、HTTP/2 `CONNECT`、gRPC `EdgeSession` 环回、Prometheus 与 `metric-server` 环回、以及 APE 产物结构与 `-I` 隔离不变量。
- 涉及真实 Android 设备的端到端路径（Attach 引导、端口转发、Docker 隧道）由 `tests/devtools` 经 `bazel run --config=local //tools/device -- runsc ...` 在真机验证。
