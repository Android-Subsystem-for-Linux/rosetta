//go:build linux || android

// Package spawn connects a Go process to the Android Service beside it.
// Slot selection and process lifetime remain on the Android side.
package spawn

import (
	"context"
	"fmt"
	"net"
	"os"
	"time"

	kratosgrpc "github.com/go-kratos/kratos/v3/transport/grpc"
	"golang.org/x/sys/unix"
	"google.golang.org/grpc"

	spawnpb "github.com/LukeXeon/rosetta/core/api/rosetta/spawn/v1"
)

// Client owns one gRPC connection to the companion Service in this process.
type Client struct {
	conn *grpc.ClientConn
	rpc  spawnpb.SpawnClient
}

// New dials the companion endpoint for workerID. The caller closes the
// connection before its process exits.
func New(ctx context.Context, workerID string) (*Client, error) {
	if workerID == "" {
		return nil, fmt.Errorf("worker ID 为空")
	}
	name := "rosetta.spawn." + workerID
	conn, err := kratosgrpc.NewClient(ctx,
		kratosgrpc.WithEndpoint("passthrough:///"+name),
		kratosgrpc.WithOptions(
			grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
				return dialSameUID(ctx, name)
			}),
			// A companion has one endpoint; use gRPC's built-in picker so this
			// connection does not depend on Kratos's process-global selector.
			grpc.WithDefaultServiceConfig(`{"loadBalancingConfig":[{"pick_first":{}}]}`),
		),
		kratosgrpc.WithTimeout(150*time.Second),
	)
	if err != nil {
		return nil, err
	}
	return &Client{conn: conn, rpc: spawnpb.NewSpawnClient(conn)}, nil
}

func (c *Client) Close() error { return c.conn.Close() }

// SpawnSentry requests a sentry process for a container.
func (c *Client) SpawnSentry(ctx context.Context, containerID, requestID string) (bool, error) {
	return c.spawn(ctx, &spawnpb.SpawnReq{
		RequestId: requestID,
		Params: &spawnpb.SpawnReq_Member{Member: &spawnpb.MemberParams{
			ContainerId: containerID,
		}},
	})
}

// SpawnWorker requests a role that rendezvous with a sentry.
func (c *Client) SpawnWorker(ctx context.Context, role, containerID, endpoint, nonce, rootPath, requestID string) (bool, error) {
	return c.spawn(ctx, &spawnpb.SpawnReq{
		RequestId: requestID,
		Params: &spawnpb.SpawnReq_Rendezvous{Rendezvous: &spawnpb.RendezvousParams{
			Role: role, ContainerId: containerID, SentryEndpoint: endpoint,
			Nonce: nonce, RootPath: rootPath,
		}},
	})
}

func (c *Client) spawn(ctx context.Context, req *spawnpb.SpawnReq) (bool, error) {
	if req.GetRequestId() == "" {
		return false, fmt.Errorf("请求 ID 为空")
	}
	resp, err := c.rpc.Spawn(ctx, req)
	if err != nil {
		return false, err
	}
	return resp.GetExhausted(), nil
}

// ReapContainer terminates workers associated with a container.
func (c *Client) ReapContainer(ctx context.Context, containerID string) (int, error) {
	resp, err := c.rpc.ReapContainer(ctx, &spawnpb.ReapReq{ContainerId: containerID})
	if err != nil {
		return 0, err
	}
	return int(resp.GetReaped()), nil
}

func dialSameUID(ctx context.Context, name string) (net.Conn, error) {
	conn, err := (&net.Dialer{}).DialContext(ctx, "unix", "@"+name)
	if err != nil {
		return nil, err
	}
	uc, ok := conn.(*net.UnixConn)
	if !ok {
		conn.Close()
		return nil, fmt.Errorf("伴生端点不是 Unix socket")
	}
	raw, err := uc.SyscallConn()
	if err != nil {
		conn.Close()
		return nil, err
	}
	var cred *unix.Ucred
	var peerErr error
	if err := raw.Control(func(fd uintptr) {
		cred, peerErr = unix.GetsockoptUcred(int(fd), unix.SOL_SOCKET, unix.SO_PEERCRED)
	}); err != nil || peerErr != nil || cred == nil {
		conn.Close()
		return nil, fmt.Errorf("无法核验伴生端点 UID: %v, %v", err, peerErr)
	}
	if cred.Uid != uint32(os.Geteuid()) {
		conn.Close()
		return nil, fmt.Errorf("伴生端点 UID 不匹配")
	}
	return conn, nil
}
