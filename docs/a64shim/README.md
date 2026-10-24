# 旧执行端 a64shim

旧执行端文档，产品切换到 shim 并验收后与 a64shim/ 模块一起删除。切换状态见[总体架构](../architecture/overview.md#执行端)。

本目录按原样保留，只修正了失效链接；其中的结果属于各自历史产物，不代表 shim。

| 文档 | 内容 |
|---|---|
| [执行模型](execution.md) | 地址、TLS、syscall 与完整现场 |
| [块翻译](translation.md) | 寻址、寄存器、出口、指令覆盖 |
| [控制流区域](control-flow.md) | 有界内联、稳定目标、热函数入口 |
| [采样生命周期](sampling.md) | 稳定索引、64 次统计、页与预算 |
| [返回续点](returns.md) | 私有返回栈、匹配与通用回退 |
| [源码一致性](consistency.md) | 保护、失效、版本替换与发布 |
| [Box64 JIT 页恢复](box64-jit.md) | a64shim 对 Box64 生成代码的写保护恢复 |
| [正确性与性能限制](limitations.md) | 已知缺陷与边界 |
| [共享缓存](cache/architecture.md) | [存储与包](cache/storage.md) · [并发与回收](cache/concurrency.md) |
| [Rust 分配器](allocator.md) | mimalloc 的范围与独立对照 |
| [QEMU 与参考实现](qemu-tcg.md) | 固定源码与取舍 |
| [Box64 官方测试性能](box64-tests-performance.md) | 34 项整程序原生对照 |
| [映射 FD 真机诊断](mapping-fd-performance.md) | 首次交付、闲置复用率与锁等待 |
