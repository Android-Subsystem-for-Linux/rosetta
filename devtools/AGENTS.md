# devtools 的约定

本文件是 `devtools/`（宿主命令行，QuickJS-NG 运行时 + TypeScript 逻辑）的模块规则，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 定位与交付

- `devtools` 是一个 Gradle 项目的两个交付物：宿主命令行（`devtools runsc` 与 `devtools docker`），以 Cosmopolitan Libc（`cosmocc`）编译为单一双架构（`x86_64` + `aarch64`）Fat APE，输出 `devtools/build/bin/devtools`；以及 Android 库 `:devtools`，提供 CLI 接入 Provider 与 runsc 会话。
- `:devtools:stageHostAssets` 把 Fat APE 打包为 APK 的 `assets/host/devtools`（Deflate 压缩），不进入 `mnt/mainifest.json`、`go:embed` 或 guest 的 `/mnt/asl/`；`:core` 不感知宿主 CLI。
- `DevToolsProvider`（包 `com.github.rosetta.devtools`）随 App 主进程启动，不随 `:supervisor` 的 FGS 进程；只服务 `/host/devtools`、`/attach/<端口>/<令牌>` 与 `/help`，不保留旧的按平台分目录下载路径。
- 会话、命令适配与 stdio 同在 `:devtools`，只经 `:arch` 与 `:core` 的公开 AIDL 使用 `ISupervisor`、`ISentry` 与 `IExecSession`，不访问 WorkerTree、Room 或 Supervisor 的私有作用域。

## Android 侧

- `src/main/kotlin/com/github/rosetta/devtools/` 只放 CLI 接入：`DevToolsProvider`（ContentProvider）、`RunscSession`（一条认证 gRPC 流）、`RunscCommand`（把 gRPC 命令映射为公开 AIDL 调用）与 `RunscStdio`（本次命令的管道）。
- 只依赖 `:arch` 与 `:core` 的公开 AIDL 与 `:proto` 的生成类型，不引用 App、Go 绑定或 Supervisor 内部对象。Provider 的清单条目由本模块 `src/main/AndroidManifest.xml` 合并，`/help` 文本在 `src/main/res/values*/strings.xml`。

## 运行时结构

- 可执行文件由 `native/main.cpp` 启动：忽略 `SIGPIPE`、初始化 QuickJS 运行时与未处理 Promise 拒绝追踪、注册原生扩展模块、执行内嵌字节码并以 `devtools_get_exit_code()` 退出。业务逻辑不写进 C++。
- TypeScript 源码在 `ts/`，依赖由 `package.json` + `pnpm-lock.yaml` 经 `PnpmExec`（固定 `pnpm@12.22.0`）安装；构建期用 `NodeExec` + `esbuild` 打包成单文件，再由从 `3rdparty/quickjs-ng` 同源构建的宿主 `qjsc` 编译为字节码（`devtools/build/generated/bytecode/*.c`），与目标 ELF 一起链接。
- 原生扩展只提供 `quickjs-libc` 缺失的最小 OS / C 库原语，均以 `devtools:` 前缀暴露给 `ts/node/*`：
  - `devtools:sys`（`native/sys.cpp`）：非阻塞 TCP/Unix socket 监听与建连、`accept`/`socketError`/`read`/`write`/`shutdown*`、`setNonblock`/`chmod`/`randomBytes`/`isWindows` 与退出码；错误统一抛出带 `.code`（如 `ENOENT`/`EEXIST`/`EPIPE`）、`.errno`、`.syscall` 的 `Error`；
  - `devtools:h2`（`native/h2.cpp`）：nghttp2 的 QuickJS 原生类 `Http2Session`（带 GC finalizer 与幂等 `close()`），负责帧收发、流式 DATA 与 trailers 排队、RFC 9113 §8.1 尾部 `RST_STREAM(NO_ERROR)`；连接调度与协议状态机留在 TS；
  - `devtools:npipe`（`native/npipe.cpp` + `npipe_win_nt.c`）：Windows 命名管道原生类 `NamedPipeServer` / `NamedPipeSocket`（带各自 finalizer 与非阻塞 `wakeFd`），通过后台线程适配到统一异步流语义。
