# 缓存数据库、身份与包格式

[文档目录](../../README.md) · [架构](architecture.md) · [并发与回收](concurrency.md)

**一个 App 安装共享一个 `cache.db`；翻译结果直接存为 BLOB，按源码和编译条件查询。数据库不引用外部缓存文件。**

## 位置与 schema

```text
<dataDir>/databases/
├── supervisor.db
├── filesystem.db
├── cache.db
├── cache.db-wal
└── cache.db-shm
```

Rust 根据 Kotlin 提供的 dataDir 拼出路径。cache.db 与其他数据库同目录，现有 Android 备份和设备迁移规则排除整个 database 域。它不属于 code_cache，系统缓存清理不回收它；应用自己管理配额。清除应用数据或卸载会删除它，正常升级后残留的旧编译结果仍计入同一个预算。

| 表或索引 | 内容与用途 |
|---|---|
| packages | 普通 rowid 表，保存 group 指纹、包内容指纹、完整 payload、字节数、后台访问时间 |
| `(group_key, content_key)` 唯一索引 | 目标 group 的有序查询和重复包判定 |
| eviction | `(touched, id)` 索引，直接选择最旧候选，不读取全库 BLOB |
| usage | 单行总字节数和总包数，由插入/删除触发器在同一事务维护 |

schema 版本只接受当前版本；空库创建，不迁移、不兼容读取、不扫描旧目录。数据库结构错误返回缓存错误，不在其他进程可能持有连接时删除或同名重建数据库。

## 缓存身份

| 身份 | 用途 |
|---|---|
| group / 分组指纹 | 翻译器、执行 ABI、CPU 能力、窗口几何、源码页内容与长度的兼容身份 |
| 包内容指纹 | 完整编码 BLOB 的内容身份；同 group、同内容只保存一份 |
| 块入口 | 包内源码页偏移、入口契约、源码检查模式等，供准备区选择候选 |

group 和包内容使用现有 128 位内容指纹。源码相同且编译条件兼容的内容可跨容器、跨进程、跨装载地址复用；rootfs 路径、容器 ID、WorkerId、PID、UID 和源 FD 不作为身份。翻译器指纹由构建生成，导入前仍核对内容及全部源码依赖。

## 缓存包

```mermaid
flowchart LR
    Pack["不可变 BLOB 缓存包"] --> Index["块记录<br/>页内偏移 / 入口契约"]
    Pack --> Code["机器码 / 源码"]
    Pack --> Reloc["重定位 / 出口 / 链接契约"]
    Pack --> Fault["故障回译信息"]
    Pack --> Decode["读入自有 Vec，结束查询后解码"]
    Decode --> Rebase["重定位到当前进程"]
    Rebase --> Publish["原 W^X / I-cache 发布"]
```

沿用多块包和 Rust 编解码，每包最多 64 块 / 1MiB。入口归一化，导入后填入当前地址；指令字四字节存储、不压缩。故障寄存器位置只存差异，载入时还原完整 31 项表。数据库内容不直接映射为执行代码。

后台最多合并 64 个命令，再把不同 group 的编码包放进一个写事务；持久批次额外限制为 64 包 / 4MiB。读取按 group 索引每页取 32 个包键，跳过已加载包，逐包有界复制；不会一次把整个 group 的 BLOB 都读入内存。[预算与失败语义](concurrency.md)

这里保存派生翻译结果，不复制 APK assets 原始资源，不改变普通 guest rootfs 的文件操作语义。
