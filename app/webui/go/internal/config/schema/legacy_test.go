package schema

import (
	"bytes"
	"log/slog"
	"testing"

	"github.com/go-openapi/testify/v2/assert"
	"github.com/go-openapi/testify/v2/require"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func TestRenamedEnv(t *testing.T) {
	renamed := RenamedEnv()

	assert.Equal(t, "WEBUI_PORT", renamed["PORT"])
	assert.Equal(t, "WEBUI_ENCRYPTION_KEY", renamed["ENCRYPTION_KEY"])
	assert.Equal(t, "WEBUI_AGENT_MTLS_MODE", renamed["EDGE_MTLS_MODE"])
	assert.Equal(t, "WEBUI_AGENT_MTLS_MODE", renamed["EDGE_MTLS_MODE"])
	assert.Equal(t, "WEBUI_PROJECTS_DIRECTORY", renamed["PROJECTS_DIRECTORY"])
	assert.Equal(t, "WEBUI_GITHUB_TOKEN", renamed["GITHUB_TOKEN"])
	assert.NotContains(t, renamed, "OIDC_CLIENT_SECRET")
	for _, unchanged := range []string{"PUID", "DOCKER_CONFIG", "DOCKER_HOST", "TZ", "HTTP_PROXY", "BACKUP_VOLUME_NAME", "IN_CONTAINER", "ANALYTICS_ENABLED", "UPDATE_CHECK_ENABLED", "JWT_SECRET"} {
		assert.NotContains(t, renamed, unchanged)
	}
}

func TestManifestEnvironmentTranslatesLegacyManifests(t *testing.T) {
	legacy := types.RecoveryManifest{
		FormatVersion: 2,
		Environment: map[string]string{
			"DATABASE_URL":             "file:/app/data/webui.db",
			"ENCRYPTION_KEY":           "legacy-key",
			"PROJECTS_DIRECTORY":       "/legacy/projects",
			"WEBUI_PROJECTS_DIRECTORY": "/current/projects",
			"PUID":                     "1000",
		},
	}

	assert.Equal(t, map[string]string{
		"WEBUI_DATABASE_URL":       "file:/app/data/webui.db",
		"WEBUI_ENCRYPTION_KEY":     "legacy-key",
		"PROJECTS_DIRECTORY":       "/legacy/projects",
		"WEBUI_PROJECTS_DIRECTORY": "/current/projects",
		"PUID":                     "1000",
	}, ManifestEnvironment(legacy))

	current := types.RecoveryManifest{
		FormatVersion: types.RecoveryManifestFormatVersion,
		Environment:   map[string]string{"PORT": "3552"},
	}
	assert.Equal(t, map[string]string{"PORT": "3552"}, ManifestEnvironment(current))
}

func TestCheckLegacyEnv(t *testing.T) {
	t.Setenv("PORT", "4000")
	t.Setenv("ENCRYPTION_KEY_FILE", "/run/secrets/key")
	t.Setenv("PROJECTS_DIRECTORY", "/projects")
	t.Setenv("LOG_LEVEL", "debug")
	t.Setenv("WEBUI_LOG_LEVEL", "info")
	t.Setenv("ANALYTICS_DISABLED", "true")
	t.Setenv("UPDATE_CHECK_DISABLED", "true")
	t.Setenv("WEBUI_UPDATE_CHECK_ENABLED", "false")

	err := CheckLegacyEnv(t.Context())
	require.Error(t, err)
	require.ErrorContains(t, err, "rename PORT to WEBUI_PORT")
	require.ErrorContains(t, err, "rename ENCRYPTION_KEY_FILE to WEBUI_ENCRYPTION_KEY_FILE")
	require.ErrorContains(t, err, "rename PROJECTS_DIRECTORY to WEBUI_PROJECTS_DIRECTORY")
	require.ErrorContains(t, err, "replace ANALYTICS_DISABLED=true with WEBUI_ANALYTICS_ENABLED=false")
	assert.NotContains(t, err.Error(), "LOG_LEVEL")
	assert.NotContains(t, err.Error(), "UPDATE_CHECK_DISABLED")
}

func TestCheckLegacyEnvWarnsForRetiredNames(t *testing.T) {
	var logs bytes.Buffer
	previous := slog.Default()
	slog.SetDefault(slog.New(slog.NewTextHandler(&logs, nil)))
	t.Cleanup(func() {
		slog.SetDefault(previous)
	})
	t.Setenv("DEPOT_TOKEN", "")
	t.Setenv("JWT_SECRET", "legacy")
	t.Setenv("VOLUME_WORKSPACE_MAX_DEPTH", "50")

	require.NoError(t, CheckLegacyEnv(t.Context()))
	assert.Contains(t, logs.String(), "env=JWT_SECRET")
	assert.Contains(t, logs.String(), "env=VOLUME_WORKSPACE_MAX_DEPTH")
}
