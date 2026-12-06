# devtools 的约定

本文件是 `devtools/cli/`（宿主命令行，QuickJS-NG 运行时 + TypeScript 逻辑）与 `devtools/android/`（Android 接入库）的模块规则，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 定位与交付

- 宿主命令行（`devtools runsc` 与 `devtools docker`）位于 `devtools/cli/`，由 Bazel（`//devtools/cli:devtools`）以 Cosmopolitan Libc（`cosmocc`）编译为单一双架构（`x86_64` + `aarch64`）Fat APE；Android 库 `//devtools/android` 提供 CLI 接入 Provider 与 runsc 会话，App 打包时将 `//devtools/cli:devtools` 作为 APK 的 `assets/host/devtools`（Deflate 压缩）。
- `assets/host/devtools` 不进入 `assets/mnt/`、`go:embed` 或 guest 的 `/mnt/asl/`；`//runtime/core/android` 不感知宿主 CLI。
- `DevToolsProvider`（包 `com.github.rosetta.devtools`）运行在独立极薄的 `:devtools` 进程（`android:process=":devtools"`），不依赖 Hilt、不建立 gRPC、不留后台常驻任务：`/host/devtools` 与 `/help` 仅在 `:devtools` 内响应，不拉起 `:supervisor` 或主进程；`/attach/<端口>/<令牌>` 经 `SupervisorConnector` 与公开 `ISupervisor` 派发至按需命名的顶层 Worker `DevToolsRole`（`RoleKey("devtools")`、名 `devtools:worker`、运行于受 `SupervisorService` `BIND_IMPORTANT` 保活的 `:workerN` 进程，免疫 Android 14+ Cached App Freezer）。只服务 `/host/devtools`、`/attach/<端口>/<令牌>` 与 `/help`，不保留旧的按平台分目录下载路径。
- `DevToolsRole`（`@AutoService(RoleFactory::class)` SPI 自动注册）、`IDevTools.aidl`、会话、命令适配与 stdio 同在 `devtools/android/`，只经 `//framework/worker/runtime` 与 `//runtime/core/android` 的公开 AIDL 使用 `ISupervisor`、`ISentry` 与 `IExecSession`，不访问 WorkerTree、Room 或 Supervisor 的私有作用域；`//framework/worker/runtime` 不感知 `devtools`。

## Android 侧

- `devtools/android/src/main/kotlin/com/github/rosetta/devtools/` 只放 CLI 接入：`DevToolsProvider`（运行于 `:devtools` 进程的极薄 ContentProvider，不依赖 Hilt，负责资产下载、`/help` 与按需派发）、`SupervisorConnector`（共享 Supervisor `flags=0` 绑定与冷启动探测）、`DevToolsRole`（运行于 `:workerN` 的按需顶层 Role，`retainSelf=false`，承载 `IDevTools.attach` 与活跃会话作用域）、`RunscSession`（一条认证 gRPC 流）、`RunscCommand`（把 gRPC 命令映射为公开 AIDL 调用）、`RunscFormatter` 与 `RunscStdio`（本次命令的管道）。
- 只依赖 `//framework/worker/runtime`、`//runtime/core/android` 的公开 AIDL 与 `//contracts/proto:proto_jvm` 的生成类型，不引用 App、Go 绑定或 Supervisor 内部对象。Provider 的清单条目由本模块 `src/main/AndroidManifest.xml` 合并，`IDevTools.aidl` 位于 `src/main/aidl/`，`/help` 文本在 `src/main/res/values*/strings.xml`。

## 运行时结构

