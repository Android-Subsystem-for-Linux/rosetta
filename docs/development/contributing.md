# 参与开发

[文档目录](../README.md) · [构建](building.md) · [质量检查](quality.md) · [测试](../testing/overview.md) · [术语表](../guide/glossary.md)

提交、范围与代码规则只在 [AGENTS.md](../../AGENTS.md) 维护；本页只给出工作流程。

工作从确认边界开始，提交前完成相关验证。

```mermaid
flowchart LR
    S["确认范围与职责"] --> D["必要的方案评审"]
    D --> I["实现并更新对应文档"]
    I --> V["定点验证与完整验收"]
    V --> Q["bazel test 与暂存审查"]
    Q --> C["按主题提交"]
```

1. 先读[总体架构](../architecture/overview.md)与相关专题，确认改动不越过既定边界（gVisor 最小修改、systrap 协议不变、进程模型由 Android 管理）。
2. 涉及架构、协议、构建链或依赖结构的改动，先写清方案：改哪些模块和文件、为什么必须改、影响与最小做法，取得维护者同意后再实施。未经过 fork 的 C/C++ 库优先经[第三方依赖](third-party.md)的 `MODULE.bazel` 固定归档与 `bazel/overlays/` 集成；需要打补丁或完整源码树的上游项目挂 `3rdparty/` 子模块，需要补丁时先在组织下 fork。
3. 实现过程中用编译、单元测试和定点设备测试验证（[测试](../testing/overview.md)）；完整 baseline 在一组改动全部完成后统一运行。
4. 提交前运行 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release`，按 [AGENTS.md](../../AGENTS.md#2-提交) 的提交规则核对暂存内容。

提交的代码以 [GPL-3.0](../../LICENSE) 发布。从 gVisor 等上游复制的文件保留原版权头；不引入与 GPL-3.0 不兼容的依赖（例如仅 GPL-2.0 的代码）。版本之间不做数据迁移，升级时卸载重装、从空数据开始。
