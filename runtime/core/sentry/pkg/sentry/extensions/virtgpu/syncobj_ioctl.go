//go:build linux || android

package virtgpu

import (
	"math"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

const maxSyncobjBatch = 1024

func (c *drmFD) allocSyncobjHandleLocked(sobj *drmSyncobj) uint32 {
	c.nextSyncHandle++
	if c.nextSyncHandle == 0 {
		c.nextSyncHandle = 1
	}
	for {
		if _, used := c.syncobjs[c.nextSyncHandle]; !used {
			break
		}
		c.nextSyncHandle++
		if c.nextSyncHandle == 0 {
			c.nextSyncHandle = 1
		}
	}
	h := c.nextSyncHandle
	c.syncobjs[h] = sobj
	return h
}

func (c *drmFD) ioctlSyncobjCreate(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjCreate]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	flags := u32At(buf[:], 4)
	if flags&^uint32(drmSyncobjCreateSignaled) != 0 {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	conn, err := c.ensureConnLocked()
	if err != nil {
		c.mu.Unlock()
		return err
	}
	hostID, carrierFD, notifyFD, err := conn.syncCreate(flags)
	if err != nil {
		c.mu.Unlock()
		return err
	}
	sobj, err := newDrmSyncobj(c.dev.socketPath, hostID, carrierFD, notifyFD, flags&drmSyncobjCreateSignaled != 0)
	if err != nil {
		_ = conn.syncDestroy(hostID)
		c.mu.Unlock()
		return err
	}
	handle := c.allocSyncobjHandleLocked(sobj)
	c.mu.Unlock()

	put32(buf[:], 0, handle)
	if err := copyOutStruct(ctx, io, addr, buf[:], usize); err != nil {
		c.mu.Lock()
		if cur, ok := c.syncobjs[handle]; ok && cur == sobj {
			delete(c.syncobjs, handle)
			sobj.decRef(c.conn)
		}
		c.mu.Unlock()
		return err
	}
	return nil
}

func (c *drmFD) ioctlSyncobjDestroy(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjDestroy]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 4) != 0 {
		return linuxerr.EINVAL
	}
	handle := u32At(buf[:], 0)
	c.mu.Lock()
	sobj, ok := c.syncobjs[handle]
	if ok {
		delete(c.syncobjs, handle)
		sobj.decRef(c.conn)
	}
	c.mu.Unlock()
	if !ok {
		return linuxerr.EINVAL
	}
	return nil
}

func (c *drmFD) ioctlSyncobjHandleToFD(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjHandle]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 12) != 0 {
		return linuxerr.EINVAL
	}
	handle := u32At(buf[:], 0)
	flags := u32At(buf[:], 4)
	if flags&^uint32(drmSyncobjHandleToFDExportSyncFile) != 0 {
		return linuxerr.EINVAL
	}

	var desc *vfs.FileDescription
	var err error
	if flags&drmSyncobjHandleToFDExportSyncFile != 0 {
		c.mu.Lock()
		sobj, ok := c.syncobjs[handle]
		if !ok {
			c.mu.Unlock()
			return linuxerr.ENOENT
		}
		conn, err := c.ensureConnLocked()
		if err != nil {
			c.mu.Unlock()
			return err
		}
		fences, avail, err := sobj.extractPointFencesLockedConn(conn, 0)
		c.mu.Unlock()
		if err != nil {
			return err
		}
		if !avail {
			return linuxerr.EINVAL
		}
		desc, err = hostdev.NewSyncFileFD(t, "drm_syncobj", "virtio_gpu", fences)
		for _, f := range fences {
			f.DecRef()
		}
		if err != nil {
			return err
		}
	} else {
		c.mu.Lock()
		sobj, ok := c.syncobjs[handle]
		if ok {
			sobj.incRef()
		}
		c.mu.Unlock()
		if !ok {
			return linuxerr.ENOENT
		}
		desc, err = newSyncobjFD(t, sobj)
		sobj.decRef(nil)
		if err != nil {
			return err
		}
	}
	defer desc.DecRef(t)

	fdNum, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: true})
	if err != nil {
		return err
	}
	put32(buf[:], 8, uint32(fdNum))
	if err := copyOutStruct(t, io, addr, buf[:], usize); err != nil {
		if removed := t.FDTable().Remove(t, fdNum); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}

