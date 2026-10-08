// Package assets provides one resource abstraction for APK and standalone builds.
package assets

import (
	"io"
	"io/fs"
)

// Resources names immutable files with the same relative path on every backend.
type Resources interface {
	Open(name string) (io.ReadSeekCloser, error)
	ReadFile(name string) ([]byte, error)
}

// ResourceManager owns backend selection; callers never inspect that backend.
// Platform-specific source files implement open using exactly one build backend.
type ResourceManager struct{}

var _ Resources = (*ResourceManager)(nil)

// New is called by the composition entry after the mobile Context is ready.
// It does not open resources or initialize JNI from Go package init.
func New() Resources { return &ResourceManager{} }

func (m *ResourceManager) Open(name string) (io.ReadSeekCloser, error) {
	if !fs.ValidPath(name) || name == "." {
		return nil, &fs.PathError{Op: "open", Path: name, Err: fs.ErrInvalid}
	}
	file, err := m.open(name)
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
