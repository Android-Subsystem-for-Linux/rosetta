# Rust 引擎分配器

[当前性能](../development/performance.md) · [执行模型](execution.md)

**Android 的 a64shim 使用 mimalloc 管理 Rust 对象。它负责翻译、缓存等管理代码的分配，不接管 guest、Go 或 ART 的分配器。**

```mermaid
flowchart LR
    R["Rust 译码 / 区域 / 缓存对象"] --> M["mimalloc"] --> H["Android 宿主内存"]
    G["guest 程序"] --> L["guest 自带分配器"] --> K["gVisor / 执行端映射"]
```

## 作用范围

| 对象 | 管理方式 |
|---|---|
| Rust / UniFFI 对象 | mimalloc，按原 Rust 所有权释放 |
| guest 的 malloc / 堆 | guest 自带运行库与 gVisor 映射 |
| Go / ART | 各自运行时 |
| MemoryFile / JIT arena / 缓存数据库 | 各自的 memfd、映射和 SQLite 连接生命周期 |

## 接入与成本

版本由 Cargo.lock 固定为 0.1.52；默认特性关闭，不启用 override 或 secure，也不劫持进程级 C malloc。crate 包装 Microsoft 的 C 实现，经现有 NDK/Corrosion 工具链构建。

分配器可保留页供后续分配复用，释放对象不保证 RSS 立即下降。当前 APK 尚未单独拆出分配器的内存占用；不沿用其他产物的 PSS 数字。

热态生成代码的指令数不会因为换分配器而减少。项目当前与原生的对比统一见[ARM64 性能](../development/performance.md)，不在本页保存历次切换跑分。[crate 文档](https://docs.rs/mimalloc/0.1.52/mimalloc/)说明其分配接口与特性。
