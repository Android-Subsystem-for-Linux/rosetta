# rose 的约定

本文件是 `rose/`（宿主命令行，QuickJS-NG 运行时 + TypeScript 逻辑）的模块规则，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 定位与交付

- `rose` 是独立于 Android 进程的宿主命令行（`rose runsc` 与 `rose docker`），以 Cosmopolitan Libc（`cosmocc`）编译为单一双架构（`x86_64` + `aarch64`）Fat APE，输出 `rose/build/bin/rose`。
- 通过 `:rose` 的 `rosePayload` 配置向 `:core:stageHostAssets` 交付单一文件，打包为 APK 的 `assets/host/rose`（Deflate 压缩），不进入 `mnt/mainifest.json`、`go:embed` 或 guest 的 `/mnt/asl/`。
- `RoseProvider` 只服务 `/host/rose`、`/attach/<端口>/<令牌>` 与 `/help`，不保留旧的按平台分目录下载路径。

## 运行时结构

- 可执行文件由 `native/main.cpp` 启动：初始化 QuickJS 运行时、注册原生扩展模块、执行内嵌字节码。业务逻辑不写进 C++。
- TypeScript 在 `ts/`，依赖由 `package.json` 经 `npm ci` 固定；构建期用 `esbuild` 打包成单文件，再由 `qjsc` 编译为 QuickJS 字节码（`rose/build/generated/bytecode/*.c`），与 ELF 一起链接。
- 原生扩展只提供系统调用形状的能力，均以 `rose:` 前缀暴露给 TS：
  - `rose:sys`（`native/sys.cpp`）：监听/连接、非阻塞读写、文件、时钟与随机数；
  - `rose:h2`（`native/h2.cpp`）：nghttp2 的拉取式绑定，帧调度与协议状态机留在 TS；
  - `rose:npipe`（`native/npipe.cpp` + `npipe_win_nt.c`）：Windows 命名管道，由后台线程适配成 fd 语义。
- `std` 与 `os` 由 quickjs-libc 提供；模块加载器只接管 `rose:` 前缀，其余交给 `js_module_loader`。

## 依赖与协议

- C/C++ 依赖只有 `quickjs-ng`（含 `libc` 特性，提供 `qjs`/`qjsc`/`libqjs`）与 `nghttp2`，经 `rose/vcpkg.json` 由仓库固定的 vcpkg Manifest 集成；不为已有成熟库的能力手写替代实现。
- 其余通用能力一律用 npm 生态：`@protobuf-ts/runtime`（`protoc-gen-ts` 生成的静态类，含 proto3 JSON）、`@protobufjs/utf8`、`@noble/hashes`（SHA-256/HMAC）、`parse-duration`。
- Protobuf schema 单源来自 `proto/src/main/proto`；`:rose:protocDescriptor` 用 `protoc-gen-ts` 生成 TypeScript 消息类（`SandboxOptions` 的描述符从 `3rdparty/gvisor` 的 Go 生成物提取）。仓库不再有 `.pb.cc` 生成物，也不使用 overlay ports。
- `ts/proto.ts` 是生成类与协议代码之间唯一的边界：调用方按 `.proto` 的 snake_case 字段名和 oneof 判别名读写，它按 `MessageType` 逐层转成生成类的 camelCase 字段名与 oneof 组对象；嵌套消息、repeated 与标量字段同样处理。标量字段的 `FieldInfo.T` 是 `ScalarType` 数值，不是函数。
- `RunscEdge.Attach` 是 h2c 上的 gRPC 双向流：`native/h2.cpp` 只做 nghttp2 调用，分帧、状态机与重连在 `ts/grpc.ts`、`ts/session.ts`。
- 连接只在流 `finish()` 且待发帧写完（`closeAfterFlush`）或 `GrpcServer.stop()` 时释放；读半关闭不释放 session，否则 handler 的响应会写到已释放的 nghttp2 会话。会话的 `adb reverse` 由 `run()` 的 `finally` 统一清理。

## 质量与测试

- 手写 C++20 源码启用 `-Wall -Wextra -Wpedantic -Werror`（`npipe_win_nt.c` 因 Cosmopolitan `libc/nt/*` 使用 `-std=gnu11 -Wno-pedantic`），格式由根目录 `.clang-format` 与 NDK `clang-format` 门禁（`:rose:clangFormatCheck` / `:rose:clangFormat`）。
- TypeScript 由 `tsc --noEmit`（`strict`）检查；测试入口 `rose/tests/run.ts` 与主程序同一条链路打包为 `rose/build/bin/rose-tests`，由 `:rose:test`（包含在 `qualityCheck`）直接执行。
- 测试断言可观察行为；涉及设备的路径（Attach、端口转发、Docker 隧道）靠真实设备验证，不在宿主单元测试里模拟。
