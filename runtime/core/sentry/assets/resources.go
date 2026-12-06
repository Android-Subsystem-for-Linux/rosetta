// Package assets provides one resource abstraction for APK and standalone builds.
package assets

import (
	"io"
	"io/fs"
	"path"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
)

const (
	// directory is the APK asset subtree that holds every guest-visible resource.
	directory = "mnt"
	// MountPath is the read-only resource root of every container. Relative names
	// under directory keep their path, so assets/mnt/a/b is MountPath/a/b.
	MountPath = "/mnt/asl"
	// SysrootLibraryPath holds the shared AArch64 glibc and its dynamic loader.
	SysrootLibraryPath = MountPath + "/sysroot/lib"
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
