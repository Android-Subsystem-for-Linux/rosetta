// Package webui hosts the embedded Rosetta web management backend for Android.
package webui

import (
	"context"
	"encoding/json/v2"
	"encoding/pem"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/labstack/echo/v5"
	mobyClient "github.com/moby/moby/client"
	"go.uber.org/fx"
	"go.uber.org/fx/fxevent"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/logcat"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/proctitle"

	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/bootstrap"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/di"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/francis"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/startup"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/timeouts"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/volumes"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
	"kit.getarcane.app/sys/crypto"
)

const (
	defaultHTTPPort    = 3552
	defaultFrancisPort = 3551
	stopTimeout        = francis.ShutdownGracePeriod + 3*time.Second
)

// MemoryInfo reports host memory metrics supplied by Android ActivityManager.
//
//gobind:record
type MemoryInfo struct {
	TotalBytes int64
	AvailBytes int64
}

// Host supplies platform callbacks to the embedded WebUI server.
//
//gobind:export
type Host interface {
	MemoryInfo() MemoryInfo
}

// Server owns a running embedded WebUI HTTP server, database, and actor host.
//
//gobind:object
type Server struct {
	port             int32
	dockerSocketPath string
	adminUsername    string
	cancelApp        context.CancelCauseFunc
	app              *fx.App
	db               *database.DB
	staticFS         *apkStaticFS
	authService      *authInternal.AuthService
	userService      *userInternal.UserService
	dockerService    *dockerInternal.DockerClientService

	stopOnce sync.Once
	stopErr  error
}

type engineStatusPayload struct {
	Running           bool   `json:"running"`
	SocketPath        string `json:"socketPath"`
	DockerVersion     string `json:"dockerVersion"`
	APIVersion        string `json:"apiVersion"`
	OS                string `json:"os"`
	Arch              string `json:"arch"`
	ContainersRunning int    `json:"containersRunning"`
	ContainersPaused  int    `json:"containersPaused"`
	ContainersStopped int    `json:"containersStopped"`
	Images            int    `json:"images"`
}

