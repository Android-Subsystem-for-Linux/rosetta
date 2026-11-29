// Package assets provides one resource abstraction for APK and standalone builds.
package assets

import (
	"encoding/json"
	"fmt"
	"io"
	"io/fs"
	"path"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
)

const (
	// directory is the APK asset subtree that holds every guest-visible resource.
	directory = "mnt"
	// MountPath is the read-only resource root of every container. Relative names
	// under directory keep their path, so assets/mnt/a/b is MountPath/a/b.
	MountPath = "/mnt/asl"
	// RuntimeLibraryPath holds the shared AArch64 glibc and its dynamic loader.
	RuntimeLibraryPath = MountPath + "/runtime/lib"
)

// Entry is immutable metadata for one child of a resource directory.
type Entry struct {
	Name string
	Mode fs.FileMode
	Size int64
}

// Resources names immutable files with the same relative path on every backend.
type Resources interface {
	Open(name string) (io.ReadSeekCloser, error)
	ReadFile(name string) ([]byte, error)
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
	f, err := m.open(directory + ".exec.json")
	if err != nil {
		return nil, err
	}
	defer func() { _ = f.Close() }()
	var names []string
	if err := json.NewDecoder(f).Decode(&names); err != nil {
		return nil, fmt.Errorf("resource execute bits: %w", err)
	}
	result := make(map[string]bool, len(names))
	for _, name := range names {
		result[name] = true
	}
	return result, nil
}

func (m *ResourceManager) ReadDir(name string) ([]Entry, error) {
	if !fs.ValidPath(name) {
		return nil, &fs.PathError{Op: "readdir", Path: name, Err: fs.ErrInvalid}
	}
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

func (m *ResourceManager) Open(name string) (io.ReadSeekCloser, error) {
	if !fs.ValidPath(name) || name == "." {
		return nil, &fs.PathError{Op: "open", Path: name, Err: fs.ErrInvalid}
	}
	file, err := m.open(directory + "/" + name)
	if err != nil {
		return nil, err
	}
	return &resourceFile{stream: file}, nil
}

func (m *ResourceManager) ReadFile(name string) ([]byte, error) {
	file, err := m.Open(name)
	if err != nil {
		return nil, err
	}
	defer func() { _ = file.Close() }()
	return io.ReadAll(file)
}

// resourceFile gives both sources identical handle lifetime and empty-read behavior.
type resourceFile struct {
	stream io.ReadSeekCloser
	closed bool
}

func (f *resourceFile) Read(buffer []byte) (int, error) {
	if f.closed {
		return 0, fs.ErrClosed
	}
	if len(buffer) == 0 {
		return 0, nil
	}
	return f.stream.Read(buffer)
}
func (f *resourceFile) Seek(offset int64, whence int) (int64, error) {
	if f.closed {
		return 0, fs.ErrClosed
	}
	return f.stream.Seek(offset, whence)
}
func (f *resourceFile) Close() error {
	if f.closed {
		return nil
	}
	f.closed = true
	return f.stream.Close()
}
