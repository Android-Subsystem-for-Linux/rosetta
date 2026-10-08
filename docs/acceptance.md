# 验收

[review 目录](architecture-review.md) · [执行](dbt-execution.md) · [一致性](dbt-consistency.md) · [优化](dbt-optimization.md) · [生命周期](process-lifecycle.md)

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
| Guest 身份 / 统一元数据 | 按 [完整 review](file-metadata-implementation.md)验证虚拟初始域、能力正/负例、stdio、子 namespace；宿主文件的 guest UID/GID/mode/ACL/xattr 由 Sentry 可选树外扩展统一访问 DB；LISAFS 保持上游；nil 扩展走原逻辑；tmpfs 不入 DB |
| 宿主上限 / 持久化 | [DB 元数据](file-metadata-design.md) 真正参与 VFS 权限判定；宿主真实 UID/GID/mode/ACL/xattr 前后相同；实际宿主拒绝仍拒绝；原子写入、别名、继承、重启/删除、Samba/fakeroot 等级的创建/删除/覆盖清理、DB 失败和普通 I/O 开销；外部绕行替换保留同类限制 |
| 外部配置资源 | [Go mobile assets / 同源 standalone embed](assets-layout.md) 分别供给 XML/文本配置；Go 无内联内容；APK 与 embed 来自同一 XML，Introspect 签名匹配；ResourceManager 隐藏后端，业务只依赖 Resources；两后端分别验证 Open/ReadFile 一致性；无宿主目录/内联 fallback |
| x64loader 供给 | [运行时 assets API 唯一输入](runtime-assets.md)；无宿主载荷副本/目录读取，独立 guest tmpfs 装载后只读、随 Kernel 释放；测试无自动文件绕行；不新增 x64 工作量 |
| 资源挂载点 / Box64 缓存 | guest sysfs 在挂载前准备 x64loader 节点；assets 文件树完整、原文件名、单点只读挂载；声明只读 sysfs 仍可初始化后保留只读；共享宿主空根并发启动不创建资源宿主目录。/var/cache/x64loader 无专用挂载：真实宿主写入、Kernel 退出保留、只读根拒绝、显式 OCI 挂载按原行为 |
| rootfs 直接访问 | 根挂载为 Gofer，无 overlay/COW/上层副本；宿主拒绝 chmod/写入时真实失败，无复制；真实数据可持久，独立 tmpfs 临时；只读根的挂载点/系统资源不依赖偷偷写根 |
| 进程与角色 | System/Sandbox 两套管理器、ID/Launch/角色集合/DAO；两张进程表与专用角色表；角色/归属/配置固定；错家族不可创建；旧表/包/服务/生成接口删除 |
| Supervisor Kotlin | 不加载 Go/a64shim/探测实现；Room/sqlite-framework 与 Go 共享库；空库创建和再次打开、FK/组件占用、失败事务/容量、once/晚订阅、认养/删除；测就绪时间、线程和PSS |
| 启动与降级 | Sandbox/probe 接收原 memfd/普通文件，固定 RW 共享映射写回；并发一次任务/等待者取消、完成后退出；maps 不含 a64shim/libgojni/执行绑定 |
| 普通文件残留 | O_TMPFILE 支持/不支持、SIGKILL 后锁释放与下次清理、失败 unlink/清理不继续创建；多 Sentry 与 Supervisor 共用 flock，不删除活跃创建、不扫描其他内容；匿名 FD/映射的最终引用释放 |
| stub 复用 | 同容器PID/引导次数减少，空闲上限1；旧映射/FD/JIT/返回提示/现场不泄漏；死亡不入池；idle仍占组件；Supervisor更替接续active/idle；sentry死亡全部回收；组件压力只退役idle；无Room/Binder复用热路径；PSS稳定 |
| 启动失败 | Binder 拒收但探测进程存活、死亡、超时、调用者退出、Supervisor 更替；无探测进程/FD/绑定遗留，不把未知失败缓存为降级 |
| executor 控制对象 | 一个路径、一个接口上同时提供 Tgkill、DeliverMappingFd、CacheUpdated；启动前完整注册、共用连接下信号/映射延迟；无独立配置对象或旧名别名 |
| 缓存配置 | 启动时调用 Ledger 获取完整账本，不依赖 Load，反向 CacheUpdated 只应用增量；迟到/重复、连续区间、失步再 Ledger、净变化合并与并发批次；配置无 FD/JSON、目录查询零 RPC |
| 缓存内容 FD | isolated 创建 → 原生 D-Bus Store → pending/disk Load；长度、空内容、范围、短读、取消和 64 轮 FD 所有权/泄漏检查 |
| 存储 | 并发、背压、恢复、原子发布、LRU；两个容器相同 group/key 不互相影响；同容器executor再启动命中，删除同名重建为空 |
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

性能阈值以 [优化目标](dbt-optimization.md) 为准。另测缓存后台并发、[普通文件后端](memory-files.md)块数/RSS/写回与最终回收、创建/停止/恢复尾部延迟。

```mermaid
flowchart LR
    Frozen["同一份已安装 arm64 产物"] --> All["255 个唯一 case<br/>600s 固定超时 / Jobs2"]
    All --> Count["至少 229 PASS"]
    All --> Regression["原 231 个通过项<br/>逐项零回退"]
    Count --> Report["报告失败集合、最慢 case 与性能变化"]
    Regression --> Report
```

新架构安装前必须完整卸载重装，从空数据开始；旧 x64loader 解包应用数据随卸载删除，不运行目录迁移或启动清理；不编号接口/格式、不做旧版迁移。记录实际安装 APK 与库指纹，不把别的构建结果冒充验收版本。ARM64/API26/4KiB及真机优先；模拟器不证明真机 cycles。x64 包括 Box64 工作量需另获明确授权。

Miri 仅用于适用的纯 Rust 边界；不能用它替代原生汇编、信号、AMS/isolated 验证。第三方源码只读研究，未授权不发布或推送第三方分支。

实施时先移除临时诊断代码和探针 APK，重新构建安装产品。记录 fork 取得空闲实例、新建进程、映射/失效、释放等阶段耗时，再复验 wait/sigstop；不以增加超时、跳过失败子项或不完整源代码替代正式结果。TTY 降级暂不做，保留实际失败；io_uring/nftables 保持关闭，MapFixed64 48TiB 按裁定暂不支持。
