//go:build linux || android

// Package fdmux 让 Kratos 控制 RPC 的 metadata cookie 与 SCM_RIGHTS 会合。
package fdmux

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net"
	"sync"
	"time"

	"github.com/go-kratos/kratos/v3/middleware"
	"github.com/go-kratos/kratos/v3/transport"
	"golang.org/x/sys/unix"

	"github.com/LukeXeon/rosetta/core/pkg/transport/fdpass"
)

const (
	HeaderCookie  = "rosetta-fd-cookie"
	packetVersion = byte(1)
	entryTTL      = 30 * time.Second
	maxEntries    = 1024
	defaultWait   = 5 * time.Second
)

var ErrClosed = errors.New("fdmux: 会合表已关闭")
var ErrSideChannel = errors.New("fdmux: FD 侧通道不可用")

type outgoingKey struct{}
type incomingKey struct{}

// WithFds 把这些 FD 的所有权交给本次客户端 RPC 中间件。
func WithFds(ctx context.Context, fds ...int) context.Context {
	return context.WithValue(ctx, outgoingKey{}, &outgoing{fds: append([]int(nil), fds...)})
}

// CloseUnsent 在 RPC 未进入客户端中间件时回收附件；已发送时可重复调用。
func CloseUnsent(ctx context.Context) {
	if box, ok := ctx.Value(outgoingKey{}).(*outgoing); ok {
		box.close()
	}
}

// WithBorrowedFds 为一次 RPC 复制 FD 引用；源 FD 由调用方继续持有。
// 调用方须在 RPC 返回后执行 release，即使 RPC 未进入客户端中间件。
func WithBorrowedFds(ctx context.Context, sources ...int) (attached context.Context, release func(), err error) {
	if len(sources) == 0 {
		return ctx, func() {}, nil
	}
	dups := make([]int, 0, len(sources))
	for _, source := range sources {
		dup, dupErr := unix.Dup(source)
		if dupErr != nil {
			closeFDs(dups)
			return nil, nil, dupErr
		}
		dups = append(dups, dup)
	}
	attached = WithFds(ctx, dups...)
	return attached, func() { CloseUnsent(attached) }, nil
}

type outgoing struct {
	mu   sync.Mutex
	fds  []int
	used bool
}

func (o *outgoing) claim() ([]int, error) {
	o.mu.Lock()
	defer o.mu.Unlock()
	if o.used {
		return nil, fmt.Errorf("fdmux: 同一 FD 附件不能用于两次 RPC")
	}
	o.used = true
	return o.fds, nil
}

func (o *outgoing) close() {
	o.mu.Lock()
	fds := o.fds
	o.fds = nil
	o.mu.Unlock()
	closeFDs(fds)
}

type incoming struct {
	mu      sync.Mutex
	fds     []int
	claimed bool
}

// Claim 在服务 handler 中领取 FD；成功后调用方负责消费或关闭。
func Claim(ctx context.Context) ([]int, error) {
	box, ok := ctx.Value(incomingKey{}).(*incoming)
	if !ok {
		return nil, nil
	}
	box.mu.Lock()
	defer box.mu.Unlock()
	if box.claimed {
		return nil, fmt.Errorf("fdmux: FD 已被领取")
	}
	box.claimed = true
	fds := box.fds
	box.fds = nil
	return fds, nil
}

func (box *incoming) closeUnclaimed() {
	box.mu.Lock()
	fds := box.fds
	box.fds = nil
	box.mu.Unlock()
	closeFDs(fds)
}

func closeFDs(fds []int) {
	for _, fd := range fds {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
	}
}

type cookie [16]byte

func newCookie() (cookie, error) {
	var value cookie
	_, err := rand.Read(value[:])
	return value, err
}

func parseCookie(text string) (cookie, error) {
	var value cookie
	if len(text) != 32 {
		return value, fmt.Errorf("fdmux: cookie 长度非法")
	}
	_, err := hex.Decode(value[:], []byte(text))
	return value, err
}

func SideName(instanceName string) string { return instanceName + ".fd" }

