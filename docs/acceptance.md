# 验收

[review 目录](cache-redesign-review.md) · [DBT](dbt-execution.md) · [生命周期](worker-lifecycle.md)

**目标链路完成后冻结实际安装产物，统一差分、性能和 baseline 验收；不做 72 小时稳定性验证。**

```mermaid
flowchart TB
    Review["用户 review"] --> Probe["FD / 启动 / 存储探针"]
    Probe --> Product["真实 OCI 与生命周期"]
    Product --> Diff["arm64 差分 / 适用 Miri"]
    Diff --> Perf["性能归因与资源成本"]
    Perf --> Freeze["冻结实际安装产物"]
    Freeze --> Baseline["全部 255 baseline"]
```

| 验证领域 | 必须覆盖 |
|---|---|
| 身份与能力 | 启动记录权威且不可重设；无自注册；Sandbox 不能取得管理 Binder、自报 UID/PID 导致误授权或误杀；认养只接续可信引用 |
| 固定 system 角色 | sentry/gofer 的初始化与重连分开，不换角色或归属；GPU 保持独立角色扩展，不提前暴露通用接口 |
| Supervisor Kotlin | 全路径不加载 libgojni；Room + sqlite-framework 与 Go 共享库、状态冲突、身份/容量、once/晚订阅、认养与删除；测就绪时间、线程、私有内存和总 PSS |
| 启动与降级 | 独立 isolated Service 接收 memfd/普通文件、RW 共享映射与写回；并发只探测一次、完成后退出、后续容器不重建探测进程；Probe 仅 JNA/libc，不加载 a64shim/Go/UniFFI 绑定 |
| 启动失败 | Binder 拒收但探测进程存活、死亡、超时、调用者退出、Supervisor 更替；无探测进程/FD/绑定遗留，不把未知失败缓存为降级 |
| 缓存 FD | isolated 创建 → 原生 D-Bus Publish → pending/disk Fetch；长度、空内容、范围、短读、取消和 64 轮 FD 所有权/泄漏检查 |
| 存储 | 并发、背压、恢复、原子发布、LRU；两个容器相同 group/key 不互相影响；同容器重启命中，删除同名重建为空 |
| 产品路径 | 新旧系统真实 OCI 启动、fork、tmpfs writev、共享 futex、线程迁移、暂停/恢复、认养、停止/删除 |
| DBT | 完整现场、ART/Go/信号共存、PIC/重定位、独占语义、HWCAP；局部改码、别名、ISB、异常回译、I-cache、W^X、安全轮询和回收 |

逐项核对 systrap 差分、非目标路径删除、协议/schema/ABI；独立探针不能代替真实产品路径。

```mermaid
flowchart TB
    Work["同机器、同工作量"] --> Native["native"]
    Work --> DBT["a64shim / DBT"]
    Work --> Stalker["Frida Stalker"]
    Work --> Mambo["MAMBO"]
    Native --> Compare["分别报告六类性能"]
    DBT --> Compare
    Stalker --> Compare
    Mambo --> Compare
```

| 六类负载 | 关注点 |
|---|---|
| 计算 | 热链、寄存器存取 |
| 规整访存 | 基址复用、硬件寻址 |
| 指针追逐 | 缓存缺失与依赖链 |
| 动态分支 | 间接出口 / callret |
| 冷译 / 装载 | 缓存导入是否有净收益 |
| syscall | Go/gVisor 与宿主边界 |

简单热态计算/规整访存初始目标 ≤1.15× native；cache off/on 稳态差异目标 ≤3%。不能承诺所有程序近原生。另测缓存后台并发、普通文件块数/RSS/写回、创建/停止/恢复尾部延迟。

```mermaid
flowchart LR
    Frozen["同一份已安装 arm64 产物"] --> All["255 个唯一 case<br/>600s 固定超时 / Jobs2"]
    All --> Count["至少 229 PASS"]
    All --> Regression["原 231 个通过项<br/>逐项零回退"]
    Count --> Report["报告失败集合、最慢 case 与性能变化"]
    Regression --> Report
```

安装完整卸载重装，从空数据开始；不编号接口/格式、不做旧版迁移。记录实际安装 APK 与库指纹，不把别的构建结果冒充验收版本。ARM64/API26/4KiB及真机优先；模拟器不证明真机 cycles。x64 包括 Box64 工作量需另获明确授权。

Miri 仅用于适用的纯 Rust 边界；不能用它替代原生汇编、信号、AMS/isolated 验证。第三方源码只读研究，未授权不发布或推送第三方分支。
