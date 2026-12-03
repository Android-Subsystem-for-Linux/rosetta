// Package assets provides one resource abstraction for APK and standalone builds.
package assets

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"path"
	"strings"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
)

const (
	// directory is the APK asset subtree that holds every guest-visible resource.
	directory = "mnt/files"
	// MountPath is the read-only resource root of every container. Relative names
	// under directory keep their path, so assets/mnt/files/a/b is MountPath/a/b.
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
	// OpenFD transfers a readable, mappable FD with offset zero and the
	// resource's EOF. The caller owns it.
	OpenFD(name string) (int, error)
}

// ResourceManager owns backend selection; callers never inspect that backend.
// Platform-specific source files implement open using exactly one build backend.
type ResourceManager struct {
	apk         proxy.AssetFiles
	executables func() (map[string]bool, error)
}

var _ Resources = (*ResourceManager)(nil)

// New takes the process-local asset opener on mobile; every FD it returns must
// support read-only shared mappings. Standalone callers pass nil.
func New(apk proxy.AssetFiles) Resources {
	m := &ResourceManager{apk: apk}
	m.executables = sync.OnceValues(m.readExecutables)
	return m
}

// APK assets and embed.FS both discard Unix execute bits. The build records
// only those bits, independently of directory enumeration.
func (m *ResourceManager) readExecutables() (map[string]bool, error) {
	result := make(map[string]bool)
	if err := m.mergeExecutableManifest("mnt/mainfest.json", result); err != nil {
		return nil, err
	}
	extras, err := m.readDir("mnt/manifests")
	if err != nil {
		if errors.Is(err, fs.ErrNotExist) {
			return result, nil
		}
		return nil, err
	}
	for _, entry := range extras {
		if entry.Mode.IsDir() || !strings.HasSuffix(entry.Name, ".json") {
			continue
		}
		if err := m.mergeExecutableManifest(path.Join("mnt/manifests", entry.Name), result); err != nil {
			return nil, err
		}
	}
	return result, nil
}

func (m *ResourceManager) mergeExecutableManifest(name string, result map[string]bool) error {
	f, err := m.open(name)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	var tree map[string]any
	if err := json.NewDecoder(f).Decode(&tree); err != nil {
		return fmt.Errorf("resource execute bits (%s): %w", name, err)
	}
	var walk func(string, map[string]any)
	walk = func(parent string, entries map[string]any) {
		for entryName, node := range entries {
			if child, ok := node.(map[string]any); ok {
				walk(path.Join(parent, entryName), child)
			} else {
				result[path.Join(parent, entryName)] = true
			}
		}
	}
	walk("", tree)
	return nil
}

func (m *ResourceManager) ReadDir(name string) ([]Entry, error) {
	entries, err := m.readDir(path.Join(directory, name))
	if err != nil {
		return nil, err
	}
	executable, err := m.executables()
	if err != nil {
		return nil, err
	}
	for i := range entries {
		entry := &entries[i]
		if entry.Mode.IsDir() || executable[path.Join(name, entry.Name)] {
			entry.Mode |= 0o111
		}
	}
	return entries, nil
}
