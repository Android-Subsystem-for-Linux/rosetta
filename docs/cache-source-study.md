# 设计依据

[缓存](cache-storage.md) · [执行](dbt-execution.md) · [一致性](dbt-consistency.md) · [优化](dbt-optimization.md) · [验收](acceptance.md)

| 参考源码 | 目标采用的原则 |
|---|---|
| [Box64 dynablock](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/dynablock.c) | 普通页保护、需要时局部复核、范围失效；正确性对标默认机制 |
| [Box64 DynaCache](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/tools/dynacache.c) | 多块物理包、语义重定位、兼容指纹、按装载收益接纳、有界后台回收 |
| [DiskLruCache](https://github.com/JakeWharton/DiskLruCache/blob/3e016356cfc7e5f9644a7a732fe0223e9742e024/src/main/java/com/jakewharton/disklrucache/DiskLruCache.java) | 不可变 Snapshot、完成后发布、LRU 生命周期；不复制全局大锁 |
| [Frida Gum](https://github.com/frida/frida-gum/tree/344b451d417d55fc6b4a6c490ce625cb68fcd38f) | 减少慢入口、间接出口和不必要现场存取；不照搬上下文与信任状态机 |
| [MAMBO](https://github.com/beehive-lab/mambo/tree/dcdf19a751092c18cccc1e31fea684dfc599c8b8) | 比较 A64 命中路径的指令和依赖链，保留 task/context 与完整现场 |
| a64dbt 只读参考 | 循环复用已算基址、批量 arena 发布、间接出口与 SP/偏移吸收；独立核对正确性 |

固定源码定位由 [sources.json](../.tools/research/cache-review-20261006/sources.json) 和 [a64dbt 只读清单](../.tools/research/cache-review-20261006/a64dbt-readonly.json) 提供；原型成绩不能代替 Android 产品验收。

元数据共享 rosetta.db，分片索引与锁外 I/O 提供并发，SQLite 仍是单写者。[WAL](https://www.sqlite.org/wal.html) 与 [同步策略](https://www.sqlite.org/pragma.html#pragma_synchronous) 定义存储边界；不自建 journal、逐次热命中日志或全量 checkpoint。

性能按计算、规整访存、指针追逐、动态分支、冷译/装载、syscall 六类对比 native/Stalker/MAMBO。简单热核的近原生目标不扩展为所有程序承诺；Box64 的 x64 工作量需明确授权。
