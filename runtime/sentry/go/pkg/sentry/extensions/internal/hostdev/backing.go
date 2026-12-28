//go:build linux || android

package hostdev

import (
	"errors"
	"sync"
	"sync/atomic"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// FDBacking owns one host memfd or kernel dma-buf FD mapped into gVisor guest
// address spaces as a memmap.File.
//
// +stateify savable
type FDBacking struct {
	fsutil.MmapFileRefs
	memmap.NoBufferedIOFallback

	size     uint64
	isDmaBuf bool
	mu       sync.Mutex   `state:"nosave"`
	fd       atomic.Int32 `state:"nosave"`
	bytes    []byte       `state:"nosave"`
}

// NewFDBacking wraps an existing host FD as a memmap.File backing.
func NewFDBacking(fd int, size uint64, isDmaBuf bool) *FDBacking {
	b := &FDBacking{size: size, isDmaBuf: isDmaBuf}
	b.fd.Store(int32(fd))
	b.Closer = b
	return b
}

// CreateMemfdBacking allocates a host-page-aligned, size-sealed host memfd of at least size bytes.
func CreateMemfdBacking(name string, size uint64) (*FDBacking, error) {
	aligned, ok := HostPageRoundUp(size)
	if !ok {
		return nil, linuxerr.EINVAL
	}
	fd, err := unix.MemfdCreate(name, unix.MFD_CLOEXEC|unix.MFD_ALLOW_SEALING)
	if err != nil {
		return nil, err
	}
	if err := unix.Ftruncate(fd, int64(aligned)); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	const seals = unix.F_SEAL_SHRINK | unix.F_SEAL_GROW | unix.F_SEAL_SEAL
	if _, err := unix.FcntlInt(uintptr(fd), unix.F_ADD_SEALS, seals); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	return NewFDBacking(fd, aligned, false), nil
}

// Close unmaps any internal host mapping and closes the underlying host FD.
func (b *FDBacking) Close() error {
	b.mu.Lock()
	fd := int(b.fd.Swap(-1))
	bytes := b.bytes
	b.bytes = nil
	b.mu.Unlock()
	var err error
	if bytes != nil {
		err = errors.Join(err, unix.Munmap(bytes))
	}
	if fd >= 0 {
		err = errors.Join(err, unix.Close(fd))
	}
	return err
}

// MapInternal lazily maps the host FD for Sentry-internal reads/writes.
func (b *FDBacking) MapInternal(fr memmap.FileRange, _ hostarch.AccessType) (safemem.BlockSeq, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	fd := int(b.fd.Load())
	if fd < 0 {
		return safemem.BlockSeq{}, linuxerr.EIO
	}
	if b.bytes == nil {
		aligned, ok := HostPageRoundUp(b.size)
		if !ok {
			return safemem.BlockSeq{}, linuxerr.ENOMEM
		}
		mapped, err := unix.Mmap(fd, 0, int(aligned), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
		if err != nil {
			return safemem.BlockSeq{}, err
		}
		b.bytes = mapped
	}
	if fr.End > uint64(len(b.bytes)) {
		return safemem.BlockSeq{}, linuxerr.EFAULT
	}
	return safemem.BlockSeqOf(safemem.BlockFromSafeSlice(b.bytes[fr.Start:fr.End])), nil
}

// FD returns the underlying host FD, or -1 if already closed.
func (b *FDBacking) FD() int { return int(b.fd.Load()) }

// DataFD implements memmap.File.
func (b *FDBacking) DataFD(memmap.FileRange) (int, error) {
	fd := int(b.fd.Load())
	if fd < 0 {
		return -1, linuxerr.EIO
	}
	return fd, nil
}

// MemoryType implements memmap.File.
func (*FDBacking) MemoryType() hostarch.MemoryType { return hostarch.MemoryTypeWriteBack }

// IsDmaBuf reports whether the underlying host FD is a kernel dma-buf.
func (b *FDBacking) IsDmaBuf() bool { return b.isDmaBuf }

// RequiresSharedMapping forces MAP_SHARED even on read-only mappings because
// Linux's dma_buf_mmap_internal rejects MAP_PRIVATE with EINVAL.
func (b *FDBacking) RequiresSharedMapping() bool { return b.isDmaBuf }

// NoIdleCache immediately retires unmapped kernel dma-buf FDs from the executor
// descriptor table so freed GPU/gralloc memory is not pinned in the LRU cache.
func (b *FDBacking) NoIdleCache() bool { return b.isDmaBuf }

// MappableBase implements the common memmap.Mappable and memmap.MappingIdentity
// boilerplate for objects backed by a single FDBacking.
//
// +stateify savable
type MappableBase struct {
	memmap.MappableNoHugepages

	Aligned uint64
	Backing *FDBacking

	mapsMu   sync.Mutex        `state:"nosave"`
	mappings memmap.MappingSet `state:"nosave"`
}

// DeviceID implements memmap.MappingIdentity.
func (*MappableBase) DeviceID() uint64 { return 0 }

// Msync implements memmap.MappingIdentity.
func (*MappableBase) Msync(context.Context, memmap.MappableRange) error { return nil }

// AddMapping implements memmap.Mappable.
func (m *MappableBase) AddMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) error {
	m.mapsMu.Lock()
	defer m.mapsMu.Unlock()
	m.mappings.AddMapping(ms, ar, offset, writable)
	return nil
}

// RemoveMapping implements memmap.Mappable.
func (m *MappableBase) RemoveMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) {
	m.mapsMu.Lock()
	defer m.mapsMu.Unlock()
	m.mappings.RemoveMapping(ms, ar, offset, writable)
}

