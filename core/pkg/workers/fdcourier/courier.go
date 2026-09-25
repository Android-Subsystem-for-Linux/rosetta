//go:build linux || android

// Package fdcourier 按 systrap syscallThread 请求顺序传递映射 FD。
package fdcourier

import (
	"context"
	"net"
	"sync"

	"github.com/LukeXeon/rosetta/core/pkg/transport/fdpass"
)

func Listen(name string) (*net.UnixListener, error) { return fdpass.Listen(name) }

func AcceptSameUID(listener *net.UnixListener) (*net.UnixConn, error) {
	return fdpass.AcceptSameUID(listener)
}

func DialSameUID(ctx context.Context, name string) (*net.UnixConn, error) {
	return fdpass.DialSameUID(ctx, name)
}

// Sender 与串行化的 systrap syscallThread 一一对应；源 FD 仍归 sentry。
type Sender struct {
	conn *net.UnixConn
	mu   sync.Mutex
}

func NewSender(conn *net.UnixConn) *Sender { return &Sender{conn: conn} }

func (s *Sender) Send(fd int) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	return fdpass.Send(s.conn, []byte{1}, []int{fd})
}
