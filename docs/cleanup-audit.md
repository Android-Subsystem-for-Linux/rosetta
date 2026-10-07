# 非目标实现约束

[删除范围](cleanup-files.md) · [总览](target-architecture.md) · [systrap](systrap-audit.md)

**只保留目标职责与协议，不为避免破坏性变更保留旧实现或兼容入口。**

| 边界 | 必须满足 |
|---|---|
| 身份 | 启动记录由 Supervisor 创建，角色/归属冻结，无目标进程自注册或身份重设 |
| Sandbox | 仅 guest DBT；无管理 Binder、探测、工具任务或预留地址空间状态 |
| system | 固定角色、专用 endpoint；公共 Service 壳不提供无类型 role 或动态角色切换 |
| Probe | 仅 JNA/libc；无 a64shim、Go、UniFFI 绑定、WorkerLease、Client 集合或常驻服务 |
| 缓存 | 仅目标 D-Bus 三项方法、按容器隔离、既有 FD 与逻辑长度 |
| 执行 | 原 systrap 消息/寄存器/队列/futex，不增加内核通知或写入协调 |
| 第三方 | godbus/zbus 使用上游接口，无 fork、replace 或私有 wire 补丁 |
| 文档 | 只描述目标；不保留互相冲突的方案、实现进度或旧测试成绩 |