// Start boots the WebUI backend in the Android :webui host process.
//
//gobind:export
func Start(
	ctx context.Context,
	dataDir, projectsDir, dockerSocketPath, apkPath, fontsPath string,
	fontsOffset, fontsLength int64,
	adminUsername, adminPassword, encryptionKey, timezone string,
	caCertsPEM []byte,
	host Host,
) (*Server, error) {
	// Step 1: Process title and logcat-backed slog.
	if err := proctitle.Set("rosetta-webui"); err != nil {
		logcat.New("webui").Write(logcat.Warn, "proctitle.Set failed: "+err.Error())
	}
	webuiLog := logcat.New("webui")
	cfg := config.DefaultHostConfig()
	bootstrap.SetupSlogLoggerWithSink(cfg, webuiLog)
	database.SetGormLogger(bootstrap.BuildGormLogger(cfg))

	// Step 2: Anchor all paths and env vars BEFORE SQLite initializes.
	hp, err := initHostPaths(dataDir, projectsDir, dockerSocketPath)
	if err != nil {
		return nil, err
	}
	if err = applyHostEnvironment(hp, dockerSocketPath); err != nil {
		return nil, err
	}

	// Step 3: Write CA bundle atomically and pin SSL_CERT_FILE/SSL_CERT_DIR.
	if err = installCACerts(hp.RunDir, hp.CACertsFile, caCertsPEM); err != nil {
		return nil, err
	}

	// Step 4: Apply staged two-phase system restore BEFORE opening SQLite.
	if err = applyPendingRestore(hp.DataDir, hp.PendingRestore); err != nil {
		return nil, fmt.Errorf("webui: apply pending restore: %w", err)
	}

	installHostStatsBridge(host)

	// Step 5: Pre-bind HTTP listener on 127.0.0.1:3552, falling back to 127.0.0.1:0 on EADDRINUSE.
	httpListener, actualPort, err := listenLoopbackTCP(defaultHTTPPort)
	if err != nil {
		return nil, fmt.Errorf("webui: bind HTTP listener: %w", err)
	}
	closeListenerOnErr := true
	defer func() {
		if closeListenerOnErr {
			_ = httpListener.Close()
		}
	}()

	// Step 6: Probe Francis UDP port on explicit 127.0.0.1:<port> (never :port/0.0.0.0).
	francisPort, err := pickLoopbackUDPPort(defaultFrancisPort)
	if err != nil {
		return nil, fmt.Errorf("webui: pick Francis UDP port: %w", err)
	}

	appURL := "http://127.0.0.1:" + strconv.Itoa(actualPort)
	databaseURL := "file:" + hp.DatabasePath + "?_journal_mode=WAL&_busy_timeout=10000&_txlock=immediate"

	cfg.AppUrl = appURL
	cfg.Port = strconv.Itoa(actualPort)
	cfg.Listen = "127.0.0.1"
	cfg.ActorPort = strconv.Itoa(francisPort)
	cfg.DatabaseURL = databaseURL
	cfg.DataDir = hp.DataDir
	cfg.ProjectsDir = hp.ProjectsDir
	cfg.TemplatesDir = hp.TemplatesDir
	cfg.BuildsDir = hp.BuildsDir
	cfg.GitWorkDir = hp.GitDir
	cfg.DockerConfig = hp.DockerConfigDir
	cfg.DockerHost = "unix://" + dockerSocketPath
	cfg.DefaultAdminUsername = adminUsername
	cfg.DefaultAdminPassword = adminPassword
	cfg.EncryptionKey = encryptionKey
	cfg.Timezone = timezone
	cfg.Environment = config.AppEnvironmentProduction
	cfg.LocalDockerEnabled = dockerSocketPath != ""
	cfg.TrustedProxies = "127.0.0.0/8,::1/128"
	if err = cfg.Validate(); err != nil {
		return nil, fmt.Errorf("webui: invalid config: %w", err)
	}

	startup.ApplyMemoryLimit(ctx)

	appCtx, cancelApp := context.WithCancelCause(context.Background())
	appCtx = activity.WithAppLifecycleContext(appCtx)

	db, err := database.Initialize(appCtx, cfg.DatabaseURL)
	if err != nil {
		cancelApp(nil)
		return nil, fmt.Errorf("webui: initialize database: %w", err)
	}
	closeDBOnErr := true
	defer func() {
		if closeDBOnErr {
			cancelApp(nil)
			if closeErr := db.Close(); closeErr != nil {
				slog.ErrorContext(ctx, "Failed to close database after startup error", "error", closeErr)
			}
		}
	}()

	resolvedKey, err := settingsInternal.ResolveEncryptionKey(appCtx, db, cfg)
	if err != nil {
		return nil, fmt.Errorf("webui: resolve encryption key: %w", err)
	}
	crypto.InitEncryption(crypto.Config{
		EncryptionKey: resolvedKey,
		Environment:   string(cfg.Environment),
	})

	instanceID, err := settingsInternal.EnsureInstanceID(appCtx, db)
	if err != nil {
		return nil, fmt.Errorf("webui: ensure instance ID: %w", err)
	}
	volumes.SetOwner(instanceID)

	staticFS := newAPKStaticFS(apkPath, fontsPath, fontsOffset, fontsLength)
	var (
		authSvc   *authInternal.AuthService
		userSvc   *userInternal.UserService
		dockerSvc *dockerInternal.DockerClientService
	)

	settingsEnv := settingsInternal.Env{
		"dockerHost":        cfg.DockerHost,
		"projectsDirectory": hp.ProjectsDir,
		"buildsDirectory":   hp.BuildsDir,
	}

	app := fx.New(
		fx.Supply(
			cfg,
			settingsEnv,
			db,
			cancelApp,
			fx.Annotated{Name: "encryptionKey", Target: resolvedKey},
		),
		fx.Provide(
			fx.Annotated{Name: "httpListener", Target: func() net.Listener { return httpListener }},
			func() context.Context { return appCtx },
			func(settingsService *settingsInternal.SettingsService) *http.Client {
				return httpx.NewHTTPClient(httpx.ClientConfig{
					Timeout:             timeouts.GetDuration(settingsService.GetSettingsConfig().HTTPClientTimeout.AsInt(), timeouts.DefaultHTTPClient),
					MaxIdleConnsPerHost: 32,
				})
			},
		),
		di.ActorOptions,
		di.ServiceOptions,
		di.JobOptions,
		bootstrap.ServerOptions(),
		bootstrap.ManagerOptions(),
		fx.Invoke(
			func(e *echo.Echo, _ *http.Server) {
				staticFS.register(e)
			},
			func(a *authInternal.AuthService, u *userInternal.UserService, d *dockerInternal.DockerClientService) {
				authSvc = a
				userSvc = u
				dockerSvc = d
			},
			bootstrap.InitializeStartupState,
			bootstrap.StartJobScheduler,
			bootstrap.RegisterJobs,
			bootstrap.RegisterDockerHooks,
			bootstrap.RegisterNotificationHooks,
			bootstrap.RegisterVariableHooks,
		),
		fx.WithLogger(func() fxevent.Logger {
			logger := &fxevent.SlogLogger{Logger: slog.Default()}
			logger.UseLogLevel(slog.LevelDebug)
			return logger
		}),
		fx.StartTimeout(2*time.Minute),
		fx.StopTimeout(stopTimeout),
	)

	startCtx, cancelStart := context.WithTimeout(ctx, app.StartTimeout())
	defer cancelStart()
	if startErr := app.Start(startCtx); startErr != nil {
		_ = staticFS.Close()
		return nil, fmt.Errorf("webui: start application: %w", startErr)
	}

	closeListenerOnErr = false
	closeDBOnErr = false
	slog.InfoContext(appCtx, "WebUI server started", "port", actualPort, "francisPort", francisPort)
	return &Server{
		port:             int32(actualPort),
		dockerSocketPath: dockerSocketPath,
		adminUsername:    adminUsername,
		cancelApp:        cancelApp,
		app:              app,
		db:               db,
		staticFS:         staticFS,
		authService:      authSvc,
		userService:      userSvc,
		dockerService:    dockerSvc,
	}, nil
}

