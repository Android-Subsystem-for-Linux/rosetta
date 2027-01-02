# 仓库协作约定

本仓协作规约（`CLAUDE.md` 为其软链）。架构见 [overview.md](docs/architecture/overview.md)，布局/DAG/AST 与 Lint 见 [modules.md](docs/architecture/modules.md) 与 [quality.md](docs/development/quality.md)。

| 模块规则 | 覆盖范围 |
|---|---|
| [framework/AGENTS.md](framework/AGENTS.md) | 基础框架：`foundation/`、`container/`、`binder/`、`hilt/`、`startup/`、`process/`、`gobind/`、`grpcjsb/`、`decorfs/`、`netstack/`、`dbus/`、`media/` |
| [bindings/AGENTS.md](bindings/AGENTS.md) | 14 个第三方原生库 `.so` 封装、`overlay.BUILD.bazel` 与 Prefab |
| [runtime/sentry/AGENTS.md](runtime/sentry/AGENTS.md) | 容器内核：`platform/asl`、EROFS、VFS 缓存、`libasl.sentry.so`/`SentryService` |
| [runtime/executor/AGENTS.md](runtime/executor/AGENTS.md) | DBT 执行端：Rust `shim`（`libasl.executor.so`/`SHC3`）与 `ExecutorService` |
| [runtime/engine/AGENTS.md](runtime/engine/AGENTS.md) | 容器引擎：`libasl.engine.so`/`EngineService`、`dockerd`/`containerd`/BuildKit |
| [runtime/graphics/AGENTS.md](runtime/graphics/AGENTS.md) | 图形服务端、显示客户端、纯原生 Vulkan 驱动分包与 `guest/graphics/` |
| [runtime/audio/AGENTS.md](runtime/audio/AGENTS.md) | 音频扩展、嵌入式 PulseAudio、Oboe 输出/采集与 `guest/audio/` |
| [runtime/bluetooth/AGENTS.md](runtime/bluetooth/AGENTS.md) | 蓝牙扩展、`BluetoothService`、`ScanArbiter`、Nordic BLE 与 BlueZ LGPL |
| [runtime/camera/AGENTS.md](runtime/camera/AGENTS.md) | 摄像头、`CameraService`、CameraX 1.7.0、`/dev/video0..N` 与 CPU/AHB 零拷贝 |
| [runtime/codec/AGENTS.md](runtime/codec/AGENTS.md) | 硬编解码、`CodecService`、MediaCodec/AMediaCodec 与 `guest/codec/vaapi/` |
| [runtime/inference/AGENTS.md](runtime/inference/AGENTS.md) | 加速推理、`InferenceService`、KServe v2、`/dev/shm` 零拷贝与 NPU SPI |
| [runtime/tpm/AGENTS.md](runtime/tpm/AGENTS.md) | vTPM 2.0（`TpmService`）与 Sentry `/dev/tpm*` 桥接 |
| [guest/xta64/AGENTS.md](guest/xta64/AGENTS.md) | x86/x64 兼容层（Box64/Box32）与原生 ARM64 Wine PE 仿真器 |
| [devtools/AGENTS.md](devtools/AGENTS.md) | 宿主共享层、Fat APE CLI 与 `:supervisor` `DevToolsProvider` |
| [app/webui/AGENTS.md](app/webui/AGENTS.md) | 宿主管理 UI：`:webui` `LifecycleService`、`libasl.webui.so` 与 SvelteKit |
| [3rdparty/AGENTS.md](3rdparty/AGENTS.md) | 6 个只读 fork 子模块（`rosetta` 分支）：gVisor/Docker/图形栈 |

## 按读者提示

- **Claude**：未经明确允许，不启子代理、后台代理或多代理工作流。
- **GPT**：直给判断与依据，禁免责句式（“不能证明/有待确认/为保险起见”）；根因处用最少机制修复，不做过度防御。
- **并行协作**：多代理分工先划清文件归属，严禁并发编辑同一文件。

## 高危红线（CI 无法拦截）

