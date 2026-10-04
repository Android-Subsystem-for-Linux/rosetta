package supervisor

import (
	"context"
	"encoding/json"
	"fmt"
	"sync"
)

// ExitListener 由 Kotlin 侧的 IContainer.Stub 实现(gomobile 反向接口);
// Go 容器触发 onExit 时回调,Kotlin 再扇出到 binder 监听者(oneway)。
type ExitListener interface {
	NotifyExit(code int64)
}

var ErrContainerGone = fmt.Errorf("supervisor: 容器已销毁")

// Container 是 IContainer 的 Go 端:只做台账状态与监听;
// 容器操作转发由 Kotlin stub 用其持有的 binding 直接完成。
type Container struct {
	sup *Supervisor
	id  string

	mu        sync.Mutex
	gone      bool
	listeners []ExitListener
	fired     bool
	lastCode  int32
}

func (c *Container) ID() string { return c.id }

// AddExitListener 订阅 onExit;已退出的容器立即回放终态
// (start→addListener 窗口内的退出不丢事件,调用方无需补 state 校验)。
func (c *Container) AddExitListener(l ExitListener) {
	c.mu.Lock()
	if c.fired {
		code := c.lastCode
		c.mu.Unlock()
		go l.NotifyExit(int64(code))
		return
	}
	c.listeners = append(c.listeners, l)
	c.mu.Unlock()
}

// fireExit 有 once 语义:MarkWorkerDead(137)与 ContainerExited(真实码)
// 可能先后到达,先到的生效,容器只广播一次。
func (c *Container) fireExit(code int32) {
	c.mu.Lock()
	if c.fired {
		c.mu.Unlock()
		return
	}
	c.fired = true
	c.lastCode = code
	listeners := c.listeners
	c.listeners = nil
	c.mu.Unlock()
	for _, l := range listeners {
		l.NotifyExit(int64(code))
	}
}

func (c *Container) markGone() {
	c.mu.Lock()
	c.gone = true
	c.mu.Unlock()
}

// MarkRunning 在 Kotlin stub 完成 ISentry.start 后落 running。
func (c *Container) MarkRunning() error {
	return c.sup.store.setContainerState(context.Background(), c.id,
		[]int{ContainerCreated, ContainerPaused}, ContainerRunning, 0)
}

func (c *Container) MarkPaused() error {
	return c.sup.store.setContainerState(context.Background(), c.id,
		[]int{ContainerRunning}, ContainerPaused, 0)
}

func (c *Container) State() (string, error) {
	row, err := c.sup.store.container(context.Background(), c.id)
	if err != nil {
		return "", err
	}
	if row == nil {
		return "", ErrNotFound
	}
	out, _ := json.Marshal(map[string]any{
		"containerId": row.ID, "state": row.Status, "exitCode": row.ExitCode,
		"sentryWorkerId": row.SentryWork,
	})
	return string(out), nil
}

// Delete 由 Kotlin stub 在完成 stop/kill binding 后调用:只删行。
func (c *Container) Delete() error {
	c.markGone()
	if err := c.sup.store.deleteContainer(context.Background(), c.id); err != nil {
		return err
	}
	c.sup.mu.Lock()
	if c.sup.containers[c.id] == c {
		delete(c.sup.containers, c.id)
	}
	c.sup.mu.Unlock()
	return nil
}

// RebuildContainer 在恢复认养后重建容器对象(重启不丢容器操作面):
// 以存活 sentry 回报的 state() 为真相同步台账。
func (s *Supervisor) RebuildContainer(containerID, workerID string, state, exitCode int64) error {
	ctx := context.Background()
	row, err := s.store.container(ctx, containerID)
	if err != nil {
		return err
	}
	if row == nil {
		return ErrNotFound
	}
	c := &Container{sup: s, id: containerID}
	/* 恢复时容器已终止:补终态,后来者的 AddExitListener 立即回放。 */
	if int(state) == ContainerStopped {
		c.fired = true
		c.lastCode = int32(exitCode)
	}
	if err := s.store.bindSentry(ctx, containerID, workerID); err != nil {
		return err
	}
	if int(state) != row.Status {
		if err := s.store.forceContainerState(ctx, containerID, int(state), int32(exitCode)); err != nil {
			return err
		}
	}
	s.mu.Lock()
	s.containers[containerID] = c
	s.mu.Unlock()
	return nil
}

// BeginCreateContainer 是 createContainer 的 Go 决策段:登记容器并
// 产出 sentry 的 SpawnTicket;随后 Kotlin bind+attach,最后
// FinishCreateContainer 落 created。containerId 由客户端选定。
func (s *Supervisor) BeginCreateContainer(containerID, specJSON string) (*SpawnTicket, error) {
	ctx := context.Background()
	workerID, err := newWorkerID()
	if err != nil {
		return nil, err
	}
	// 所有者与容器行同时发布,旧世代的死亡回调不能碰到一个尚未
	// 绑定 sentry 的新同名容器。
	if err := s.store.createContainer(ctx, ContainerRow{ID: containerID, SpecJSON: specJSON, SentryWork: workerID}); err != nil {
		return nil, err
	}
	ticket, err := s.ticketForWorkerID(workerID, RoleSentry, containerID, specJSON, 0, workerID)
	if err != nil {
		_ = s.store.deleteContainer(ctx, containerID)
		return nil, err
	}
	c := &Container{sup: s, id: containerID}
	s.mu.Lock()
	s.containers[containerID] = c
	s.mu.Unlock()
	return ticket, nil
}

// FinishCreateContainer 在 Kotlin 完成 bind+attach 后调用:
// 绑定 sentry worker、迁移 created、回滚注册(attach 失败时调用方走
// AbortCreateContainer)。
func (s *Supervisor) FinishCreateContainer(containerID, sentryWorkerID string) (*Container, error) {
	ctx := context.Background()
	c := s.GetContainer(containerID)
	if c == nil {
		return nil, ErrNotFound
	}
	if err := s.store.bindSentry(ctx, containerID, sentryWorkerID); err != nil {
		return nil, err
	}
	if err := s.store.setContainerState(ctx, containerID,
		[]int{ContainerCreating}, ContainerCreated, 0); err != nil {
		return nil, err
	}
	return c, nil
}

// AbortCreateContainer 回滚失败的 create(Kotlin bind/attach 失败路径)。
func (s *Supervisor) AbortCreateContainer(containerID string) {
	ctx := context.Background()
	_ = s.store.deleteContainer(ctx, containerID)
	s.mu.Lock()
	delete(s.containers, containerID)
	s.mu.Unlock()
}
