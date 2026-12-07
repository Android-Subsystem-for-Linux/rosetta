package assets

import (
	"context"
	"io"
	"io/fs"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fd"
)

func (m *ResourceManager) OpenFD(name string) (int, error) {
	raw, err := m.openFD(name)
	if err != nil {
		return -1, &fs.PathError{Op: "openfd", Path: name, Err: err}
	}
	return raw, nil
}

// The Android provider delivers an FD it has already proven mappable, so a
// negative value is its errno rather than a reason to build one here.
func (m *ResourceManager) openFD(name string) (int, error) {
	if m.apk == nil {
		return m.memFD(name)
	}
	raw, err := goasync.AwaitInt64(context.Background(), func(cb goasync.Int64Completion) goasync.CancelHandle {
		return m.apk.OpenAssetFDAsync(name, cb)
	})
	if err != nil {
		return -1, err
	}
	if raw < 0 {
		return -1, unix.Errno(-raw)
	}
	return int(raw), nil
}

func (m *ResourceManager) memFD(name string) (int, error) {
	input, err := m.open(directory + "/" + name)
	if err != nil {
		return -1, err
	}
	defer func() { _ = input.Close() }()
	raw, err := unix.MemfdCreate("rosetta-resource", unix.MFD_CLOEXEC)
	if err != nil {
		return -1, err
	}
	// Keep the open description at offset zero. Android can allow a memfd
	// while denying a second open of it through /proc/self/fd.
	if _, err := io.Copy(io.NewOffsetWriter(fd.NewReadWriter(raw), 0), input); err != nil {
		_ = unix.Close(raw)
		return -1, err
	}
	return raw, nil
}
