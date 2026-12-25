package xta64

import (
	goContext "context"
	"errors"
	"fmt"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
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
	"gvisor.dev/gvisor/pkg/sync"
)

// imageFD is the guest FD of one execution image. Its mappings keep the image
// alive across close, dup and fork; a child address space receives it through
// the ordinary mapping FD delivery. Mappings are tracked only so that a save
// can drop translations to the host memfd, which a statefile cannot contain.
//
// +stateify savable
type imageFD struct {
	vfs.FileDescriptionDefaultImpl
	memmap.MappableNoHugepages
	vfs.NoLockFD
	file     vfs.FileDescription
	backing  imageBacking
	mapsMu   sync.Mutex `state:"nosave"`
	mappings memmap.MappingSet
}

// imageBacking owns the host memfd. MappingResourceKind tells the executor that
// the file is an execution image, independent of its name or contents. A
// restore recreates the memfd from the saved configuration.
//
// +stateify savable
type imageBacking struct {
	fsutil.MmapFileRefs
	memmap.NoBufferedIOFallback
	config []byte
	fd     int    `state:"nosave"`
	bytes  []byte `state:"nosave"`
}

func (b *imageBacking) afterLoad(goContext.Context) {
	memfd, err := unix.MemfdCreate("shim-execution", unix.MFD_CLOEXEC)
	if err == nil {
		if err = b.init(memfd, b.config); err != nil {
			_ = unix.Close(memfd)
		}
	}
	if err != nil {
		panic(fmt.Sprintf("xta64: 恢复执行映像: %v", err))
	}
}

func (b *imageBacking) init(fd int, config []byte) error {
	if err := unix.Ftruncate(fd, ImageSize); err != nil {
		return err
	}
	if _, err := unix.Pwrite(fd, config, ImageConfig); err != nil {
		return err
	}
	bytes, err := unix.Mmap(fd, 0, ImageSize, unix.PROT_READ, unix.MAP_SHARED)
	if err != nil {
		return err
	}
	b.config, b.fd, b.bytes, b.Closer = config, fd, bytes, b
	return nil
}

func (b *imageBacking) Close() error {
	return errors.Join(unix.Munmap(b.bytes), unix.Close(b.fd))
}

func (b *imageBacking) MapInternal(fr memmap.FileRange, at hostarch.AccessType) (safemem.BlockSeq, error) {
	if at.Write {
		return safemem.BlockSeq{}, linuxerr.EACCES
	}
	return safemem.BlockSeqOf(safemem.BlockFromSafeSlice(b.bytes[fr.Start:fr.End])), nil
}

func (b *imageBacking) FD() int                              { return b.fd }
func (b *imageBacking) DataFD(memmap.FileRange) (int, error) { return b.fd, nil }
func (*imageBacking) MemoryType() hostarch.MemoryType        { return hostarch.MemoryTypeWriteBack }
func (*imageBacking) MappingResourceKind() uint32 {
	return uint32(hostedpb.DescriptorKind_DESCRIPTOR_KIND_EXECUTION_IMAGE)
}

func (fd *imageFD) Release(context.Context) {
	fd.backing.MappableRelease()
}

// AddMapping implements memmap.Mappable.AddMapping.
func (fd *imageFD) AddMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) error {
	fd.mapsMu.Lock()
	defer fd.mapsMu.Unlock()
	fd.mappings.AddMapping(ms, ar, offset, writable)
	return nil
}

// RemoveMapping implements memmap.Mappable.RemoveMapping.
func (fd *imageFD) RemoveMapping(_ context.Context, ms memmap.MappingSpace, ar hostarch.AddrRange, offset uint64, writable bool) {
	fd.mapsMu.Lock()
	defer fd.mapsMu.Unlock()
	fd.mappings.RemoveMapping(ms, ar, offset, writable)
}

// CopyMapping implements memmap.Mappable.CopyMapping.
func (fd *imageFD) CopyMapping(ctx context.Context, ms memmap.MappingSpace, _, dstAR hostarch.AddrRange, offset uint64, writable bool) error {
	return fd.AddMapping(ctx, ms, dstAR, offset, writable)
}

// InvalidateUnsavable implements memmap.Mappable.InvalidateUnsavable.
func (fd *imageFD) InvalidateUnsavable(context.Context) error {
	fd.mapsMu.Lock()
	defer fd.mapsMu.Unlock()
	fd.mappings.InvalidateAll(memmap.InvalidateOpts{})
	return nil
}

func (fd *imageFD) Stat(ctx context.Context, opts vfs.StatOptions) (linux.Statx, error) {
	vd := fd.file.VirtualDentry()
	stat, err := vd.Mount().Filesystem().VirtualFilesystem().StatAt(ctx, auth.CredentialsFromContext(ctx), &vfs.PathOperation{Root: vd, Start: vd}, &opts)
	if err == nil {
		stat.Mode = linux.S_IFREG | 0o444
		stat.Size = ImageSize
		stat.Mask |= linux.STATX_TYPE | linux.STATX_MODE | linux.STATX_SIZE
	}
	return stat, err
}

func (*imageFD) SetStat(context.Context, vfs.SetStatOptions) error { return linuxerr.EPERM }

func (fd *imageFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	if opts.Offset >= ImageSize || opts.Length > ImageSize-opts.Offset {
		return linuxerr.EINVAL
	}
	if opts.Perms.Write {
		return linuxerr.EACCES
	}
	opts.MaxPerms = opts.MaxPerms.Intersect(hostarch.ReadExecute)
	return vfs.GenericConfigureMMap(&fd.file, fd, opts)
}

func (fd *imageFD) Translate(_ context.Context, required, optional memmap.MappableRange, at hostarch.AccessType) ([]memmap.Translation, error) {
	if at.Write {
		return nil, linuxerr.EACCES
	}
	if required.End > ImageSize {
		return nil, &memmap.BusError{Err: linuxerr.EFAULT}
	}
	source := optional.Intersect(memmap.MappableRange{Start: 0, End: ImageSize})
	return []memmap.Translation{{Source: source, File: &fd.backing, Offset: source.Start, Perms: hostarch.ReadExecute}}, nil
}
