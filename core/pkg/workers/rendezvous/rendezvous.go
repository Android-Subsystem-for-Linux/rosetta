//go:build linux || android

// Package rendezvous 会合 sentry 与新生 executor，隐藏 Kotlin 的槽位选择。
package rendezvous

import (
	"context"
	"fmt"
	"net"
	"net/url"
	"sync"
	"time"

	rendezvouspb "github.com/LukeXeon/rosetta/core/api/rosetta/rendezvous/v1"
	_ "github.com/LukeXeon/rosetta/core/internal/kratosinit"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	kg "github.com/go-kratos/kratos/v3/transport/grpc"
	"google.golang.org/grpc"
)

const maxPending = 256

type Announcement struct {
	ContainerID string
	WorkerID    string
	Endpoint    string
	GuestLo     uint64
	GuestHi     uint64
}

type pending struct {
	containerID  string
	ready        chan struct{}
	announcement Announcement
}

type Broker struct {
	rendezvouspb.UnimplementedRendezvousServer
	mu      sync.Mutex
	pending map[string]*pending
}

func NewBroker() *Broker { return &Broker{pending: make(map[string]*pending)} }

type Waiter struct {
	broker *Broker
	ctx    context.Context
	nonce  string
	entry  *pending
	stop   func() bool
}

// Expect 必须先于 Kotlin spawn 请求登记；nonce 只能成功使用一次。
func (b *Broker) Expect(ctx context.Context, containerID, nonce string) (*Waiter, error) {
	if containerID == "" || len(nonce) < 32 {
		return nil, fmt.Errorf("rendezvous: 容器身份或 nonce 非法")
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if len(b.pending) >= maxPending {
		return nil, fmt.Errorf("rendezvous: 待会合 worker 过多")
	}
	if b.pending[nonce] != nil {
		return nil, fmt.Errorf("rendezvous: nonce 已在使用")
	}
	entry := &pending{containerID: containerID, ready: make(chan struct{})}
	b.pending[nonce] = entry
	waiter := &Waiter{broker: b, ctx: ctx, nonce: nonce, entry: entry}
	waiter.stop = context.AfterFunc(ctx, waiter.Cancel)
	return waiter, nil
}

func (w *Waiter) Cancel() {
	w.broker.mu.Lock()
	if w.broker.pending[w.nonce] == w.entry {
		delete(w.broker.pending, w.nonce)
	}
	w.broker.mu.Unlock()
	if w.stop != nil {
		w.stop()
	}
}

func (w *Waiter) Wait() (Announcement, error) {
	defer w.Cancel()
	select {
	case <-w.entry.ready:
		return w.entry.announcement, nil
	case <-w.ctx.Done():
		return Announcement{}, w.ctx.Err()
	}
}

func (b *Broker) Announce(_ context.Context, req *rendezvouspb.AnnounceRequest) (*rendezvouspb.AnnounceReply, error) {
	if req.GetContainerId() == "" || req.GetNonce() == "" || req.GetWorkerId() == "" ||
		req.GetGuestLo() >= req.GetGuestHi() || req.GetGuestLo()&4095 != 0 || req.GetGuestHi()&4095 != 0 ||
		uds.NameOfEndpoint(req.GetWorkerEndpoint()) != "rosetta.worker."+req.GetWorkerId() {
		return nil, fmt.Errorf("rendezvous: worker 通告形态非法")
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	entry := b.pending[req.GetNonce()]
	if entry == nil || entry.containerID != req.GetContainerId() {
		return nil, fmt.Errorf("rendezvous: 会合凭证不存在或容器不匹配")
	}
	delete(b.pending, req.GetNonce())
	entry.announcement = Announcement{
		ContainerID: req.GetContainerId(), WorkerID: req.GetWorkerId(),
		Endpoint: req.GetWorkerEndpoint(), GuestLo: req.GetGuestLo(), GuestHi: req.GetGuestHi(),
	}
	close(entry.ready)
	return &rendezvouspb.AnnounceReply{}, nil
}

type Runtime struct {
	broker   *Broker
	grpc     *kg.Server
	endpoint string
}

func NewRuntime(sentryID string) (*Runtime, error) {
	if sentryID == "" {
		return nil, fmt.Errorf("rendezvous: sentry ID 为空")
	}
	name := "rosetta.rendezvous." + sentryID
	listener, err := uds.Listen(name)
	if err != nil {
		return nil, err
	}
	endpoint, err := url.Parse(uds.DirectTarget(name))
	if err != nil {
		_ = listener.Close()
		return nil, err
	}
	broker := NewBroker()
	server := kg.NewServer(kg.Listener(listener), kg.Endpoint(endpoint), kg.Timeout(0))
	rendezvouspb.RegisterRendezvousServer(server, broker)
	return &Runtime{broker: broker, grpc: server, endpoint: uds.DirectTarget(name)}, nil
}

func (r *Runtime) Broker() *Broker                 { return r.broker }
func (r *Runtime) Endpoint() string                { return r.endpoint }
func (r *Runtime) Start(ctx context.Context) error { return r.grpc.Start(ctx) }
func (r *Runtime) Stop(ctx context.Context) error  { return r.grpc.Stop(ctx) }

// Announce 从新生 executor 的 Go 角色循环调用，使用具体 sentry UDS。
func Announce(ctx context.Context, sentryEndpoint string, message Announcement, nonce string) error {
	name := uds.NameOfEndpoint(sentryEndpoint)
	if name == "" {
		return fmt.Errorf("rendezvous: sentry 端点非法")
	}
	conn, err := kg.NewClient(ctx,
		kg.WithEndpoint(uds.DirectTarget(name)),
		kg.WithOptions(grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return uds.Dial(ctx, name)
		})),
		kg.WithTimeout(30*time.Second),
	)
	if err != nil {
		return err
	}
	defer conn.Close()
	_, err = rendezvouspb.NewRendezvousClient(conn).Announce(ctx, &rendezvouspb.AnnounceRequest{
		ContainerId: message.ContainerID, Nonce: nonce,
		WorkerId: message.WorkerID, WorkerEndpoint: message.Endpoint,
		GuestLo: message.GuestLo, GuestHi: message.GuestHi,
	})
	return err
}
