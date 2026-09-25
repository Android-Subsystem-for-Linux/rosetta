//go:build linux || android

package registry

import (
	"context"
	"fmt"
	"net"
	"net/url"
	"time"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	_ "github.com/LukeXeon/rosetta/core/internal/kratosinit"
	"github.com/LukeXeon/rosetta/core/pkg/control/cluster"
	"github.com/LukeXeon/rosetta/core/pkg/transport/fdmux"
	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
	"github.com/go-kratos/kratos/v3/middleware/metadata"
	kg "github.com/go-kratos/kratos/v3/transport/grpc"
	gogrpc "google.golang.org/grpc"
)

type Runtime struct {
	store  *cluster.Store
	server *Server
	grpc   *kg.Server
	side   *fdmux.SideServer
}

func NewRuntime(dataDir string, self cluster.Member, reaper Reaper) (*Runtime, error) {
	if self.ID == "" {
		return nil, fmt.Errorf("registry: 成员 ID 为空")
	}
	name := "rosetta.registry." + self.ID
	self.RegistryEndpoint = uds.DirectTarget(name)
	store, err := cluster.Open(dataDir)
	if err != nil {
		return nil, err
	}
	listener, err := uds.Listen(name)
	if err != nil {
		_ = store.Close()
		return nil, err
	}
	rendezvous := fdmux.NewRendezvous()
	side, err := fdmux.ServeSide(name, rendezvous)
	if err != nil {
		_ = listener.Close()
		rendezvous.Close()
		_ = store.Close()
		return nil, err
	}
	server := NewServer(store, dataDir, self, reaper)
	endpoint, err := url.Parse(uds.DirectTarget(name))
	if err != nil {
		_ = side.Close()
		_ = listener.Close()
		_ = store.Close()
		return nil, err
	}
	grpcServer := kg.NewServer(
		kg.Listener(listener), kg.Endpoint(endpoint),
		kg.Middleware(metadata.Server(), fdmux.Server(rendezvous)),
		kg.Timeout(0),
	)
	registrypb.RegisterRegistryServer(grpcServer, server)
	return &Runtime{store: store, server: server, grpc: grpcServer, side: side}, nil
}

func (rt *Runtime) Store() *cluster.Store { return rt.store }
func (rt *Runtime) Server() *Server       { return rt.server }

func (rt *Runtime) Start(ctx context.Context) error {
	rt.server.startElection()
	return rt.grpc.Start(ctx)
}

func (rt *Runtime) Stop(ctx context.Context) error {
	rt.server.stopElection()
	err := rt.grpc.Stop(ctx)
	_ = rt.side.Close()
	rt.server.releaseLeader()
	if closeErr := rt.store.Close(); err == nil {
		err = closeErr
	}
	return err
}

// DialInstance 直拨一个已知 Registry/Worker 实例，零 FD RPC 零侧通道。
func DialInstance(ctx context.Context, instanceName string, timeout time.Duration) (*gogrpc.ClientConn, error) {
	return kg.NewClient(ctx,
		kg.WithEndpoint(uds.DirectTarget(instanceName)),
		kg.WithMiddleware(fdmux.Client(instanceName), metadata.Client()),
		kg.WithOptions(gogrpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return uds.Dial(ctx, instanceName)
		})),
		kg.WithTimeout(timeout),
	)
}