func (c *drmFD) ioctlSyncobjFDToHandle(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjHandle]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 12) != 0 {
		return linuxerr.EINVAL
	}
	handle := u32At(buf[:], 0)
	flags := u32At(buf[:], 4)
	fdNum := int32(u32At(buf[:], 8))
	if flags&^uint32(drmSyncobjFDToHandleImportSyncFile) != 0 {
		return linuxerr.EINVAL
	}

	file := t.GetFile(fdNum)
	if file == nil {
		return linuxerr.EINVAL
	}
	defer file.DecRef(t)

	if flags&drmSyncobjFDToHandleImportSyncFile != 0 {
		sf, ok := file.Impl().(*hostdev.SyncFileFD)
		if !ok {
			return linuxerr.EINVAL
		}
		c.mu.Lock()
		defer c.mu.Unlock()
		sobj, ok := c.syncobjs[handle]
		if !ok {
			return linuxerr.ENOENT
		}
		conn, err := c.ensureConnLocked()
		if err != nil {
			return err
		}
		return sobj.setPointLockedConn(conn, 0, sf.Fences(), c.dev.done)
	}

	sfd, ok := file.Impl().(*syncobjFD)
	if !ok || sfd.sobj == nil {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	sfd.sobj.incRef()
	newHandle := c.allocSyncobjHandleLocked(sfd.sobj)
	c.mu.Unlock()

	put32(buf[:], 0, newHandle)
	if err := copyOutStruct(t, io, addr, buf[:], usize); err != nil {
		c.mu.Lock()
		if cur, ok := c.syncobjs[newHandle]; ok && cur == sfd.sobj {
			delete(c.syncobjs, newHandle)
			sfd.sobj.decRef(c.conn)
		}
		c.mu.Unlock()
		return err
	}
	return nil
}

func readU32Array(ctx context.Context, io usermem.IO, addr hostarch.Addr, count uint32) ([]uint32, error) {
	if count == 0 || count > maxSyncobjBatch {
		return nil, linuxerr.EINVAL
	}
	raw := make([]byte, int(count)*4)
	if _, err := io.CopyIn(ctx, addr, raw, usermem.IOOpts{}); err != nil {
		return nil, err
	}
	out := make([]uint32, count)
	for i := range int(count) {
		out[i] = u32At(raw, i*4)
	}
	return out, nil
}

func readU64Array(ctx context.Context, io usermem.IO, addr hostarch.Addr, count uint32) ([]uint64, error) {
	if count == 0 || count > maxSyncobjBatch {
		return nil, linuxerr.EINVAL
	}
	raw := make([]byte, int(count)*8)
	if _, err := io.CopyIn(ctx, addr, raw, usermem.IOOpts{}); err != nil {
		return nil, err
	}
	out := make([]uint64, count)
	for i := range int(count) {
		out[i] = u64At(raw, i*8)
	}
	return out, nil
}

func (c *drmFD) lookupSyncobjsLocked(handles []uint32) ([]*drmSyncobj, error) {
	out := make([]*drmSyncobj, len(handles))
	for i, h := range handles {
		sobj, ok := c.syncobjs[h]
		if !ok {
			return nil, linuxerr.ENOENT
		}
		out[i] = sobj
	}
	return out, nil
}

