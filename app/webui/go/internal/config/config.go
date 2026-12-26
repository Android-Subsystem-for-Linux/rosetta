package config

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"time"
	_ "time/tzdata"

	kit "kit.getarcane.app"
	"kit.getarcane.app/fs"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/agent"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/paths"
)

type (
	AppEnvironment string

	// Config holds WebUI runtime configuration.
	Config struct {
		AgentEnabled bool   // Always false on Android host (manager-only mode; no env tag).
		AppUrl       string `env:"WEBUI_APP_URL" default:""`
		DatabaseURL  string `env:"WEBUI_DATABASE_URL" default:"file:webui.db?_pragma=journal_mode(WAL)&_pragma=busy_timeout(10000)&_txlock=immediate" options:"file"`
		DataDir      string `env:"WEBUI_DATA_DIR" default:""`
		ProjectsDir  string `env:"WEBUI_PROJECTS_DIR" default:""`
		TemplatesDir string `env:"WEBUI_TEMPLATES_DIR" default:""`
		BuildsDir    string `env:"WEBUI_BUILDS_DIR" default:""`
		DockerHost   string `env:"DOCKER_HOST" default:""`
		ActorPort    string `env:"WEBUI_ACTOR_PORT" default:"3551"`
		Port         string `env:"WEBUI_PORT" default:"3552"`
		Listen       string `env:"WEBUI_LISTEN" default:"127.0.0.1"`
		// Optional host:port for a second listener serving only remote agent traffic.
		AgentListen          string         `env:"WEBUI_AGENT_LISTEN" default:""`
		AgentURL             string         `env:"WEBUI_AGENT_URL" default:""`
		TLSCertFile          string         `env:"WEBUI_TLS_CERT_FILE" default:""`
		TLSKeyFile           string         `env:"WEBUI_TLS_KEY_FILE" default:""`
		Environment          AppEnvironment `env:"WEBUI_ENVIRONMENT" default:"production"`
		EncryptionKey        string         `env:"WEBUI_ENCRYPTION_KEY" default:"" options:"file"`
		AdminStaticAPIKey    string         `env:"WEBUI_ADMIN_STATIC_API_KEY" default:"" options:"file"`
		DefaultAdminUsername string         `env:"WEBUI_DEFAULT_ADMIN_USERNAME" default:"rosetta"`
		DefaultAdminPassword string         `env:"WEBUI_DEFAULT_ADMIN_PASSWORD" default:"" options:"file"`
		DockerConfig         string         `env:"DOCKER_CONFIG" default:""`
		LogLevel             string         `env:"WEBUI_LOG_LEVEL" default:"info" options:"toLower"`
		AgentTransport       string         `env:"WEBUI_AGENT_TRANSPORT" default:"auto" options:"toLower"`
		AgentMTLSMode        string         `env:"WEBUI_AGENT_MTLS_MODE" default:"disabled" options:"toLower"`
		AgentMTLSCAFile      string         `env:"WEBUI_AGENT_MTLS_CA_FILE" default:""`
		AgentMTLSCertFile    string         `env:"WEBUI_AGENT_MTLS_CERT_FILE" default:""`
		AgentMTLSKeyFile     string         `env:"WEBUI_AGENT_MTLS_KEY_FILE" default:""`
		AgentMTLSServerName  string         `env:"WEBUI_AGENT_MTLS_SERVER_NAME" default:""`
		AgentMTLSAssetsDir   string         `env:"WEBUI_AGENT_MTLS_ASSETS_DIR" default:""`

		TrustedProxies          string        `env:"WEBUI_TRUSTED_PROXIES" default:""`
		GitWorkDir              string        `env:"WEBUI_GIT_WORK_DIR" default:""`
		BackupVolumeName        string        `env:"WEBUI_BACKUP_VOLUME_NAME" default:"rosetta-backups"`
		HTTPProxy               string        `env:"HTTP_PROXY" default:""`
		HTTPSProxy              string        `env:"HTTPS_PROXY" default:""`
		NoProxy                 string        `env:"NO_PROXY" default:""`
		Timezone                string        `env:"TZ" default:"Local"`
		JWTRefreshExpiry        time.Duration `env:"WEBUI_JWT_REFRESH_EXPIRY" default:"168h"`
		AgentReconnectInterval  int           `env:"WEBUI_AGENT_RECONNECT_INTERVAL" default:"5"`
		FilePerm                os.FileMode   `env:"WEBUI_FILE_PERM" default:"0644"`
		DirPerm                 os.FileMode   `env:"WEBUI_DIR_PERM" default:"0755"`
		DefaultAdminDisabled    bool          `env:"WEBUI_DEFAULT_ADMIN_DISABLED" default:"false"`
		TLSEnabled              bool          `env:"WEBUI_TLS_ENABLED" default:"false"`
		LogJson                 bool          `env:"WEBUI_LOG_JSON" default:"false"`
		UIConfigurationDisabled bool          `env:"WEBUI_UI_CONFIGURATION_DISABLED" default:"false"`
		LocalDockerEnabled      bool          `env:"WEBUI_LOCAL_DOCKER_ENABLED" default:"true"`
	}
)

