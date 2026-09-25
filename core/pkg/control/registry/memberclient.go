//go:build linux || android

package registry

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"sync"
	"sync/atomic"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/anchorfile"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
)

var ErrRetired = errors.New("registry: 编排者要求此 worker 退出")

type MemberClient struct {
	dataDir  string
	identity cluster.Member
	mu       sync.Mutex
	status   string
	exitCode int32
	leaving  bool
	pulse    chan struct{}
	done     chan struct{}
	result   error
	started  atomic.Bool
}

func NewMemberClient(dataDir string, identity cluster.Member) *MemberClient {
	if identity.HostPID == 0 {
		identity.HostPID = int32(os.Getpid())
	}
	if identity.RegistryEndpoint == "" {
		identity.RegistryEndpoint = uds.DirectTarget("rosetta.registry." + identity.ID)
	}
	return &MemberClient{
		dataDir: dataDir, identity: identity,
		pulse: make(chan struct{}, 1), done: make(chan struct{}),
	}
}

func (c *MemberClient) snapshot() (string, int32, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.status, c.exitCode, c.leaving
}

func (c *MemberClient) signal() {
	select {
	case c.pulse <- struct{}{}:
	default:
	}
}

// ReportState 只更新本进程的最新状态；断流后的 Join 会携带它对账。
func (c *MemberClient) ReportState(status string, exitCode int32) error {
	if c.identity.Kind != registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER {
		return fmt.Errorf("registry: gateway 无容器状态")
	}
	switch status {
	case "creating", "created", "running", "paused", "stopped":
	default:
		return fmt.Errorf("registry: OCI 状态非法")
	}
	c.mu.Lock()
	c.status, c.exitCode = status, exitCode
	c.mu.Unlock()
	c.signal()
	return nil
}

// Leave 等 State→Leave→LeaveAck 全链完成后才返回。
func (c *MemberClient) Leave(ctx context.Context) error {
	c.mu.Lock()
	c.leaving = true
	c.mu.Unlock()
	c.signal()
	select {
	case <-c.done:
		c.mu.Lock()
		defer c.mu.Unlock()
		return c.result
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (c *MemberClient) Run(ctx context.Context) (result error) {
	if !c.started.CompareAndSwap(false, true) {
		return fmt.Errorf("registry: 成员循环已启动")
	}
	defer func() {
		c.mu.Lock()
		c.result = result
		c.mu.Unlock()
		close(c.done)
	}()
	backoff := 100 * time.Millisecond
	preferred := ""
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		endpoint := preferred
		preferred = ""
		if endpoint == "" {
			anchor, err := anchorfile.Read(c.dataDir)
			if err == nil {
				endpoint = anchor.Endpoint
			}
		}
		if endpoint == "" {
			if err := waitBackoff(ctx, backoff); err != nil {
				return err
			}
			backoff = min(backoff*2, 2*time.Second)
			continue
		}
		err := c.joinOnce(ctx, endpoint)
		if err == nil {
			return nil
		} // LeaveAck
		if errors.Is(err, ErrRetired) {
			return err
		}
		var redirect *redirectError
		if errors.As(err, &redirect) && redirect.endpoint != endpoint {
			preferred = redirect.endpoint
			continue
		}
		slog.Warn("成员流断，准备重连", "member", c.identity.ID, "err", err)
		if err := waitBackoff(ctx, backoff); err != nil {
			return err
		}
		backoff = min(backoff*2, 2*time.Second)
	}
}

func waitBackoff(ctx context.Context, delay time.Duration) error {
	timer := time.NewTimer(delay)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return nil
	}
}

type redirectError struct{ endpoint string }

func (e *redirectError) Error() string { return "registry: 重定向到 " + e.endpoint }

func (c *MemberClient) joinOnce(ctx context.Context, endpoint string) error {
	name := uds.NameOfEndpoint(endpoint)
	if name == "" {
		return fmt.Errorf("registry: 锚端点格式非法")
	}
	conn, err := DialInstance(ctx, name, 0)
	if err != nil {
		return err
	}
	defer conn.Close()
	streamCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	joinTimer := time.AfterFunc(10*time.Second, cancel)
	defer joinTimer.Stop()
	stream, err := registrypb.NewRegistryClient(conn).Membership(streamCtx)
	if err != nil {
		return err
	}
	status, exitCode, _ := c.snapshot()
	join := &registrypb.Join{
		MemberId: c.identity.ID, Kind: c.identity.Kind,
		ContainerId: c.identity.ContainerID, HostPid: c.identity.HostPID,
		RegistryEndpoint: c.identity.RegistryEndpoint,
		WorkerEndpoint:   c.identity.WorkerEndpoint,
		OciState:         status, ExitCode: exitCode,
	}
	if err := stream.Send(&registrypb.MemberEvent{Event: &registrypb.MemberEvent_Join{Join: join}}); err != nil {
		return err
	}
	first, err := stream.Recv()
	if err != nil {
		return err
	}
	ack := first.GetAck()
	if ack == nil {
		return fmt.Errorf("registry: Join 首帧非 Ack")
	}
	if !ack.GetAccepted() {
		if ack.GetReason() == "retire" {
			return ErrRetired
		}
		if ack.GetOrchestratorEndpoint() != "" {
			return &redirectError{ack.GetOrchestratorEndpoint()}
		}
		return fmt.Errorf("registry: Join 被拒: %s", ack.GetReason())
	}
	joinTimer.Stop()
	type received struct {
		event *registrypb.LeaderEvent
		err   error
	}
	recvCh := make(chan received, 1)
	go func() {
		for {
			event, err := stream.Recv()
			select {
			case recvCh <- received{event, err}:
			case <-streamCtx.Done():
				return
			}
			if err != nil {
				return
			}
		}
	}()
	c.signal() // 检查 Join 期间发生的状态变化或 Leave
	leaveSent := false
	for {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-c.pulse:
			if leaveSent {
				continue
			}
			status, exitCode, leaving := c.snapshot()
			if status != "" && c.identity.Kind == registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER {
				if err := stream.Send(&registrypb.MemberEvent{Event: &registrypb.MemberEvent_State{
					State: &registrypb.MemberState{ContainerId: c.identity.ContainerID, OciState: status, ExitCode: exitCode},
				}}); err != nil {
					return err
				}
			}
			if leaving && !leaveSent {
				if err := stream.Send(&registrypb.MemberEvent{Event: &registrypb.MemberEvent_Leave{Leave: &registrypb.Leave{}}}); err != nil {
					return err
				}
				leaveSent = true
			}
		case msg := <-recvCh:
			if msg.err != nil {
				return msg.err
			}
			if msg.event.GetRetire() != nil {
				return ErrRetired
			}
			if msg.event.GetLeaveAck() != nil && leaveSent {
				return nil
			}
		}
	}
}
