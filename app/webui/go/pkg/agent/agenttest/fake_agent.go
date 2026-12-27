package agenttest

import (
	"bytes"
	"context"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/coder/websocket"
	"github.com/go-openapi/testify/v2/require"
	"github.com/hashicorp/yamux"
	"github.com/labstack/echo/v5"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/agent"
)

type wsBinaryConn struct {
	conn   *websocket.Conn
	ctx    context.Context
	mu     sync.Mutex
	unread bytes.Buffer
	closed bool
}

func (c *wsBinaryConn) Read(p []byte) (int, error) {
	for c.unread.Len() == 0 {
		messageType, r, err := c.conn.Reader(c.ctx)
		if err != nil {
			return 0, err
		}
		if messageType != websocket.MessageBinary {
			continue
		}
		c.unread.Reset()
		if _, err := c.unread.ReadFrom(r); err != nil {
			return 0, err
		}
	}
	return c.unread.Read(p)
}

func (c *wsBinaryConn) Write(p []byte) (int, error) {
	wctx, cancel := context.WithTimeout(c.ctx, 30*time.Second)
	defer cancel()
	if err := c.conn.Write(wctx, websocket.MessageBinary, p); err != nil {
		return 0, err
	}
	return len(p), nil
}

func (c *wsBinaryConn) Close() error {
	c.mu.Lock()
	already := c.closed
	c.closed = true
	c.mu.Unlock()
	if already {
		return nil
	}
	return c.conn.Close(websocket.StatusNormalClosure, "")
}

func (c *wsBinaryConn) LocalAddr() net.Addr              { return fakeAddr{} }
func (c *wsBinaryConn) RemoteAddr() net.Addr             { return fakeAddr{} }
func (c *wsBinaryConn) SetDeadline(time.Time) error      { return nil }
func (c *wsBinaryConn) SetReadDeadline(time.Time) error  { return nil }
func (c *wsBinaryConn) SetWriteDeadline(time.Time) error { return nil }

type fakeAddr struct{}

func (fakeAddr) Network() string { return "ws" }
func (fakeAddr) String() string  { return "fake-agent" }

// ConnectFakeAgent starts a TunnelServer over WebSocket, connects a minimal yamux fake agent serving handler,
// and waits until envID becomes active in tunnels.
func ConnectFakeAgent(t *testing.T, tunnels *agent.TunnelRegistry, envID string, handler http.Handler) {
	t.Helper()

	manager := echo.New()
	manager.GET("/api/tunnel/connect", agent.NewTunnelServer(agent.TunnelServerOptions{
		StreamWindowMiB: func() int { return 16 },
		Registry:        tunnels,
		Resolver: func(context.Context, string) (string, error) {
			return envID, nil
		},
		MTLS: agent.NewMTLS(agent.MTLSConfig{}),
	}).HandleConnect)
	managerServer := httptest.NewServer(manager)
	t.Cleanup(managerServer.Close)

	ctx, cancel := context.WithCancel(context.WithoutCancel(t.Context()))
	wsURL := "ws" + strings.TrimPrefix(managerServer.URL, "http") + "/api/tunnel/connect"
	conn, _, err := websocket.Dial(ctx, wsURL, nil)
	require.NoError(t, err)

	tunnelConn := agent.NewWebSocketTunnelConn(conn)
	require.NoError(t, tunnelConn.Send(&agent.TunnelMessage{
		Type:         agent.MessageTypeRegister,
		AgentToken:   "agent-" + envID,
		Capabilities: []string{
			"mux-v1",
			agent.TunnelCapabilityForwardedPermissions,
			agent.TunnelCapabilityForwardedGlobalAdmin,
		},
	}))
	resp, err := tunnelConn.Receive()
	require.NoError(t, err)
	require.True(t, resp.Accepted, "fake agent registration rejected: %s", resp.Error)

	cfg := yamux.DefaultConfig()
	cfg.MaxStreamWindowSize = 16 << 20
	session, err := yamux.Client(&wsBinaryConn{conn: conn, ctx: ctx}, cfg)
	require.NoError(t, err)

	srv := &http.Server{
		Handler:           handler,
		ReadHeaderTimeout: 30 * time.Second,
		IdleTimeout:       180 * time.Second,
		BaseContext:       func(net.Listener) context.Context { return ctx },
	}
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = srv.Serve(session)
	}()

	t.Cleanup(func() {
		cancel()
		_ = srv.Close()
		_ = session.Close()
		_ = conn.CloseNow()
		tunnels.Unregister(envID)
		<-done
	})

	require.True(t, tunnels.WaitForActive(t.Context(), envID, agent.WaitForActiveOptions{Timeout: 5 * time.Second}).IsPresent())
}
