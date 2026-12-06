# Rosetta 文档

Rosetta 在 Android 应用内运行 Linux 程序。第一次使用从运行指南开始；遇到不熟悉的缩写，可随时查看[术语表](guide/glossary.md)。

## 按目标阅读

| 你的目标 | 建议顺序 |
|---|---|
| 跑一个程序 | [运行容器](guide/running.md) → [常见问题](guide/troubleshooting.md) |
| 判断是否适合自己的软件 | [已知限制](architecture/overview.md#已知限制) → [x64 兼容层](x64/box64.md) → [验收结果](results/acceptance.md) |
| 理解工作原理 | [总体架构](architecture/overview.md) → [模块职责](architecture/modules.md) → 下方对应专题 |
| 修改项目 | [构建](development/building.md) → [参与开发](development/contributing.md) → [测试](testing/overview.md) |
| 了解性能 | [普通程序成本](results/shim.md) · [文件操作成本](results/filesystem.md)；复现方法见[性能测量](testing/performance.md) |

```mermaid
flowchart TB
    Start["guide：运行、排错、术语"] --> Design["architecture：谁负责什么"]
    Design --> Contract["专题：进程、接口、文件、执行、App 与图形"]
    Design --> Dev["development：构建、依赖与代码规范"]
    Dev --> Testing["testing：测试方法与验收契约"]
    Testing --> Results["results：已测数据与覆盖缺口"]
```

## 架构与运行基础

| 文档 | 回答的问题 |
|---|---|
| [总体架构](architecture/overview.md) | 程序怎样执行？有哪些限制？ |
| [模块职责](architecture/modules.md) | App、core、shim 如何分工？KSP 生成什么？ |
| [安全模型](architecture/security.md) | 共用应用 UID 有什么影响？seccomp 保护哪里？ |
| [rootfs 输入](runtime/rootfs.md) | 谁准备程序和根目录？ |
| [内核装配](runtime/kernel-capabilities.md) | 挂载、网络、cgroup 与终端怎样提供？ |
| [容器网络](runtime/network.md) | 容器怎样访问外网、解析域名、发布端口？ |
| [运行资源](runtime/assets.md) | APK assets 怎样进入 guest？ |
| [内存文件](runtime/memory.md) | memfd、代码内存怎样创建和释放？ |
| [NT 同步设备](runtime/ntsync.md) | `/dev/ntsync` 的等待与对象语义是什么？ |
| [checkpoint 与 restore](runtime/checkpoint.md) | 容器怎样保存成镜像并在新 sentry 里继续运行？ |

## 进程与接口

| 主题 | 文档 |
|---|---|
| Worker | [角色与 Factory](workers/roles.md) · [管理与身份](workers/management.md) · [生命周期](workers/lifecycle.md) · [空闲 executor 复用](workers/executor-pool.md) |
| 宿主命令行 `devtools` | [接入总览](ipc/runsc-grpc.md) · [启动与重绑](ipc/runsc-control.md) · [参数、stdio 与取消](ipc/runsc-stream.md) |
| 跨语言与 Binder | [Binder 接口](ipc/binder.md) · [Kotlin ↔ Go](ipc/native-bindings.md) · [Executor 引导](ipc/executor-bootstrap.md) · [共享内存字节流](ipc/shared-byte-stream.md) |
| Sentry ↔ executor | [执行端信号](ipc/executor-signals.md) · [执行端 D-Bus 控制](ipc/executor-control.md) · [映射 FD 协议](ipc/mapping-files.md) · [闲置 FD 缓存](ipc/mapping-cache.md) |

## 文件与数据

| 主题 | 文档 |
|---|---|
| 数据归属 | [应用数据目录里保存什么](storage/database.md) |
| decorfs 的行为 | [使用与能力](storage/decorfs/overview.md) · [所有权与权限](storage/decorfs/ownership.md) · [临时权限适配](storage/decorfs/dac.md) · [硬链接模拟](storage/decorfs/hardlinks.md) |
| decorfs 的内部 | [存储布局](storage/decorfs/layout.md) · [并发协调](storage/decorfs/concurrency.md) · [操作恢复](storage/decorfs/recovery.md) · [原生 VFS 实现](storage/decorfs/implementation.md) |

## 指令执行与兼容

| 主题 | 文档 |
|---|---|
| shim 入门 | [执行端概览](shim/overview.md) · [代码生成](shim/codegen.md) · [故障与中断恢复](shim/recovery.md) |
| shim 运行时 | [Hosted 执行](shim/hosted.md) · [取码与缓存](shim/cache.md) · [跳转表与代码一致性](shim/coherence.md) |
| x64 指令 | [前端概览](shim/x64/overview.md) · [内存与原子](shim/x64/memory.md) · [浮点](shim/x64/floating-point.md) · [整数](shim/x64/integer.md) · [向量](shim/x64/simd.md) · [控制流](shim/x64/control.md) |
| x64 程序与库 | [Box64 兼容层](x64/box64.md) · [xta64 跨 ISA 调用](x64/xta64.md) · [/dev/shim 执行接口](x64/execution-device.md) |
| gVisor 接入 | [分支与升级](gvisor/fork.md) · [systrap 副本](gvisor/systrap.md) · [Android 宿主兼容](gvisor/hostcompat.md) |
| Docker Engine 接入 | [容器引擎](engine/overview.md) · [moby、buildkit、platforms、sys 与 arcane 分支](engine/fork.md) |

## App 与图形

| 主题 | 文档 |
|---|---|
| App | [启动页与素材](design/splash-screen.md) |
| Linux 图形与媒体 | [总体架构](graphics/architecture.md) · [Wayland 协议与桌面](graphics/wayland.md) · [渲染栈（Vulkan / Zink / MobileGlues / EGL）](graphics/rendering.md) · [硬件视频解码（V4L2 / VA-API）](graphics/video.md) |

## 开发

| 主题 | 文档 |
|---|---|
| 构建 | [构建](development/building.md) · [第三方依赖](development/third-party.md) · [Protobuf 生成](development/protobuf.md) |
| 协作 | [参与开发](development/contributing.md) · [质量检查](development/quality.md) |

## 测试、验收与结果

| 主题 | 文档 |
|---|---|
| 测试方法 | [测试与工具索引](testing/overview.md) · [验收契约](testing/validation.md) · [性能测量](testing/performance.md) |
| 专项运行 | [gVisor 上游测试](testing/upstream-tests.md) · [Box64 官方测试](testing/x64-validation.md) · [ntsync 测试](testing/ntsync-validation.md) |
| 当前结果 | [验收结果](results/acceptance.md) · [普通程序成本](results/shim.md) · [文件操作成本](results/filesystem.md) · [winsys 真机性能](results/winsys.md) |

专题页说明当前契约，`development/` 与 `testing/` 说明如何操作，`results/` 只报告注明产物与条件的测量。`todo/` 记录进行中任务的上下文，写给代理。仓库协作规则见 [AGENTS.md](../AGENTS.md)。
