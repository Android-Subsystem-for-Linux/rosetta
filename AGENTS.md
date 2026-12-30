# 仓库协作约定

本文件约束本仓协作者与自动化代理，`CLAUDE.md` 是指向它的符号链接。架构见 [docs/architecture/overview.md](docs/architecture/overview.md)，目录/DAG/AST 与 Lint 细则见 [docs/architecture/modules.md](docs/architecture/modules.md) 与 [docs/development/quality.md](docs/development/quality.md)。

| 模块规则 | 覆盖范围 |
|---|---|
| [framework/AGENTS.md](framework/AGENTS.md) | 跨语言基础框架：`foundation/`、`container/`、`binder/`、`hilt/`、`startup/`、`process/`、`gobind/`、`grpcjsb/`、`decorfs/`、`netstack/`、`dbus/`、`media/`、`ndk/` |
| [bindings/AGENTS.md](bindings/AGENTS.md) | 14 个第三方原生库独立 `.so` 封装、就近 `overlay.BUILD.bazel` 与 Prefab 桥接 |
| [runtime/sentry/AGENTS.md](runtime/sentry/AGENTS.md) | 容器内核域：`platform/asl`、EROFS 资产、VFS 缓存、`libasl.sentry.so`、`SentryService` |
| [runtime/executor/AGENTS.md](runtime/executor/AGENTS.md) | DBT 执行端域：Rust `shim`（`libasl.executor.so`、`SHC3` 缓存）与 `ExecutorService` |
| [runtime/engine/AGENTS.md](runtime/engine/AGENTS.md) | 容器引擎域：`libasl.engine.so`、`EngineService`、`dockerd`/embedded `containerd`/BuildKit |
| [runtime/graphics/AGENTS.md](runtime/graphics/AGENTS.md) | 图形服务端、显示客户端、纯原生 Vulkan 驱动分包与 `guest/graphics/` |
| [runtime/audio/AGENTS.md](runtime/audio/AGENTS.md) | 音频扩展、嵌入式 PulseAudio、Oboe 输出/采集与 `guest/audio/` |
| [runtime/bluetooth/AGENTS.md](runtime/bluetooth/AGENTS.md) | 蓝牙扩展、`BluetoothService`、`ScanArbiter`、Nordic BLE 与 BlueZ LGPL |
| [runtime/camera/AGENTS.md](runtime/camera/AGENTS.md) | 摄像头扩展、`CameraService`、CameraX 1.7.0、`/dev/video0..N` 与 CPU/AHB 零拷贝 |
| [runtime/codec/AGENTS.md](runtime/codec/AGENTS.md) | 硬件视频编解码扩展、`CodecService`、MediaCodec/AMediaCodec 与 `guest/codec/vaapi/` |
| [runtime/inference/AGENTS.md](runtime/inference/AGENTS.md) | 宿主加速推理扩展、`InferenceService`、KServe v2、`/dev/shm` 零拷贝与 NPU SPI |
| [runtime/tpm/AGENTS.md](runtime/tpm/AGENTS.md) | 宿主虚拟 TPM 2.0 服务（`TpmService`）与 Sentry `/dev/tpm*` 桥接 |
| [guest/xta64/AGENTS.md](guest/xta64/AGENTS.md) | x86/x64 兼容层（Box64/Box32）与原生 ARM64 Wine PE 仿真器 |
| [devtools/AGENTS.md](devtools/AGENTS.md) | 宿主共享层、Cosmopolitan Fat APE CLI 与 `:supervisor` `DevToolsProvider` |
| [app/webui/AGENTS.md](app/webui/AGENTS.md) | 宿主原生管理界面：独立 `:webui` `LifecycleService`、`libasl.webui.so` 与 SvelteKit 前端 |
| [3rdparty/AGENTS.md](3rdparty/AGENTS.md) | 8 个只读组织 fork 子模块（`rosetta` 分支）：gVisor、Docker 系列与图形栈 |

## 按读者提示

- **Claude**：未经用户明确允许，不启动子代理、后台代理或多代理工作流。
- **GPT**：直给判断与依据，不用“不能证明/有待确认/为保险起见”等免责句式；在根因处用最少机制修复，不为改默认值/改名/文档补写冗余测试，不做过度防御。
- **并行协作**：多代理分工先划清文件归属，严禁并发编辑同一文件。

## 高危红线（CI 无法拦截）

