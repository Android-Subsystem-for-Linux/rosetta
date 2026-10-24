# DBT 产品路径探针

仅用于 arm64/4KiB 诊断，检查完整寄存器/向量/标志、信号共存、原版 systrap 队列、task迁移、独占语义、取指故障、中断和生命周期。

源码变化验证覆盖 context 恢复、ISB、guest 写代码和真实只读故障。native control 探针另验证 ExecutorControl、映射 FD 生命周期、64 轮无 FD 增长，以及直接文件缓存的多进程发布、异常退出和跨执行实例导入后的完整现场。主动压力通知另覆盖闲置无周期RPC、128个外部FD突发、真实EMFILE、0软上限、恢复、过期写截止时间与持映射锁时的双向调用；有界合并由原生事件及Go收件单元测试验证。`PRESSURE_PUSH` JSON记录独立探针从指令发出到快照收件的时延，不代表APK整体性能。执行仍使用原版 sysmsg 队列。

有效检查范围、执行顺序和最终验收以 [验收要求](../../docs/development/validation.md) 为准。针对性探针和编译在重构期间执行；完整 baseline 在目标链路完成后统一运行，历史产物不能替代当前验证。

Go 驱动 `control-probe <Rust探针路径> performance` 可启用缓存性能诊断；驱动向原生探针传入控制 FD、可信 UID、dataDir 和可选 `performance` 参数。使用 arm64 release 构建，在同一 CPU 上交替测试缓存关闭/开启，每类核 16 对样本并检查完整现场；输出 `CACHE_PERF` 与 `CACHE_COST` JSON。探针沿用固定 systrap stub 地址，每次只保留一个 Engine。该结果覆盖原生执行端缓存帮助线程，不替代 AMS 生命周期和完整容器性能验收；模拟器用于正确性，性能结论在指定真机上获得。

这是独立诊断应用，不是产品角色。普通Worker的executor加载a64shim，角色库装载、统一管理链、执行线程过滤和stub复用的验证要求见 [验收](../../docs/development/validation.md)。

驱动先打开本诊断应用的前台 Activity，再启动测试 Service，以覆盖启用后台限制的真机；不修改后台执行或自启动设置。Activity 只维持诊断应用的前台身份，不参与原生执行、计时或服务间通信。测试结束或失败后停止整个诊断包。

探针 Service 导出供 adb shell 启动，要求 `android.permission.DUMP`；应用自身的双进程调用仍可用，不向普通第三方应用开放。此为独立诊断 APK，不属于产品角色接口。

故障对照须匹配进程、线程与地址空间共享条件，记录 VMA 权限及页是否已经触碰；优先在同一进程、同一线程访问同一地址，fork 出来的单线程参考不能自动视为相同条件。内核可能按地址空间是否由多个线程共享选择不同缺页路径并给出不同的原始 `si_code`（[厂商内核的推测缺页入口](https://github.com/MiCode/Xiaomi_Kernel_OpenSource/blob/sunstone-u-oss/include/linux/mm.h)），不能把这种差异归因于 DBT，也不能改写错误值后再比较。
