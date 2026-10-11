# 缓存目录、身份与包格式

[文档目录](../../README.md) · [目标架构](architecture.md) · [并发与回收](concurrency.md)

**磁盘文件本身就是持久缓存，进程内准备区和包内块目录负责读取定位；不另建目录数据库或持久账本。**

## 目录

```text
<dataDir>/code_cache/a64shim/
└── <group 指纹>/
    ├── <包内容指纹>.cache
    └── .tmp.<PID>.<递增序号>
```

缓存根目录下只有 **group 这一层目录**。预取入口知道 group，一个 group 可以有多个不可变包；直接枚举该目录即可找到候选包，不必扫描全应用缓存。PID 只用于临时文件防重名，不参与正式缓存身份。

路径规则只在 Rust 定义，Kotlin 只提供 `Context.dataDir`。目录位于 App 的 `code_cache` 范围，对应 `Context.codeCacheDir`；应用或平台升级时系统会清理其中的文件。后台把文件消失视为 miss，并按需重建目录；已经读入的自有数据不受 unlink 影响。[Android codeCacheDir 契约](https://developer.android.com/reference/android/content/Context#getCodeCacheDir())

## 缓存身份

| 身份 | 用途 |
|---|---|
| group / 分组指纹 | 现有翻译器、执行 ABI、CPU 能力、窗口几何、源码页内容与长度共同决定的兼容身份 |
| 包内容指纹 | 完整编码包的内容身份；不同内容使用不同正式文件名 |
| 块入口 | 包内记录源码页偏移、入口契约、源码检查模式等，供进程内准备区选择候选块 |

不同 rootfs 的相同路径不能证明内容相同；沿用源码内容身份。兼容内容可以跨容器、跨进程、跨装载地址复用，导入时重定位到当前进程。容器 ID、WorkerId、PID、UID 和源 FD 数字不参与缓存身份。

翻译器指纹在构建时生成；源码页指纹随本地映射、改码和 ISB 失效撤销，不保存周期扫描快照。包内容指纹在后台编码后计算；保留现有导入校验，不逐字比较已保存的重复包。

## 缓存包

```mermaid
flowchart LR
    Pack["一个不可变缓存包"] --> Index["块记录<br/>页内偏移 / 入口契约"]
    Pack --> Code["机器码 / 源码"]
    Pack --> Reloc["重定位 / 出口 / 链接契约"]
    Pack --> Fault["故障回译信息"]
    Pack --> Decode["读入并解码为 Rust 自有数据"]
    Decode --> Rebase["按本进程地址重定位"]
    Rebase --> Publish["原 W^X / I-cache 发布"]
```

沿用现有多块包与 Rust 编解码，每包最多 64 块 / 1MiB。入口归一化，导入后填入当前进程地址；指令字四字节存储、不压缩。故障寄存器位置只存差异，载入时还原完整 31 项表。包不包含本进程堆指针，不直接执行磁盘文件内容。

保存由后台合批，不能把每条指令或每个小块变成独立落盘。读取只访问目标 group，逐包读入并解码；缓存不提供全目录强一致快照。准备区和队列的预算见[并发与回收](concurrency.md#后台预算)。

新部署卸载重装，不做格式迁移、旧目录适配或兼容读取。这里保存的是派生翻译结果，不复制 APK assets 原始资源，也不改变 `/var/cache/x64loader` 的普通 guest rootfs 语义。
