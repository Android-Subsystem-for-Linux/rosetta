package bootstrap

import (
	"context"
	"log/slog"
	"net"
	"net/http"
	"path"
	"slices"
	"strings"
	"time"

	"github.com/labstack/echo/v5"
	echomiddleware "github.com/labstack/echo/v5/middleware"
	slogecho "github.com/samber/slog-echo/v2"
	"go.uber.org/fx"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/api"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/api/ws"
	apikeyInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/apikey"
	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/cookie"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/startup"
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
		GateToken      string `name:"gateToken"`
	}

	HTTPServerParams struct {
		fx.In

		AppCtx   context.Context
		Config   *config.Config
		Router   *echo.Echo
		Listener net.Listener `name:"httpListener" optional:"true"`
	}

	initializeManagerStartupStateParams struct {
		fx.In

		AppCtx context.Context
		Config *config.Config
		DB     *database.DB

		Settings *settingsInternal.SettingsService
		Role     *roleInternal.RoleService
		User     *userInternal.UserService
		APIKey   *apikeyInternal.ApiKeyService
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
			newRouter,
			NewHTTPServer,
		),
	)
}

func ManagerOptions() fx.Option {
	return fx.Invoke(initializeManagerStartupState)
}

func newRouter(p RouterParams) *echo.Echo {
	e := echo.NewWithConfig(echo.Config{
		Router: echo.NewRouter(echo.RouterConfig{AllowOverwritingRoute: true, UnescapePathParamValues: true}),
	})
	e.Pre(middleware.NewGateCookieMiddleware(p.GateToken))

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
	apiGroup.Use(middleware.PerIPRateLimitForPaths([]string{"/api/search"}, 60, 15))

	permissionMatcher := authz.NewPermissionMatcher()
	apiGroup.Use(middleware.NewEnvironmentScopeMiddleware(func(ctx context.Context, id string) (types.EnvironmentRef, error) {
		env, err := p.HandlerDeps.EnvironmentService.GetEnvironmentByIDCached(ctx, id)
		if err != nil {
			return types.EnvironmentRef{}, err
		}
		return types.EnvironmentRef{ID: id, Name: environmentInternal.DisplayName(id, env.Name)}, nil
	}, permissionMatcher, func(ctx context.Context) int {
		return p.HandlerDeps.Settings.Service().GetIntSetting(ctx, "allEnvironmentsLimit")
	}))
	apiGroup.Use(middleware.NewLocalEnvironmentGuardMiddleware(types.LocalDockerEnvironmentID, "id"))

	humaAPI := api.SetupAPI(api.SetupParams{
		Echo:        e,
		Group:       apiGroup,
		AppContext:  handlerutil.NewActivityAppContext(p.Context),
		Config:      p.Config,
		Deps:        p.HandlerDeps,
		ManagerDeps: p.ManagerDeps,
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
	baseCtx, cancelBase := context.WithCancel(context.Background()) //nolint:forbidigo // HTTP requests need a root without the application lifecycle marker.
	srv := &http.Server{
		Addr:              p.Config.ListenAddr(),
		Handler:           p.Router,
		ReadHeaderTimeout: 5 * time.Second,
		IdleTimeout:       120 * time.Second,
		BaseContext:       func(net.Listener) context.Context { return baseCtx },
		ConnContext:       httpx.WithConn,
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
			return p.APIKey.ReconcileDefaultAdminAPIKey(ctx, p.Config.DefaultAdminUsername, p.Config.AdminStaticAPIKey)
		},
	)
	if err := p.APIKey.BackfillApiKeyPermissions(p.AppCtx); err != nil {
		slog.WarnContext(p.AppCtx, "Failed to backfill API key permissions", "error", err)
	}
	if err := p.Role.AssertGlobalAdminExists(p.AppCtx, p.DB.WithContext(p.AppCtx)); err != nil {
		slog.ErrorContext(p.AppCtx, "RBAC global admin guard failed", "error", err)
	}
	return nil
}

func EchoRoutePermissions() []authz.PermissionRoute {
	permissionRoutes := api.SpecRoutes()
	for _, route := range ws.Routes() {
		permissionRoutes = append(permissionRoutes, route.PermissionRoute)
	}
	return permissionRoutes
}
