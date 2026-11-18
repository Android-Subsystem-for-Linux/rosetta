package assets

import (
	"io"
	"io/fs"
	"os"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fd"
	"gvisor.dev/gvisor/pkg/log"
)

func (m *ResourceManager) OpenFD(name string) (int, error) {
	if !fs.ValidPath(name) || name == "." {
		return -1, &fs.PathError{Op: "openfd", Path: name, Err: fs.ErrInvalid}
	}
	handle, err := m.proxyFD(name)
	if err == nil && handle < 0 {
		handle, err = m.memFD(name)
	}
	if err != nil {
		return -1, &fs.PathError{Op: "openfd", Path: name, Err: err}
	}
	return handle, nil
}

// The mapping permission belongs to the AppFuse mount and the app security domain.
// Check it before publishing the first FD; the VMA does not need to fault in any data.
func (m *ResourceManager) proxyFD(name string) (int, error) {
	m.proxyMu.Lock()
	defer m.proxyMu.Unlock()
	if m.useMemFD {
		return -1, nil
	}
	raw, err := m.apk.OpenProxyFD(name)
	if err != nil {
		return -1, err
	}
	if raw < 0 {
		err = unix.Errno(-raw)
	} else if m.proxyMapped {
		return int(raw), nil
	} else {
		var page []byte
		page, err = unix.Mmap(int(raw), 0, os.Getpagesize(), unix.PROT_READ, unix.MAP_SHARED)
		if err == nil {
			if unmapErr := unix.Munmap(page); unmapErr != nil {
				_ = unix.Close(int(raw))
				return -1, unmapErr
			}
			m.proxyMapped = true
			log.Infof("assets: using AppFuse FD for resource mappings")
			return int(raw), nil
		}
		_ = unix.Close(int(raw))
	}
	switch err {
	case unix.EACCES, unix.EPERM, unix.ENODEV, unix.EOPNOTSUPP, unix.ENOSYS:
		m.useMemFD = true
		log.Infof("assets: using per-file memfd for resource mappings: AppFuse: %v", err)
		return -1, nil
	default:
		return -1, err
	}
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