func (c *drmFD) ioctlSyncobjReset(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjArray]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 12) != 0 {
		return linuxerr.EINVAL
	}
	handles, err := readU32Array(ctx, io, hostarch.Addr(u64At(buf[:], 0)), u32At(buf[:], 8))
	if err != nil {
		return err
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	sobjs, err := c.lookupSyncobjsLocked(handles)
	if err != nil {
		return err
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	for _, sobj := range sobjs {
		if err := sobj.resetLockedConn(conn); err != nil {
			return err
		}
	}
	return nil
}

func (c *drmFD) ioctlSyncobjSignal(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjArray]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 12) != 0 {
		return linuxerr.EINVAL
	}
	handles, err := readU32Array(ctx, io, hostarch.Addr(u64At(buf[:], 0)), u32At(buf[:], 8))
	if err != nil {
		return err
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	sobjs, err := c.lookupSyncobjsLocked(handles)
	if err != nil {
		return err
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	for _, sobj := range sobjs {
		if err := sobj.setPointLockedConn(conn, 0, nil, c.dev.done); err != nil {
			return err
		}
	}
	return nil
}

func (c *drmFD) ioctlSyncobjTimelineSignal(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjTimelineArray]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 20) != 0 {
		return linuxerr.EINVAL
	}
	count := u32At(buf[:], 16)
	handles, err := readU32Array(ctx, io, hostarch.Addr(u64At(buf[:], 0)), count)
	if err != nil {
		return err
	}
	points, err := readU64Array(ctx, io, hostarch.Addr(u64At(buf[:], 8)), count)
	if err != nil {
		return err
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	sobjs, err := c.lookupSyncobjsLocked(handles)
	if err != nil {
		return err
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	for i, sobj := range sobjs {
		if err := sobj.setPointLockedConn(conn, points[i], nil, c.dev.done); err != nil {
			return err
		}
	}
	return nil
}

func (c *drmFD) ioctlSyncobjQuery(ctx context.Context, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjTimelineArray]byte
	if err := copyInStruct(ctx, io, addr, buf[:], usize); err != nil {
		return err
	}
	flags := u32At(buf[:], 20)
	if flags&^uint32(drmSyncobjQueryFlagsLastSubmitted) != 0 {
		return linuxerr.EINVAL
	}
	count := u32At(buf[:], 16)
	handles, err := readU32Array(ctx, io, hostarch.Addr(u64At(buf[:], 0)), count)
	if err != nil {
		return err
	}
	c.mu.Lock()
	sobjs, err := c.lookupSyncobjsLocked(handles)
	if err == nil {
		for _, s := range sobjs {
			s.incRef()
		}
	}
	c.mu.Unlock()
	if err != nil {
		return err
	}
	defer func() {
		for _, s := range sobjs {
			s.decRef(nil)
		}
	}()

	lastSub := flags&drmSyncobjQueryFlagsLastSubmitted != 0
	out := make([]byte, int(count)*8)
	for i, sobj := range sobjs {
		put64(out, i*8, sobj.query(lastSub))
	}
	_, err = io.CopyOut(ctx, hostarch.Addr(u64At(buf[:], 8)), out, usermem.IOOpts{})
	return err
}

func (c *drmFD) ioctlSyncobjTransfer(t *kernel.Task, io usermem.IO, addr hostarch.Addr, usize int) error {
	var buf [sizeDrmSyncobjTransfer]byte
	if err := copyInStruct(t, io, addr, buf[:], usize); err != nil {
		return err
	}
	if u32At(buf[:], 28) != 0 {
		return linuxerr.EINVAL
	}
	srcHandle := u32At(buf[:], 0)
	dstHandle := u32At(buf[:], 4)
	srcPoint := u64At(buf[:], 8)
	dstPoint := u64At(buf[:], 16)
	flags := u32At(buf[:], 24)
	if flags&^uint32(drmSyncobjWaitFlagsWaitForSubmit) != 0 {
		return linuxerr.EINVAL
	}

	if flags&drmSyncobjWaitFlagsWaitForSubmit != 0 {
		c.mu.Lock()
		src, okSrc := c.syncobjs[srcHandle]
		_, okDst := c.syncobjs[dstHandle]
		if okSrc && okDst {
			src.incRef()
		}
		c.mu.Unlock()
		if !okSrc || !okDst {
			return linuxerr.ENOENT
		}
		_, err := waitSyncobjSlice(
			t,
			[]*drmSyncobj{src},
			[]uint64{srcPoint},
			drmSyncobjWaitFlagsWaitAvailable|drmSyncobjWaitFlagsWaitForSubmit,
			math.MaxInt64,
		)
		src.decRef(nil)
		if err != nil {
			return err
		}
	}

	c.mu.Lock()
	defer c.mu.Unlock()
	src, ok := c.syncobjs[srcHandle]
	if !ok {
		return linuxerr.ENOENT
	}
	dst, ok := c.syncobjs[dstHandle]
	if !ok {
		return linuxerr.ENOENT
	}
	conn, err := c.ensureConnLocked()
	if err != nil {
		return err
	}
	fences, avail, err := src.extractPointFencesLockedConn(conn, srcPoint)
	if err != nil {
		return err
	}
	if !avail {
		return linuxerr.EINVAL
	}
	defer func() {
		for _, f := range fences {
			f.DecRef()
		}
	}()
	return dst.setPointLockedConn(conn, dstPoint, fences, c.dev.done)
}
