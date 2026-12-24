//go:build linux || android

package hostfonts

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/kernfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/sync"
	"gvisor.dev/gvisor/pkg/usermem"
)

const readChunkBytes = 64 * 1024

// +stateify savable
type fontInode struct {
	kernfs.InodeAlwaysValid
	kernfs.InodeAttrs
	kernfs.InodeNotDirectory
	kernfs.InodeNotSymlink
	kernfs.InodeNoStatFS
	kernfs.InodeNotAnonymous
	kernfs.InodeNoopRefCount
	kernfs.InodeWatches
	kernfs.InodeFSOwned

	name        string
	hostPath    string
	size        uint64
	modTimeNsec int64
	locks       vfs.FileLocks

	mu          sync.Mutex       `state:"nosave"`
	backing     *hostFontBacking `state:"nosave"`
	backingRefs int              `state:"nosave"`
}

var _ kernfs.Inode = (*fontInode)(nil)

func (i *fontInode) Stat(ctx context.Context, fs *vfs.Filesystem, opts vfs.StatOptions) (linux.Statx, error) {
	stat, err := i.InodeAttrs.Stat(ctx, fs, opts)
	if err != nil {
		return linux.Statx{}, err
	}
	stat.Mask |= linux.STATX_SIZE | linux.STATX_BLOCKS
	stat.Size = i.size
	stat.Blocks = (i.size + 511) / 512
	if i.modTimeNsec != 0 {
		ts := linux.NsecToStatxTimestamp(i.modTimeNsec)
		stat.Mtime = ts
		stat.Ctime = ts
	}
	return stat, nil
}

func (*fontInode) SetStat(context.Context, *vfs.Filesystem, *auth.Credentials, vfs.SetStatOptions) error {
	return linuxerr.EROFS
}

func (i *fontInode) acquireBacking() (*hostFontBacking, error) {
	i.mu.Lock()
	defer i.mu.Unlock()
	if i.backing != nil {
		i.backingRefs++
		return i.backing, nil
	}
	fd, err := unix.Open(i.hostPath, unix.O_RDONLY|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	b := newHostFontBacking(fd, i.size)
	i.backing = b
	i.backingRefs = 1
	return b, nil
}

func (i *fontInode) releaseBacking(b *hostFontBacking) {
	if b == nil {
		return
	}
	i.mu.Lock()
	i.backingRefs--
	release := false
	if i.backingRefs == 0 && i.backing == b {
		i.backing = nil
		release = true
	}
	i.mu.Unlock()
	if release {
		// Defers closing hostFD until all memmap page references drop.
		b.MappableRelease()
	}
}

func (i *fontInode) Open(_ context.Context, rp *vfs.ResolvingPath, d *kernfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	if vfs.AccessTypesForOpenFlags(&opts).MayWrite() || opts.Flags&linux.O_TRUNC != 0 {
		return nil, linuxerr.EROFS
	}
	backing, err := i.acquireBacking()
	if err != nil {
		return nil, err
	}
	fd := &fontFD{
		inode:   i,
		backing: backing,
	}
	fd.Init(&i.locks)
	if err := fd.vfsfd.Init(fd, opts.Flags, rp.Credentials(), rp.Mount(), d.VFSDentry(), &vfs.FileDescriptionOptions{
		AllowDirectIO: true,
	}); err != nil {
		i.releaseBacking(backing)
		return nil, err
	}
	return &fd.vfsfd, nil
}

// +stateify savable
type fontFD struct {
	vfsfd vfs.FileDescription
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.LockFD

	inode   *fontInode
	backing *hostFontBacking `state:"nosave"`
	offMu   sync.Mutex       `state:"nosave"`
	off     int64
}

var _ vfs.FileDescriptionImpl = (*fontFD)(nil)

func (fd *fontFD) Release(context.Context) {
	fd.inode.releaseBacking(fd.backing)
	fd.backing = nil
}

func (fd *fontFD) Stat(ctx context.Context, opts vfs.StatOptions) (linux.Statx, error) {
	return fd.inode.Stat(ctx, fd.vfsfd.Mount().Filesystem(), opts)
}

func (*fontFD) SetStat(context.Context, vfs.SetStatOptions) error {
	return linuxerr.EROFS
}

func (fd *fontFD) Read(ctx context.Context, dst usermem.IOSequence, opts vfs.ReadOptions) (int64, error) {
	fd.offMu.Lock()
	defer fd.offMu.Unlock()
	n, err := fd.PRead(ctx, dst, fd.off, opts)
	fd.off += n
	return n, err
}

func (fd *fontFD) PRead(ctx context.Context, dst usermem.IOSequence, offset int64, opts vfs.ReadOptions) (int64, error) {
	if opts.Flags != 0 {
		return 0, linuxerr.EOPNOTSUPP
	}
	if offset < 0 {
		return 0, linuxerr.EINVAL
	}
	if uint64(offset) >= fd.inode.size || dst.NumBytes() == 0 {
		return 0, nil
	}
	remaining := min(uint64(dst.NumBytes()), fd.inode.size-uint64(offset))
	bufSize := min(remaining, readChunkBytes)
	buf := make([]byte, bufSize)
	var total int64
	curOff := offset
	for remaining > 0 {
		want := int(min(remaining, uint64(len(buf))))
		n, err := preadRetry(fd.backing.fd, buf[:want], curOff)
		if n > 0 {
			copied, copyErr := dst.CopyOut(ctx, buf[:n])
			total += int64(copied)
			curOff += int64(copied)
			remaining -= uint64(copied)
			dst = dst.DropFirst(copied)
			if copyErr != nil {
				return total, copyErr
			}
		}
		if err != nil {
			if total > 0 {
				return total, nil
			}
			return 0, err
		}
		if n == 0 {
			break
		}
	}
	return total, nil
}

func preadRetry(fd int, dst []byte, offset int64) (int, error) {
	for {
		n, err := unix.Pread(fd, dst, offset)
		if err == unix.EINTR {
			continue
		}
		return n, err
	}
}

func (fd *fontFD) Seek(_ context.Context, offset int64, whence int32) (int64, error) {
	fd.offMu.Lock()
	defer fd.offMu.Unlock()
	switch whence {
	case linux.SEEK_SET:
	case linux.SEEK_CUR:
		offset += fd.off
	case linux.SEEK_END:
		offset += int64(fd.inode.size)
	default:
		return 0, linuxerr.EINVAL
	}
	if offset < 0 {
		return 0, linuxerr.EINVAL
	}
	fd.off = offset
	return fd.off, nil
}

func (fd *fontFD) ConfigureMMap(_ context.Context, opts *memmap.MMapOpts) error {
	if !opts.Private && (opts.Perms.Write || opts.MaxPerms.Write) {
		return linuxerr.EROFS
	}
	// GenericConfigureMMap binds MappingIdentity=&fd.vfsfd with an extra ref,
	// keeping the hostFD alive across open -> mmap -> close(fd) -> page fault
	// until every VMA referencing this mapping is unmapped.
	return vfs.GenericConfigureMMap(&fd.vfsfd, fd.backing, opts)
}

func (*fontFD) Write(context.Context, usermem.IOSequence, vfs.WriteOptions) (int64, error) {
	return 0, linuxerr.EBADF
}

func (*fontFD) PWrite(context.Context, usermem.IOSequence, int64, vfs.WriteOptions) (int64, error) {
	return 0, linuxerr.EBADF
}
