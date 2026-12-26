package webui

import (
	"fmt"
	"os"
	"path/filepath"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/paths"
)

// HostPaths holds every filesystem directory anchored beneath dataDir and projectsDir.
type HostPaths = paths.HostPaths

func initHostPaths(dataDir, projectsDir, dockerSocketPath string) (HostPaths, error) {
	if dataDir == "" {
		return HostPaths{}, fmt.Errorf("webui: dataDir is empty")
	}
	absData, err := filepath.Abs(dataDir)
	if err != nil {
		return HostPaths{}, fmt.Errorf("webui: resolve dataDir %q: %w", dataDir, err)
	}
	if projectsDir == "" {
		projectsDir = filepath.Join(absData, "projects")
	}
	absProjects, err := filepath.Abs(projectsDir)
	if err != nil {
		return HostPaths{}, fmt.Errorf("webui: resolve projectsDir %q: %w", projectsDir, err)
	}
	hp := paths.NewHostPaths(absData, absProjects, dockerSocketPath)
	dirs := []struct {
		path string
		perm os.FileMode
	}{
		{hp.DataDir, 0o700},
		{hp.TmpDir, 0o700},
		{hp.HomeDir, 0o700},
		{hp.XDGConfigDir, 0o700},
		{hp.XDGCacheDir, 0o700},
		{hp.DockerConfigDir, 0o700},
		{hp.RunDir, 0o700},
		{hp.GitDir, 0o700},
		{hp.BuildsDir, 0o700},
		{hp.TemplatesDir, 0o700},
		{hp.ProjectsDir, 0o755},
	}
	for _, d := range dirs {
		if err := os.MkdirAll(d.path, d.perm); err != nil {
			return HostPaths{}, fmt.Errorf("webui: create dir %s: %w", d.path, err)
		}
	}
	paths.SetHostPaths(hp)
	return hp, nil
}

// applyHostEnvironment MUST run before any modernc.org/libc or modernc.org/sqlite
// package initialization touches TMPDIR/SQLITE_TMPDIR (libc.SetEnviron freezes env once).
func applyHostEnvironment(hp HostPaths, dockerSocketPath string) error {
	envs := []struct{ k, v string }{
		{"TMPDIR", hp.TmpDir},
		{"SQLITE_TMPDIR", hp.TmpDir},
		{"HOME", hp.HomeDir},
		{"XDG_CONFIG_HOME", hp.XDGConfigDir},
		{"XDG_CACHE_HOME", hp.XDGCacheDir},
		{"DOCKER_CONFIG", hp.DockerConfigDir},
	}
	if dockerSocketPath != "" {
		envs = append(envs, struct{ k, v string }{"DOCKER_HOST", "unix://" + dockerSocketPath})
	}
	for _, e := range envs {
		if err := os.Setenv(e.k, e.v); err != nil {
			return fmt.Errorf("webui: setenv %s=%s: %w", e.k, e.v, err)
		}
	}
	return nil
}