// Port returns the actual bound TCP port on 127.0.0.1.
func (s *Server) Port() int32 {
	return s.port
}

// MintLocalSession issues Set-Cookie headers for the default admin account without password verification.
func (s *Server) MintLocalSession(ctx context.Context) ([]string, error) {
	if s.authService == nil || s.userService == nil {
		return nil, errors.New("webui: auth service unavailable")
	}
	admin, err := s.userService.GetUserByUsername(ctx, s.adminUsername)
	if err != nil {
		return nil, fmt.Errorf("webui: load local admin %q: %w", s.adminUsername, err)
	}
	pair, err := s.authService.CompleteLogin(
		ctx,
		admin,
		types.SessionMeta{
			UserAgent: "rosetta-android-webview",
			IPAddress: "127.0.0.1",
			Source:    "local",
		},
		"local",
		"",
	)
	if err != nil {
		return nil, fmt.Errorf("webui: mint local session: %w", err)
	}
	return pair.CookieHeaders(false), nil
}

// EngineStatus returns local Docker engine status JSON matching DashboardBridge.buildStatus().
func (s *Server) EngineStatus(ctx context.Context) (string, error) {
	payload := engineStatusPayload{
		Running:    false,
		SocketPath: s.dockerSocketPath,
		OS:         "Android",
		Arch:       "aarch64",
	}
	if s.dockerService != nil && s.dockerService.LocalDockerEnabled() {
		infoRes, infoErr := s.dockerService.Call(ctx, dockerInternal.TimeoutDockerAPI, func(ctx context.Context, cli *mobyClient.Client) (mobyClient.SystemInfoResult, error) {
			return cli.Info(ctx, mobyClient.InfoOptions{})
		})
		if infoErr == nil {
			info := infoRes.Info
			payload.Running = true
			if info.OperatingSystem != "" {
				payload.OS = info.OperatingSystem
			}
			if info.Architecture != "" {
				payload.Arch = info.Architecture
			}
			payload.ContainersRunning = info.ContainersRunning
			payload.ContainersPaused = info.ContainersPaused
			payload.ContainersStopped = info.ContainersStopped
			payload.Images = info.Images
			if verRes, verErr := s.dockerService.Call(ctx, dockerInternal.TimeoutDockerAPI, func(ctx context.Context, cli *mobyClient.Client) (mobyClient.ServerVersionResult, error) {
				return cli.ServerVersion(ctx, mobyClient.ServerVersionOptions{})
			}); verErr == nil {
				payload.DockerVersion = verRes.Version
				payload.APIVersion = verRes.APIVersion
			}
		} else {
			slog.InfoContext(ctx, "Docker info unavailable", "error", infoErr)
		}
	}
	encoded, err := json.Marshal(payload)
	if err != nil {
		return "", fmt.Errorf("webui: encode engine status: %w", err)
	}
	return string(encoded), nil
}

// Stop gracefully shuts down the HTTP server, Francis actor host, database, and static APK reader.
func (s *Server) Stop() error {
	s.stopOnce.Do(func() {
		ctx, cancel := context.WithTimeout(context.Background(), stopTimeout)
		defer cancel()
		var errs []error
		if s.app != nil {
			if err := s.app.Stop(ctx); err != nil {
				errs = append(errs, fmt.Errorf("stop application: %w", err))
			}
		}
		if s.cancelApp != nil {
			s.cancelApp(nil)
		}
		if s.db != nil {
			if err := s.db.Close(); err != nil {
				errs = append(errs, fmt.Errorf("close database: %w", err))
			}
		}
		if s.staticFS != nil {
			if err := s.staticFS.Close(); err != nil {
				errs = append(errs, fmt.Errorf("close apk static fs: %w", err))
			}
		}
		bootstrap.FlushLogs()
		s.stopErr = errors.Join(errs...)
	})
	return s.stopErr
}

