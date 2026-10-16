# Mac runsc 与 Android 接入

[文档目录](../README.md) · [启动与控制接口](runsc-control.md) · [参数、stdio 与取消](runsc-stream.md)

**runsc 在 Mac 运行。workers 提供的 RunscEdgeProvider 位于 `:supervisor`，只通过公开 AIDL 管理容器；SupervisorService 是唯一 FGS。** content 只触发 gRPC 接入；随后 Provider 与 Mac 协商启动 FGS 和建立绑定，必要时重绑。

```mermaid
flowchart LR
    CLI["Mac runsc<br/>命令解析 / bundle / 本机 stdio"] -->|"content call：仅 attach 引导"| P
    CLI -->|"未连接时：am start-foreground-service"| S
    CLI <-->|"gRPC · adb reverse"| P
    subgraph Phone["Android · :supervisor"]
        P["workers：RunscEdgeProvider<br/>共享绑定 / CLI 会话"] -->|"公开 AIDL"| S["workers：SupervisorService<br/>唯一 FGS / 容器管理"]
    end
    UI["App UI"] -->|"同一公开 AIDL"| S
    S --> W["sentry / gofer / executor"]
```

| 层 | 负责什么 |
|---|---|
| Mac CLI | 标准命令解析、读取本机 bundle、adb 设备选择与反向隧道、gRPC 服务端、本机 stdin/stdout/stderr 和退出码 |
| workers 的 Provider | 先连接 gRPC，再协商启动 FGS 与绑定/重绑；会话通过公开 AIDL 执行 gRPC 命令 |
| Supervisor 管理层 | 现有通用管理 AIDL、容器与 Worker 生命周期；不解释 CLI、port/token 或 gRPC 消息 |

Provider、会话、命令适配和 stdio 都属于 workers 框架，不依赖 App 业务类、资源或示例配置。Provider 和 Supervisor 同进程，但仍只使用 `ISupervisor / IContainer / IExecSession`，不访问 Service、Coordinator、Room 或 Supervisor 的私有作用域。Provider 不加载 Go/Rust；普通程序走已有 rootfs 与 exec 路径。

## 一次命令

```mermaid
flowchart LR
    C["content attach<br/>一次唤起"] --> G["认证 gRPC"]
    G --> B["协商 FGS<br/>绑定 / 必要重绑"]
    B --> R["取得 ISupervisor Binder"]
    R --> Start["Start / stdio / Exit"]
```

Provider 连接 gRPC 不依赖 Supervisor 已运行。暖路径复用 Binder；冷路径通过 gRPC 请求 Mac 执行 shell am，再等待绑定。启动协商和错误处理集中在[握手与重绑](runsc-control.md)，不靠反复 content 查询推进。

Supervisor 的内部初始化沿用原管理调用的 readyGate 等待，不增加 AIDL 方法或进度查询。只使用原 Attach 双向流：新增三个启动协商消息，取得 Binder 后才发送唯一业务命令 Start，随后为既定输入/输出和终态。OCI 与 argv 仍走 PB，不放进 shell 引导参数。

## 命令与路径

公开命令保留现有标准子集：`run / exec / kill / state / delete / pause / resume / list`。就绪检查是接入内部逻辑，不增加 `runsc status`。`runsc workers` 删除；框架的 `ISupervisor.listWorkers()` 和进程池测试继续保留。

bundle 的 `config.json` 由 Mac 读取；OCI 中 rootfs、bind 源和 guest 路径仍按原契约解释，宿主文件路径指向 Android，CLI 不猜测或自动改写成本机路径。信号名和数值采用 **Linux ABI**，不使用 Darwin 的信号编号。CLI、runner 与被测产物同次发布，不保留设备版 CLI 或旧门铃入口。

## 模块边界

| 模块 | 职责 |
|---|---|
| `workers` 接入层 | Provider/manifest、会话/命令/stdio 类型；使用 workers 现有 grpc-okhttp 依赖；每个 Kotlin 文件一个同名类型 |
| `workers` 管理层 | 通用管理 AIDL；Supervisor 不解释 CLI 引导参数，接入与管理职责分开 |
| `proto` / `core/api` | 统一定义 Attach RPC、三个启动协商消息、业务命令和 stdio；Provider 引导直接使用 Bundle 键值 |
| `core/cmd/runsc` | 本机 CLI、启动请求的宿主动作、业务 Start 提交界限与专用隧道所有权 |
| 既有测试工具 | upstream runner、a64bench 调用本机 CLI，OCI 文件留本机；普通测试 ELF 与 rootfs 交付到设备 |
| 质量与文档 | `ci/checks/native-quality.sh` 同时检查宿主 CLI 与 Android 框架；接口、模块与验收说明保持一致 |

不新增 Service、FGS、模块、库或构建机制；不改 Gradle/CMake/KSP 的生成与产物接入，不改 Worker 角色、gVisor、systrap/LISAFS、DBT 或资源供给。

rootfs 和普通程序由调用方按[标准输入契约](../runtime/rootfs.md)提供。验证使用同一冻结产物，先做定点功能和完整 qualityCheck，再按仓库约定验收 baseline。

## 验证边界

同一 debug 产品 APK 已在 API26/API36 完成定点验证：

| 验证层 | 结果与边界 |
|---|---|
| 真实 AMS / 容器 | shell 冷启动、暖 Binder 复用、并发 CLI、exec/信号、Supervisor 进程死亡后的管理恢复通过 |
| 字节与退出码 | 空输入、17 字节、1MiB 二进制逐字节一致；stdout/stderr 分离，Exit=37 |
| 取消与回收 | 8MiB 输入背压时仍能取消；本次容器和 reverse 释放 |
| 绑定状态机 | 用产品 Provider 注入 SDK 回调，验证共享绑定、普通断连、死绑定重绑、迟到回调、拒绝与空 Binder |
| 启动 ACK 丢失 | 实际 gRPC 注入一次 ACK 丢失，两个系统均恢复：两条流，只发送一次业务 Start |
| 框架边界 | 预制普通 rootfs 正常执行；App/Supervisor 不加载 Go，不安装或覆盖程序 |

回调注入证明 Provider 的状态处理；真实冷启动和进程死亡验证 AMS 接入。API26 没有 SDK 的 onNullBinding 回调，该错误路径直接调用产品自身 override 验证。模拟器结果用于正确性，不能据此报告真机性能；定点结果不代替完整 baseline。产物与输入身份集中于[复现附录](../development/measurements.json)。
