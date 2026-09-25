//go:build linux || android

// Package gateway 从锚文件定位编排者，并把 OCI 请求送到具体 Registry 实例。
package gateway

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"golang.org/x/sys/unix"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	"github.com/LukeXeon/rosetta/core/pkg/control/anchorfile"
	"github.com/LukeXeon/rosetta/core/pkg/control/registry"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
)

type Client struct{ dataDir string }

func New(dataDir string) *Client { return &Client{dataDir: dataDir} }

func (c *Client) dial(ctx context.Context) (*anchorfile.Content, *grpc.ClientConn, registrypb.RegistryClient, error) {
	for {
		anchor, err := anchorfile.Read(c.dataDir)
		if err == nil {
			name := uds.NameOfEndpoint(anchor.Endpoint)
			if name == "" {
				return nil, nil, nil, fmt.Errorf("gateway: 编排者端点非法")
			}
			conn, err := registry.DialInstance(ctx, name, 0)
			if err != nil {
				return nil, nil, nil, err
			}
			return anchor, conn, registrypb.NewRegistryClient(conn), nil
		}
		if !errors.Is(err, anchorfile.ErrNoLeader) {
			return nil, nil, nil, err
		}
		select {
		case <-ctx.Done():
			return nil, nil, nil, ctx.Err()
		case <-time.After(100 * time.Millisecond):
		}
	}
}

// Stdio 接管宿主交付的 FD；缺失的流接到 /dev/null。
type Stdio struct{ fds [3]int }

func TakeStdio(stdin, stdout, stderr int) (*Stdio, error) {
	streams := &Stdio{fds: [3]int{stdin, stdout, stderr}}
	for i, fd := range streams.fds {
		if fd >= 0 {
			continue
		}
		opened, err := unix.Open("/dev/null", unix.O_RDWR|unix.O_CLOEXEC, 0)
		if err != nil {
			streams.Close()
			return nil, err
		}
		streams.fds[i] = opened
	}
	return streams, nil
}

func (s *Stdio) Close() {
	if s == nil {
		return
	}
	for i, fd := range s.fds {
		if fd >= 0 {
			_ = unix.Close(fd)
			s.fds[i] = -1
		}
	}
}

func (s *Stdio) attach(ctx context.Context) (context.Context, func(), error) {
	if s == nil {
		return nil, nil, fmt.Errorf("gateway: stdio 未装配")
	}
	return fdmux.WithBorrowedFds(ctx, s.fds[:]...)
}

// 侧通道失败发生在控制 RPC 发出之前。编排者换届时锚文件可能短暂
// 指向旧实例；每轮重新发现并重新复制 FD，避免复用已消费的 cookie。
func (c *Client) withFDLeaderRetry(ctx context.Context, stdio *Stdio,
	call func(context.Context, registrypb.RegistryClient) (int32, error)) (int32, error) {
	deadline := time.Now().Add(5 * time.Second)
	for {
		_, conn, rpc, err := c.dial(ctx)
		if err != nil {
			return 0, err
		}
		attached, release, err := stdio.attach(ctx)
		if err != nil {
			_ = conn.Close()
			return 0, err
		}
		result, err := call(attached, rpc)
		release()
		_ = conn.Close()
		if err == nil || !errors.Is(err, fdmux.ErrSideChannel) || time.Now().After(deadline) {
			return result, err
		}
		select {
		case <-ctx.Done():
			return 0, ctx.Err()
		case <-time.After(100 * time.Millisecond):
		}
	}
}

func (c *Client) Create(ctx context.Context, id, specJSON string, stdio *Stdio) (int32, error) {
	return c.withFDLeaderRetry(ctx, stdio, func(attached context.Context, rpc registrypb.RegistryClient) (int32, error) {
		reply, err := rpc.CreateContainer(attached, &registrypb.CreateContainerRequest{Id: id, SpecJson: specJSON})
		if err != nil {
			return 0, err
		}
		return reply.GetHostPid(), nil
	})
}

