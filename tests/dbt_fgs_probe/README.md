# DBT 产品路径探针

仅用于 arm64/4KiB 诊断，检查完整寄存器/向量/标志、信号共存、原版 systrap 队列、task迁移、独占语义、取指故障、中断和生命周期。

源码变化验证覆盖 context 恢复、ISB、guest 写代码和真实只读故障。native control 探针另验证缓存账本/内容接口与统一ExecutorControl、FD 生命周期、64 轮无 FD 增长，以及磁盘多块包在另一执行实例导入后保持完整现场。执行仍使用原版 sysmsg 队列。

有效检查范围、执行顺序和最终验收以 [验收要求](../../docs/development/validation.md) 为准。针对性探针和编译在重构期间执行；完整 baseline 在目标链路完成后统一运行，历史产物不能替代当前验证。

原生 `control_probe` 的可选第三参数 `performance` 用于缓存性能诊断；Go 驱动为 `control-probe <Rust探针路径> performance`。使用 arm64 release 构建，在同一 CPU 上交替测试缓存关闭/开启，每类核 16 对样本并检查完整现场；输出 `CACHE_PERF`、`CACHE_COST` 与 `CACHE_RPC` JSON。RPC 对照返回正式文件的原始 FD，分别测量 1/8/64 包的往返与读取耗时。探针沿用固定 systrap stub 地址，每次只保留一个 Engine。该结果覆盖原生执行端缓存帮助线程，不替代 AMS 生命周期和完整容器性能验收。

这是独立诊断应用，不是产品角色；产品没有probe/MemoryProbeService。普通Worker的executor加载a64shim，角色库装载、统一管理链、执行线程过滤和stub复用的验证要求见 [交付与验收](../../docs/development/delivery.md)。

探针 Service 导出供 adb shell 启动，要求 `android.permission.DUMP`；应用自身的双进程调用仍可用，不向普通第三方应用开放。此为独立诊断 APK，不属于产品角色接口。
