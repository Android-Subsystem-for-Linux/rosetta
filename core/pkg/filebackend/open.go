//go:build linux || android

package filebackend

import (
	"io"
	"sync"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fd"
	"gvisor.dev/gvisor/pkg/lisafs"
	"gvisor.dev/gvisor/pkg/marshal/primitive"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
)

type openFD struct {
	lisafs.OpenFD
	fd   int
	file *File // Kept alive by OpenFD's reference on ControlFD.
	mu   sync.Mutex
	dir  []gofer.BackendDirent
	pos  int
}

func (o *openFD) FD() *lisafs.OpenFD          { return &o.OpenFD }
func (o *openFD) Close()                      { _ = unix.Close(o.fd) }
func (o *openFD) Stat() (lisafs.Statx, error) { return o.file.lisaStat(o.fd) }
func (o *openFD) Sync() error                 { return o.file.Sync(o.fd, false) }

func (o *openFD) Write(buf []byte, off uint64) (uint64, error) {
	if len(buf) == 0 {
		return 0, nil
	}
	if o.file.fileType == unix.S_IFREG {
		if err := o.file.DropCapability(); err != nil {
			return 0, err
		}
	}
	n, err := fd.NewReadWriter(o.fd).WriteAt(buf, int64(off))
	return uint64(n), err
}

func (o *openFD) Read(buf []byte, off uint64) (uint64, error) {
	n, err := fd.NewReadWriter(o.fd).ReadAt(buf, int64(off))
	if err == io.EOF {
		err = nil
	}
	return uint64(n), err
}

func (o *openFD) Allocate(mode, off, length uint64) error {
	if err := o.file.DropCapability(); err != nil {
		return err
	}
	return unix.Fallocate(o.fd, uint32(mode), int64(off), int64(length))
}

func (o *openFD) Flush() error { return nil }
func (o *openFD) Renamed()     {}

func (o *openFD) Getdent64(count uint32, seek0 bool, record func(lisafs.Dirent64)) error {
	o.mu.Lock()
	defer o.mu.Unlock()
	if seek0 || o.dir == nil {
		var err error
		o.dir, err = o.file.ReadDir()
		if err != nil {
			return err
		}
		o.pos = 0
	}
	used := uint32(0)
	for o.pos < len(o.dir) {
		e := o.dir[o.pos]
		// Match linux_dirent64's aligned record size for the byte budget.
		size := (uint32(len(e.Name)) + 19 + 1 + 7) &^ 7
		if used+size > count {
			break
		}
		o.pos++
		record(lisafs.Dirent64{
			Ino: primitive.Uint64(e.Ino), Off: primitive.Uint64(o.pos),
			DevMajor: primitive.Uint32(unix.Major(e.Dev)), DevMinor: primitive.Uint32(unix.Minor(e.Dev)),
			Type: primitive.Uint8(e.Type), Name: lisafs.SizedString(e.Name),
		})
		used += size
	}
	return nil
}

var _ lisafs.OpenFDImpl = (*openFD)(nil)
