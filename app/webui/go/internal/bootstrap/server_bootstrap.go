package bootstrap

import (
	"context"
	"encoding/json/v2"
	"log/slog"
	"net"
	"net/http"
	"path"
	"slices"
	"strings"
	"time"

	"github.com/labstack/echo/v5"
	echomiddleware "github.com/labstack/echo/v5/middleware"
	"github.com/pires/go-proxyproto"
	slogecho "github.com/samber/slog-echo/v2"
	"go.uber.org/fx"
	"google.golang.org/grpc"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/api"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/api/ws"
	apikeyInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/apikey"
	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	webhookInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/webhook"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/agent"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/cookie"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/startup"
	tunnelpb "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/proto/tunnel/v1"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	RouterParams struct {
		fx.In

		Context        context.Context
		Lifecycle      fx.Lifecycle
		Config         *config.Config
		HandlerDeps    api.HandlerDeps
		ManagerDeps    api.ManagerHandlerDeps
		AuthMiddleware *authInternal.AuthMiddleware
		TunnelRegistry *agent.TunnelRegistry
		TunnelServer   *agent.TunnelServer
	}

	HTTPServerParams struct {
		fx.In

		AppCtx          context.Context
		Config          *config.Config
		Router          *echo.Echo
		TunnelServer    *agent.TunnelServer
		SettingsService *settingsInternal.SettingsService
		Listener        net.Listener `name:"httpListener" optional:"true"`
	}

	initializeManagerStartupStateParams struct {
		fx.In

		AppCtx context.Context
		Config *config.Config
		DB     *database.DB

		Settings    *settingsInternal.SettingsService
		Environment *environmentInternal.EnvironmentService
		Role        *roleInternal.RoleService
		User        *userInternal.UserService
		ApiKey      *apikeyInternal.ApiKeyService
	}
)

var loggerSkipPatterns = []string{
	"GET /api/agents/*/ws/containers/stats",
	"GET /api/agents/*/ws/containers/*/logs",
	"GET /api/agents/*/ws/containers/*/stats",
	"GET /api/agents/*/ws/containers/*/terminal",
	"GET /api/agents/*/ws/containers/*/attach",
	"GET /api/agents/*/ws/projects/*/logs",
	"GET /api/agents/*/ws/system/stats",
	"GET /api/stream",
	"GET /_app/*",
	"GET /__rosetta_fonts/*",
	"GET /img",
	"GET /api/health",
	"HEAD /api/health",
	"GET /api/app/images/*",
	"PUT /api/agents/*/uploads/*/*/chunks/*",
}

func ServerOptions() fx.Option {
	return fx.Options(
		fx.Provide(
			func(cfg *config.Config) *agent.MTLS {
				return buildAgentRuntimeConfig(cfg).MTLS
			},
			newRouter,
			newTunnelServer,
			NewHTTPServer,
		),
	)
}

func ManagerOptions() fx.Option {
	return fx.Invoke(registerWebhookLifecycle, initializeManagerStartupState)
}

func registerWebhookLifecycle(lc fx.Lifecycle, service *webhookInternal.WebhookService) {
	lc.Append(fx.Hook{
		OnStart: service.LoadTokenHashes,
		OnStop: func(ctx context.Context) error {
			if err := service.DrainActions(ctx); err != nil {
				slog.WarnContext(ctx, "shutdown proceeding with webhook actions still in flight", "error", err)
			}
			return nil
		},
	})
}

