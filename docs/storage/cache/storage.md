# 缓存内容、索引与回收

[文档目录](../../README.md)

**内容存文件，目录与 LRU 元数据存共享 rosetta.db；按容器隔离。**

```mermaid
flowchart TB
    A["容器 A 的 sentry / executor"] --> AF["native-cache / 容器 A 指纹"]
    B["容器 B 的 sentry / executor"] --> BF["native-cache / 容器 B 指纹"]
    AF --> DB[("同一个 rosetta.db<br/>主键：container_id / group_key / object_key")]
    BF --> DB
    Sup["Supervisor Kotlin / Room 管理表"] --> DB
    Meta["sentry 文件元数据扩展<br/>file_inodes / file_xattrs"] --> DB
```

容器分区由 sentry 的固定启动归属决定，缓存 RPC 不提供选择或重定义分区的方法。同容器的 executor 共享，未删除期间保留；新 executor 与 Supervisor 重连继续命中；不同容器不查询、合并、覆盖或共用内容。这是业务分区，不提供同 UID native 逃逸后的隔离保证；共享数据库不代表正常接口共享缓存内容，删除顺序见 [生命周期](../../workers/lifecycle.md)。

```text
内容：<app.cacheDir>/native-cache/<容器ID指纹>/<分组指纹>/<包指纹>.cache
目录：<app.dataDir>/databases/rosetta.db → native_cache_objects
```

| 身份 | 用途 |
|---|---|
| 容器 ID 指纹 | 从可信容器 ID 计算，区分目录 |
| group / 分组指纹 | 翻译器与 ABI、CPU 能力、窗口几何、源码页指纹；归类可复用的包 |
| key / 包指纹 | 完整包内容的固定长度身份；内容改变则换 key，不覆盖 |

指纹只在准备/发布时计算。翻译器指纹在构建时生成；页指纹随本地映射/改码/ISB 失效撤销，不保存扫描快照。表和目录不编号，新部署卸载重装，从空库开始。

| native_cache_objects 列 | 类型 | 内容 |
|---|---|---|
| container_id | TEXT NOT NULL | 可信初始化绑定的容器 ID |
| group_key | TEXT NOT NULL | 分组身份 |
| object_key | TEXT NOT NULL | 包内容身份 |
| relative_path | TEXT NOT NULL | 正式文件相对路径 |
| byte_size | INTEGER NOT NULL，≥0 | 包的逻辑字节数 |
| last_access_ms | INTEGER NOT NULL | 后台合并的访问时间 |

联合主键 `(container_id, group_key, object_key)`；索引 `(container_id, last_access_ms)` 与全应用 `last_access_ms`。表不存内容、FD、原生堆指针；不对容器管理表设置级联删除。

```mermaid
flowchart TB
    Load["并发 Load"] --> RLock["16 份索引：短读锁取得内容引用"]
    RLock --> IO["锁外 open / pread / 传 FD"]
    Store["Store 接管不可变 FD"] --> WLock["分片短写锁登记"]
    WLock --> Reply["立即回复可见"]
    WLock -.后台.-> Write["锁外写完整唯一临时文件"]
    Write --> Rename["RENAME_NOREPLACE 原子发布"]
    Rename --> Tx["共享 DB 短事务登记"]
```

每个物理包可含多个完整翻译块：机器码、源码、重定位、链接契约、故障回译信息。入口归一化，导入后填入当前进程地址；指令字四字节存储、不压缩。故障寄存器位置只存差异，载入时还原完整 31 项表。包不含当前进程指针，服务不解释 DBT 内容。

```mermaid
flowchart TB
    Budget["超过全应用预算"] --> Claim["BEGIN IMMEDIATE<br/>核对总量、选最旧包<br/>认领并删记录，最多 64 包"]
    Claim --> Commit["提交事务"]
    Commit --> Unlink["锁外 unlink 文件"]
    Unlink --> Target["回收到预算 80%"]
```

各 sentry 独立连接：WAL/NORMAL、50ms busy timeout、最多一个连接。SQLite 仍是单写者；访问时间合并更新，锁忙延后，事务内不做文件 I/O，不占 Supervisor 的 Room 连接池，不经 Binder 转发。共享 schema/表所有权见 [Room 设计](../database.md)。数据库日志整理在后台，不自建 journal 或全量 JSON checkpoint。

| 初始预算 | 字节 / 条数 |
|---|---|
| executor 已准备内容 | 32MiB / 4096 块 |
| sentry 待落盘内容 | 32MiB / 4096 包 |
| 全应用正式磁盘缓存 | 256MiB / 16384 包 |

队列满返回 Busy；磁盘失败返回 Unavailable 或后台丢弃，不阻塞 guest。Store 不承诺每次掉电持久。文件先发布再登记；淘汰先删记录再 unlink；孤立文件后台清理，缺文件记录按 miss，缓存表/查询不可用则缓存Unavailable，本地翻译继续；不重建或删除管理/文件元数据表。进程管理数据库不可用按管理失败处理，不伪造容器状态。已取得的不可变内容引用保持可读。

## 设计依据

| 参考源码 | 目标采用的原则 |
|---|---|
| [Box64 dynablock](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/dynablock.c) | 普通页保护、需要时局部复核、范围失效；正确性对标默认机制 |
| [Box64 DynaCache](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/tools/dynacache.c) | 多块物理包、语义重定位、兼容指纹、按装载收益接纳、有界后台回收 |
| [DiskLruCache](https://github.com/JakeWharton/DiskLruCache/blob/3e016356cfc7e5f9644a7a732fe0223e9742e024/src/main/java/com/jakewharton/disklrucache/DiskLruCache.java) | 不可变 Snapshot、完成后发布、LRU 生命周期；不复制全局大锁 |
| [Frida Gum](https://github.com/frida/frida-gum/tree/344b451d417d55fc6b4a6c490ce625cb68fcd38f) | 减少慢入口、间接出口和不必要现场存取；不照搬上下文与信任状态机 |
| [MAMBO](https://github.com/beehive-lab/mambo/tree/dcdf19a751092c18cccc1e31fea684dfc599c8b8) | 比较 A64 命中路径的指令和依赖链，保留 task/context 与完整现场 |
| a64dbt 只读参考 | 循环复用已算基址、批量 arena 发布、间接出口与 SP/偏移吸收；独立核对正确性 |

固定源码定位由 [sources.json](../../../.tools/research/cache-review-20261006/sources.json) 和 [a64dbt 只读清单](../../../.tools/research/cache-review-20261006/a64dbt-readonly.json) 提供；原型成绩不能代替 Android 产品验收。

缓存目录与映射关联按[业务边界](../../ipc/replication.md)独立实现，数据库表、磁盘格式与LRU存储策略不改变。pending内容复用已有payload引用，目录保持无FD的元数据；同修订全量快照共享、变化记录只覆盖触及key。不引入公共状态机或资源注册表。
