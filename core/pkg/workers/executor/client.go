//go:build linux || android

package executor

import (
	"context"
	"fmt"
	"time"

	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/registry"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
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

func (c *Client) Detach(ctx context.Context, containerID, nonce string) error {
	if containerID == "" || nonce == "" {
		return fmt.Errorf("executor: 释放地址空间身份不完整")
	}
	_, err := c.rpc.DetachAddressSpace(ctx, &workerpb.DetachAddressSpaceRequest{
		ContainerId: containerID, Nonce: nonce,
	})
	return err
}

// Attach 使用独立的四个 FD 引用；原 FD 留给 sentry 映射和有序发送器。
func (c *Client) Attach(ctx context.Context, containerID, nonce string, nativeThreads int, queueFD, contextsFD, syscallFD, courierFD int) (uint64, uint64, error) {
	if containerID == "" || nonce == "" || nativeThreads <= 0 || nativeThreads > 128 {
		return 0, 0, fmt.Errorf("executor: 地址空间会合参数非法")
	}
	attached, release, err := fdmux.WithBorrowedFds(ctx, queueFD, contextsFD, syscallFD, courierFD)
	if err != nil {
		return 0, 0, err
	}
	defer release()
	reply, err := c.rpc.AttachAddressSpace(attached, &workerpb.AttachAddressSpaceRequest{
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
