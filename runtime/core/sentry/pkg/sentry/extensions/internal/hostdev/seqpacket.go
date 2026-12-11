//go:build linux || android

package hostdev

import (
	"errors"

	"golang.org/x/sys/unix"
)

// DialSeqpacket connects an AF_UNIX SOCK_SEQPACKET|SOCK_CLOEXEC socket to socketPath.
func DialSeqpacket(socketPath string) (int, error) {
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return -1, err
	}
	if err := unix.Connect(fd, &unix.SockaddrUnix{Name: socketPath}); err != nil {
		_ = unix.Close(fd)
		return -1, err
	}
	return fd, nil
}

// SendMsgRights sends payload with optional SCM_RIGHTS FDs, retrying on EINTR.
func SendMsgRights(fd int, payload []byte, flags int, fds ...int) error {
	var oob []byte
	if len(fds) > 0 {
		oob = unix.UnixRights(fds...)
	}
	for {
		err := unix.Sendmsg(fd, payload, oob, nil, flags)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		return err
	}
}

// ParseUnixRights extracts all SCM_RIGHTS FDs from oob, appending into dst.
// On error, any already-parsed FDs are closed.
func ParseUnixRights(oob []byte, dst []int) ([]int, error) {
	if len(oob) == 0 {
		return nil, nil
	}
	cmsgs, err := unix.ParseSocketControlMessage(oob)
	if err != nil {
		return nil, err
	}
	fds := dst
	for _, cm := range cmsgs {
		rfds, err := unix.ParseUnixRights(&cm)
		if err != nil {
			CloseFDs(fds)
			return nil, err
		}
		fds = append(fds, rfds...)
	}
	return fds, nil
}

// CloseFDs closes every non-negative file descriptor in fds.
func CloseFDs(fds []int) {
	for _, fd := range fds {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
	}
}