func newRouter(p RouterParams) *echo.Echo {
	e := echo.NewWithConfig(echo.Config{
		Router: echo.NewRouter(echo.RouterConfig{AllowOverwritingRoute: true, UnescapePathParamValues: true}),
	})

	var trustedProxyNets []*net.IPNet
	trustOpts := []echo.TrustOption{echo.TrustLoopback(false), echo.TrustLinkLocal(false), echo.TrustPrivateNet(false)}
	for cidr := range strings.SplitSeq(p.Config.TrustedProxies, ",") {
		cidr = strings.TrimSpace(cidr)
		if cidr == "" {
			continue
		}
		_, ipnet, err := net.ParseCIDR(cidr)
		if err != nil {
			continue
		}
		trustedProxyNets = append(trustedProxyNets, ipnet)
		trustOpts = append(trustOpts, echo.TrustIPRange(ipnet))
	}
	if len(trustedProxyNets) == 0 {
		e.IPExtractor = echo.ExtractIPDirect()
	} else {
		e.IPExtractor = echo.ExtractIPFromXFFHeader(trustOpts...)
	}

	e.Use(echomiddleware.Recover())
	e.Use(echomiddleware.RequestID())
	e.Use(middleware.RejectDotSegmentParams)
	requestLogger := slogecho.NewWithConfig(slog.Default(), slogecho.Config{
		DefaultLevel:     slog.LevelInfo,
		ClientErrorLevel: slog.LevelWarn,
		ServerErrorLevel: slog.LevelError,
		Filters: []slogecho.Filter{func(c *echo.Context, _ error) bool {
			mp := c.Request().Method + " " + c.Request().URL.Path
			return !slices.ContainsFunc(loggerSkipPatterns, func(pat string) bool {
				if prefix, ok := strings.CutSuffix(pat, "/*"); ok && strings.HasPrefix(mp, prefix) {
					return true
				}
				matched, _ := path.Match(pat, mp)
				return matched
			})
		}},
		WithRequestID: true,
	})
	e.Use(func(next echo.HandlerFunc) echo.HandlerFunc {
		logged := requestLogger(next)
		return func(c *echo.Context) error {
			if c.Request().Body == nil {
				c.Request().Body = http.NoBody
			}
			return logged(c)
		}
	})
	e.Use(echomiddleware.SecureWithConfig(echomiddleware.SecureConfig{
		ContentTypeNosniff:    "nosniff",
		XFrameOptions:         "SAMEORIGIN",
		ContentSecurityPolicy: "frame-ancestors 'self'; base-uri 'self'; object-src 'none'",
	}))
	e.Use(secureCookieContextMiddleware(trustedProxyNets))
	e.Use(middleware.NewCORSMiddleware(p.Config).Add())
	e.Use(middleware.NewCSRFMiddleware(p.Config).Add())

	apiGroup := e.Group("/api")
	apiGroup.Use(middleware.NewCompressionMiddleware())
	apiGroup.Use(middleware.PerIPRateLimitForPaths([]string{"/api/auth/login", "/api/auth/password"}, 5, 5))
	apiGroup.Use(middleware.PerIPRateLimitForPaths([]string{"/api/auth/refresh"}, 30, 30))
	apiGroup.Use(middleware.PerIPRateLimitForPaths([]string{"/api/agents/enroll"}, 30, 10))
	apiGroup.Use(middleware.PerIPRateLimitForPaths([]string{"/api/search"}, 60, 15))
	apiGroup.Use(middleware.PerTokenRateLimitForPaths(
		[]string{"/api/webhooks/trigger/:token"}, 60, 10,
		func(c *echo.Context) string { return c.Param("token") },
		p.ManagerDeps.Webhook.Service().IsKnownToken,
	))
	apiGroup.Use(middleware.PerTokenRateLimitForPaths(
		[]string{"/api/events"}, 600, 2*eventInternal.DaemonEventBatchSize,
		func(c *echo.Context) string {
			return strings.TrimSpace(c.Request().Header.Get(middleware.HeaderAgentToken))
		},
		p.HandlerDeps.EnvironmentService.IsKnownAccessToken,
	))

	envResolver := func(ctx context.Context, id string) (*string, bool, error) {
		env, err := p.HandlerDeps.EnvironmentService.GetEnvironmentByIDCached(ctx, id)
		if err != nil {
			return nil, false, err
		}
		return env.AccessToken, env.Enabled, nil
	}

	permissionMatcher := authz.NewPermissionMatcher()
	envProxyMiddleware := middleware.NewEnvironmentProxyMiddleware(middleware.EnvironmentProxyConfig{
		LocalID:       types.LocalDockerEnvironmentID,
		ParamName:     "id",
		Resolver:      envResolver,
		AuthValidator: createAuthValidator(p.HandlerDeps, p.ManagerDeps),
		SessionCheck:  p.HandlerDeps.AuthService.CheckSessionActive,
		Matcher:       permissionMatcher,
		Registry:      p.TunnelRegistry,
		CheckOrigin:   httpx.ValidateWebSocketOrigin(p.Config.GetAppURL()),
	})
	apiGroup.Use(middleware.NewEnvironmentScopeMiddleware(func(ctx context.Context, id string) (types.EnvironmentRef, error) {
		env, err := p.HandlerDeps.EnvironmentService.GetEnvironmentByIDCached(ctx, id)
		if err != nil {
			return types.EnvironmentRef{}, err
		}
		return types.EnvironmentRef{ID: id, Name: environmentInternal.DisplayName(id, env.Name)}, nil
	}, permissionMatcher, func(ctx context.Context) int {
		return p.HandlerDeps.Settings.Service().GetIntSetting(ctx, "allEnvironmentsLimit")
	}))
	apiGroup.Use(envProxyMiddleware)

	middleware.RegisterEchoRoutes(apiGroup, tunnelRoutes(p.TunnelServer))

	humaAPI := api.SetupAPI(api.SetupParams{
		Echo:        e,
		Group:       apiGroup,
		AppContext:  handlerutil.NewActivityAppContext(p.Context),
		Config:      p.Config,
		Deps:        p.HandlerDeps,
		ManagerDeps: p.ManagerDeps,
		Tunnel:      p.TunnelServer,
	})

	permissionMatcher.CollectFromHumaAPI(humaAPI)
	ws.AddProxiedPermissions(permissionMatcher)
	permissionMatcher.AddDenied(http.MethodGet, "/templates/variables")
	permissionMatcher.AddDenied(http.MethodPut, "/templates/variables")

	ws.NewWebSocketHandler(ws.HandlerParams{
		AppCtx:             p.Context,
		Group:              apiGroup,
		ProjectService:     p.HandlerDeps.Project.Service(),
		ContainerService:   p.HandlerDeps.Container.Service(),
		SystemService:      p.HandlerDeps.System.Service(),
		DiagnosticsService: p.HandlerDeps.Diagnostics,
		AuthMiddleware:     p.AuthMiddleware,
		AuthService:        p.HandlerDeps.AuthService,
		SettingsService:    p.HandlerDeps.Settings.Service(),
		Config:             p.Config,
	})

	apiNotFound := func(c *echo.Context) error {
		return c.JSON(http.StatusNotFound, map[string]any{
			"success": false,
			"error":   "API endpoint not found: " + c.Request().URL.Path,
		})
	}
	apiGroup.RouteNotFound("", apiNotFound)
	apiGroup.RouteNotFound("/*", apiNotFound)
	return e
}

