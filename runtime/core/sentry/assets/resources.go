// Package assets provides one resource abstraction for APK and standalone builds.
package assets

import (
	"io"
	"io/fs"
	"path"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
)

const (
	// directory is the APK asset subtree that holds every packaged resource.
	directory = "mnt"
	// InitResourcePath is the relative path under directory for the container
	// init binary (tini), bound only from Sentry's source namespace and never
	// exposed under MountPath.
	InitResourcePath = "init/tini"
	// OptResourceDir is the relative directory under directory mounted read-only
	// at OptMountPath inside every container.
	OptResourceDir = "opt"
	// MountPath is the top-level ASL mount root inside every container.
	MountPath = "/mnt/asl"
	// OptMountPath holds read-only static payloads (sysroot, xta64, graphics, audio).
	OptMountPath = MountPath + "/" + OptResourceDir
	// RunMountPath holds on-demand dynamic runtime mounts (pulse, wayland, xdg).
	RunMountPath = MountPath + "/run"
	// PulseRunMount is the read-only bind target for the host PulseAudio socket dir.
	PulseRunMount = RunMountPath + "/pulse"
	// WaylandRunMount is the read-only bind target for the host Wayland socket dir.
	WaylandRunMount = RunMountPath + "/wayland"
	// XDGRuntimeMount is the writable tmpfs XDG_RUNTIME_DIR mountpoint.
	XDGRuntimeMount = RunMountPath + "/xdg"
	// GlibcLibraryPath holds the private AArch64 glibc and dynamic loader for xta64.
	GlibcLibraryPath = OptMountPath + "/glibc/lib"
)

// Entry is immutable metadata for one child of a resource directory.
type Entry struct {
	Name string
	Mode fs.FileMode
	Size int64
}

// Resources names immutable files with the same relative path on every backend.
type Resources interface {
	ReadDir(name string) ([]Entry, error)
	// ReadFile returns the bytes of a small resource (such as per-directory
	// .metadata) without allocating a mappable FD.
	ReadFile(name string) ([]byte, error)
	// OpenFD transfers a readable, mappable FD with offset zero and the
	// resource's EOF. The caller owns it.
	OpenFD(name string) (int, error)
}

// ResourceManager owns backend selection; callers never inspect that backend.
// Platform-specific source files implement readDir and open using exactly one build backend.
type ResourceManager struct {
	apk proxy.AssetFiles
}

var _ Resources = (*ResourceManager)(nil)

// New takes the process-local asset opener on mobile; every FD it returns must
// support read-only shared mappings. Standalone callers pass nil.
func New(apk proxy.AssetFiles) Resources {
	return &ResourceManager{apk: apk}
}

func (m *ResourceManager) ReadDir(name string) ([]Entry, error) {
	return m.readDir(path.Join(directory, name))
}

func (m *ResourceManager) ReadFile(name string) ([]byte, error) {
	f, err := m.open(path.Join(directory, name))
	if err != nil {
		return nil, err
	}
	defer func() { _ = f.Close() }()
	return io.ReadAll(f)
}
