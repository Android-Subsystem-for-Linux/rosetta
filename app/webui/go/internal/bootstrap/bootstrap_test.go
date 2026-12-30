package bootstrap

import (
	"context"
	"io"
	"net/http"
	"testing"

	"github.com/go-openapi/testify/v2/require"
	"github.com/labstack/echo/v5"
	"go.uber.org/fx/fxtest"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/api"
	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	containerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/container"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	healthInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/health"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	systemInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/cookie"
)

const testGateToken = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

func newTestSettingsModule(t *testing.T, cfg *config.Config) *settingsInternal.Module {
	t.Helper()
	return settingsInternal.New(settingsInternal.ModuleParams{
		Service: newTestSettingsService(t, cfg, settingsInternal.Env{}),
		Config:  cfg,
	})
}

func newTestSettingsService(t *testing.T, cfg *config.Config, env settingsInternal.Env) *settingsInternal.SettingsService {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
	require.NoError(t, err)
	require.NoError(t, db.AutoMigrate(&settingsInternal.SettingVariable{}))
	sqlDB, err := db.DB()
	require.NoError(t, err)
	sqlDB.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = sqlDB.Close() })
	settingsService, err := settingsInternal.NewSettingsService(settingsInternal.SettingsServiceParams{
		Ctx:    t.Context(),
		DB:     &database.DB{DB: db},
		Config: cfg,
		Env:    env,
	})
	require.NoError(t, err)
	t.Cleanup(func() {
		require.NoError(t, settingsService.Stop(context.WithoutCancel(t.Context())))
	})
	return settingsService
}

func startTestHTTPServer(t *testing.T, cfg *config.Config, router *echo.Echo) string {
	t.Helper()
	lc := fxtest.NewLifecycle(t)
	srv, err := NewHTTPServer(lc, HTTPServerParams{
		AppCtx: t.Context(),
		Config: cfg,
		Router: router,
	})
	require.NoError(t, err)
	lc.RequireStart()
	t.Cleanup(func() { lc.RequireStop() })
	return srv.Addr
}

func TestNewHTTPServerServesHealth(t *testing.T) {
	cfg := &config.Config{
		AppUrl:      "http://127.0.0.1:3552",
		Environment: config.AppEnvironmentTest,
	}
	router := newRouter(RouterParams{
		Context: t.Context(),
		Config:  cfg,
		HandlerDeps: api.HandlerDeps{
			Project:   projectInternal.New(projectInternal.ModuleParams{Service: &projectInternal.ProjectService{}}),
			Container: containerInternal.New(&containerInternal.ContainerService{}, nil, nil),
			System:    systemInternal.New(&systemInternal.SystemService{}, nil, nil),
			Health:    healthInternal.New(&healthInternal.Service{}),
			Settings:  newTestSettingsModule(t, cfg),
		},
		AuthMiddleware: authInternal.NewAuthMiddleware(nil, cfg),
		GateToken:      testGateToken,
	})
	addr := startTestHTTPServer(t, &config.Config{
		Listen: "127.0.0.1",
		Port:   "0",
	}, router)

	// Without gate cookie, even /api/health is rejected with 403 Forbidden.
	blockedResp, err := http.Get("http://" + addr + "/api/health")
	require.NoError(t, err)
	_, err = io.ReadAll(blockedResp.Body)
	require.NoError(t, err)
	require.NoError(t, blockedResp.Body.Close())
	require.Equal(t, http.StatusForbidden, blockedResp.StatusCode)

	req, err := http.NewRequestWithContext(t.Context(), http.MethodGet, "http://"+addr+"/api/health", http.NoBody)
	require.NoError(t, err)
	req.AddCookie(&http.Cookie{Name: cookie.GateCookieName, Value: testGateToken})
	resp, err := http.DefaultClient.Do(req)
	require.NoError(t, err)
	defer func() { _ = resp.Body.Close() }()

	_, err = io.ReadAll(resp.Body)
	require.NoError(t, err)
	require.Equal(t, http.StatusOK, resp.StatusCode)
}