- 可执行文件由 `devtools/cli/native/main.cpp` 启动：忽略 `SIGPIPE`、初始化 QuickJS 运行时与未处理 Promise 拒绝追踪、注册原生扩展模块、执行内嵌字节码并以 `devtools_get_exit_code()` 退出。业务逻辑不写进 C++。
- TypeScript 源码在 `devtools/cli/ts/`，依赖由 `devtools/cli/package.json` + `pnpm-lock.yaml` 经 Bazel `rules_js` 管理；构建期由 `esbuild` 打包成单文件，再由同源 `@quickjs_ng` 编译出的宿主 `qjsc` 转为字节码，与目标 `x86_64`/`aarch64` ELF 链接并经 `apelink` 合并为 Fat APE。
- 原生扩展只提供 `quickjs-libc` 缺失的最小 OS / C 库原语，均以 `devtools:` 前缀暴露给 `ts/node/*`：
  - `devtools:sys`（`native/sys.cpp`）：非阻塞 TCP/Unix socket 监听与建连、`accept`/`socketError`/`read`/`write`/`shutdown*`、`setNonblock`/`chmod`/`randomBytes`/`isWindows` 与退出码；错误统一抛出带 `.code`（如 `ENOENT`/`EEXIST`/`EPIPE`）、`.errno`、`.syscall` 的 `Error`；
  - `devtools:h2`（`native/h2.cpp`）：nghttp2 的 QuickJS 原生类 `Http2Session`（带 GC finalizer 与幂等 `close()`），负责帧收发、流式 DATA 与 trailers 排队、RFC 9113 §8.1 尾部 `RST_STREAM(NO_ERROR)`；连接调度与协议状态机留在 TS；
  - `devtools:npipe`（`native/npipe.cpp` + `npipe_win_nt.c`）：Windows 命名管道原生类 `NamedPipeServer` / `NamedPipeSocket`（带各自 finalizer 与非阻塞 `wakeFd`），通过后台线程适配到统一异步流语义。
- `ts/node/` 在 `std`/`os` 与 `devtools:*` 之上提供贴近 Node.js 风格的运行时适配层，并在 `tsconfig.json` 与打包脚本中映射为标准模块名：`node:process`、`node:fs`、`node:path`、`node:crypto`、`node:child_process`、`node:net`、`node:http`、`node:http2`，以及 `ts/node/globals.ts` 补齐的标准全局（`TextEncoder`/`TextDecoder`/`AbortController`/`AbortSignal`/`setTimeout`）。业务代码只面向 `node:*` 与标准全局编程，不直接调用 `devtools:*`、`os` 或 `std`。

## 依赖与协议

- C/C++ 依赖均由 `MODULE.bazel` 固定版本并由 Bazel 直接编译（不使用 vcpkg）：
  - `@quickjs_ng`（含 `libc`，构建定义见 `bazel/overlays/quickjs-ng.BUILD.bazel`）：同源提供宿主 `qjsc` 与目标 `libqjs.a`，保证字节码版本完全一致；
  - `@nghttp2`：不为已有成熟库的能力手写替代实现。
- 其余通用能力优先复用 npm 生态：`@protobuf-ts/runtime`、`@protobufjs/utf8`、`@noble/hashes`（SHA-256/HMAC）、`eventemitter3`、`path-browserify`、`parse-duration`。
- Protobuf schema 单源来自 `contracts/proto/`；Bazel 在输出树中用 `//bazel/toolchains/buf` + `protoc-gen-ts`（配置见 `devtools/cli/buf.gen.yaml`）同时从 `contracts/proto/` 与 `3rdparty/gvisor` 的 `SandboxOptions` 生成 TypeScript 消息类。业务层直接使用强类型生成类，不落盘源码树，仓库没有 `.pb.cc` 生成物。
- `RunscEdge.Attach` 是 h2c 上的 gRPC 双向流：`native/h2.cpp` 只做 nghttp2 绑定，分帧、鉴权、状态机与重连在 `ts/grpc.ts`、`ts/session.ts`；会话结束先由 `stream.finish(status)` 刷出 trailers 再触发会话释放与服务端优雅关闭。`adb reverse` 与 `adb forward` 均由 `finally` 统一清理。

## 质量与测试

- 手写 C++20 源码启用 `-Wall -Wextra -Wpedantic -Werror`（`npipe_win_nt.c` 因 Cosmopolitan `libc/nt/*` 使用 `-std=gnu11 -Wno-pedantic`），格式由根目录 `.clang-format` 与 NDK `clang-format` 门禁（包含在 `bazel test //devtools/cli/...`，统一格式化走 `bazel run --config=local //bazel/lint:format`）。
- TypeScript 类型检查（`tsc --noEmit`，`strict` 模式）与宿主测试入口 `devtools/cli/tests/run.ts`（同一条链路打包为宿主可执行测试）均由 `bazel test //devtools/cli/...` 直接执行，覆盖 CLI 解析、OCI/SandboxOptions、statefile、原生字节切片/Socket/子进程、HTTP/2 CONNECT、gRPC EdgeSession 环回、Prometheus 与 MetricServer 环回。
- 涉及真实 Android 设备的端到端路径（Attach 引导、端口转发、Docker 隧道）由 `tests/devtools` 经 `bazel run //tools/device -- runsc ...` 在真机验证。
