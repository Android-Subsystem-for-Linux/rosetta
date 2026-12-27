package agent

import (
	"compress/gzip"
	"context"
	"errors"
	"net"
	"net/http"
	"strings"
	"time"

	"github.com/hashicorp/yamux"
	"github.com/klauspost/compress/gzhttp"
	"google.golang.org/grpc"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/test/bufconn"

	tunnelpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/webui"
)

// serveFakeMuxSession runs a minimal yamux HTTP server over rw for server-side tunnel tests.
func serveFakeMuxSession(ctx context.Context, rw *muxConn, streamWindowMiB int, handler http.Handler) error {
	compress, err := gzhttp.NewWrapper(
		gzhttp.MinSize(muxCompressMinSize),
		gzhttp.CompressionLevel(gzip.BestSpeed),
		gzhttp.ContentTypes([]string{"application/json", "application/problem+json", "text/plain"}),
	)
	if err != nil {
		_ = rw.Close()
		return err
	}
	compressed := compress(handler)

	session, err := yamux.Client(rw, newMuxConfig(streamWindowMiB))
	if err != nil {
		_ = rw.Close()
		return err
	}
	srv := &http.Server{
		Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if rw.pendingLimit.Load() >= muxMaxPendingWrite {
				handler.ServeHTTP(w, r)
				return
			}
			compressed.ServeHTTP(w, r)
		}),
		ReadHeaderTimeout: 30 * time.Second,
		IdleTimeout:       180 * time.Second,
		BaseContext:       func(net.Listener) context.Context { return ctx },
	}
	defer func() { _ = srv.Close() }()

	serveDone := make(chan error, 1)
	go func() { serveDone <- srv.Serve(muxListener{Session: session, conn: rw}) }()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-session.CloseChan():
		return ErrTunnelConnectionClosed
	case serveErr := <-serveDone:
		return serveErr
	}
}

func startTestGRPCTunnelServer(tunnels *TunnelRegistry, envID string) (*bufconn.Listener, *grpc.Server) {
	lis := bufconn.Listen(1024 * 1024)
	tunnelServer := NewTunnelServer(TunnelServerOptions{
		StreamWindowMiB: testStreamWindowMiB,
		Registry:        tunnels,
		Resolver: func(_ context.Context, token string) (string, error) {
			if token != "valid-token" {
				return "", errors.New("invalid token")
			}
			return envID, nil
		},
		MTLS: NewMTLS(MTLSConfig{}),
	})
	grpcServer := grpc.NewServer(tunnelServer.GRPCServerOptions()...)
	tunnelpb.RegisterTunnelServiceServer(grpcServer, tunnelServer)
	return lis, grpcServer
}

func testGRPCOutgoingContext(ctx context.Context, token string) context.Context {
	return metadata.NewOutgoingContext(ctx, metadata.Pairs(strings.ToLower(HeaderAgentToken), token))
}