func NewHTTPServer(lc fx.Lifecycle, p HTTPServerParams) (*http.Server, error) {
	grpcServer := grpc.NewServer(p.TunnelServer.GRPCServerOptions()...)
	tunnelpb.RegisterTunnelServiceServer(grpcServer, p.TunnelServer)
	lc.Append(fx.Hook{OnStop: func(ctx context.Context) error {
		stopped := make(chan struct{})
		go func() {
			grpcServer.GracefulStop()
			close(stopped)
		}()
		select {
		case <-stopped:
		case <-time.After(2 * time.Second):
			grpcServer.Stop()
			<-stopped
		case <-ctx.Done():
			grpcServer.Stop()
			return ctx.Err()
		}
		return nil
	}})

	tunnelHandler := agent.GRPCTunnelHandler(agent.GRPCTunnelHandlerConfig{
		GRPC:      grpcServer,
		Next:      p.Router,
		ExtractIP: p.Router.IPExtractor,
	})
	var protocols http.Protocols
	protocols.SetHTTP1(true)
	protocols.SetHTTP2(false)
	protocols.SetUnencryptedHTTP2(true)
	httpHandler := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.ProtoMajor == 2 && r.TLS == nil {
			httpx.ClearReadDeadline(r.Context())
		}
		tunnelHandler.ServeHTTP(w, r)
	})

	trustedProxyRanges := strings.Fields(strings.ReplaceAll(p.Config.TrustedProxies, ",", " "))
	proxyPolicy, proxyPolicyErr := proxyproto.PolicyFromRanges(trustedProxyRanges, proxyproto.USE, proxyproto.SKIP)
	http2Window := p.SettingsService.GetSettingsConfig().HTTP2ReceiveWindowMb.AsInt() << 20
	baseCtx, cancelBase := context.WithCancel(context.Background()) //nolint:forbidigo // HTTP requests need a root without the application lifecycle marker.
	srv := &http.Server{
		Addr:              p.Config.ListenAddr(),
		Handler:           httpHandler,
		Protocols:         &protocols,
		ReadHeaderTimeout: 5 * time.Second,
		IdleTimeout:       120 * time.Second,
		BaseContext:       func(net.Listener) context.Context { return baseCtx },
		ConnContext:       httpx.WithConn,
		HTTP2: &http.HTTP2Config{
			MaxReceiveBufferPerStream:     http2Window,
			MaxReceiveBufferPerConnection: 2 * http2Window,
			SendPingTimeout:               30 * time.Second,
			PingTimeout:                   10 * time.Second,
		},
	}

	lc.Append(fx.Hook{
		OnStart: func(ctx context.Context) error {
			listener := p.Listener
			if listener == nil {
				var listenErr error
				listener, listenErr = new(net.ListenConfig).Listen(ctx, "tcp", srv.Addr)
				if listenErr != nil {
					cancelBase()
					return listenErr
				}
			}
			srv.Addr = listener.Addr().String()
			if len(trustedProxyRanges) > 0 && proxyPolicyErr == nil && p.Listener == nil {
				listener = &proxyproto.Listener{
					Listener:   listener,
					ConnPolicy: proxyPolicy,
				}
			}
			slog.InfoContext(ctx, "Starting HTTP server", "addr", srv.Addr)
			go func() {
				defer func() { _ = listener.Close() }()
				if serveErr := srv.Serve(listener); serveErr != nil && serveErr != http.ErrServerClosed {
					slog.ErrorContext(p.AppCtx, "HTTP server exited with error", "error", serveErr)
				}
			}()
			return nil
		},
		OnStop: func(ctx context.Context) error {
			shutdownDone := make(chan error, 1)
			go func() { shutdownDone <- srv.Shutdown(ctx) }()
			drainTimer := time.NewTimer(3 * time.Second)
			var shutdownErr error
			select {
			case shutdownErr = <-shutdownDone:
				drainTimer.Stop()
				cancelBase()
			case <-drainTimer.C:
				cancelBase()
				shutdownErr = <-shutdownDone
			}
			return shutdownErr
		},
	})
	return srv, nil
}

