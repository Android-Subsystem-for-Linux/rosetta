# 验收结果

[文档目录](../README.md) · [验收契约](../development/validation.md) · [Box64 官方测试](../development/x64-validation.md)

以下结果都属于旧执行端 a64shim 的 debug APK；产品切换到 shim 后需按[验收契约](../development/validation.md)重新执行。

## ARM64 baseline

条件：自有 API36 模拟器（ARM64、4 KiB、8 CPU）；源码提交 2e97f60；debug APK；`tests/upstream` 原版 256 目标，Jobs2，按上游目标/分片时限。模拟器只证明正确性与时限，不是性能结果。

| 项目 | 结果 |
|---|---|
| 目标 | 256 个中 252 通过：有上游声明的 251 个通过 247 个，无声明的 5 个补充诊断全部通过 |
| 覆盖 | 462 个分片、14,044 个活动子项全部有终态；零超时 |
| 回退 | 历史 231、240、250、252 项通过集合逐项零回退 |
| 失败 | host_pty（Termios2 宿主权限）、iouring（实验功能关闭）、mmap（48 TiB MapFixed64 超出窗口）、socket_netlink_netfilter（nftables 关闭），共 279 个失败子项；均为[已知限制](../architecture/overview.md#已知限制)，没有转为通过 |

sigstop_test 五项共用上游 300 秒预算，实际 284.9 秒；第四项（100 线程 × 10 次 fork）占大部分时间，余量约 15 秒，不能视为性能问题已解决。同一 ELF 在同 App UID 下原生运行只需数秒。

## 定点验证

| 验证 | 条件 | 结果 |
|---|---|---|
| stub 复用与生命周期 | 真机、API26、API36；记录于 3759551 | 各 5 项，共 15 项通过；六个空闲实例保留，三轮复用全部原 Worker ID/Binder |
| 组件压力 | 同上 | 测试数据库占满 512 个组件预留（不启动 512 个进程）；回收六个 idle 后可创建另一容器，原 active 继续运行与暂停/恢复 |
| 清理与错误 | 同上 | 容器删除后原 Binder 全部死亡，无容器/Worker 残留；失败 exec 重试、停止 idle 后替换、失败 init 回收通过 |
| executor 最终退役 | API26/API36 模拟器与真机；记录于 3ff56cc | Go 定点每设备 700 个顶层测试，共 2,100 次；Android 定点 22 项（真实 Binder 重要绑定、原实例死亡、池满/压力退役、失败引导、空闲复用、管理停止后继续执行）；同一 APK 完整 baseline 252/256、零超时 |
| Mac runsc 接入 | API26/API36 模拟器；记录于 4ffce98 | 冷启动、暖 Binder 复用、并发 CLI、exec/信号、Supervisor 进程死亡后的管理恢复通过；空输入、17 字节、1 MiB 二进制逐字节一致，stdout/stderr 分离，Exit=37；8 MiB 输入背压时可取消；产品 Provider 注入 SDK 回调验证共享绑定、断连、死绑定重绑、迟到回调、拒绝与空 Binder；注入一次启动 ACK 丢失后两条流只发送一次业务 Start；连续 20 次 CLI 后 FD 数与 reverse 无增长 |

API26 没有 SDK 的 `onNullBinding` 回调，该错误路径直接调用产品自身 override 验证。

## x64：Box64 官方测试

条件：[测量设备](../development/performance.md#条件)；源码提交 2e97f60；debug APK；`tests/box64/runner.py`，Box64 上游提交 e2345d73 的 34 项 Linux x64 测试，每项独立容器、顺序执行。

| 项目 | 结果 |
|---|---|
| 完整集合 | 34/34 通过；同机原生 Box64 对照 34/34 通过 |
| 重复 | 重点六项各五对复测；全部 128 次执行原退出码为 0、stdout 逐字节匹配上游参考 |
| 回收 | 结束后容器与物理 Worker 无残留 |
