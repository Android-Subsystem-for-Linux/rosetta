package bootstrap_test

import (
	"context"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/go-openapi/testify/v2/assert"
	"github.com/go-openapi/testify/v2/require"
	"github.com/labstack/echo/v5"
	"go.uber.org/fx"

	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/bootstrap"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/di"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/paths"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/timeouts"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
	"kit.getarcane.app/sys/crypto"
)

func buildProductionAppOptions(
	appCtx context.Context,
	cancelApp context.CancelCauseFunc,
	cfg *config.Config,
	db *database.DB,
	encryptionKey string,
	httpListener net.Listener,
	onReady func(*authInternal.AuthService, *userInternal.UserService, *dockerInternal.DockerClientService),
) []fx.Option {
	settingsEnv := settingsInternal.Env{
		"dockerHost":        cfg.DockerHost,
		"projectsDirectory": cfg.ProjectsDir,
		"buildsDirectory":   cfg.BuildsDir,
	}
	provides := []any{
		func() context.Context { return appCtx },
		func(settingsService *settingsInternal.SettingsService) *http.Client {
			return httpx.NewHTTPClient(httpx.ClientConfig{
				Timeout:             timeouts.GetDuration(settingsService.GetSettingsConfig().HTTPClientTimeout.AsInt(), timeouts.DefaultHTTPClient),
				MaxIdleConnsPerHost: 32,
			})
		},
	}
	if httpListener != nil {
		provides = append(provides, fx.Annotated{Name: "httpListener", Target: func() net.Listener { return httpListener }})
	}
	return []fx.Option{
		fx.NopLogger,
		fx.Supply(
			cfg,
			settingsEnv,
			db,
			cancelApp,
			fx.Annotated{Name: "encryptionKey", Target: encryptionKey},
		),
		fx.Provide(provides...),
		di.ActorOptions,
		di.ServiceOptions,
		di.JobOptions,
		bootstrap.ServerOptions(),
		bootstrap.ManagerOptions(),
		fx.Invoke(
			func(*echo.Echo, *http.Server) {},
			func(a *authInternal.AuthService, u *userInternal.UserService, d *dockerInternal.DockerClientService) {
				if onReady != nil {
					onReady(a, u, d)
				}
			},
			bootstrap.InitializeStartupState,
			bootstrap.StartJobScheduler,
			bootstrap.RegisterJobs,
			bootstrap.RegisterDockerHooks,
			bootstrap.RegisterNotificationHooks,
			bootstrap.RegisterVariableHooks,
		),
	}
}

func TestFullAppGraphValidates(t *testing.T) {
	appCtx, cancelApp := context.WithCancelCause(t.Context())
	defer cancelApp(nil)

	cfg := config.DefaultHostConfig()
	opts := buildProductionAppOptions(appCtx, cancelApp, cfg, nil, "test-encryption-key", nil, nil)
	require.NoError(t, fx.ValidateApp(opts...))
}

type testAppHandle struct {
	ctx           context.Context
	loopbackBase  string
	localhostBase string
	adminCookies  []*http.Cookie
	httpClient    *http.Client
}

