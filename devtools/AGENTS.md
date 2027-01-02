# devtools 模块约定

本文件覆盖 `devtools/python/{common,cli}/`（跨平台 Cosmopolitan Python Fat APE CLI）与 `devtools/kotlin/`（`:supervisor` `DevToolsProvider`），与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构见 [docs/subsystems/devtools/overview.md](../docs/subsystems/devtools/overview.md)。

## 交付与依赖边界

- `//devtools/python/cli:devtools` 经 `cosmo_python_binary` 打包为双架构（`x86_64`+`aarch64`）跨平台单文件 Fat APE，作为 `ZIP_STORED` 资产 `assets/host/devtools` 打入可选 `split_devtools`（不进 `base.apk`、EROFS、`go:embed` 或 guest `/mnt/asl/`）。
- `//devtools/kotlin` 仅依赖 `framework/{foundation/kotlin/core,container/kotlin/control,binder/{discovery,runtime},process/api}`、`contracts/{parcel,proto}` 与 `grpc-okhttp`：**零 `runtime/*`、零 Hilt、零 App 依赖**；驻留 `:supervisor` 进程避开 Android 14+ Cached App Freezer，仅经公开 `Supervisor`/`SentryControl`/`BinderDiscovery` 协作。
- Python 依赖由根 `pyproject.toml` 与 `uv.lock` 锁定，经 **`rules_python` 原生 `pip.parse(uv_lock = "//:uv.lock")`** 解析为双仓：`@host_pypi`（宿主脚本、`mypy`、`tests/device` 与 `dev` 组如 `pyelftools`）与 `@cosmo_pypi`（独立 `cosmo_pure` 平台，严格仅允许 `py3-none-any`/`py2.py3-none-any` 纯 Python wheel 供 Fat APE，由 `//bazel/lint:no_duplicate_deps` 强制门禁，绝不混入原生扩展或 `tests/device` 依赖）。

## Cosmopolitan Python 跨三端雷区

- **禁 `sys.platform == "win32"` / `os.name == "nt"`**：`cosmo-python` 中 `os.name` 恒为 `"posix"`、`sys.platform` 为编译期静态值，统一用 `devtools_common.platform.is_windows()` 读取 `os.uname().sysname`。
- **隔离与事件循环**：APE `/zip/.args` 固定 `-I -m devtools_cli` 隔绝宿主机 `PYTHONPATH`；最早设 `PROTOCOL_BUFFERS_PYTHON_IMPLEMENTATION=python` 与 `MULTIDICT_NO_EXTENSIONS=1`，统一跑 `SelectorEventLoop(PollSelector())`。
- **子进程与 Windows 路径**：`adb` / `docker` 异步子进程一律经 `devtools_common.subprocess_util` 并设 `stdin=DEVNULL`（防 `adb shell -T` 抢读 CLI stdin）；Windows 宿主路径在传给外部原生二进制前须由 `to_host_path()` 从 Cosmopolitan `/C/...` 转为 `C:/...`。
- **共享传输与协议**：gRPC 复用 `grpclib` 生成桩（单源 `@protobuf//:protoc`），Docker API 隧道三端统一走本机回环 TCP（`127.0.0.1`）+ HTTP/2 `CONNECT` 端到端 mTLS（复用 `devtools_common.{h2_connect,docker_tunnel}`），`adb reverse`/`forward` 在 `finally` 精确回收。

## 验证命令

```sh
bazel test //devtools/python/common/... //devtools/python/cli/...
bazel run --config=local //tests/device -- runsc --serial <序列号>
```
