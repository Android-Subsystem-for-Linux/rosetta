//go:build linux || android

package gofer

import (
	"context"
	"fmt"

	workerpb "github.com/LukeXeon/rosetta/core/api/rosetta/worker/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/registry"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"google.golang.org/grpc"
)

type Client struct {
	conn *grpc.ClientConn
	rpc  workerpb.WorkerClient
}

func NewClient(ctx context.Context, workerID string) (*Client, error) {
	if workerID == "" {
		return nil, fmt.Errorf("gofer: worker ID 为空")
	}
	conn, err := registry.DialInstance(ctx, "rosetta.worker."+workerID, 0)
	if err != nil {
		return nil, err
	}
	return &Client{conn: conn, rpc: workerpb.NewWorkerClient(conn)}, nil
}

func (c *Client) Close() error { return c.conn.Close() }

func (c *Client) AttachMount(ctx context.Context, containerID, nonce, sourcePath string,
	index, total uint32, readonly bool, socketFD int) (bool, error) {
	attached, release, err := fdmux.WithBorrowedFds(ctx, socketFD)
	if err != nil {
		return false, err
	}
	defer release()
	reply, err := c.rpc.AttachGoferMount(attached, &workerpb.AttachGoferMountRequest{
		ContainerId: containerID, Nonce: nonce, SourcePath: sourcePath,
		Index: index, Total: total, Readonly: readonly,
	})
	if err != nil {
		return false, err
	}
	return reply.GetIsFile(), nil
}
