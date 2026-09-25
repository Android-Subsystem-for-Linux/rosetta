//go:build linux || android

package executor

import (
	"context"
	"fmt"
	"time"

	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/registry"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"golang.org/x/sys/unix"
	"google.golang.org/grpc"
)

type Client struct {
	conn *grpc.ClientConn
	rpc  workerpb.WorkerClient
}

func NewClient(ctx context.Context, memberID string) (*Client, error) {
	if memberID == "" {
		return nil, fmt.Errorf("executor: worker ID 为空")
	}
	conn, err := registry.DialInstance(ctx, "rosetta.worker."+memberID, 30*time.Second)
	if err != nil {
		return nil, err
	}
	return &Client{conn: conn, rpc: workerpb.NewWorkerClient(conn)}, nil
}

func (c *Client) Close() error { return c.conn.Close() }

// Attach 使用独立的四个 FD 引用；原 FD 留给 sentry 映射和有序发送器。
func (c *Client) Attach(ctx context.Context, containerID, nonce string, nativeThreads int, queueFD, contextsFD, syscallFD, courierFD int) (uint64, uint64, error) {
	if containerID == "" || nonce == "" || nativeThreads <= 0 || nativeThreads > 128 {
		return 0, 0, fmt.Errorf("executor: 地址空间会合参数非法")
	}
	sources := [...]int{queueFD, contextsFD, syscallFD, courierFD}
	fds := make([]int, 0, len(sources))
	for _, fd := range sources {
		copyFD, err := unix.Dup(fd)
		if err != nil {
			for _, owned := range fds {
				_ = unix.Close(owned)
			}
			return 0, 0, err
		}
		fds = append(fds, copyFD)
	}
	ctx = fdmux.WithFds(ctx, fds...)
	defer fdmux.CloseUnsent(ctx)
	reply, err := c.rpc.AttachAddressSpace(ctx, &workerpb.AttachAddressSpaceRequest{
		ContainerId: containerID, Nonce: nonce, NativeThreads: uint32(nativeThreads),
	})
	if err != nil {
		return 0, 0, err
	}
	if reply.GetGuestLo() >= reply.GetGuestHi() {
		return 0, 0, fmt.Errorf("executor: worker 客体地址窗非法")
	}
	return reply.GetGuestLo(), reply.GetGuestHi(), nil
}