func startTestApp(t *testing.T, localDocker bool, dockerHost string) testAppHandle {
	t.Helper()

	tmpDir := t.TempDir()
	dataDir := filepath.Join(tmpDir, "webui")
	projectsDir := filepath.Join(tmpDir, "projects")
	prevPaths := paths.Current()
	paths.SetHostPaths(paths.NewHostPaths(dataDir, projectsDir, ""))
	t.Cleanup(func() { paths.SetHostPaths(prevPaths) })

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	require.NoError(t, err)
	httpPort := ln.Addr().(*net.TCPAddr).Port

	udpPC, err := net.ListenPacket("udp", "127.0.0.1:0")
	require.NoError(t, err)
	francisPort := udpPC.LocalAddr().(*net.UDPAddr).Port
	require.NoError(t, udpPC.Close())

	const testEncryptionKey = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	const adminUsername = "rosetta"
	const adminPassword = "TestPassword!234567890ab"

	cfg := config.DefaultHostConfig()
	cfg.AppUrl = "http://127.0.0.1:" + strconv.Itoa(httpPort)
	cfg.Port = strconv.Itoa(httpPort)
	cfg.Listen = "127.0.0.1"
	cfg.ActorPort = strconv.Itoa(francisPort)
	cfg.DataDir = dataDir
	cfg.ProjectsDir = projectsDir
	cfg.TemplatesDir = filepath.Join(dataDir, "templates")
	cfg.BuildsDir = filepath.Join(dataDir, "builds")
	cfg.GitWorkDir = filepath.Join(dataDir, "git")
	cfg.DockerConfig = filepath.Join(dataDir, "docker")
	cfg.DatabaseURL = "file:" + filepath.Join(dataDir, "webui.db") + "?_pragma=journal_mode(WAL)&_pragma=busy_timeout(10000)&_txlock=immediate"
	cfg.DefaultAdminUsername = adminUsername
	cfg.DefaultAdminPassword = adminPassword
	cfg.EncryptionKey = testEncryptionKey
	cfg.Timezone = "UTC"
	cfg.Environment = config.AppEnvironmentProduction
	cfg.LocalDockerEnabled = localDocker
	if dockerHost != "" {
		cfg.DockerHost = dockerHost
	}
	cfg.TrustedProxies = "127.0.0.0/8,::1/128"
	require.NoError(t, cfg.Validate())

	appCtx, cancelApp := context.WithCancelCause(context.Background())
	appCtx = activity.WithAppLifecycleContext(appCtx)
	t.Cleanup(func() { cancelApp(nil) })

	db, err := database.Initialize(appCtx, cfg.DatabaseURL)
	require.NoError(t, err)
	t.Cleanup(func() { _ = db.Close() })

	resolvedKey, err := settingsInternal.ResolveEncryptionKey(appCtx, db, cfg)
	require.NoError(t, err)
	crypto.InitEncryption(crypto.Config{
		EncryptionKey: resolvedKey,
		Environment:   string(cfg.Environment),
	})

	var (
		authSvc *authInternal.AuthService
		userSvc *userInternal.UserService
	)
	opts := buildProductionAppOptions(
		appCtx,
		cancelApp,
		cfg,
		db,
		resolvedKey,
		ln,
		func(a *authInternal.AuthService, u *userInternal.UserService, _ *dockerInternal.DockerClientService) {
			authSvc = a
			userSvc = u
		},
	)
	app := fx.New(opts...)

	startCtx, cancelStart := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancelStart()
	require.NoError(t, app.Start(startCtx))
	t.Cleanup(func() {
		stopCtx, cancelStop := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancelStop()
		assert.NoError(t, app.Stop(stopCtx))
	})

	admin, err := userSvc.GetUserByUsername(appCtx, adminUsername)
	require.NoError(t, err)
	require.False(t, admin.RequiresPasswordChange)
	pair, err := authSvc.CompleteLogin(
		appCtx,
		admin,
		types.SessionMeta{UserAgent: "bootstrap-test", IPAddress: "127.0.0.1", Source: "local"},
		"local",
		"",
	)
	require.NoError(t, err)
	setCookies := pair.CookieHeaders(false)
	require.NotEmpty(t, setCookies)
	parsedCookies := (&http.Response{Header: http.Header{"Set-Cookie": setCookies}}).Cookies()
	require.NotEmpty(t, parsedCookies)

	return testAppHandle{
		ctx:           appCtx,
		loopbackBase:  "http://127.0.0.1:" + strconv.Itoa(httpPort),
		localhostBase: "http://localhost:" + strconv.Itoa(httpPort),
		adminCookies:  parsedCookies,
		httpClient: &http.Client{
			Timeout: 5 * time.Second,
			CheckRedirect: func(*http.Request, []*http.Request) error {
				return http.ErrUseLastResponse
			},
		},
	}
}