- **RBE 红线**：默认 BuildBuddy RBE；不可用立刻停止报错请示，**严禁**私自 `--config=local` 跑本地构建/全量测试（仅 `//bazel/lint:format` 等写工作区命令除外）；禁读/打印 `.bazelrc.user`。
- **优先复用开源库与官方产物**：全语言优先复用成熟开源库或官方预编译 AAR/Prefab，禁手写标准格式/协议/底层基础设施，禁绕过官方包自编源码；仅给出硬障碍（须打补丁、缺 16 KiB 对齐、GPL 冲突、无平台支持）时例外。原生优先级：**Rust > C++ > C**。
- **零向后兼容**：升级采用卸载重装、从空数据开始；不写数据迁移、旧表/旧参数适配、proto `reserved` 或“未知值回退旧行为”，改接口直接改全部调用方，未知/非法值一律报错。已删机制（System/Sandbox、isolated、probe、内存降级等）不得恢复。
- **框架与 App 边界**：依赖单向由 App 指向框架；`framework/` 与 `runtime/` 零 App 耦合，10 个 `runtime/*` 域双向零依赖；共享容器契约归 `framework/container/`；普通软件走标准 rootfs/VFS/execve，不为单功能或测试程序加专用通道。
- **契约单源**：Schema 只定一处——Proto `contracts/proto/`，Parcel `contracts/parcel/`，AIDL `contracts/aidl/executor/`，P2P D-Bus `contracts/dbus/`，二进制 ABI `contracts/abi/`，`decorfs` `framework/decorfs/`，`supervisor.db` `framework/process/runtime/`，`SHC3` `runtime/executor/rust/`。
- **ASL / Rosetta 与通用命名**：内部框架/子系统/契约/guest/OCI 标签/CLI 统一 `asl`/`ASL`（`com.github.asl.*`、`libasl.<domain>[.<part>].so`、`dev.asl.*`、`x-asl-token`）；对外旗舰 App UI、分发产物（`rosetta-*.{apk,aab}`、`rosetta-webui`、`/__rosetta_fonts/`）与 Git 坐标保留 `Rosetta`/`rosetta`（详表见[总体架构](docs/architecture/overview.md#内部与对外命名边界)）。`bazel/` 规则与脚本一律项目无关通用命名。
- **安全与性能底线**：全部 Employee 共用普通 App UID；仅 `a64-exec-*` 执行线程装轻量 seccomp 拒绝表，成功才发布 TID，复用不叠加。性能结论须出真机并注明 debug/release 与多核（单核永久关 `platform/asl` 快路径，仅作诊断），分析遵循[性能测量方法](docs/testing/performance.md#优化分析的必需证据)；不做 TTY 降级；跑 baseline/容器期间不装 APK。
- **生产代码零测试路径侵入**：**严禁**生产代码探测 Host JVM / `mockable_android_jar`（禁 `SDK_INT == 0`、`>= minSdk`、`@SuppressLint("ObsoleteSdkInt")` 及生产-测试双路径），**严禁**保留 `*ForTest`/`*ForTesting`/`@VisibleForTesting`/`test*Factory`/非 `#[cfg(test)]` `*_host_test` 与手抄 `OsConstants` 数值常量（机械门禁见 `repo_layout_test` `M5_NO_HOST_TEST_PROD_INTRUSION`）。纯算法与状态机抽成零 `android.*` 类跑 Host JVM 单测；薄平台壳（`Looper`/`QueuedWork`/`PFD`/`Binder`/`ConnectivityManager`/`UsbManager`/`AndroidKeyStore`/`Os.*` 等）**严禁**注入假 lambda、provider 或镜像接口，统一入 `rosetta-androidTest.apk` 真机 `androidTest`；Host Native JVM 测试仅在 Host 与 Android 执行 100% 同一生产路径时允许，凡执行路径分叉或依赖 Android 机制的一律删除并迁移到 `rosetta-androidTest.apk`。

## 工程与文档纪律

- **代码与质量**：不做过度防御，能在构造/编译/发布期校验的不进热路径；函数 >80 行或文件 >600 行拆分；注释只写原因、不变量与外部契约；每个 `unsafe` 紧邻 `// SAFETY:`；编译与 Lint 警告须直接修复，禁 baseline 文件或大范围抑制清空告警，`#[expect]`/`@Suppress`/`//nolint` 写明原因。
- **ProcessContext**：Kotlin 进程级设施经 `ProcessContext.application` 与 Split 刷新方法取用，禁静态缓存 `Context` 或 `@SuppressLint("StaticFieldLeak")`，见 [framework/AGENTS.md](framework/AGENTS.md#processcontext-使用边界)。
- **构建与仓库卫生**：源码/语料拉取与交叉编译由 Bazel 声明式完成，禁在 `tests/device` 手写下载、拼编译器参数或调 `make`/`cmake`/`ar`/`docker`；生成物仅落 Bazel 输出树 / `.ide/` / `build/outputs/`，禁新建独立输出根；`tests/build/reports/` 与 `.tools/handoffs/` 仅存文本证据、指纹与压缩样本，禁拷构建目录/AVD/APK/可执行文件，实验后清 `/tmp`、临时 worktree 与冻结二进制；子模块只读，`MODULE.bazel.lock` 禁本机路径，全新 clone 连续两次构建通过且工作树干净。
- **测试与验收**：按风险写测试（护指令语义/协议格式/并发生命周期/跨语言布局），一种行为一例；改名/默认值/注释/文档/配置不补冗余测试，修 bug 仅在可复发且现测抓不住时加最小复现，不断言脆弱报错文案。**严禁**写零检错能力的重言式单测（传 `null`/空回调断言假 lambda 未被调用、断言假回调原样返回、测常量/默认值/`data class copy`、测已退化为透传的空壳函数）；无独立于平台 API 的非平凡逻辑时不建 `unit_tests_lib`，薄平台壳与 Android 绑定机制统一入 `rosetta-androidTest.apk` 真机 `androidTest`（红线见上）。ARM64 baseline 对标固定 release（255/259，三层零回退），x64 用 Box64/Box32 官方套件。
- **文档与 `docs/todo/`**：中文文档放 `docs/`，只描述现行设计、接口、性能与限制，单源不重复抄写，改动行为/接口/边界须同提交更新；`docs/todo/` 记录代理任务上下文（不拆分改写），仅在补测/实现完成（或放弃并在提交说明交代）后删除。

## 提交与验证命令卡

- 提交标题 `范围: 做了什么`（原因/改动/验证/范围），末尾附参与模型 `Co-Authored-By: <实际模型名> <邮箱>`；用 `git diff --cached --stat` 核对暂存；未经要求不推送；子模块提交用英文。

```sh
bazel test --build_tests_only //...                    # 统一质量门（7 语言单测/Lint/Qodana/ELF/APK/依赖/DAG）
bazel build //app:rosetta_debug //app:rosetta_release  # 产品出包（Debug / Release）
./gradlew help -Pbazel.ide.sync=true                   # Gradle IDE Sync（改目录/BUILD/版本/bridge 必跑）
bazel run --config=local //bazel/lint:format           # 全仓一键格式化（本机写工作区）
```
