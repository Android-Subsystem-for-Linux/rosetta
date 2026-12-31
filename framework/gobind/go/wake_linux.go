//go:build linux || android

package gobindrt

import (
	"encoding/binary"
	"errors"

	"golang.org/x/sys/unix"
)

type wakeFD struct {
	fd int
}

func newWakeFD() (*wakeFD, error) {
	fd, err := unix.Eventfd(0, unix.EFD_NONBLOCK|unix.EFD_CLOEXEC)
	if err != nil {
		return nil, err
	}
	return &wakeFD{fd: fd}, nil
}

func (w *wakeFD) dupReadFD() (int, error) {
	return unix.FcntlInt(uintptr(w.fd), unix.F_DUPFD_CLOEXEC, 0)
}

func (w *wakeFD) notify() {
	var one [8]byte
	binary.NativeEndian.PutUint64(one[:], 1)
	for {
		_, err := unix.Write(w.fd, one[:])
		if !errors.Is(err, unix.EINTR) {
			return
		}
	}
}

func (w *wakeFD) drainReset() {
	var buf [8]byte
	for {
		_, err := unix.Read(w.fd, buf[:])
		if errors.Is(err, unix.EINTR) {
			continue
		}
		return
	}
}

func (w *wakeFD) close() {
	_ = unix.Close(w.fd)
}
