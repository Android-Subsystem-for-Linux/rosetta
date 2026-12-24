//go:build linux || android

package hostdev

import (
	"encoding/binary"
	"sync"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	sizeSyncMergeData = 48
	maxMergedFences   = 256
)

// SyncFileFD implements a Linux sync_file guest FD shared across virtgpu and v4l2.
//
// +stateify savable
type SyncFileFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	name   string
	driver string
	fences []*HostFence   `state:"nosave"`
	mu     sync.Mutex     `state:"nosave"`
	wq     waiter.Queue   `state:"nosave"`
	hooks  []waiter.Entry `state:"nosave"`
	hooked bool           `state:"nosave"`
}

var _ vfs.FileDescriptionImpl = (*SyncFileFD)(nil)

// NewSyncFileFD creates a Linux sync_file VFS FD backed by fences (incrementing
// each fence's refcount). An empty slice creates an already-signaled sync_file.
func NewSyncFileFD(t *kernel.Task, name, driver string, fences []*HostFence) (*vfs.FileDescription, error) {
	if driver == "" {
		driver = "virtio_gpu"
	}
	sf := &SyncFileFD{
		name:   name,
		driver: driver,
		fences: make([]*HostFence, 0, len(fences)),
	}
	for _, f := range fences {
		if f == nil {
			continue
		}
		f.IncRef()
		sf.fences = append(sf.fences, f)
	}
	vd := t.Kernel().VFS().NewAnonVirtualDentry("sync_file")
	defer vd.DecRef(t)
	if err := sf.file.Init(sf, linux.O_RDONLY, auth.CredentialsFromContext(t), vd.Mount(), vd.Dentry(), &vfs.FileDescriptionOptions{
		UseDentryMetadata: true, DenyPRead: true, DenyPWrite: true,
	}); err != nil {
		sf.releaseFences()
		return nil, err
	}
	return &sf.file, nil
}

// Fences returns the underlying HostFences (borrowed for the lifetime of sf).
func (sf *SyncFileFD) Fences() []*HostFence {
	return sf.fences
}

// ExportHostFD exports a host pollable FD representing all fences in this
// sync_file for outgoing SCM_RIGHTS bridging over host Unix sockets.
func (sf *SyncFileFD) ExportHostFD() (int, func(bool), error) {
	return ExportFencesHostFD(sf.fences, true, nil)
}

func (sf *SyncFileFD) releaseFences() {
	sf.mu.Lock()
	hooked := sf.hooked
	hooks := sf.hooks
	sf.hooked = false
	sf.hooks = nil
	sf.mu.Unlock()
	if hooked {
		for i, f := range sf.fences {
			f.Unregister(&hooks[i])
		}
	}
	for _, f := range sf.fences {
		f.DecRef()
	}
}

func (sf *SyncFileFD) Release(context.Context) {
	sf.releaseFences()
}

func (sf *SyncFileFD) IsSignaled() bool {
	for _, f := range sf.fences {
		if !f.IsSignaled() {
			return false
		}
	}
	return true
}

func (sf *SyncFileFD) WaitTask(t *kernel.Task) error {
	for _, f := range sf.fences {
		if err := f.WaitTask(t); err != nil {
			return err
		}
	}
	return nil
}

type syncFileFanIn struct {
	sf *SyncFileFD
}

func (cb syncFileFanIn) NotifyEvent(waiter.EventMask) {
	if cb.sf.IsSignaled() {
		cb.sf.wq.Notify(waiter.ReadableEvents)
	}
}

func (sf *SyncFileFD) ensureHooked() {
	sf.mu.Lock()
	if sf.hooked || len(sf.fences) == 0 {
		sf.mu.Unlock()
		return
	}
	sf.hooks = make([]waiter.Entry, len(sf.fences))
	for i := range sf.fences {
		sf.hooks[i].Init(syncFileFanIn{sf: sf}, waiter.ReadableEvents)
	}
	sf.hooked = true
	fences := sf.fences
	hooks := sf.hooks
	sf.mu.Unlock()
	for i, f := range fences {
		f.Register(&hooks[i])
	}
}

func (*SyncFileFD) Epollable() bool { return true }

func (sf *SyncFileFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	if sf.IsSignaled() {
		return waiter.ReadableEvents & mask
	}
	return 0
}

func (sf *SyncFileFD) EventRegister(e *waiter.Entry) error {
	sf.wq.EventRegister(e)
	sf.ensureHooked()
	if sf.IsSignaled() {
		sf.wq.Notify(waiter.ReadableEvents)
	}
	return nil
}

func (sf *SyncFileFD) EventUnregister(e *waiter.Entry) {
	sf.wq.EventUnregister(e)
}