func createAuthValidator(deps api.HandlerDeps, mgrDeps api.ManagerHandlerDeps) middleware.AuthValidator {
	resolveUser := func(ctx context.Context, user *types.Actor) *authz.PermissionSet {
		ps, err := deps.RoleService.ResolvePermissions(ctx, user.ID)
		if err != nil || ps == nil {
			return authz.NewPermissionSet()
		}
		return ps
	}
	resolveKey := func(ctx context.Context, keyID string) *authz.PermissionSet {
		ps, err := deps.RoleService.ResolveApiKeyPermissions(ctx, keyID)
		if err != nil || ps == nil {
			return authz.NewPermissionSet()
		}
		return ps
	}
	return func(ctx context.Context, c *echo.Context) (*authz.PermissionSet, *types.Actor, *string, bool) {
		req := c.Request()
		if apiKey := req.Header.Get(middleware.HeaderApiKey); apiKey != "" {
			key, err := deps.ApiKeyService.ValidateRawApiKey(ctx, apiKey)
			if err != nil {
				return nil, nil, nil, false
			}
			if key.UserID != nil {
				u, userErr := mgrDeps.User.Service().GetUserByID(ctx, *key.UserID)
				if userErr != nil || u.Disabled {
					return nil, nil, nil, false
				}
				if key.Kind != apikeyInternal.ApiKeyKindPersonal {
					return resolveKey(ctx, key.ID), u.Actor(), nil, true
				}
				return resolveUser(ctx, u.Actor()), u.Actor(), nil, true
			}
			if key.EnvironmentID != nil {
				return authz.EnvironmentPermissionSet(*key.EnvironmentID), nil, key.EnvironmentID, true
			}
			return nil, nil, nil, false
		}

		verify := deps.AuthService.VerifyBrowserToken
		token, err := cookie.GetTokenCookie(req)
		if bearer, ok := strings.CutPrefix(req.Header.Get("Authorization"), "Bearer "); ok {
			verify, token, err = deps.AuthService.VerifyToken, bearer, nil
		}
		if err != nil || token == "" {
			return nil, nil, nil, false
		}
		u, sessionID, sessionSource, err := verify(ctx, token)
		if err != nil || u == nil || deps.AuthService.RequirePasswordChanged(u, "") != nil {
			return nil, nil, nil, false
		}
		c.Set(string(middleware.ContextKeyUserID), u.ID)
		c.Set(string(middleware.ContextKeyCurrentSessionID), sessionID)
		c.Set(string(middleware.ContextKeyCurrentSessionSource), sessionSource)
		return resolveUser(ctx, u.Actor()), u.Actor(), nil, true
	}
}