func startMockDockerUnixServer(t *testing.T) string {
	t.Helper()

	sockDir, err := os.MkdirTemp("/tmp", "wd-*")
	require.NoError(t, err)
	t.Cleanup(func() { _ = os.RemoveAll(sockDir) })
	sockPath := filepath.Join(sockDir, "docker.sock")

	ln, err := (&net.ListenConfig{}).Listen(t.Context(), "unix", sockPath)
	require.NoError(t, err)

	handler := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		p := r.URL.Path
		if strings.HasPrefix(p, "/v") {
			if idx := strings.IndexByte(p[1:], '/'); idx >= 0 {
				p = p[idx+1:]
			}
		}
		w.Header().Set("Api-Version", "1.48")
		w.Header().Set("Docker-Experimental", "false")
		w.Header().Set("Ostype", "linux")
		switch p {
		case "/_ping":
			w.WriteHeader(http.StatusOK)
			_, _ = w.Write([]byte("OK"))
		case "/version":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"Version":"27.5.1","ApiVersion":"1.48","MinAPIVersion":"1.24","Os":"linux","Arch":"arm64","Components":[{"Name":"Engine","Version":"27.5.1","Details":{"ApiVersion":"1.48","GoVersion":"go1.24.0","Os":"linux","Arch":"arm64"}}]}`))
		case "/info":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"ID":"mock-engine","Name":"mock","OperatingSystem":"Linux","OSType":"linux","Architecture":"aarch64","NCPU":8,"MemTotal":8589934592,"ServerVersion":"27.5.1","Containers":0,"ContainersRunning":0,"ContainersPaused":0,"ContainersStopped":0,"Images":0,"Driver":"overlay2"}`))
		case "/containers/json", "/images/json", "/networks":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`[]`))
		case "/volumes":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"Volumes":[],"Warnings":[]}`))
		case "/system/df":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"LayersSize":0,"Images":[],"Containers":[],"Volumes":[],"BuildCache":[]}`))
		case "/events":
			<-r.Context().Done()
		default:
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusNotFound)
			_, _ = w.Write([]byte(`{"message":"not found"}`))
		}
	})

	srv := httptest.NewUnstartedServer(handler)
	require.NoError(t, srv.Listener.Close())
	srv.Listener = ln
	srv.Start()
	t.Cleanup(srv.Close)

	return "unix://" + sockPath
}

func TestFullAppStartAndHTTP(t *testing.T) {
	app := startTestApp(t, false, "")

	// 1. Public version endpoint responds 200 on 127.0.0.1.
	verReq, err := http.NewRequestWithContext(t.Context(), http.MethodGet, app.loopbackBase+"/api/app/version", http.NoBody)
	require.NoError(t, err)
	resp, err := app.httpClient.Do(verReq)
	require.NoError(t, err)
	_ = resp.Body.Close()
	assert.Equal(t, http.StatusOK, resp.StatusCode)

	// 2. Protected endpoint rejects unauthenticated caller with 401.
	envReq, err := http.NewRequestWithContext(t.Context(), http.MethodGet, app.loopbackBase+"/api/agents", http.NoBody)
	require.NoError(t, err)
	resp, err = app.httpClient.Do(envReq)
	require.NoError(t, err)
	_ = resp.Body.Close()
	assert.Equal(t, http.StatusUnauthorized, resp.StatusCode)

	// 3. Minted local admin session accesses /api/auth/me and /api/auth/bootstrap with 200 (not 403).
	for _, endpoint := range []string{"/api/auth/me", "/api/auth/bootstrap"} {
		req, reqErr := http.NewRequestWithContext(t.Context(), http.MethodGet, app.loopbackBase+endpoint, http.NoBody)
		require.NoError(t, reqErr)
		for _, ck := range app.adminCookies {
			req.AddCookie(ck)
		}
		authResp, doErr := app.httpClient.Do(req)
		require.NoError(t, doErr)
		_ = authResp.Body.Close()
		assert.Equal(t, http.StatusOK, authResp.StatusCode, "endpoint %s", endpoint)
	}

	// 4. localhost origin is accepted with matching CORS header.
	corsReq, err := http.NewRequestWithContext(t.Context(), http.MethodGet, app.localhostBase+"/api/app/version", http.NoBody)
	require.NoError(t, err)
	corsReq.Header.Set("Origin", app.localhostBase)
	corsResp, err := app.httpClient.Do(corsReq)
	require.NoError(t, err)
	_ = corsResp.Body.Close()
	assert.Equal(t, http.StatusOK, corsResp.StatusCode)
	assert.Equal(t, app.localhostBase, corsResp.Header.Get("Access-Control-Allow-Origin"))
}