func (c *Client) Start(ctx context.Context, id string) (int32, error) {
	_, conn, rpc, err := c.dial(ctx)
	if err != nil {
		return 0, err
	}
	defer conn.Close()
	reply, err := rpc.StartContainer(ctx, &registrypb.ContainerRequest{Id: id})
	if err != nil {
		return 0, err
	}
	return reply.GetHostPid(), nil
}

// Wait 在编排者更替时重新发现；容器终态保存在同一集群库。
func (c *Client) Wait(ctx context.Context, id string) (int32, error) {
	for {
		anchor, conn, rpc, err := c.dial(ctx)
		if err != nil {
			return 0, err
		}
		reply, err := rpc.WaitContainer(ctx, &registrypb.ContainerRequest{Id: id})
		_ = conn.Close()
		if err == nil {
			return reply.GetExitCode(), nil
		}
		if ctx.Err() != nil {
			return 0, ctx.Err()
		}
		current, readErr := anchorfile.Read(c.dataDir)
		retry := readErr == nil && current.Term > anchor.Term
		if errors.Is(readErr, anchorfile.ErrNoLeader) {
			retry = true // 新编排者尚未发布的短暂窗口。
		}
		switch status.Code(err) {
		case codes.Unavailable, codes.Canceled, codes.DeadlineExceeded:
			retry = true // 旧 gRPC 服务停机先于锚文件更替。
		}
		if !retry {
			if readErr != nil {
				return 0, errors.Join(err, readErr)
			}
			return 0, err
		}
		select {
		case <-ctx.Done():
			return 0, ctx.Err()
		case <-time.After(100 * time.Millisecond):
		}
	}
}

func (c *Client) State(ctx context.Context, id string) (string, error) {
	_, conn, rpc, err := c.dial(ctx)
	if err != nil {
		return "", err
	}
	defer conn.Close()
	reply, err := rpc.ContainerState(ctx, &registrypb.ContainerRequest{Id: id})
	if err != nil {
		return "", err
	}
	return reply.GetOciStateJson(), nil
}

func (c *Client) Signal(ctx context.Context, id string, signo int32, all bool) error {
	_, conn, rpc, err := c.dial(ctx)
	if err != nil {
		return err
	}
	defer conn.Close()
	_, err = rpc.SignalContainer(ctx, &registrypb.SignalContainerRequest{Id: id, Signo: signo, All: all})
	return err
}

func (c *Client) Exec(ctx context.Context, id, processJSON string, stdio *Stdio) (int32, error) {
	return c.withFDLeaderRetry(ctx, stdio, func(attached context.Context, rpc registrypb.RegistryClient) (int32, error) {
		reply, err := rpc.ExecContainer(attached, &registrypb.ExecContainerRequest{Id: id, ProcessJson: processJSON})
		if err != nil {
			return 0, err
		}
		return reply.GetExitCode(), nil
	})
}

func (c *Client) Pause(ctx context.Context, id string) error {
	_, conn, rpc, err := c.dial(ctx)
	if err != nil {
		return err
	}
	defer conn.Close()
	_, err = rpc.PauseContainer(ctx, &registrypb.ContainerRequest{Id: id})
	return err
}

func (c *Client) Resume(ctx context.Context, id string) error {
	_, conn, rpc, err := c.dial(ctx)
	if err != nil {
		return err
	}
	defer conn.Close()
	_, err = rpc.ResumeContainer(ctx, &registrypb.ContainerRequest{Id: id})
	return err
}

func (c *Client) Delete(ctx context.Context, id string, force bool) error {
	_, conn, rpc, err := c.dial(ctx)
	if err != nil {
		return err
	}
	defer conn.Close()
	_, err = rpc.DeleteContainer(ctx, &registrypb.DeleteContainerRequest{Id: id, Force: force})
	return err
}

func (c *Client) List(ctx context.Context) (string, error) {
	_, conn, rpc, err := c.dial(ctx)
	if err != nil {
		return "", err
	}
	defer conn.Close()
	reply, err := rpc.ListContainers(ctx, &registrypb.Empty{})
	if err != nil {
		return "", err
	}
	containers := reply.GetContainers()
	if containers == nil {
		return "[]", nil
	}
	data, err := json.Marshal(containers)
	return string(data), err
}