func (sf *SyncFileFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	switch args[1].Uint() {
	case SyncIocFileInfo:
		return 0, sf.ioctlFileInfo(ctx, io, args[2].Pointer())
	case SyncIocMerge:
		return 0, sf.ioctlMerge(t, io, args[2].Pointer())
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (sf *SyncFileFD) ioctlFileInfo(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [SizeSyncFileInfo]byte
	if err := CopyInStruct(ctx, io, addr, buf[:], SizeSyncFileInfo); err != nil {
		return err
	}
	if binary.LittleEndian.Uint32(buf[36:40]) != 0 || binary.LittleEndian.Uint32(buf[44:48]) != 0 {
		return linuxerr.EINVAL
	}
	requested := binary.LittleEndian.Uint32(buf[40:44])
	fencePtr := hostarch.Addr(binary.LittleEndian.Uint64(buf[48:56]))

	numFences := uint32(len(sf.fences))
	if numFences == 0 {
		numFences = 1
	}
	if requested > 0 {
		if requested < numFences {
			return linuxerr.EINVAL
		}
		out := make([]byte, int(numFences)*SizeSyncFenceInfo)
		if len(sf.fences) == 0 {
			fillFenceInfo(out[0:SizeSyncFenceInfo], sf.name, sf.driver, true, 0)
		} else {
			for i, f := range sf.fences {
				sig := f.IsSignaled()
				fillFenceInfo(out[i*SizeSyncFenceInfo:(i+1)*SizeSyncFenceInfo], sf.name, sf.driver, sig, f.Timestamp())
			}
		}
		if _, err := io.CopyOut(ctx, fencePtr, out, usermem.IOOpts{}); err != nil {
			return err
		}
	}

	clear(buf[:32])
	copy(buf[:31], sf.name)
	status := uint32(0)
	if sf.IsSignaled() {
		status = 1
	}
	binary.LittleEndian.PutUint32(buf[32:36], status)
	binary.LittleEndian.PutUint32(buf[36:40], 0)
	binary.LittleEndian.PutUint32(buf[40:44], numFences)
	return CopyOutStruct(ctx, io, addr, buf[:], SizeSyncFileInfo)
}

func fillFenceInfo(dst []byte, name, driver string, signaled bool, ts uint64) {
	copy(dst[0:31], name)
	copy(dst[32:63], driver)
	if signaled {
		binary.LittleEndian.PutUint32(dst[64:68], 1)
		binary.LittleEndian.PutUint64(dst[72:80], ts)
	}
}

func (sf *SyncFileFD) ioctlMerge(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeSyncMergeData]byte
	if err := CopyInStruct(t, io, addr, buf[:], sizeSyncMergeData); err != nil {
		return err
	}
	if binary.LittleEndian.Uint32(buf[40:44]) != 0 || binary.LittleEndian.Uint32(buf[44:48]) != 0 {
		return linuxerr.EINVAL
	}
	fd2 := int32(binary.LittleEndian.Uint32(buf[32:36]))
	otherFile := t.GetFile(fd2)
	if otherFile == nil {
		return linuxerr.EINVAL
	}
	defer otherFile.DecRef(t)
	other, ok := otherFile.Impl().(*SyncFileFD)
	if !ok {
		return linuxerr.EINVAL
	}
	capHint := min(len(sf.fences)+len(other.fences), maxMergedFences)
	seen := make(map[*HostFence]struct{}, capHint)
	merged := make([]*HostFence, 0, capHint)
	addFences := func(list []*HostFence) error {
		for _, f := range list {
			if f == nil || f.IsSignaled() {
				continue
			}
			if _, dup := seen[f]; dup {
				continue
			}
			if len(merged) >= maxMergedFences {
				return linuxerr.ENOMEM
			}
			seen[f] = struct{}{}
			merged = append(merged, f)
		}
		return nil
	}
	if err := addFences(sf.fences); err != nil {
		return err
	}
	if err := addFences(other.fences); err != nil {
		return err
	}
	nameEnd := 0
	for nameEnd < 32 && buf[nameEnd] != 0 {
		nameEnd++
	}
	name := string(buf[:nameEnd])
	if name == "" {
		name = sf.name
	}
	desc, err := NewSyncFileFD(t, name, sf.driver, merged)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	return InstallFDAndCopyOut(t, io, addr, buf[:], sizeSyncMergeData, 36, desc, kernel.FDFlags{CloseOnExec: true})
}

// InstallFDAndCopyOut installs desc into t's FD table, stores the new guest FD
// number as a little-endian uint32 at buf[fdOffset:fdOffset+4], and copies
// min(userSize, len(buf)) bytes to addr. On copy-out failure the installed FD
// is removed and released.
func InstallFDAndCopyOut(
	t *kernel.Task,
	io usermem.IO,
	addr hostarch.Addr,
	buf []byte,
	userSize int,
	fdOffset int,
	desc *vfs.FileDescription,
	flags kernel.FDFlags,
) error {
	num, err := t.NewFDFrom(0, desc, flags)
	if err != nil {
		return err
	}
	binary.LittleEndian.PutUint32(buf[fdOffset:fdOffset+4], uint32(num))
	if err := CopyOutStruct(t, io, addr, buf, userSize); err != nil {
		if removed := t.FDTable().Remove(t, num); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}

// InstallExportedSyncFile implements DMA_BUF_IOCTL_EXPORT_SYNC_FILE: it copies
// in and validates struct dma_buf_export_sync_file, obtains refcounted fences
// via getFences (releasing one reference per returned fence after creating the
// sync_file), installs the CLOEXEC sync_file FD, and copies the struct out to
// addr (rolling back the FD on copy-out failure).
func InstallExportedSyncFile(
	t *kernel.Task,
	io usermem.IO,
	addr hostarch.Addr,
	name, driver string,
	getFences func(flags uint32) ([]*HostFence, error),
) error {
	var buf [8]byte
	if err := CopyInStruct(t, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	flags := binary.LittleEndian.Uint32(buf[0:4])
	if flags == 0 || flags&^uint32(DmaBufSyncRW) != 0 {
		return linuxerr.EINVAL
	}
	fences, err := getFences(flags)
	if err != nil {
		return err
	}
	desc, err := NewSyncFileFD(t, name, driver, fences)
	for _, f := range fences {
		if f != nil {
			f.DecRef()
		}
	}
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	return InstallFDAndCopyOut(t, io, addr, buf[:], len(buf), 4, desc, kernel.FDFlags{CloseOnExec: true})
}
