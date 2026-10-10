# 缓存目录与映射关联的同步边界

[文档目录](../README.md) · [总 review](../architecture/overview.md#sigstop--unix-datagram-优化-review) · [实施范围](../development/slow-cases.md#具体修改范围)

**缓存目录与映射关联分别实现，不引入统一泛型状态机或公共资源注册框架。复用现有 D-Bus 连接、明确类型的方法与标准 FD 所有权方式。**

## 两条独立同步链

```mermaid
flowchart TB
    Cache["Sentry 缓存目录"] --> Feed["缓存 Feed<br/>共享全量快照 / 稀疏净变化"]
    Files["Sentry hosted 映射来源"] --> Bindings["文件关联表<br/>首次 / 访问能力升级 / 回收"]
    Feed --> Bus["同一 D-Bus 连接<br/>同一 ExecutorControl 对象"]
    Bindings --> Bus
    Bus --> C["CachesUpdated<br/>本地缓存目录"]
    Bus --> F["FilesUpdated<br/>本地文件关联 / 已交付 FD"]
    C --> Read["缓存查询：本地内存<br/>不可用时本地翻译"]
    F --> Map["映射：先确认依赖<br/>再执行原 mmap"]
```

| 项目 | 缓存目录 | 映射关联 |
|---|---|---|
| 权威状态 | Sentry Store 的 group/key/length 与可用状态 | hosted 已接纳的映射来源、实际交付引用及使用量 |
| 初始化 | executor 调用 Ledger 获取全量 | 原 attach 的引导关联，后续来源按需登记 |
| 更新 | 后台 CachesUpdated，合并触及 key 的变化 | 原 syscallThreadMu 下 FilesUpdated，同步确认 |
| FD | 目录没有 FD；内容由 Load/Store 按需交付 | 首次或访问能力不足时交付，后续复用 |
| 失步 | 重新 Ledger，暂按 miss，本地翻译继续 | 不提交依赖未知关联的 mmap，沿原控制链报错 |
| 重试 | 允许重发同一不可变增量 | 结果不明关闭原控制连接，不猜测是否接管 |
| 回收 | 删除目录项不撤销已取得内容 | 活跃映射保留；simplelru 闲置索引、Release、断连回收 |

两者确实都需要序号和原子提交，但缓存的基线、后台合并与失步恢复不适用于同步映射。文件更新的 FD 接管、访问模式和映射引用也不进入缓存 Feed。各自的少量序号判断留在业务类型内，不为消除几行代码增加抽象层。

## 共同约定

- Sentry 为各自状态的权威来源；executor 使用已确认的本地副本。缓存序号与文件序号独立。
- 每批内容发送后保持不变；接收先准备资源，再一次提交状态和序号。重复批次不能重复接管 FD，失败不能留下半批状态。
- Tgkill、CachesUpdated、FilesUpdated 使用同一对象，分别持有自己的业务锁；没有万能 Update 方法、共享大锁或统一业务队列。
- 共用连接仍有传输竞争，需要实际测量。文件冷路径不等待缓存的目录锁、后台落盘或重试计时器。
- gVisor 的文件源、原 systrap 消息和 LISAFS 协议保持现有实现；没有 FD 表扫描、内核通知或逐页身份查询。

## FD 所有权

| 业务 | 持有方式 |
|---|---|
| 缓存 pending 内容 | 复用已有 payload.acquire/release；Load 回复持有内容引用直到实际发送完成，消除额外临时 dup |
| 正式缓存内容 | 按需打开原文件；LoadResult 发送完成后关闭自己的引用 |
| 映射交付 | 冷路径 dup 固定当前借用 FD，持有到 FilesUpdated 确认或失败关闭；不长期保留 Sentry 额外 dup |
| executor 映射 | 标准 OwnedFd / Arc；关联表与现有映射共享已收到的引用，不为入表再 dup |
| 取消 / 部分失败 | 各业务通过自己的请求或批次所有者释放；复用标准析构，不手写 Rust 引用计数 |

不新增 core/pkg/replica、core/pkg/fdref 或 runtime::{replica,resources}。缓存内容不登记成映射资源；映射 FD 不进入磁盘缓存目录、磁盘缓存淘汰器或数据库。

## 具体设计

[映射来源、权限升级、参数及回收](mapping-files.md)；[缓存全量与增量](../storage/cache/ledger.md)；[缓存 FD](../storage/cache/fd.md)。[实施页](../development/slow-cases.md)列出修改、清理、验证和停止点；批准前不实施或运行 baseline。
