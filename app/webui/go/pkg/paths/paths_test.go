package paths

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/go-openapi/testify/v2/assert"
	"github.com/go-openapi/testify/v2/require"
)

func TestGetProjectsDirectory_ResolvesRelativePathAgainstHostDataDir(t *testing.T) {
	dataDir := t.TempDir()
	SetHostPaths(NewHostPaths(dataDir, filepath.Join(dataDir, "projects"), filepath.Join(dataDir, "docker.sock")))
	t.Cleanup(func() { SetHostPaths(HostPaths{}) })

	resolved, err := GetProjectsDirectory(t.Context(), "custom-projects")
	require.NoError(t, err)
	assert.Equal(t, filepath.Join(dataDir, "custom-projects"), resolved)
}

func TestGetProjectsDirectory_ResolvesRelativePathFromBackendWorkingDirectory(t *testing.T) {
	backendRoot := t.TempDir()
	require.NoError(t, os.MkdirAll(filepath.Join(backendRoot, "internal"), 0o755))
	require.NoError(t, os.MkdirAll(filepath.Join(backendRoot, "pkg"), 0o755))
	require.NoError(t, os.MkdirAll(filepath.Join(backendRoot, "data", "projects"), 0o755))
	require.NoError(t, os.WriteFile(filepath.Join(backendRoot, "go.mod"), []byte("module example.com/backend\n"), 0o644))

	t.Chdir(backendRoot)

	resolved, err := GetProjectsDirectory(t.Context(), "data/projects")
	require.NoError(t, err)
	assert.Equal(t, filepath.Join(backendRoot, "data", "projects"), resolved)
}

func TestResolveConfiguredContainerDirectory(t *testing.T) {
	t.Run("uses default when empty", func(t *testing.T) {
		got := ResolveConfiguredContainerDirectory("", "/app/data/swarm/sources")
		assert.Equal(t, "/app/data/swarm/sources", got)
	})

	t.Run("preserves plain absolute path", func(t *testing.T) {
		got := ResolveConfiguredContainerDirectory("/app/data/custom/stacks", "/app/data/swarm/sources")
		assert.Equal(t, "/app/data/custom/stacks", got)
	})

	t.Run("extracts container path from bind mapping", func(t *testing.T) {
		got := ResolveConfiguredContainerDirectory("/app/data/swarm/sources:/srv/arcane/swarm", "/app/data/swarm/sources")
		assert.Equal(t, "/app/data/swarm/sources", got)
	})

	t.Run("normalizes relative path", func(t *testing.T) {
		cwd := t.TempDir()
		t.Chdir(cwd)

		got := ResolveConfiguredContainerDirectory("data/swarm/sources", "/app/data/swarm/sources")
		assert.Equal(t, filepath.Join(cwd, "data", "swarm", "sources"), got)
	})
}

func TestResolvePathWithinDir(t *testing.T) {
	workingDir := filepath.Join(string(filepath.Separator), "tmp", "stack")

	t.Run("allows paths within the directory", func(t *testing.T) {
		resolved, err := ResolvePathWithinDir(workingDir, filepath.Join("configs", "app.env"))
		require.NoError(t, err)
		require.Equal(t, filepath.Join(workingDir, "configs", "app.env"), resolved)
	})

	t.Run("rejects escaping paths", func(t *testing.T) {
		_, err := ResolvePathWithinDir(workingDir, filepath.Join("..", "..", "etc", "shadow"))
		require.Error(t, err)
		require.Contains(t, err.Error(), "escapes directory")
	})
}