- `ts/node/` 在 `std`/`os` 与 `devtools:*` 之上提供贴近 Node.js 风格的运行时适配层，并在 `tsconfig.json` 与 `scripts/build.mjs` 映射为标准模块名：`node:process`、`node:fs`、`node:path`、`node:crypto`、`node:child_process`、`node:net`、`node:http`、`node:http2`，以及 `ts/node/globals.ts` 补齐的标准全局（`TextEncoder`/`TextDecoder`/`AbortController`/`AbortSignal`/`setTimeout`）。业务代码只面向 `node:*` 与标准全局编程，不直接调用 `devtools:*`、`os` 或 `std`。

## 依赖与协议

- C/C++ 依赖：
  - `quickjs-ng`（含 `libc`）：来自只读上游子模块 `3rdparty/quickjs-ng`（`v0.18.0`），由 CMake 同时构建宿主 `qjsc` 与目标 `libqjs.a`，保证字节码版本完全一致；
  - `nghttp2`：经 `devtools/vcpkg.json` 由仓库统一的 vcpkg Manifest 集成；不为已有成熟库的能力手写替代实现。
- 其余通用能力优先复用 npm 生态：`@protobuf-ts/runtime`（由 `@bufbuild/buf` + `@protobuf-ts/plugin` 生成的强类型静态类，含 proto3 JSON）、`@protobufjs/utf8`、`@noble/hashes`（SHA-256/HMAC）、`eventemitter3`、`path-browserify`、`parse-duration`。
- Protobuf schema 单源来自 `proto/`；`devtools/scripts/gen-proto.mjs`（Gradle 任务 `:devtools:generateProto` / `pnpm run proto`）用 `@bufbuild/buf` + `protoc-gen-ts`（`ts_nocheck,force_disable_services`，配置见 `devtools/buf.gen.yaml`）同时从 `../proto` 与 `3rdparty/gvisor` 提取的 `SandboxOptions` 描述符生成 TypeScript 消息类。业务层直接使用强类型生成类（`Start`、`UpFrame`、`DownFrame`、`SandboxOptions` 等），不再维护手工 snake_case 中转层；仓库没有 `.pb.cc` 生成物，也不使用 vcpkg overlay ports。
- `RunscEdge.Attach` 是 h2c 上的 gRPC 双向流：`native/h2.cpp` 只做 nghttp2 绑定，分帧、鉴权、状态机与重连在 `ts/grpc.ts`、`ts/session.ts`；会话结束先由 `stream.finish(status)` 刷出 trailers 再触发会话释放与服务端优雅关闭。`adb reverse` 与 `adb forward` 均由 `finally` 统一清理。

## 质量与测试

- 手写 C++20 源码启用 `-Wall -Wextra -Wpedantic -Werror`（`npipe_win_nt.c` 因 Cosmopolitan `libc/nt/*` 使用 `-std=gnu11 -Wno-pedantic`），格式由根目录 `.clang-format` 与 NDK `clang-format` 门禁（`:devtools:clangFormatCheck` / `:devtools:clangFormat`）。
- TypeScript 由 `:devtools:typecheck`（`tsc --noEmit`，`strict` 模式）检查；宿主测试入口 `devtools/tests/run.ts` 与主程序同一条链路打包为 `devtools/build/bin/devtools-tests`，由 `:devtools:testHost`（包含在 `qualityCheck`）直接执行，覆盖 CLI 解析、OCI/SandboxOptions、statefile、原生字节切片/Socket/子进程、HTTP/2 CONNECT、gRPC EdgeSession 环回、Prometheus 与 MetricServer 环回。
- 涉及真实 Android 设备的端到端路径（Attach 引导、端口转发、Docker 隧道）由 `tests/devtools` 经真机验证。