- **RBE 红线**：默认走 BuildBuddy RBE；不可用时立刻停止报错并请示，**严禁**未经允许私自改传 `--config=local` 跑本地构建或全量测试（仅 `//bazel/lint:format` 等本机写工作区命令除外）；严禁读取或打印 `.bazelrc.user`。
- **优先复用开源库与官方产物（全语言通用）**：Rust/Kotlin/Go/Python/TS/C++ 优先复用成熟开源库或官方预编译 AAR/Prefab，禁手写标准格式/协议/底层基础设施，禁绕过官方包自编源码；仅在给出明确硬障碍（须打补丁、缺 16 KiB 对齐、GPL 冲突、无平台支持）时例外。原生语言优先级：**Rust > C++ > C**。
- **破坏性重构与零向后兼容**：升级采用卸载重装、从空数据开始；不写数据迁移、旧表/旧参数适配、proto `reserved` 或“未知值回退旧行为”，改接口直接改全部调用方，未知/非法值一律报错。已删机制（System/Sandbox、isolated、probe、内存降级等）不得恢复。
- **框架与 App 边界**：依赖单向由 App 指向框架；`framework/` 与 `runtime/` 零 App 耦合，10 个 `runtime/*` 域双向零依赖；共享容器契约归 `framework/container/`；普通软件走标准 rootfs/VFS/execve，不为单功能或测试程序加专用通道。
- **契约单源**：Schema 只定一处——Proto 在 `contracts/proto/`，Parcel 在 `contracts/parcel/`，AIDL 在 `contracts/aidl/executor/`，P2P D-Bus 在 `contracts/dbus/`，二进制 ABI 在 `contracts/abi/`，`decorfs` 布局归 `framework/decorfs/`，`supervisor.db` 归 `framework/process/runtime/`，`SHC3` 归 `runtime/executor/rust/`。
- **ASL / Rosetta 与通用构建命名**：内部框架/子系统/契约/guest/OCI 标签/CLI 统一 `asl`/`ASL`（`com.github.asl.*`、`libasl.<domain>[.<part>].so`、`dev.asl.*`、`x-asl-token`）；对外旗舰 App UI、分发产物（`rosetta-*.{apk,aab}`、`rosetta-webui`、`/__rosetta_fonts/`）与 Git 坐标保留 `Rosetta`/`rosetta`（详表见[总体架构](docs/architecture/overview.md#内部与对外命名边界)）。`bazel/` 规则与脚本一律项目无关通用命名。
- **安全与性能底线**：全部 Employee 共享普通 App UID；仅 `a64-exec-*` 执行线程装轻量 seccomp 拒绝表，成功才发布 TID，复用不叠加。性能结论须出真机并注明 debug/release 与多核（单核永久关 `platform/asl` 快路径，仅作诊断），分析遵循[性能测量方法](docs/testing/performance.md#优化分析的必需证据)；不做 TTY 降级；跑 baseline/容器期间不装 APK。

## 工程与文档纪律

- 不做过度防御；能在构造/编译/发布期校验的不进热路径；函数 >80 行或文件 >600 行按职责拆分；注释只写原因、不变量与外部契约；每个 `unsafe` 紧邻 `// SAFETY:`；`#[expect]`/`@Suppress`/`//nolint` 写明原因。
- Kotlin 进程级设施经 `ProcessContext.application` 与 Split 刷新方法取用，禁静态缓存 `Context` 或 `@SuppressLint("StaticFieldLeak")`，边界见 [framework/AGENTS.md](framework/AGENTS.md#processcontext-使用边界)。
- 生成物仅落 Bazel 输出树 / `.ide/` / `build/outputs/`；子模块只读；`MODULE.bazel.lock` 禁本机路径；全新 clone 连续两次构建均须通过且工作树干净。
- 验收：ARM64 baseline 对标固定 release（现行 255/259，三层零回退），x64 用 Box64/Box32 官方套件；断言可观察行为，不测脆弱报错文案。
- 文档：中文文档放 `docs/`，只描述现行设计、接口、性能与限制，单源不重复抄写；改动行为、接口或边界须同提交更新文档。

## 提交与验证命令卡

- 提交标题 `范围: 做了什么`，写清原因、改动、验证与范围；所有参与模型末尾附 `Co-Authored-By: <实际模型名> <邮箱>`；用 `git diff --cached --stat` 核对暂存；未经要求不推送；子模块提交用英文。

```sh
# 统一质量门（7 语言单测/Lint/Qodana/ELF/APK/依赖单一来源/布局 DAG & AST）
bazel test --build_tests_only //...

# 产品出包（Debug / Release）
bazel build //app:rosetta_debug //app:rosetta_release

# Gradle IDE Sync（改目录/BUILD.bazel/android_versions.bzl/bazel/ide/tools/gradle-bridge 必跑）
./gradlew help -Pbazel.ide.sync=true

# 全仓一键格式化（本机写工作区命令）
bazel run --config=local //bazel/lint:format
```
