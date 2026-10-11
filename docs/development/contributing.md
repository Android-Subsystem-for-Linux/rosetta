# 参与开发

[文档目录](../README.md) · [构建](building.md) · [质量检查](quality.md)

## 工作流程

1. 先读 [总体架构](../architecture/overview.md) 与相关专题,确认改动不越过既定边界(gVisor 最小修改、systrap 协议不变、进程模型由 Android 管理)。
2. 涉及架构、协议、构建链或依赖结构的改动,先写清楚方案:改哪些模块和文件、为什么必须改、影响与最小做法,取得维护者同意后再实施。
3. 实现过程中用编译、单元测试和定点设备测试验证;完整 baseline 在一组改动全部完成后统一运行。
4. 提交前运行 `./gradlew qualityCheck --warning-mode fail`,并对照 baseline 确认没有回退。

## 提交

- 一个提交一个主题。顺带发现的问题单独提交,不混进无关改动。
- 提交标题用 `范围: 做了什么`,例如 `a64shim: 编译器指纹递归计入源码子目录`。范围取模块名:`a64shim`、`core`、`workers`、`app`、`build`、`tests`、`docs`、`tools`。
- 说明写清楚:为什么改、改了什么、怎么验证的、修改范围(逐项列出文件或目录)。不用笼统标题掩盖额外改动。
- 只暂存本次要提交的文件,提交前用 `git diff --cached --stat` 核对。
- gVisor 子模块里的提交使用英文、遵循上游风格,见 [gVisor 分支](../gvisor/fork.md)。

## 代码约定

| 语言 | 约定 |
|---|---|
| Kotlin | 每个 `.kt` 文件只有一个同名顶层类型;只服务一个类的实现留在类内。管理链、DAO、事务与等待使用挂起函数和协程 Mutex;`runBlocking` 只用在同步 Binder/gomobile/测试入口。协程超时使用 `kotlin.time.Duration` |
| Go | 沿用 gVisor 的风格;树外代码不修改 gVisor 包的内部状态 |
| Rust | `isa`、`translate` 禁止 unsafe;原生效果集中在 `arena::mem`、`abi::shm`、`runtime::{asm,signal,sys}`。注释用中文 |
| 生成代码 | 不手改;改 schema 或生成器后重新生成 |

警告当作错误处理,不用 baseline 文件或大范围抑制来清空质量问题;确需局部例外时就地写明原因。

## 测试

| 层次 | 内容 |
|---|---|
| 单元测试 | Rust:`cargo test -p a64shim --features probe`(宿主,覆盖 isa/translate/arena)与 `ci/checks/rust-device-tests.sh <设备>`(runtime 模块只在 Android 上编译);Kotlin:`./gradlew :workers:testDebugUnitTest`(已含在 qualityCheck 里);Go:`GO_TEST_ROOT=1 ci/checks/go-device-tests.sh <userdebug 设备>`,大部分包依赖 linux/android 的 gVisor 代码,只能交叉编译后在设备上运行 |
| 设备探针 | `a64shim/probes` 的执行级探针:翻译后在真机或模拟器上执行,核对完整寄存器与内存 |
| 上游 syscall 测试 | 256 个 gVisor 原版测试目标,见 [上游测试接入](upstream-tests.md) |
| 性能 | a64bench 原生/容器对照,见 [DBT 性能](../dbt/performance.md) |

DBT 热路径的改动必须有能逐条检查翻译结果并实际执行的探针,只看反汇编不够。模拟器结果只说明正确性,性能结论要在真机上得出。

## 许可证

提交的代码以 [GPL-3.0](../../LICENSE) 发布。从 gVisor 等上游复制的文件保留原版权头;不要引入与 GPL-3.0 不兼容的依赖(例如仅 GPL-2.0 的代码)。

## 部署

版本之间不做数据迁移。升级时卸载重装,从空数据开始。
