//go:build linux || android

package appfs

import (
	"fmt"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/runsc/config"
)

// MountOptions describes one trusted host mount supplied during kernel setup.
type MountOptions struct {
	Source           string
	ReadOnly         bool
	HostUDS          string
	HostFIFO         string
	RequireDirectory bool
}

// PreparedMount owns one pinned host inode until GetFilesystem consumes it.
type PreparedMount struct {
	fs       *FilesystemType
	source   string
	file     *File
	readonly bool
	hostUDS  config.HostUDS
	hostFIFO config.HostFifo
}

// NewFilesystemType creates the appfs instance shared by all mounts in a Kernel.
func NewFilesystemType(dataDir string, resources assets.Resources) (*FilesystemType, error) {
	backend, err := openHostFS(dataDir, resources)
	if err != nil {
		return nil, err
	}
	return &FilesystemType{backend: backend}, nil
}

// PrepareMount resolves and pins a host source without donating an FD.
func (ft *FilesystemType) PrepareMount(opts MountOptions) (*PreparedMount, error) {
	if ft == nil || ft.backend == nil {
		return nil, fmt.Errorf("appfs: mount on uninitialized filesystem")
	}
	var hostUDS config.HostUDS
	if err := hostUDS.Set(opts.HostUDS); err != nil {
		return nil, fmt.Errorf("appfs: host UDS policy for %q: %w", opts.Source, err)
	}
	var hostFIFO config.HostFifo
	if err := hostFIFO.Set(opts.HostFIFO); err != nil {
		return nil, fmt.Errorf("appfs: host FIFO policy for %q: %w", opts.Source, err)
	}
	file, err := ft.backend.ResolveMount(opts.Source, opts.ReadOnly)
	if err != nil {
		return nil, fmt.Errorf("appfs: resolve mount %q: %w", opts.Source, err)
	}
	m := &PreparedMount{fs: ft, source: opts.Source, file: file, readonly: opts.ReadOnly, hostUDS: hostUDS, hostFIFO: hostFIFO}
	if err := m.validate(opts.RequireDirectory); err != nil {
		m.Close()
		return nil, err
	}
	return m, nil
}

func (m *PreparedMount) validate(requireDirectory bool) error {
	var stat unix.Statx_t
	if err := m.file.Stat(m.file.FD(), &stat); err != nil {
		return fmt.Errorf("appfs: stat mount source: %w", err)
	}
	mode := uint32(stat.Mode) & unix.S_IFMT
	if requireDirectory && mode != unix.S_IFDIR {
		return fmt.Errorf("appfs: root mount must be a directory, mode=%#o", mode)
	}
	allowed := mode == unix.S_IFDIR || mode == unix.S_IFREG ||
		(mode == unix.S_IFSOCK && m.hostUDS.AllowOpen()) ||
		(mode == unix.S_IFIFO && m.hostFIFO.AllowOpen())
	if !allowed {
		return fmt.Errorf("appfs: unsupported mount source type %#o", mode)
	}
	return nil
}

// Close releases a source that has not been consumed by GetFilesystem.
func (m *PreparedMount) Close() {
	if m != nil && m.file != nil {
		m.file.Close()
		m.file = nil
	}
}

func (m *PreparedMount) take() *File {
	file := m.file
	m.file = nil
	return file
}

// Name implements vfs.FilesystemType.Name.
func (ft *FilesystemType) Name() string { return Name }

// Release implements vfs.FilesystemType.Release.
func (ft *FilesystemType) Release(ctx context.Context) {
	if ft.backend != nil {
		_ = ft.backend.Close()
	}
}

// GetFilesystem implements vfs.FilesystemType.GetFilesystem.
func (ft *FilesystemType) GetFilesystem(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, source string, opts vfs.GetFilesystemOptions) (*vfs.Filesystem, *vfs.Dentry, error) {
	m, ok := opts.InternalData.(*PreparedMount)
	if !opts.InternalMount || !ok || m == nil || m.fs != ft || m.file == nil {
		return nil, nil, linuxerr.EINVAL
	}
	mf := pgalloc.MemoryFileFromContext(ctx)
	if mf == nil {
		return nil, nil, linuxerr.EINVAL
	}
	file := m.take()
	transferred := false
	defer func() {
		if !transferred {
			file.Close()
		}
	}()
	devMinor, err := vfsObj.GetAnonBlockDevMinor()
	if err != nil {
		return nil, nil, err
	}
	fsopts := filesystemOptions{
		interop:         InteropModeShared,
		dfltuid:         defaultGuestUID,
		dfltgid:         defaultGuestGID,
		dcache:          defaultMaxCachedDentries,
		disableFifoOpen: !m.hostFIFO.AllowOpen(),
	}
	fs := &filesystem{
		mf:         mf,
		opts:       fsopts,
		clock:      ktime.RealtimeClockFromContext(ctx),
		devMinor:   devMinor,
		inoByKey:   make(map[inoKey]uint64),
		inodeByKey: make(map[inoKey]*inode),
		hostUDS:    m.hostUDS,
		hostFIFO:   m.hostFIFO,
		source:     m.source,
		readonly:   m.readonly,
	}
	if globalDentryCache != nil {
		fs.dentryCache = globalDentryCache
	} else {
		fs.dentryCache = &dentryCache{maxCachedDentries: fsopts.dcache}
	}
	fs.vfsfs.Init(vfsObj, ft, fs)
	root, err := fs.newHostDentryWithFile(file.FD(), file)
	transferred = true
	if err != nil {
		fs.vfsfs.DecRef(ctx)
		return nil, nil, err
	}
	root.refs = atomicbitops.FromInt64(2)
	fs.root = root
	return &fs.vfsfs, &root.vfsd, nil
}
