// Package paths centralizes writable host directories and safe path helpers.
package paths

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"io/fs"
	"log/slog"
	"path"
	"path/filepath"
	"strings"
	"sync"

	"golang.org/x/sys/unix"

	"kit.getarcane.app/acfs"
	kitfs "kit.getarcane.app/fs"
)

// HostPaths centralizes every Android-host writable path under DataDir and ProjectsDir.
type HostPaths struct {
	DataDir          string
	ProjectsDir      string
	TemplatesDir     string
	BuildsDir        string
	GitDir           string
	TmpDir           string
	HomeDir          string
	XDGConfigDir     string
	XDGCacheDir      string
	DockerConfigDir  string
	RunDir           string
	PendingRestore   string
	DatabasePath     string
	CACertsFile      string
	DockerSocketPath string
}

var (
	hostPathsMu sync.RWMutex
	hostPaths   HostPaths
)

func NewHostPaths(dataDir, projectsDir, dockerSocketPath string) HostPaths {
	home := filepath.Join(dataDir, "home")
	return HostPaths{
		DataDir:          dataDir,
		ProjectsDir:      projectsDir,
		TemplatesDir:     filepath.Join(dataDir, "templates"),
		BuildsDir:        filepath.Join(dataDir, "builds"),
		GitDir:           filepath.Join(dataDir, "git"),
		TmpDir:           filepath.Join(dataDir, "tmp"),
		HomeDir:          home,
		XDGConfigDir:     filepath.Join(home, ".config"),
		XDGCacheDir:      filepath.Join(home, ".cache"),
		DockerConfigDir:  filepath.Join(dataDir, "docker"),
		RunDir:           filepath.Join(dataDir, "run"),
		PendingRestore:   filepath.Join(dataDir, ".pending-restore"),
		DatabasePath:     filepath.Join(dataDir, "webui.db"),
		CACertsFile:      filepath.Join(dataDir, "run", "ca-certificates.crt"),
		DockerSocketPath: dockerSocketPath,
	}
}

func SetHostPaths(hp HostPaths) {
	hostPathsMu.Lock()
	hostPaths = hp
	hostPathsMu.Unlock()
}

func Current() HostPaths {
	hostPathsMu.RLock()
	hp := hostPaths
	hostPathsMu.RUnlock()
	return hp
}

func DefaultDataDir() string {
	return Current().DataDir
}

func DefaultProjectsDir() string {
	return Current().ProjectsDir
}

func DefaultTemplatesDir() string {
	return Current().TemplatesDir
}

func DefaultBuildsDir() string {
	return Current().BuildsDir
}

func DefaultGitDir() string {
	return Current().GitDir
}

func DefaultDockerHost() string {
	if sock := strings.TrimSpace(Current().DockerSocketPath); sock != "" {
		return "unix://" + sock
	}
	return ""
}

// FreeSpaceBudget uses unix.Statfs directly to avoid scanning Android /proc/self/mountinfo.
func FreeSpaceBudget(_ context.Context, dir string) (budget, reserve int64, err error) {
	var st unix.Statfs_t
	if err := unix.Statfs(dir, &st); err != nil {
		return 0, 0, err
	}
	blockSize := uint64(max(st.Bsize, 0))
	total := st.Blocks * blockSize
	avail := st.Bavail * blockSize
	// Keep at least 1 GiB or 5% of the filesystem free.
	reserve = max(1<<30, int64(total/20))
	return int64(avail) - reserve, reserve, nil
}

func ResolveConfiguredContainerDirectory(configuredPath, defaultPath string) string {
	directory := cmp.Or(strings.TrimSpace(configuredPath), defaultPath)

	// Handle mapping format: "container_path:host_path"
	if parts := strings.SplitN(directory, ":", 2); len(parts) == 2 {
		if !IsWindowsDrivePath(directory) && strings.HasPrefix(parts[0], "/") {
			directory = parts[0]
		}
	}

	return resolveProjectsDirectoryPath(directory)
}