func listenLoopbackTCP(preferredPort int) (net.Listener, int, error) {
	addr := net.JoinHostPort("127.0.0.1", strconv.Itoa(preferredPort))
	ln, err := net.Listen("tcp", addr)
	if err != nil && errors.Is(err, syscall.EADDRINUSE) {
		ln, err = net.Listen("tcp", "127.0.0.1:0")
	}
	if err != nil {
		return nil, 0, err
	}
	tcpAddr, ok := ln.Addr().(*net.TCPAddr)
	if !ok {
		_ = ln.Close()
		return nil, 0, fmt.Errorf("unexpected listener address %T", ln.Addr())
	}
	return ln, tcpAddr.Port, nil
}

func pickLoopbackUDPPort(preferredPort int) (int, error) {
	addr := net.JoinHostPort("127.0.0.1", strconv.Itoa(preferredPort))
	pc, err := net.ListenPacket("udp", addr)
	if err != nil {
		pc, err = net.ListenPacket("udp", "127.0.0.1:0")
		if err != nil {
			return 0, err
		}
	}
	defer func() { _ = pc.Close() }()
	udpAddr, ok := pc.LocalAddr().(*net.UDPAddr)
	if !ok {
		return 0, fmt.Errorf("unexpected packet addr %T", pc.LocalAddr())
	}
	return udpAddr.Port, nil
}

func installCACerts(runDir, caCertsPath string, caCertsPEM []byte) error {
	if len(caCertsPEM) == 0 {
		return nil
	}
	var valid bool
	rest := caCertsPEM
	for {
		var block *pem.Block
		block, rest = pem.Decode(rest)
		if block == nil {
			break
		}
		if block.Type == "CERTIFICATE" {
			valid = true
			break
		}
	}
	if !valid {
		return nil
	}
	tmp, err := os.CreateTemp(runDir, "ca-*.crt")
	if err != nil {
		return fmt.Errorf("webui: create temp CA bundle: %w", err)
	}
	tmpPath := tmp.Name()
	committed := false
	defer func() {
		if !committed {
			_ = os.Remove(tmpPath)
		}
	}()
	if err = tmp.Chmod(0o600); err != nil {
		_ = tmp.Close()
		return fmt.Errorf("webui: chmod temp CA bundle: %w", err)
	}
	if _, err = tmp.Write(caCertsPEM); err != nil {
		_ = tmp.Close()
		return fmt.Errorf("webui: write temp CA bundle: %w", err)
	}
	if err = tmp.Close(); err != nil {
		return fmt.Errorf("webui: close temp CA bundle: %w", err)
	}
	if err = os.Rename(tmpPath, caCertsPath); err != nil {
		return fmt.Errorf("webui: replace %s: %w", caCertsPath, err)
	}
	committed = true
	if err = os.Setenv("SSL_CERT_FILE", caCertsPath); err != nil {
		return fmt.Errorf("webui: set SSL_CERT_FILE: %w", err)
	}
	// Point SSL_CERT_DIR at a nonexistent path so crypto/x509 respects disabled Android system CAs.
	if err = os.Setenv("SSL_CERT_DIR", filepath.Join(runDir, "no-ca-cert-dir")); err != nil {
		return fmt.Errorf("webui: set SSL_CERT_DIR: %w", err)
	}
	return nil
}

// applyPendingRestore atomically swaps staged backup files into dataDir before SQLite opens.
func applyPendingRestore(dataDir, pendingDir string) error {
	entries, err := os.ReadDir(pendingDir)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return fmt.Errorf("read pending restore dir: %w", err)
	}
	for _, entry := range entries {
		name := entry.Name()
		if name == "." || name == ".." || strings.ContainsRune(name, filepath.Separator) {
			continue
		}
		src := filepath.Join(pendingDir, name)
		dst := filepath.Join(dataDir, name)
		if name == "webui.db" || name == "webui.francis.db" {
			// Clear stale WAL/SHM companions from the previous database before replacement.
			_ = os.Remove(dst + "-wal")
			_ = os.Remove(dst + "-shm")
		}
		if entry.IsDir() {
			backup := dst + ".pre-restore"
			_ = os.RemoveAll(backup)
			if _, statErr := os.Stat(dst); statErr == nil {
				if renameErr := os.Rename(dst, backup); renameErr != nil {
					return fmt.Errorf("move old %s aside: %w", name, renameErr)
				}
			}
			if renameErr := os.Rename(src, dst); renameErr != nil {
				_ = os.Rename(backup, dst)
				return fmt.Errorf("install restored %s: %w", name, renameErr)
			}
			_ = os.RemoveAll(backup)
			continue
		}
		if renameErr := os.Rename(src, dst); renameErr != nil {
			return fmt.Errorf("install restored %s: %w", name, renameErr)
		}
	}
	return os.RemoveAll(pendingDir)
}