// CopyMapping implements memmap.Mappable.
func (m *MappableBase) CopyMapping(ctx context.Context, ms memmap.MappingSpace, _, dstAR hostarch.AddrRange, offset uint64, writable bool) error {
	return m.AddMapping(ctx, ms, dstAR, offset, writable)
}

// InvalidateUnsavable implements memmap.Mappable.
func (m *MappableBase) InvalidateUnsavable(context.Context) error {
	m.mapsMu.Lock()
	defer m.mapsMu.Unlock()
	m.mappings.InvalidateAll(memmap.InvalidateOpts{})
	return nil
}

// Translate implements memmap.Mappable.
func (m *MappableBase) Translate(_ context.Context, required, optional memmap.MappableRange, _ hostarch.AccessType) ([]memmap.Translation, error) {
	if required.End > m.Aligned {
		return nil, &memmap.BusError{Err: linuxerr.EFAULT}
	}
	source := optional.Intersect(memmap.MappableRange{Start: 0, End: m.Aligned})
	return []memmap.Translation{{Source: source, File: m.Backing, Offset: source.Start, Perms: hostarch.ReadWrite}}, nil
}

// StatDmaBuf fills Statx for an anonymous dma-buf FileDescription of the given size.
func StatDmaBuf(ctx context.Context, file *vfs.FileDescription, size uint64, opts vfs.StatOptions) (linux.Statx, error) {
	vd := file.VirtualDentry()
	stat, err := vd.Mount().Filesystem().VirtualFilesystem().StatAt(ctx, auth.CredentialsFromContext(ctx), &vfs.PathOperation{Root: vd, Start: vd}, &opts)
	if err == nil {
		stat.Mode = linux.S_IFREG | 0o600
		stat.Size = size
		stat.Mask |= linux.STATX_TYPE | linux.STATX_MODE | linux.STATX_SIZE
	}
	return stat, err
}

// SeekDmaBuf implements Linux dma_buf_llseek semantics (SEEK_SET 0 and SEEK_END 0).
func SeekDmaBuf(size uint64, offset int64, whence int32) (int64, error) {
	if offset != 0 {
		return 0, linuxerr.EINVAL
	}
	switch whence {
	case linux.SEEK_SET:
		return 0, nil
	case linux.SEEK_END:
		return int64(size), nil
	default:
		return 0, linuxerr.EINVAL
	}
}