func GetProjectsDirectory(ctx context.Context, projectsDir string) (string, error) {
	fallback := cmp.Or(DefaultProjectsDir(), filepath.Join(DefaultDataDir(), "projects"))
	projectsDirectory := ResolveConfiguredContainerDirectory(projectsDir, fallback)

	if _, statErr := (acfs.Host{}).Stat(ctx, projectsDirectory, acfs.StatOptions{FollowFinal: true}); errors.Is(statErr, fs.ErrNotExist) {
		if mkdirAllErr := (acfs.Host{}).MkdirAll(ctx, projectsDirectory, kitfs.DirPerm); mkdirAllErr != nil {
			return "", mkdirAllErr
		}
		slog.InfoContext(ctx, "Created projects directory", "path", projectsDirectory)
	}

	return projectsDirectory, nil
}

func GetTemplatesDirectory(ctx context.Context, templatesDir string) (string, error) {
	fallback := cmp.Or(DefaultTemplatesDir(), filepath.Join(DefaultDataDir(), "templates"))
	resolved := ResolveConfiguredContainerDirectory(templatesDir, fallback)
	if _, statErr := (acfs.Host{}).Stat(ctx, resolved, acfs.StatOptions{FollowFinal: true}); errors.Is(statErr, fs.ErrNotExist) {
		if mkdirAllErr := (acfs.Host{}).MkdirAll(ctx, resolved, kitfs.DirPerm); mkdirAllErr != nil {
			return "", mkdirAllErr
		}
		slog.InfoContext(ctx, "Created templates directory", "path", resolved)
	}
	return resolved, nil
}

func resolveProjectsDirectoryPath(projectsDirectory string) string {
	if filepath.IsAbs(projectsDirectory) {
		return filepath.Clean(projectsDirectory)
	}
	if dataDir := DefaultDataDir(); dataDir != "" {
		return filepath.Clean(filepath.Join(dataDir, projectsDirectory))
	}
	absDir, err := filepath.Abs(projectsDirectory)
	if err == nil {
		return filepath.Clean(absDir)
	}
	return filepath.Clean(projectsDirectory)
}

func IsSafeSubdirectory(baseDir, subdir string) bool {
	absBase, err1 := filepath.Abs(baseDir)
	absSubdir, err2 := filepath.Abs(subdir)
	if err1 != nil || err2 != nil {
		return false
	}
	rel, err := filepath.Rel(absBase, absSubdir)
	return err == nil && filepath.IsLocal(rel)
}

// ResolveRelative joins a relative filesystem path to baseDir without enforcing containment.
func ResolveRelative[P ~string](baseDir string, candidate P) P {
	if filepath.IsAbs(string(candidate)) {
		return candidate
	}
	return P(filepath.Join(baseDir, string(candidate)))
}

func ResolvePathWithinDir(baseDir, candidate string) (string, error) {
	resolvedBase, err := filepath.Abs(filepath.Clean(baseDir))
	if err != nil {
		return "", fmt.Errorf("failed to resolve base directory %q: %w", baseDir, err)
	}

	resolvedPath, err := filepath.Abs(ResolveRelative(resolvedBase, candidate))
	if err != nil {
		return "", fmt.Errorf("failed to resolve path %q: %w", candidate, err)
	}
	if !IsSafeSubdirectory(resolvedBase, resolvedPath) {
		return "", fmt.Errorf("path %q escapes directory %q", candidate, baseDir)
	}

	return resolvedPath, nil
}

func JoinHostRelativePath(base, rel string) string {
	rel = strings.ReplaceAll(rel, "\\", "/")
	if rel == "" || rel == "." {
		return base
	}

	useBackslash := IsWindowsDrivePath(base) && strings.Contains(base, "\\")
	normalized := strings.ReplaceAll(base, "\\", "/")

	drive := ""
	if IsWindowsDrivePath(normalized) {
		drive, normalized = normalized[:2], normalized[2:]
	}

	joined := drive + path.Join(normalized, rel)
	if useBackslash {
		joined = strings.ReplaceAll(joined, "/", "\\")
	}
	return joined
}

func IsWindowsDrivePath(candidate string) bool {
	if len(candidate) < 3 {
		return false
	}
	return ((candidate[0] >= 'a' && candidate[0] <= 'z') || (candidate[0] >= 'A' && candidate[0] <= 'Z')) &&
		candidate[1] == ':' &&
		(candidate[2] == '/' || candidate[2] == '\\')
}