// Client 只接到具体实例的 Kratos 客户端；无 FD 调用没有侧通道开销。
func Client(instanceName string) middleware.Middleware {
	return func(next middleware.Handler) middleware.Handler {
		return func(ctx context.Context, req any) (any, error) {
			out, ok := ctx.Value(outgoingKey{}).(*outgoing)
			if !ok {
				return next(ctx, req)
			}
			fds, err := out.claim()
			if err != nil {
				return nil, err
			}
			defer out.close()
			if len(fds) == 0 {
				return next(context.WithValue(ctx, outgoingKey{}, nil), req)
			}
			tr, ok := transport.FromClientContext(ctx)
			if !ok || instanceName == "" || tr.Endpoint() != "passthrough:///"+instanceName {
				return nil, fmt.Errorf("fdmux: 带 FD 的 RPC 必须直拨具体实例")
			}
			var lastErr error
			for attempt := 0; attempt < 2; attempt++ {
				if attempt != 0 {
					select {
					case <-ctx.Done():
						return nil, ctx.Err()
					case <-time.After(50 * time.Millisecond):
					}
				}
				value, err := newCookie()
				if err != nil {
					return nil, err
				}
				tr.RequestHeader().Set(HeaderCookie, hex.EncodeToString(value[:]))
				if err := sendSide(ctx, SideName(instanceName), value, fds); err == nil {
					// 下游 RPC 不再携带 FD 上下文；有意转发必须重新 WithFds。
					return next(context.WithValue(ctx, outgoingKey{}, nil), req)
				} else {
					lastErr = err
				}
			}
			return nil, fmt.Errorf("%w: %w", ErrSideChannel, lastErr)
		}
	}
}

// Server 在 handler 开始前完成 cookie/FD 会合，未领取的 FD 自动关闭。
func Server(r *Rendezvous) middleware.Middleware {
	return func(next middleware.Handler) middleware.Handler {
		return func(ctx context.Context, req any) (any, error) {
			tr, ok := transport.FromServerContext(ctx)
			if !ok {
				return next(ctx, req)
			}
			valueText := tr.RequestHeader().Get(HeaderCookie)
			if valueText == "" {
				return next(ctx, req)
			}
			value, err := parseCookie(valueText)
			if err != nil {
				return nil, err
			}
			fds, err := r.Wait(ctx, value, defaultWait)
			if err != nil {
				return nil, err
			}
			box := &incoming{fds: fds}
			defer box.closeUnclaimed()
			return next(context.WithValue(ctx, incomingKey{}, box), req)
		}
	}
}

type entry struct {
	ready   chan struct{}
	fds     []int
	arrived bool
	at      time.Time
}

// Rendezvous 的每个 FD 引用都有定时到期和 Close 回收路径。
type Rendezvous struct {
	mu      sync.Mutex
	entries map[cookie]*entry
	closed  bool
	done    chan struct{}
	once    sync.Once
}

func NewRendezvous() *Rendezvous {
	r := &Rendezvous{entries: make(map[cookie]*entry), done: make(chan struct{})}
	go r.sweep()
	return r
}

func (r *Rendezvous) put(value cookie, fds []int) error {
	r.mu.Lock()
	if r.closed {
		r.mu.Unlock()
		closeFDs(fds)
		return ErrClosed
	}
	e := r.entries[value]
	if e != nil && e.arrived {
		r.mu.Unlock()
		closeFDs(fds)
		return fmt.Errorf("fdmux: 重复 cookie")
	}
	if e == nil {
		if len(r.entries) >= maxEntries {
			r.mu.Unlock()
			closeFDs(fds)
			return fmt.Errorf("fdmux: 会合表已满")
		}
		e = &entry{ready: make(chan struct{}), at: time.Now()}
		r.entries[value] = e
	}
	e.fds = fds
	e.arrived = true
	e.at = time.Now()
	close(e.ready)
	r.mu.Unlock()
	return nil
}

func (r *Rendezvous) Wait(ctx context.Context, value cookie, timeout time.Duration) ([]int, error) {
	r.mu.Lock()
	if r.closed {
		r.mu.Unlock()
		return nil, ErrClosed
	}
	e := r.entries[value]
	if e == nil {
		if len(r.entries) >= maxEntries {
			r.mu.Unlock()
			return nil, fmt.Errorf("fdmux: 会合表已满")
		}
		e = &entry{ready: make(chan struct{}), at: time.Now()}
		r.entries[value] = e
	}
	r.mu.Unlock()

	timer := time.NewTimer(timeout)
	defer timer.Stop()
	var waitErr error
	select {
	case <-e.ready:
	case <-ctx.Done():
		waitErr = ctx.Err()
	case <-timer.C:
		waitErr = fmt.Errorf("fdmux: 等待 FD 超时")
	case <-r.done:
		waitErr = ErrClosed
	}
	r.mu.Lock()
	if r.entries[value] != e {
		r.mu.Unlock()
		if waitErr != nil {
			return nil, waitErr
		}
		return nil, fmt.Errorf("fdmux: 会合已过期")
	}
	delete(r.entries, value)
	fds := e.fds
	e.fds = nil
	r.mu.Unlock()
	if waitErr != nil || !e.arrived {
		closeFDs(fds)
		if waitErr != nil {
			return nil, waitErr
		}
		return nil, fmt.Errorf("fdmux: 未收到 FD")
	}
	return fds, nil
}

