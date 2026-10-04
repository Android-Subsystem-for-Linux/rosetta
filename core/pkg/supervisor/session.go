package supervisor

import (
	"context"
	"fmt"
	"runtime"
)

// nativeThreadPoolSize 与原 host.NativeThreadPoolSize 同式(纯设备推导,
// supervisor 与 sentry 同机同值,无需跨进程传递)。
func nativeThreadPoolSize() int {
	count := runtime.NumCPU()
	if count < 2 {
		return 2
	}
	if count > 16 {
		return 16
	}
	return count
}

// SentrySession 是 ISentrySession 的 Go 端(每 sentry worker 一条,
// 经 attach 注入;Kotlin stub 直接持有本对象调方法)。
// 对象流由 Kotlin 驱动;这里只做决策、台账与容量锚。
type SentrySession struct {
	sup         *Supervisor
	containerID string
	workerID    string
}

// NewSentrySession 供 Kotlin 在 sentry attach/认养前创建会话对象。
func (s *Supervisor) NewSentrySession(containerID, workerID string) *SentrySession {
	return &SentrySession{sup: s, containerID: containerID, workerID: workerID}
}

// 会话绑定 sentry 身份,相同容器 ID 的下一世代不继承旧会话。
func (s *SentrySession) spawnChild(role string, threads int) (*SpawnTicket, error) {
	id, err := newWorkerID()
	if err != nil {
		return nil, err
	}
	return s.sup.ticketForWorkerID(id, role, s.containerID, "", threads, s.workerID)
}

// BeginSpawnAddressSpace 登记 executor,随后由宿主 bind/attach。
func (s *SentrySession) BeginSpawnAddressSpace() (*SpawnTicket, error) {
	return s.spawnChild(RoleExecutor, nativeThreadPoolSize())
}

// CommitCapacity 按首个容量锚 commit;更小容量报错(Kotlin 据此杀
// 刚拉起的 executor 并向 guest fork 报失败)。锚落容器记录,
// 跨 supervisor 重启不重锚(在役 executor 的预留承诺不漂移)。
func (s *SentrySession) CommitCapacity(capacity int64) error {
	if capacity <= 0 {
		return fmt.Errorf("supervisor: executor 回报容量非法(%d)", capacity)
	}
	return s.sup.store.commitCapacity(context.Background(), s.containerID, s.workerID, capacity)
}

// LogicalCapacity 返回事务中确定的容器容量。并发首启的物理容量
// 可以不同,所有成功的回执必须使用同一份持久承诺。
func (s *SentrySession) LogicalCapacity() (int64, error) {
	var capacity int64
	err := s.sup.store.db.QueryRowContext(context.Background(),
		`SELECT logical_capacity FROM containers WHERE id=? AND sentry_worker_id=? AND status<>4`, s.containerID, s.workerID).Scan(&capacity)
	return capacity, err
}

// MarkWorkerPid 落本会话拉起的 worker 的进程 pid(attach 握手回报)。
func (s *SentrySession) MarkWorkerPid(workerID string, pid int64) error {
	worker, err := s.sup.store.worker(context.Background(), workerID)
	if err != nil {
		return err
	}
	if worker == nil || worker.ParentID != s.workerID {
		return ErrConflict
	}
	return s.sup.store.setWorkerPid(context.Background(), workerID, int(pid))
}

// BeginSpawnGofer 响应 stage 的决策段:登记 gofer 并产出 SpawnTicket。
func (s *SentrySession) BeginSpawnGofer() (*SpawnTicket, error) {
	return s.spawnChild(RoleGofer, 0)
}

// ContainerExited 响应 guest init 死亡:落库并广播 onExit(once,
// 见 Container.fireExit)。worker 收割由客户端 delete 驱动——runsc
// 语义要求退出后状态仍可查,此处不自动 reap。
func (s *SentrySession) ContainerExited(code int64) {
	ctx := context.Background()
	sup := s.sup
	result, err := sup.store.db.ExecContext(ctx, `UPDATE containers SET status=?,exit_code=? WHERE id=? AND sentry_worker_id=? AND status IN (0,1,2,3)`, ContainerStopped, int32(code), s.containerID, s.workerID)
	if err != nil {
		return
	}
	if changed, _ := result.RowsAffected(); changed != 1 {
		return
	}
	if c := sup.GetContainer(s.containerID); c != nil {
		c.fireExit(int32(code))
	}
}

// 入向身份来自 Kotlin Binder 驱动,不接受消息体自报调用者。
func (s *SentrySession) AuthorizeCaller(uid, pid int64) bool {
	worker, err := s.sup.store.worker(context.Background(), s.workerID)
	return err == nil && worker != nil && worker.State != WorkerDead && worker.Kind == "system" &&
		worker.InstanceID != "" && int64(worker.UID) == uid && int64(worker.PID) == pid
}
