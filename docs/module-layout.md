# 模块与接口命名

[review](architecture-review.md) · [删除清单](cleanup-files.md)

```mermaid
flowchart TB
    App["app · UI / 客户端"] --> P["processes · Kotlin/AIDL<br/>Supervisor / System / Sandbox"]
    P --> Core["core · Go / gVisor<br/>System 的 sentry / gofer"]
    P --> Shim["a64shim · Sandbox executor<br/>纯 Rust DBT"]
    P --> JNA["JNA/libc · Sandbox probe"]
    KSP["annotations / ksp<br/>两组 Service 组件"] --> P
```

| 修改范围 | 目标位置/类型 |
|---|---|
| Android 模块、namespace、Kotlin/AIDL package | processes / com.github.rosetta.processes |
| 两类管理器、启动参数、记录与公开返回值 | SystemManager/SystemLaunch/SystemId/SystemInfo；SandboxManager/SandboxLaunch/SandboxId/SandboxInfo |
| Go 角色 | core/pkg/system/sentry 与 core/pkg/system/gofer；对象名 Sentry/Gofer |
| Go 宿主接缝 | core/pkg/hosted/{host,proxy,control}；表达地址空间/宿主代理 |
| 统一资源管理 | core/assets：Resources 抽象、ResourceManager、私有 mobile/embed 后端与同源 files 资源；上层不直接引用具体后端 |
| 通用 native 缓存 | core/pkg/cache；生命周期所有者仍为 sentry |
| Go 导出引导 | core/bind/roles_android_arm64.go；gomobile 重新生成 |
| 子引用/快照 | GoferBinding、ExecutorBinding、ExecutorSnapshot；详见 [类型契约](aidl-types.md) |

整体更新 settings/Gradle 依赖、Manifest、KSP 生成组与 namespace、app/import、runsc 的 Supervisor 组件路径、AIDL/Parcelable、gomobile/UniFFI 引用、测试入口和脚本。清理旧构建输出后重新生成，不保留旧包壳、别名或桥接适配。

System 与 Sandbox 的 Service/角色实现都属于 processes 模块，边界由独立类型与管理链表达；不为每个角色再建 Android 模块。单类专用实现保持在该类内部。

产品术语统一 System、Sandbox、sentry、gofer、executor、probe。第三方上游的 worker 线程等术语保留原义；独立诊断工具不是产品进程模型，其入口同步后仍仅用于诊断，不加入角色集合。

设备侧runsc的systems/sandboxes命令分别读取两类管理快照；executor usage来自可信sentry，仅查询时取值。

构建专用 `ci/lint-rules` 模块注册 detekt 规则，不参与产品依赖；所有 `.kt` 一文件一顶层类型，私有实现嵌入所属类。检查入口见 [代码质量](code-quality.md)。
