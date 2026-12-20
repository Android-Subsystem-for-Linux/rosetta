//go:build linux || android

package decorfs

import (
	"errors"

	"golang.org/x/sys/unix"
)

func isSupportedSocketType(sockType int) bool {
	switch sockType {
	case unix.SOCK_STREAM, unix.SOCK_DGRAM, unix.SOCK_SEQPACKET:
		return true
	default:
		return false
	}
}

// BindSocket creates a host AF_UNIX socket entry under f, returning the pinned
// child handle, the bound non-blocking listener FD, and an independent pin
// handle that keeps the socket inode alive for the listener.
func (f *HostFile) BindSocket(name string, sockType int, mode, uid, gid uint32) (*HostFile, int, *HostFile, error) {
	if !isSupportedSocketType(sockType) {
		return nil, -1, nil, unix.ENXIO
	}
	listener, err := unix.Socket(unix.AF_UNIX, sockType|unix.SOCK_NONBLOCK|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, -1, nil, err
	}
	child, err := f.makeNode(name, unix.S_IFSOCK|mode, uid, gid, func(staged string) error {
		return unix.Bind(listener, &unix.SockaddrUnix{Name: f.fs.procPath(f.FD()) + "/" + staged})
	})
	if err != nil {
		_ = unix.Close(listener)
		return nil, -1, nil, err
	}
	fail := func(cause error) (*HostFile, int, *HostFile, error) {
		id := child.id
		child.Close()
		_ = unix.Close(listener)
		return nil, -1, nil, errors.Join(cause, f.UnlinkIfSame(name, id.dev, id.ino, 0))
	}
	pinFD, err := unix.FcntlInt(uintptr(child.FD()), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return fail(err)
	}
	pin, err := f.fs.newFile(pinFD, child.readonly)
	if err != nil {
		return fail(err)
	}
	return child, listener, pin, nil
}

// ConnectSocket opens a host AF_UNIX socket and connects it to the socket inode
// pinned by f, widening write permission temporarily when needed.
func (f *HostFile) ConnectSocket(sockType int) (int, error) {
	if !isSupportedSocketType(sockType) {
		return -1, unix.ENXIO
	}
	fd, err := unix.Socket(unix.AF_UNIX, sockType|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return -1, err
	}
	err = f.access(unix.S_IWUSR, func() error {
		return unix.Connect(fd, &unix.SockaddrUnix{Name: f.fs.procPath(f.FD())})
	})
	if err != nil {
		_ = unix.Close(fd)
		return -1, err
	}
	return fd, nil
}