func (r *Rendezvous) sweep() {
	ticker := time.NewTicker(time.Second)
	defer ticker.Stop()
	for {
		select {
		case <-r.done:
			return
		case <-ticker.C:
			var expired [][]int
			r.mu.Lock()
			for key, e := range r.entries {
				if time.Since(e.at) < entryTTL {
					continue
				}
				delete(r.entries, key)
				expired = append(expired, e.fds)
				e.fds = nil
				if !e.arrived {
					close(e.ready)
				}
			}
			r.mu.Unlock()
			for _, fds := range expired {
				closeFDs(fds)
			}
		}
	}
}

func (r *Rendezvous) Close() {
	r.once.Do(func() {
		r.mu.Lock()
		r.closed = true
		close(r.done)
		var pending [][]int
		for key, e := range r.entries {
			delete(r.entries, key)
			pending = append(pending, e.fds)
			e.fds = nil
			if !e.arrived {
				close(e.ready)
			}
		}
		r.mu.Unlock()
		for _, fds := range pending {
			closeFDs(fds)
		}
	})
}

type SideServer struct {
	listener *net.UnixListener
	r        *Rendezvous
	mu       sync.WaitGroup
	limit    chan struct{}
}

func ServeSide(instanceName string, r *Rendezvous) (*SideServer, error) {
	listener, err := fdpass.Listen(SideName(instanceName))
	if err != nil {
		return nil, err
	}
	s := &SideServer{listener: listener, r: r, limit: make(chan struct{}, 64)}
	s.mu.Add(1)
	go s.accept()
	return s, nil
}

func (s *SideServer) accept() {
	defer s.mu.Done()
	for {
		conn, err := fdpass.AcceptSameUID(s.listener)
		if err != nil {
			return
		}
		select {
		case s.limit <- struct{}{}:
			s.mu.Add(1)
			go func() {
				defer s.mu.Done()
				defer func() { <-s.limit }()
				s.handle(conn)
			}()
		default:
			_ = conn.Close()
		}
	}
}

func (s *SideServer) handle(conn *net.UnixConn) {
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
	payload, fds, err := fdpass.Recv(conn, 17, 8)
	if err != nil {
		return
	}
	if len(payload) != 17 || payload[0] != packetVersion {
		closeFDs(fds)
		return
	}
	var value cookie
	copy(value[:], payload[1:])
	if err := s.r.put(value, fds); err != nil {
		return // put 已关闭拒收的 FD
	}
	_, _ = conn.Write([]byte{'A'}) // ACK 只表示接收端已持有 FD 引用
}

func (s *SideServer) Close() error {
	err := s.listener.Close()
	s.mu.Wait()
	s.r.Close()
	return err
}

func sendSide(ctx context.Context, name string, value cookie, fds []int) error {
	conn, err := fdpass.DialSameUID(ctx, name)
	if err != nil {
		return err
	}
	defer conn.Close()
	stop := context.AfterFunc(ctx, func() { _ = conn.Close() })
	defer stop()
	deadline := time.Now().Add(2 * time.Second)
	if parent, ok := ctx.Deadline(); ok && parent.Before(deadline) {
		deadline = parent
	}
	_ = conn.SetDeadline(deadline)
	var packet [17]byte
	packet[0] = packetVersion
	copy(packet[1:], value[:])
	if err := fdpass.Send(conn, packet[:], fds); err != nil {
		return err
	}
	var ack [1]byte
	if _, err := io.ReadFull(conn, ack[:]); err != nil {
		return fmt.Errorf("fdmux: 接收 ACK: %w", err)
	}
	if ack[0] != 'A' {
		return fmt.Errorf("fdmux: ACK 非法")
	}
	return nil
}
