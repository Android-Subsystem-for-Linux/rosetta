//go:build linux || android

// Copyright 2019 The gVisor Authors.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

package decorfs

import (
	"fmt"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/sync"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

// specialFileFD owns a nonblocking host FIFO or socket handle. Character
// devices are opened by the VFS device registry, not by this file description.
//
// +stateify savable
type specialFileFD struct {
	fileDescription
	specialFDEntry
	handle handle `state:"nosave"`
	queue  waiter.Queue

	// Save drains a readable FIFO into buf; restore consumes it before the
	// reopened host stream. bufMu protects buf and updates to haveBuf.
	bufMu   sync.Mutex `state:"nosave"`
	haveBuf atomicbitops.Uint32
	buf     []byte
}

func newSpecialFileFD(h handle, mnt *vfs.Mount, d *dentry, flags uint32, creds *auth.Credentials) (*specialFileFD, error) {
	fd := &specialFileFD{handle: h}
	fd.LockFD.Init(&d.inode.locks)
	if err := fdnotifier.AddFD(h.fd, &fd.queue); err != nil {
		return nil, err
	}
	if err := fd.vfsfd.Init(fd, flags, creds, mnt, &d.vfsd, &vfs.FileDescriptionOptions{
		AllowDirectIO: true, DenyPRead: true, DenyPWrite: true, SpecialFile: true,
	}); err != nil {
		fdnotifier.RemoveFD(h.fd)
		return nil, err
	}
	d.inode.fs.syncMu.Lock()
	d.inode.fs.specialFileFDs.PushBack(fd)
	d.inode.fs.syncMu.Unlock()
	return fd, nil
}

func (fd *specialFileFD) Release(ctx context.Context) {
	if fd.handle.fd >= 0 {
		fdnotifier.RemoveFD(fd.handle.fd)
		fd.handle.close(ctx)
	}
	fs := fd.filesystem()
	fs.syncMu.Lock()
	fs.specialFileFDs.Remove(fd)
	fs.syncMu.Unlock()
}

func (fd *specialFileFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	return fdnotifier.NonBlockingPoll(fd.handle.fd, mask)
}

func (fd *specialFileFD) EventRegister(e *waiter.Entry) error {
	fd.queue.EventRegister(e)
	if err := fdnotifier.UpdateFD(fd.handle.fd); err != nil {
		fd.queue.EventUnregister(e)
		return err
	}
	return nil
}

func (fd *specialFileFD) EventUnregister(e *waiter.Entry) {
	fd.queue.EventUnregister(e)
	if err := fdnotifier.UpdateFD(fd.handle.fd); err != nil {
		panic(fmt.Sprintf("decorfs: updating stream FD %d notifier: %v", fd.handle.fd, err))
	}
}

func (fd *specialFileFD) Epollable() bool { return true }

func (fd *specialFileFD) Read(ctx context.Context, dst usermem.IOSequence, opts vfs.ReadOptions) (int64, error) {
	if opts.Flags&^linux.RWF_HIPRI != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	var buffered int64
	if fd.haveBuf.Load() != 0 {
		fd.bufMu.Lock()
		var err error
		if len(fd.buf) != 0 {
			var n int
			n, err = dst.CopyOut(ctx, fd.buf)
			dst = dst.DropFirst(n)
			fd.buf = fd.buf[n:]
			if len(fd.buf) == 0 {
				fd.haveBuf.Store(0)
				fd.buf = nil
			}
			buffered = int64(n)
		}
		fd.bufMu.Unlock()
		if err != nil {
			return buffered, err
		}
	}
	rw := getHandleReadWriter(ctx, &fd.handle)
	n, err := dst.CopyOutFrom(ctx, rw)
	putHandleReadWriter(rw)
	if linuxerr.Equals(linuxerr.EAGAIN, err) {
		err = linuxerr.ErrWouldBlock
	}
	return buffered + n, err
}

func (fd *specialFileFD) Write(ctx context.Context, src usermem.IOSequence, opts vfs.WriteOptions) (int64, error) {
	if opts.Flags&^linux.RWF_HIPRI != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	rw := getHandleReadWriter(ctx, &fd.handle)
	n, err := src.CopyInTo(ctx, rw)
	putHandleReadWriter(rw)
	if linuxerr.Equals(linuxerr.EAGAIN, err) {
		err = linuxerr.ErrWouldBlock
	}
	return n, err
}

func (fd *specialFileFD) updateMetadata(ctx context.Context) error {
	d := fd.dentry()
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	return d.inode.host.updateMetadataLocked(fd.handle)
}
