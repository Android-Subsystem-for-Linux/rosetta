# Box64 官方测试

[验收契约](validation.md) · [已知能力边界](../dbt/box64-assets.md#透明性的范围) · [x64 性能](../dbt/x64-performance.md)

**x64 用 Box64 官方测试集验收；该集合尚未运行，目前没有正式通过成绩。gVisor x64 只保留主动诊断能力。**

```mermaid
flowchart TB
    A["ARM64 验收"] --> G["gVisor 原版 256 项<br/>同产物零回退"]
    X["x64 验收"] --> T["对应成品版本的<br/>Box64 官方测试集"]
    T --> P["现有 binfmt / assets API<br/>Sentry / a64shim"]
    P --> R["原退出码 + 原参考输出<br/>完整测试清单"]
    D["主动诊断"] -.-> V["gVisor x64 runner<br/>不纳入默认队列和验收门槛"]
```

## 跑什么、怎样算通过

采用与[当前 Box64 成品](../dbt/box64-assets.md)对应的上游清单，参数以 [CMakeLists.txt](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/CMakeLists.txt#L1587) 为准，判定遵循 [runTest.cmake](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/runTest.cmake)。

| 项目 | 契约 |
|---|---|
| 变体 | 产品是 Linux ARM64/glibc Box64，选上游非 Android 的 x64 分支；不因宿主是 Android 而换成 bionic 的 `_android` 测试件 |
| 集合 | 34 项：32 个启用的编号测试、xsave_xrstor、mmx；test14/AppImage 是上游已注释项，BOX32 未接入 |
| 覆盖 | 启动与 syscall、参数、整数/浮点/SIMD、线程/TLS、fork、信号/longjmp、上下文、装载、锁、页边界 |
| 输入 | 原 ELF、测试库及参考文本；不改测试体、输出或按失败删项 |
| 参数 | 保留原参数与各项 FASTROUND、FASTNAN、SYNC_ROUNDING、AVX、X87DOUBLE 等设置；库路径映射到测试输入目录 |
| 判定 | BOX64_LOG=0、BOX64_NOBANNER=1；退出码为 0，stdout 按上游规则与参考文件一致；stderr 独立保存 |
| 执行链 | 同一冻结 APK、runsc、Box64 与输入，经现有 binfmt 和 a64shim 实际执行；运行资源只来自 APK assets API |

运行测试不需要恢复 Box64 源码构建、子模块或 fork。原生 DBT 探针、性能跑分和 ARM64 baseline 均不能折算为这 34 项通过。

## 失败归谁处理

| 情况 | 处理 |
|---|---|
| 本系统改变了同一 Box64 的正常 ARM64 Linux 行为 | 修复本系统 |
| 当前 Box64 成品自身存在缺口 | 记录边界，不维护补丁或 fork |
| 尚未定位 | 保留失败，不能直接归给 Box64，也不能计为通过 |

归因需要源码、实际执行证据，必要时加同版本 ARM64 Linux 对照。已有 gVisor x64 的 186/256 结果及逐项事实放在[诊断矩阵](x64-failures.md)，不作为验收积压；主动运行入口见[上游 runner](upstream-tests.md#x86_64-诊断)。