func secureCookieContextMiddleware(trustedProxyNets []*net.IPNet) echo.MiddlewareFunc {
	return func(next echo.HandlerFunc) echo.HandlerFunc {
		return func(c *echo.Context) error {
			req := c.Request()
			secure := req.TLS != nil
			if !secure && len(trustedProxyNets) > 0 && strings.EqualFold(req.Header.Get("X-Forwarded-Proto"), "https") {
				host, _, err := net.SplitHostPort(req.RemoteAddr)
				if err != nil {
					host = req.RemoteAddr
				}
				if ip := net.ParseIP(host); ip != nil {
					secure = slices.ContainsFunc(trustedProxyNets, func(n *net.IPNet) bool { return n.Contains(ip) })
				}
			}
			if secure {
				c.SetRequest(req.WithContext(context.WithValue(req.Context(), cookie.SecureCookieContextKey{}, true)))
			}
			return next(c)
		}
	}
}

func initializeManagerStartupState(p initializeManagerStartupStateParams) error {
	if err := p.Environment.ReconcileAgentStatusesOnStartup(p.AppCtx); err != nil {
		slog.WarnContext(p.AppCtx, "Failed to reconcile agent environment statuses on startup", "error", err)
	}
	startup.InitializeNonAgentFeatures(p.AppCtx,
		p.Role.EnsureBuiltInRoles,
		func(ctx context.Context) error {
			if err := p.Role.BackfillLegacyRoleAssignments(ctx); err != nil {
				slog.WarnContext(ctx, "Failed to backfill legacy role assignments before admin bootstrap", "error", err)
			}
			if p.Config.DefaultAdminDisabled {
				return nil
			}
			return p.User.CreateDefaultAdmin(ctx, userInternal.DefaultAdminOptions{
				Username:       p.Config.DefaultAdminUsername,
				Password:       p.Config.DefaultAdminPassword,
				PasswordPolicy: p.Settings.GetSettingsConfig().PasswordPolicy(),
				DataDirectory:  p.Config.ResolvedDataDir(),
			})
		},
		func(ctx context.Context) error {
			return p.ApiKey.ReconcileDefaultAdminAPIKey(ctx, p.Config.DefaultAdminUsername, p.Config.AdminStaticAPIKey)
		},
	)
	if err := p.ApiKey.BackfillApiKeyPermissions(p.AppCtx); err != nil {
		slog.WarnContext(p.AppCtx, "Failed to backfill API key permissions", "error", err)
	}
	if err := p.Role.AssertGlobalAdminExists(p.AppCtx, p.DB.WithContext(p.AppCtx)); err != nil {
		slog.ErrorContext(p.AppCtx, "RBAC global admin guard failed", "error", err)
	}
	return nil
}

func buildAgentRuntimeConfig(cfg *config.Config) *agent.Config {
	return &agent.Config{
		MTLS: agent.NewMTLS(agent.MTLSConfig{
			Mode:       cfg.AgentMTLSMode,
			CAFile:     cfg.AgentMTLSCAFile,
			CertFile:   cfg.AgentMTLSCertFile,
			KeyFile:    cfg.AgentMTLSKeyFile,
			ServerName: cfg.AgentMTLSServerName,
			AssetsDir:  cfg.AgentMTLSAssetsDir,
			AppURL:     cfg.GetAppURL(),
		}),
		AgentTransport:         cfg.AgentTransport,
		AgentReconnectInterval: cfg.AgentReconnectInterval,
	}
}

