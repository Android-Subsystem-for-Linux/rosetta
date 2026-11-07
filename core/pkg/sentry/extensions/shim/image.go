package shim

import (
	"errors"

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

// imageFD is the guest FD of one execution image. Its mappings keep the image
// alive across close, dup and fork; a child address space receives it through
// the ordinary mapping FD delivery.
type imageFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.NoLockFD
	memmap.MappableNoTrackMappings
	file    vfs.FileDescription
	backing imageBacking
}

// imageBacking owns the host memfd. MappingResourceKind tells the executor that
// the file is an execution image, independent of its name or contents.
type imageBacking struct {
	fsutil.MmapFileRefs
	memmap.NoBufferedIOFallback
	fd    int
	bytes []byte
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
	b.fd, b.bytes, b.Closer = fd, bytes, b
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
func (*imageBacking) MappingResourceKind() uint32            { return ResourceImage }

func (fd *imageFD) Release(context.Context) {
	fd.backing.MappableRelease()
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

func (fd *imageFD) ConfigureMMap(ctx context.Context, opts *memmap.MMapOpts) error {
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
