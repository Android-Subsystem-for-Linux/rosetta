# Android worker 壳

Supervisor 是唯一产品 FGS。Kotlin 选择 KSP 生成的 Service 组件,用 AMS 重要绑定维持进程;组件标识在 Go 中仅作为不透明宿主绑定值保存。

IWorker 先回报不可变身份/PID,再交付角色 Binder。查询身份不装配 Go/Rust。真实 PID 与一次性 worker 身份一起验证,恢复时不得把新进程认养为旧内核。身份确认后立即登记 Binder 死亡,不等 native 初始化结束。

sentry 另持到 executor/gofer 的真实重要绑定,与可更替的 Supervisor 会话分离。Go 会话绑定 sentry 唯一身份,子 worker 与容量承诺归同一身份组。Go 决定父 worker 死亡后的回收名单,Kotlin 执行精确组件/进程操作。

sentry 在内核存活期持有自身 ServiceConnection,先于 Supervisor 死亡建立引用,避免 AMS 在死亡回调执行前排队销毁其 Service。内核终结时明确解除并回收进程。Supervisor 由 UI/门铃显式启动,返回 START_STICKY;AMS 重启既有 FGS 后认养原 worker,不重新投递已经失联的 runsc 门铃。sentry 不在死亡回调中另发后台 FGS 启动或绑定请求。Android 12 起后台新启动与系统 sticky 重启的资格不同,不可依赖测试门铃的短时豁免。[Service API](https://developer.android.com/reference/android/app/Service#START_STICKY)

绑定超时但 PID/Binder 尚未确认的请求保留组件。确认死亡后才归还;迟到回执进入回收流程。历史 PID 不能用来终结已复用组件的新拥有者。没有组件保留或活 Binder 时不凭历史 PID 杀进程。

executor 通过 UniFFI 装配纯 Rust 引擎,任意原生执行线程从 systrap 共享队列领取 guest task。Go/Rust 不接收组件槽号。Rust 用有序 FD 通道的 HUP 观察 sentry 消失;正常 detach 与意外断开分别处理。

针对性 OCI 验证已覆盖部分进程死亡及 Supervisor 更替;结果按 APK 版本保存。迟到启动、长期运行和最终逐项验收仍需完成,不能以编译或一次恢复成功替代。