func EchoRoutePermissions() []authz.PermissionRoute {
	permissionRoutes := api.SpecRoutes()
	for _, route := range slices.Concat(tunnelRoutes(nil), ws.Routes()) {
		permissionRoutes = append(permissionRoutes, route.PermissionRoute)
	}
	return permissionRoutes
}

type tunnelServerParams struct {
	fx.In

	Lifecycle       fx.Lifecycle
	AppCtx          context.Context
	MTLS            *agent.MTLS
	Registry        *agent.TunnelRegistry
	Environment     *environmentInternal.EnvironmentService
	Event           *eventInternal.EventService
	SettingsService *settingsInternal.SettingsService
}

func newTunnelServer(p tunnelServerParams) *agent.TunnelServer {
	srv := agent.NewTunnelServer(agent.TunnelServerOptions{
		MTLS:     p.MTLS,
		Registry: p.Registry,
		Resolver: func(ctx context.Context, token string) (string, error) {
			return p.Environment.ResolveAgentEnvironmentByToken(ctx, token)
		},
		StatusCallback: func(ctx context.Context, envID string, state agent.ConnectionState) {
			var status environmentInternal.EnvironmentStatus
			switch state {
			case agent.ConnectionStateOnline:
				status = environmentInternal.EnvironmentStatusOnline
			case agent.ConnectionStateUnresponsive:
				status = environmentInternal.EnvironmentStatusError
			default:
				status = environmentInternal.EnvironmentStatusOffline
			}
			if err := p.Environment.UpdateEnvironmentConnectionState(ctx, envID, status); err != nil {
				slog.WarnContext(ctx, "Failed to update tunnel environment status", "envId", envID, "state", state, "error", err)
			}
		},
		EventCallback: func(ctx context.Context, envID string, ev *agent.TunnelEvent) error {
			req := eventInternal.CreateEventRequest{
				Type:        eventInternal.EventType(ev.Type),
				Severity:    eventInternal.EventSeverity(ev.Severity),
				Title:       ev.Title,
				Description: ev.Description,
			}
			if ev.ResourceType != "" {
				req.ResourceType = &ev.ResourceType
			}
			if ev.ResourceID != "" {
				req.ResourceID = &ev.ResourceID
			}
			if ev.ResourceName != "" {
				req.ResourceName = &ev.ResourceName
			}
			if ev.UserID != "" {
				req.UserID = &ev.UserID
			}
			if ev.Username != "" {
				req.Username = &ev.Username
			}
			if len(ev.MetadataJSON) > 0 {
				var metadata database.JSON
				if err := json.Unmarshal(ev.MetadataJSON, &metadata); err != nil {
					slog.WarnContext(ctx, "Failed to decode tunnel event metadata", "envId", envID, "type", ev.Type, "error", err)
				} else {
					req.Metadata = metadata
				}
			}
			_, err := p.Event.IngestAgentEvent(ctx, envID, req)
			return err
		},
		StreamWindowMiB: func() int {
			return p.SettingsService.GetSettingsConfig().AgentTunnelStreamWindowMb.AsInt()
		},
	})
	stopCtx, cancel := context.WithCancel(p.AppCtx)
	p.Lifecycle.Append(fx.Hook{
		OnStart: func(context.Context) error {
			go srv.StartCleanupLoop(stopCtx)
			return nil
		},
		OnStop: func(context.Context) error {
			cancel()
			return nil
		},
	})
	return srv
}

func tunnelRoutes(srv *agent.TunnelServer) []middleware.EchoRoute {
	var connect echo.HandlerFunc
	if srv != nil {
		connect = srv.HandleConnect
	}
	return []middleware.EchoRoute{
		{
			PermissionRoute: authz.PermissionRoute{
				Method: http.MethodGet,
				Path:   "/tunnel/connect",
				Access: authz.EndpointAccessPublic,
			},
			Handler: connect,
		},
	}
}
