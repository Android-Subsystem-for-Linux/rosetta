# Android worker 出生与会合

槽位只存在于 Kotlin 的 Service 认领层。Go 的 sentry 通过伴生 Kratos `Spawn` RPC 请求 `executor` 角色，不接收槽号，也不依据槽号定位进程；Rust 只接收共享映射和客体现场。

sentry 先在自身的 Kratos `Rendezvous` 服务登记一次性 128 位 nonce，再发送 spawn 请求。新生 worker Service 建立自己的执行端点，向 sentry 报告 worker ID、具体 UDS 端点和客体地址窗。sentry 验证 nonce、容器身份与端点形状，再通过具体实例的 FD 侧通道交付 systrap 队列、线程现场、syscall 请求页及有序 FD socket。报到前尚未收到 spawn 回答也不会丢失会合；重复、迟到和容器不匹配的报到均被拒绝。

Go 的 executor 角色循环已按 30 秒预算等待地址空间装配；超时会返回错误，由 Kotlin 结束自身 Service 进程并释放所有权锁。地址空间销毁时由 sentry 关闭具体 worker 连接并安排进程回收。设备测试先用模拟 spawn 和模拟 worker 验证了 nonce 会合与四个 FD 的所有权；再在两个独立 FGS Service PID 中运行真实 Go executor 角色循环，完成报到、装配和 arm64 guest `svc`。两个 Service 由设备命令启动，尚未通过正式 `bind` 门面和 Kotlin 槽位认领链路。
