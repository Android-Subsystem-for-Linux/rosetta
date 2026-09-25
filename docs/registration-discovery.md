# 注册、发现与容器状态

## 接线

gateway 与承载 sentry 的 worker 各自启动 Kratos Registry 服务，地址是本进程的抽象 UDS 名称。worker 出生时生成随机 `worker_id`；它是进程身份，不是 Android Service 槽号。Kotlin 独自负责槽位选择和占用，Go 只向伴生 spawn 服务请求创建角色，并等待新进程通过成员流注册。

所有进程读取应用私有目录中的同一份 SQLite 集群库。库保存成员、容器、容器到 worker 的绑定、退出码和编排任期。现任编排者持有 `flock` 锁并发布原子替换的锚文件；成员读取锚文件、验证锁仍被持有，再直拨该端点。非编排者返回现任端点，调用方重新发现。端点连接仍验证 `SO_PEERCRED` 的 UID。

成员打开双向 `Membership` 流，首帧携带身份、角色、容器 ID、服务端点、进程 PID 和当前容器状态。编排者在事务中登记，确认后该流的存续表示成员在线。后续状态帧在事务中更新容器状态；正常退出按“终态写入 → Leave → LeaveAck → 进程退出”的顺序完成。流断只撤销与该流代际一致的成员记录，必要时把其容器记为 `stopped/137`。编排者更替后，成员重新读取锚并以相同进程身份和最新状态重连；找不到容器登记或发现同一容器已有别的有效 worker 时，返回明确的收退指令。

Kratos Discovery 从集群库投影两类服务：所有在册进程的 Registry 端点，以及在册 worker 的执行端点。gateway 定位容器时先查容器表中的 `worker_id`，再查该成员的执行端点；需要随 RPC 传 FD 的调用必须直拨该实例。普通无 FD 的服务调用可使用 Discovery。systrap 只处理客体执行与共享内存协议，不承担注册、发现或容器状态存储。

容器记录保存 `creating/created/running/paused/stopped`、创建规格、对应 worker、宿主 PID 和退出码。创建流程为“事务登记 creating → 请求 Kotlin spawn → 新 worker Join → 下发 Stage → 事务改为 created”；启动、暂停、恢复和终止由编排者转发到该 worker，再按实际结果更新状态。`Wait` 从持久状态读取终态并可跨编排者更替重复回答；`Delete` 清理 worker 后删除记录。所有状态变更使用期望前态与代际条件更新，避免并发创建、重复 Join 和迟到的旧流覆盖新状态。

## 必须修正的边界

- 锚文件更新使用唯一临时文件、同步和原子替换。锁探活只把 `EWOULDBLOCK` 视为“已有持有者”；其他错误应返回错误。新编排者先取得锁，再增加持久任期并发布端点；每笔写事务检查任期，防止旧 RPC 在交接后继续写。
- 成员表给每次 Join 分配代际。旧流 EOF、迟到状态帧和清理操作必须按代际条件执行；新 Join 不会被旧流删除。
- 创建和成员绑定放在有唯一约束的事务中。禁止“先查不存在，再无条件覆盖插入”的竞争路径。
- Discovery 的 `Watch` 首次返回完整快照；本进程提交直接通知，其他进程提交由持久修订号轮询发现。`Stop` 注销订阅并让 `Next` 以停止错误返回，避免关闭通道后空转或长期积累回调。
- 编排者接手时先等待成员重连的短暂窗口，再核验端点与成员身份；确认为死亡的成员才摘册并把非终态容器记为 `stopped/137`。锚文件读写交错时，客户端以重定向和重新读取收敛。

## 验收

当前 Android 设备测试已经覆盖成员流入册、状态持久化、编排者更替后的自动重连，以及 gateway→具体 worker 的 OCI 控制 RPC 转发。gateway 的 `Wait` 在编排者交接前阻塞、交接后重新发现并读到持久退出码。模拟 worker 验证了 create/start/pause/resume/signal/exec/wait/delete 顺序、两层 Kratos RPC 的 stdio FD 顺序和不确定 spawn 回答后的回收清账。真实 sentry worker 的容器内核启动、跨进程成员流和 baseline 仍须完成。

1. 在同一 Android 应用 UID 的两个独立进程中，Join、State、LeaveAck、流断摘册及容器退出码持久化均通过真实 Kratos/UDS/SQLite 链路。
2. gateway 经容器 ID 找到正确 worker；另一个同 UID 进程提交注册后，已有 Discovery watcher 在轮询上限内收到更新；取消 watcher 后不再占用回调或 goroutine。
3. 编排者正常关停和意外死亡后，另一进程取得锁、发布新端点、成员重连；旧流的迟到清理不能删除新代际；`Wait` 在更替前后返回相同退出码。
4. 两个 worker 竞争同一容器时仅一个绑定成功；迟到 worker 收到收退指令。创建失败、Stage 失败和 worker 死亡均有确定的状态与资源收口。
5. 异 UID 连接在注册与 FD 侧通道均被拒绝；带 FD 的 gateway→worker RPC 必须定位到具体实例。
