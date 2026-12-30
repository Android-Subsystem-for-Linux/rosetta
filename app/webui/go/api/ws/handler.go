package ws

import (
	"context"
	"encoding/json/v2"
	"log/slog"
	"net/http"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/coder/websocket"
	"github.com/labstack/echo/v5"

	"kit.getarcane.app/concurrency"
	"kit.getarcane.app/docker/streams/agg"

	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	containerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/container"
	diagnosticsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/diagnostics"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	systemInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system/children/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/jsonx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/ws"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	WebSocketHandler struct {
		// ctx ends after open connections were closed with StatusGoingAway on app shutdown.
		ctx                context.Context
		authService        *authInternal.AuthService
		projectService     *projectInternal.ProjectService
		containerService   *containerInternal.ContainerService
		systemService      *systemInternal.SystemService
		settingsService    *settingsInternal.SettingsService
		diagnosticsService *diagnosticsInternal.DiagnosticsService
		checkWSOrigin      func(*http.Request) bool
		activeConnections  map[string]int
		logStreams         map[string]*wsLogStream
		cpuCache           concurrency.Snapshot[float64]
		containersStatsHub *agg.Hub[containersStatsResult]

		projectLogStreamer   func(ctx context.Context, projectID string, logsChan chan<- string, opts types.LogStreamOptions) error
		containerLogStreamer func(ctx context.Context, containerID string, logsChan chan<- string, opts types.LogStreamOptions) error
		systemStatsCollector func(ctx context.Context) types.SystemStats
		cpuUsageReader       func(interval time.Duration) (float64, bool)
		conns                sync.Map
		containerStatsHubs   sync.Map
		systemStatsSampler   systemStatsSampler
		activeConnectionsMu  sync.Mutex
		logStreamsMu         sync.Mutex
	}
	systemStatsSampler struct {
		latest            concurrency.Snapshot[types.SystemStats]
		intervals         map[time.Duration]int
		cancel            context.CancelFunc
		ready             chan struct{}
		wake              chan struct{}
		clients           int
		effectiveInterval atomic.Int64
		lifecycleMu       sync.Mutex
		running           bool
	}
	HandlerParams struct {
		AppCtx             context.Context
		Group              *echo.Group
		ProjectService     *projectInternal.ProjectService
		ContainerService   *containerInternal.ContainerService
		SystemService      *systemInternal.SystemService
		DiagnosticsService *diagnosticsInternal.DiagnosticsService
		AuthMiddleware     *authInternal.AuthMiddleware
		AuthService        *authInternal.AuthService
		SettingsService    *settingsInternal.SettingsService
		Config             *config.Config
	}
)

var defaultWebSocketMetrics = ws.NewWebSocketMetrics()

func NewWebSocketHandler(p HandlerParams) {
	ctx, cancel := context.WithCancel(context.WithoutCancel(p.AppCtx))
	cpuSampler := host.NewCPUPercentSampler()
	handler := &WebSocketHandler{
		ctx:                ctx,
		authService:        p.AuthService,
		projectService:     p.ProjectService,
		containerService:   p.ContainerService,
		systemService:      p.SystemService,
		settingsService:    p.SettingsService,
		diagnosticsService: p.DiagnosticsService,
		activeConnections:  make(map[string]int),
		logStreams:         make(map[string]*wsLogStream),
		systemStatsSampler: systemStatsSampler{intervals: make(map[time.Duration]int)},
		containersStatsHub: &agg.Hub[containersStatsResult]{},
		cpuUsageReader: func(interval time.Duration) (float64, bool) {
			return cpuSampler.Read(ctx, interval)
		},
		checkWSOrigin: httpx.ValidateWebSocketOrigin(p.Config.GetAppURL()),
	}
	// Send the close frames before cancelling hubs, whose teardown closes connections without a handshake.
	context.AfterFunc(p.AppCtx, func() {
		var wg sync.WaitGroup
		handler.conns.Range(func(key, _ any) bool {
			wg.Go(func() {
				_ = key.(*websocket.Conn).Close(websocket.StatusGoingAway, "server shutting down")
			})
			return true
		})
		wg.Wait()
		cancel()
	})
	middleware.RegisterEchoRoutes(p.Group, slices.Concat(handler.proxiedRoutes(), handler.diagnosticsRoutes()), p.AuthMiddleware.WithAdminNotRequired().Add())
}

// The returned unregister func must be called exactly once when the connection ends.
func (h *WebSocketHandler) acceptWS(c *echo.Context, kind, resourceID string) (*websocket.Conn, func(), bool) {
	req := c.Request()
	conn, err := ws.Accept(c.Response(), req, h.checkWSOrigin)
	if err != nil {
		slog.DebugContext(req.Context(), "websocket accept failed", "kind", kind, "resourceId", resourceID, "error", err)
		return nil, nil, false
	}
	userID, _ := c.Get("userID").(string)
	info := types.WebSocketConnectionInfo{
		Kind:       kind,
		EnvID:      c.Param("id"),
		ResourceID: resourceID,
		ClientIP:   c.RealIP(),
		UserID:     userID,
		UserAgent:  req.Header.Get("User-Agent"),
	}
	connID := defaultWebSocketMetrics.RegisterConnection(info)
	h.conns.Store(conn, struct{}{})
	// Hub-served sockets outlive the request, so the watcher stops on unregister instead.
	watchCtx, stopWatch := context.WithCancel(context.WithoutCancel(req.Context()))
	// Only session logins are re-checked.
	if sessionID, _ := c.Get(string(middleware.ContextKeyCurrentSessionID)).(string); sessionID != "" {
		go ws.WatchAccess(watchCtx, func() {
			if closeErr := conn.Close(websocket.StatusPolicyViolation, "session ended"); closeErr != nil {
				slog.DebugContext(watchCtx, "Failed to close websocket after session ended", "error", closeErr)
			}
		}, func(ctx context.Context) error {
			return h.authService.CheckSessionActive(ctx, userID, sessionID)
		})
	}
	return conn, func() {
		stopWatch()
		h.conns.Delete(conn)
		defaultWebSocketMetrics.UnregisterConnection(connID)
	}, true
}

func requireWSParam(c *echo.Context, param, label string) (string, bool, error) {
	value := c.Param(param)
	if strings.TrimSpace(value) == "" {
		return "", false, c.JSON(http.StatusBadRequest, map[string]any{"success": false, "error": label + " is required"})
	}
	return value, true, nil
}

func writeWSJSON(ctx context.Context, conn *websocket.Conn, v any) error {
	b, err := json.Marshal(v, jsonx.DurationNano)
	if err != nil {
		return err
	}
	return writeWSMessage(ctx, conn, b)
}

func writeWSMessage(ctx context.Context, conn *websocket.Conn, b []byte) error {
	wctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	return conn.Write(wctx, websocket.MessageText, b)
}