const (
	AppEnvironmentProduction  AppEnvironment = "production"
	AppEnvironmentDevelopment AppEnvironment = "development"
	AppEnvironmentTest        AppEnvironment = "test"
)

func DefaultHostConfig() *Config {
	return &Config{
		Port:                   "3552",
		ActorPort:              "3551",
		Listen:                 "127.0.0.1",
		Environment:            AppEnvironmentProduction,
		DefaultAdminUsername:   "rosetta",
		LogLevel:               "info",
		AgentTransport:         agent.TransportAuto,
		AgentMTLSMode:          "disabled",
		BackupVolumeName:       "rosetta-backups",
		Timezone:               "Local",
		JWTRefreshExpiry:       168 * time.Hour,
		AgentReconnectInterval: 5,
		FilePerm:               0o644,
		DirPerm:                0o755,
		LocalDockerEnabled:     true,
	}
}

func Load() (*Config, error) {
	cfg := DefaultHostConfig()
	if err := loadFromEnv(cfg); err != nil {
		return nil, err
	}
	applyOptions(cfg)
	cfg.Listen = strings.TrimSpace(cfg.Listen)
	cfg.AgentListen = strings.TrimSpace(cfg.AgentListen)
	cfg.AgentURL = strings.TrimSpace(cfg.AgentURL)
	if _, err := strconv.Atoi(cfg.Listen); err == nil {
		return nil, fmt.Errorf("WEBUI_LISTEN=%q is a port, not an address: set WEBUI_PORT=%s or WEBUI_LISTEN=:%s", cfg.Listen, cfg.Listen, cfg.Listen)
	}
	if host, port, err := net.SplitHostPort(cfg.Listen); err == nil && port != "" {
		cfg.Listen, cfg.Port = host, port
	}
	applyProxyDefaults(cfg)

	key := strings.TrimSpace(cfg.EncryptionKey)
	if cfg.Environment.IsProdEnvironment() && key != "" &&
		!strings.HasPrefix(key, "hex:") && !strings.HasPrefix(key, "base64:") && len(strings.TrimPrefix(key, "raw:")) < 32 {
		return nil, errors.New("WEBUI_ENCRYPTION_KEY passphrase must be at least 32 characters in production (or use a hex:/base64: encoded 32-byte key)")
	}

	fs.FilePerm = cfg.FilePerm
	fs.DirPerm = cfg.DirPerm
	return cfg, nil
}

func (c *Config) ResolvedDataDir() string {
	return cmp.Or(strings.TrimSpace(c.DataDir), paths.DefaultDataDir())
}

func (c *Config) ResolvedProjectsDir() string {
	return cmp.Or(strings.TrimSpace(c.ProjectsDir), paths.DefaultProjectsDir(), filepath.Join(c.ResolvedDataDir(), "projects"))
}

func (c *Config) ResolvedTemplatesDir() string {
	return cmp.Or(strings.TrimSpace(c.TemplatesDir), paths.DefaultTemplatesDir(), filepath.Join(c.ResolvedDataDir(), "templates"))
}

func (c *Config) ResolvedBuildsDir() string {
	return cmp.Or(strings.TrimSpace(c.BuildsDir), paths.DefaultBuildsDir(), filepath.Join(c.ResolvedDataDir(), "builds"))
}

func (c *Config) ResolvedGitWorkDir() string {
	return cmp.Or(strings.TrimSpace(c.GitWorkDir), paths.DefaultGitDir(), filepath.Join(c.ResolvedDataDir(), "git"))
}

func EnvNames() []string {
	var names []string
	visitConfigFields(reflect.ValueOf(&Config{}).Elem(), func(_ reflect.Value, fieldType reflect.StructField) {
		if envTag := fieldType.Tag.Get("env"); envTag != "" {
			names = append(names, envTag)
		}
	})
	return names
}

func applyProxyDefaults(cfg *Config) {
	if cfg.TrustedProxies != "" {
		return
	}
	host := strings.Trim(strings.TrimSpace(cfg.Listen), "[]")
	if host == "" {
		return
	}
	ip := net.ParseIP(host)
	if ip == nil || !ip.IsLoopback() {
		return
	}
	cfg.TrustedProxies = "127.0.0.0/8,::1/128"
}

func loadFromEnv(cfg *Config) error {
	var errs []error
	v := reflect.ValueOf(cfg).Elem()
	visitConfigFields(v, func(field reflect.Value, fieldType reflect.StructField) {
		envTag := fieldType.Tag.Get("env")
		if envTag == "" {
			return
		}
		envValue := os.Getenv(envTag)
		var fromFile bool
		if slices.Contains(strings.Split(fieldType.Tag.Get("options"), ","), "file") {
			envValue, _, fromFile = kit.LookupEnvOrFile(envTag)
		}
		if !fromFile {
			envValue = cmp.Or(kit.TrimQuotes(envValue), fieldType.Tag.Get("default"))
		}
		if err := setFieldValue(field, envValue); err != nil {
			errs = append(errs, fmt.Errorf("invalid environment variable %s: %w", envTag, err))
		}
	})
	return errors.Join(errs...)
}