func TestAllSafeGETRoutesNo500(t *testing.T) {
	dockerHost := startMockDockerUnixServer(t)
	app := startTestApp(t, true, dockerHost)

	specReq, err := http.NewRequestWithContext(t.Context(), http.MethodGet, app.loopbackBase+"/api/openapi.json", http.NoBody)
	require.NoError(t, err)
	specResp, err := app.httpClient.Do(specReq)
	require.NoError(t, err)
	defer func() { _ = specResp.Body.Close() }()
	require.Equal(t, http.StatusOK, specResp.StatusCode)

	var spec struct {
		Paths map[string]map[string]json.RawMessage `json:"paths"`
	}
	require.NoError(t, json.NewDecoder(specResp.Body).Decode(&spec))
	require.NotEmpty(t, spec.Paths)

	skipSuffixes := []string{
		"/stream",
		"/events/changes",
		"/debug/pprof/profile",
		"/debug/pprof/trace",
	}

	var rawPaths []string
	for p, methods := range spec.Paths {
		if _, hasGet := methods["get"]; hasGet {
			rawPaths = append(rawPaths, p)
		}
	}
	slices.Sort(rawPaths)

	swept := 0
	skipped := 0
	okCount := 0
	var serverErrors []string
	for _, rawPath := range rawPaths {
		apiPath := rawPath
		if !strings.HasPrefix(apiPath, "/api/") {
			apiPath = "/api" + apiPath
		}
		if strings.Contains(apiPath, "/ws/") {
			skipped++
			continue
		}
		skip := false
		for _, suffix := range skipSuffixes {
			if strings.HasSuffix(apiPath, suffix) {
				skip = true
				break
			}
		}
		if skip {
			skipped++
			continue
		}

		resolved := strings.ReplaceAll(apiPath, "{id}", "0")
		if strings.Contains(resolved, "{") {
			skipped++
			continue
		}

		req, reqErr := http.NewRequestWithContext(t.Context(), http.MethodGet, app.loopbackBase+resolved, http.NoBody)
		require.NoError(t, reqErr)
		for _, ck := range app.adminCookies {
			req.AddCookie(ck)
		}

		resp, doErr := app.httpClient.Do(req)
		require.NoError(t, doErr, "GET %s", resolved)
		bodyBytes, _ := io.ReadAll(io.LimitReader(resp.Body, 512))
		_ = resp.Body.Close()

		swept++
		switch {
		case resp.StatusCode >= 200 && resp.StatusCode < 400:
			okCount++
		case resp.StatusCode >= 500:
			msg := "GET " + rawPath + " (" + resolved + ") -> " + strconv.Itoa(resp.StatusCode) + ": " + strings.TrimSpace(string(bodyBytes))
			serverErrors = append(serverErrors, msg)
			t.Logf("FAIL %s", msg)
		default:
			t.Logf("NON-2XX GET %s (%s) -> %d: %s", rawPath, resolved, resp.StatusCode, strings.TrimSpace(string(bodyBytes)))
		}
	}

	t.Logf("Swept %d safe GET routes (%d 2xx/3xx, %d skipped, %d 5xx)", swept, okCount, skipped, len(serverErrors))
	require.Positive(t, swept)
	assert.Empty(t, serverErrors, "safe GET routes returned >=500")
}
