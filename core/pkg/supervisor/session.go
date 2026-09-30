package supervisor

import (
	"context"
	"fmt"
	"runtime"
	"strconv"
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
}

// NewSentrySession 供 Kotlin 在 sentry attach/认养前创建会话对象。
func (s *Supervisor) NewSentrySession(containerID string) *SentrySession {
	return &SentrySession{sup: s, containerID: containerID}
}

// BeginSpawnAddressSpace 响应 guest fork 的决策段:分配 executor 槽位
// 并产出 SpawnTicket;Kotlin 随后 bind+attach 并回报容量走
// CommitCapacity。
func (s *SentrySession) BeginSpawnAddressSpace() (*SpawnTicket, error) {
	return s.sup.spawnTicket(RoleExecutor, s.containerID, "", nativeThreadPoolSize())
}

// CommitCapacity 按首个容量锚 commit;更小容量报错(Kotlin 据此杀
// 刚拉起的 executor 并向 guest fork 报失败)。锚落 meta 表,
// 跨 supervisor 重启不重锚(在役 executor 的预留承诺不漂移)。
func (s *SentrySession) CommitCapacity(capacity int64) error {
	if capacity <= 0 {
		return fmt.Errorf("supervisor: executor 回报容量非法(%d)", capacity)
	}
	s.sup.mu.Lock()
	first := s.sup.capacityAnchor == 0
	if first {
		s.sup.capacityAnchor = capacity
	}
	anchor := s.sup.capacityAnchor
	s.sup.mu.Unlock()
	if capacity < anchor {
		return fmt.Errorf("supervisor: executor 容量 %d 低于锚 %d", capacity, anchor)
	}
	if first {
		/* 落库失败只削弱重启后的锚恢复,不构成拒绝本实例的理由。 */
		_ = s.sup.store.metaSet(context.Background(), metaCapacityAnchor,
			strconv.FormatInt(capacity, 10))
	}
	return nil
}

// MarkWorkerPid 落本会话拉起的 worker 的进程 pid(attach 握手回报)。
func (s *SentrySession) MarkWorkerPid(workerID string, pid int64) error {
	return s.sup.store.setWorkerPid(context.Background(), workerID, int(pid))
}

// BeginSpawnGofer 响应 stage 的决策段:分配 gofer 槽位并产出 SpawnTicket。
func (s *SentrySession) BeginSpawnGofer() (*SpawnTicket, error) {
	return s.sup.spawnTicket(RoleGofer, s.containerID, "", 0)
}

// ContainerExited 响应 guest init 死亡:落库并广播 onExit(once,
// 见 Container.fireExit)。worker 收割由客户端 delete 驱动——runsc
// 语义要求退出后状态仍可查,此处不自动 reap。
func (s *SentrySession) ContainerExited(code int64) {
	ctx := context.Background()
	sup := s.sup
	_ = sup.store.setContainerState(ctx, s.containerID,
		[]int{ContainerCreating, ContainerCreated, ContainerRunning, ContainerPaused},
		ContainerStopped, int32(code))
	if c := sup.GetContainer(s.containerID); c != nil {
		c.fireExit(int32(code))
	}
}