func applyOptions(cfg *Config) {
	v := reflect.ValueOf(cfg).Elem()
	visitConfigFields(v, func(field reflect.Value, fieldType reflect.StructField) {
		optionsTag := fieldType.Tag.Get("options")
		if optionsTag == "" {
			return
		}
		for option := range strings.SplitSeq(optionsTag, ",") {
			switch strings.TrimSpace(option) {
			case "toLower":
				if field.Kind() == reflect.String {
					field.SetString(strings.ToLower(field.String()))
				}
			case "trimTrailingSlash":
				if field.Kind() == reflect.String {
					field.SetString(strings.TrimRight(field.String(), "/"))
				}
			}
		}
	})
}

func visitConfigFields(v reflect.Value, fn func(reflect.Value, reflect.StructField)) {
	if v.Kind() == reflect.Pointer {
		if v.IsNil() {
			return
		}
		v = v.Elem()
	}
	if v.Kind() != reflect.Struct {
		return
	}
	t := v.Type()
	for i := range v.NumField() {
		fn(v.Field(i), t.Field(i))
	}
}

func setFieldValue(field reflect.Value, value string) error {
	if !field.CanSet() {
		return nil
	}
	switch {
	case field.Kind() == reflect.String:
		field.SetString(value)
	case field.Kind() == reflect.Bool:
		b, err := strconv.ParseBool(value)
		if err != nil {
			return err
		}
		field.SetBool(b)
	case field.Kind() == reflect.Uint32:
		i, err := strconv.ParseUint(value, 8, 32)
		if err != nil {
			return fmt.Errorf("expected an octal file mode: %w", err)
		}
		field.SetUint(i)
	case field.Type() == reflect.TypeFor[time.Duration]():
		d, err := time.ParseDuration(value)
		if err != nil {
			return err
		}
		if d <= 0 {
			return fmt.Errorf("duration %q must be positive", value)
		}
		field.SetInt(int64(d))
	case field.Kind() == reflect.Int:
		i, err := strconv.Atoi(value)
		if err != nil {
			return err
		}
		field.SetInt(int64(i))
	case field.Type().ConvertibleTo(reflect.TypeFor[string]()):
		field.Set(reflect.ValueOf(value).Convert(field.Type()))
	}
	return nil
}

func (a AppEnvironment) IsProdEnvironment() bool {
	return a == AppEnvironmentProduction
}

func (a AppEnvironment) IsTestEnvironment() bool {
	return a == AppEnvironmentTest
}

func (c *Config) ListenAddr() string {
	host := strings.TrimSpace(c.Listen)
	port := cmp.Or(c.Port, "3552")
	if host == "" {
		return "127.0.0.1:" + port
	}
	return net.JoinHostPort(host, port)
}

func (c *Config) Validate() error {
	if c.AgentListen != "" {
		_, port, err := net.SplitHostPort(c.AgentListen)
		n, portErr := strconv.ParseUint(port, 10, 16)
		if err != nil || portErr != nil || n == 0 {
			return errors.New("WEBUI_AGENT_LISTEN requires a host:port address with a port between 1 and 65535")
		}
	}
	if c.AgentURL != "" {
		u, err := httpx.ValidateOutboundHTTPURL(c.AgentURL)
		if err != nil {
			return fmt.Errorf("invalid WEBUI_AGENT_URL: %w", err)
		}
		if u.RawQuery != "" || u.ForceQuery || u.Fragment != "" {
			return errors.New("WEBUI_AGENT_URL must not contain a query or fragment")
		}
	}
	if !slices.Contains([]string{agent.TransportAuto, agent.TransportGRPC, agent.TransportWebSocket}, c.AgentTransport) {
		return fmt.Errorf("unsupported WEBUI_AGENT_TRANSPORT %q: use auto, grpc, or websocket", c.AgentTransport)
	}
	return nil
}

func (c *Config) GetLocation() *time.Location {
	tz := strings.TrimSpace(c.Timezone)
	if tz == "" {
		return time.UTC
	}
	loc, err := time.LoadLocation(tz)
	if err != nil {
		slog.WarnContext(context.Background(), "Failed to load timezone, falling back to UTC", "timezone", tz, "error", err) //nolint:forbidigo // Timezone resolution is a process-wide setting lookup.
		return time.UTC
	}
	return loc
}

func (c *Config) TimezoneName() string {
	loc := c.GetLocation()
	if loc != time.Local {
		return loc.String()
	}
	zone, _ := time.Now().In(loc).Zone()
	return zone
}

func (c *Config) GetAppURL() string {
	scheme := kit.Ternary(c.TLSEnabled, "https", "http")
	return cmp.Or(c.AppUrl, scheme+"://127.0.0.1:"+cmp.Or(c.Port, "3552"))
}
