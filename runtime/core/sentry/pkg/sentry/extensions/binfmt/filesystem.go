package binfmt

import (
	"bytes"
	goContext "context"
	"sync"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/kernfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

const Name = "binfmt_misc"

// FilesystemType exposes one registry through every mount in a Kernel.
//
// +stateify savable
type FilesystemType struct {
	Registry *Registry
	Owner    *auth.Credentials
}

type restoredRegistryKey struct{}

// WithRestoredRegistry makes the FilesystemType loaded under ctx publish its
// Registry to *registry. Kernel's binary format handler is not saved, so the
// restorer installs the loaded Registry again before starting the kernel.
func WithRestoredRegistry(ctx context.Context, registry **Registry) context.Context {
	return context.WithValue(ctx, restoredRegistryKey{}, registry)
}

func (ft *FilesystemType) afterLoad(ctx goContext.Context) {
	if registry, ok := ctx.Value(restoredRegistryKey{}).(**Registry); ok {
		*registry = ft.Registry
	}
}

func (*FilesystemType) Name() string { return Name }

func (ft *FilesystemType) Release(ctx context.Context) { ft.Registry.Clear(ctx) }

func (ft *FilesystemType) GetFilesystem(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, _ string, _ vfs.GetFilesystemOptions) (*vfs.Filesystem, *vfs.Dentry, error) {
	if ft.Registry == nil {
		return nil, nil, linuxerr.EINVAL
	}
	minor, err := vfsObj.GetAnonBlockDevMinor()
	if err != nil {
		return nil, nil, err
	}
	fs := &filesystem{minor: minor, registry: ft.Registry, inodes: make(map[uint64]uint64)}
	fs.VFSFilesystem().Init(vfsObj, ft, fs)
	owner := ft.Owner
	if owner == nil {
		owner = creds
	}
	root := fs.newRoot(ctx, owner)
	var dentry kernfs.Dentry
	dentry.InitRoot(&fs.Filesystem, root)
	return fs.VFSFilesystem(), dentry.VFSDentry(), nil
}

// +stateify savable
type filesystem struct {
	kernfs.Filesystem
	minor    uint32
	registry *Registry
	owner    *auth.Credentials
	inodeMu  sync.Mutex `state:"nosave"`
	inodes   map[uint64]uint64
}

func (fs *filesystem) Release(ctx context.Context) {
	fs.VFSFilesystem().VirtualFilesystem().PutAnonBlockDevMinor(fs.minor)
	fs.Filesystem.Release(ctx)
}

func (*filesystem) MountOptions() string { return "" }

func (fs *filesystem) inodeFor(id uint64) uint64 {
	fs.inodeMu.Lock()
	defer fs.inodeMu.Unlock()
	if ino := fs.inodes[id]; ino != 0 {
		return ino
	}
	ino := fs.NextIno()
	fs.inodes[id] = ino
	return ino
}

// +stateify savable
type rootDir struct {
	kernfs.InodeAlwaysValid
	kernfs.InodeAttrs
	kernfs.InodeDirectoryNoNewChildren
	kernfs.InodeNoStatFS
	kernfs.InodeNotAnonymous
	kernfs.InodeNotSymlink
	kernfs.InodeNoopRefCount
	kernfs.InodeWatches
	kernfs.OrderedChildren
	kernfs.InodeFSOwned
	locks vfs.FileLocks
	fs    *filesystem
}

var _ kernfs.Inode = (*rootDir)(nil)

func (fs *filesystem) newRoot(ctx context.Context, owner *auth.Credentials) *rootDir {
	fs.owner = owner
	root := &rootDir{fs: fs}
	root.InodeAttrs.Init(ctx, owner, linux.UNNAMED_MAJOR, fs.minor, fs.NextIno(), linux.ModeDirectory|0o555)
	root.OrderedChildren.Init(kernfs.OrderedChildrenOptions{})
	status := &statusFile{registry: fs.registry}
	status.Init(ctx, owner, linux.UNNAMED_MAJOR, fs.minor, fs.NextIno(), status, 0o644)
	register := &registerFile{registry: fs.registry}
	register.Init(ctx, owner, linux.UNNAMED_MAJOR, fs.minor, fs.NextIno(), register, 0o200)
	root.IncLinks(root.OrderedChildren.Populate(map[string]kernfs.Inode{
		"status": status, "register": register,
	}))
	return root
}

func (d *rootDir) Lookup(ctx context.Context, name string) (kernfs.Inode, error) {
	if inode, err := d.OrderedChildren.Lookup(ctx, name); err == nil {
		return inode, nil
	}
	status, ok := d.fs.registry.Lookup(name)
	if !ok {
		return nil, linuxerr.ENOENT
	}
	return d.fs.newEntry(ctx, status.ID), nil
}

func (fs *filesystem) newEntry(ctx context.Context, id uint64) kernfs.Inode {
	e := &entryFile{registry: fs.registry, id: id}
	e.Init(ctx, fs.owner, linux.UNNAMED_MAJOR, fs.minor, fs.inodeFor(id), e, 0o644)
	return e
}

func (d *rootDir) IterDirents(_ context.Context, _ *vfs.Mount, cb vfs.IterDirentsCallback, offset, relOffset int64) (int64, error) {
	_, entries := d.fs.registry.Status()
	for i := relOffset; i < int64(len(entries)); i++ {
		e := entries[i]
		if err := cb.Handle(vfs.Dirent{
			Name: e.Rule.Name, Type: linux.DT_REG,
			Ino: d.fs.inodeFor(e.ID), NextOff: offset + 1,
		}); err != nil {
			return offset, err
		}
		offset++
	}
	return offset, nil
}

func (d *rootDir) Open(_ context.Context, rp *vfs.ResolvingPath, dnt *kernfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	fd, err := kernfs.NewGenericDirectoryFD(rp.Mount(), dnt, rp.Credentials(), &d.OrderedChildren, &d.locks, &opts, kernfs.GenericDirectoryFDOptions{
		SeekEnd: kernfs.SeekEndZero,
	})
	if err != nil {
		return nil, err
	}
	return fd.VFSFileDescription(), nil
}

func payload(ctx context.Context, src usermem.IOSequence, limit int64) ([]byte, error) {
	if src.NumBytes() > limit {
		return nil, linuxerr.EINVAL
	}
	buf := make([]byte, src.NumBytes())
	_, err := src.CopyIn(ctx, buf)
	return buf, err
}

// +stateify savable
type statusFile struct {
	kernfs.DynamicBytesFile
	registry *Registry
}

var _ vfs.WritableDynamicBytesSource = (*statusFile)(nil)

func (f *statusFile) Generate(_ context.Context, buf *bytes.Buffer) error {
	enabled, _ := f.registry.Status()
	if enabled {
		buf.WriteString("enabled\n")
	} else {
		buf.WriteString("disabled\n")
	}
	return nil
}

func (f *statusFile) Write(ctx context.Context, _ *vfs.FileDescription, src usermem.IOSequence, _ int64) (int64, error) {
	data, err := payload(ctx, src, 3)
	if err != nil {
		return 0, err
	}
	command, err := ParseCommand(data)
	if err != nil {
		return 0, err
	}
	switch command {
	case 1:
		f.registry.SetEnabled(false)
	case 2:
		f.registry.SetEnabled(true)
	case 3:
		f.registry.Clear(ctx)
	}
	return src.NumBytes(), nil
}

// +stateify savable
type registerFile struct {
	kernfs.DynamicBytesFile
	registry *Registry
}

var _ vfs.WritableDynamicBytesSource = (*registerFile)(nil)

func (*registerFile) Generate(_ context.Context, _ *bytes.Buffer) error { return nil }

func (f *registerFile) Write(ctx context.Context, _ *vfs.FileDescription, src usermem.IOSequence, _ int64) (int64, error) {
	data, err := payload(ctx, src, maxRegistration)
	if err != nil {
		return 0, err
	}
	rule, err := ParseRegistration(data)
	if err != nil {
		return 0, err
	}
	var fixed *vfs.FileDescription
	if rule.FixedInterpreter {
		fixed, err = openInterpreter(ctx, rule.Interpreter)
		if err != nil {
			return 0, err
		}
		defer fixed.DecRef(ctx)
	}
	if err := f.registry.Register(rule, fixed); err != nil {
		return 0, err
	}
	return src.NumBytes(), nil
}

func openInterpreter(ctx context.Context, path string) (*vfs.FileDescription, error) {
	task := kernel.TaskFromContext(ctx)
	if task == nil {
		return nil, linuxerr.EINVAL
	}
	fsc := task.FSContext()
	root := fsc.RootDirectory()
	defer root.DecRef(ctx)
	wd := fsc.WorkingDirectory()
	defer wd.DecRef(ctx)
	parsed := fspath.Parse(path)
	start := wd
	if parsed.Absolute {
		start = root
	}
	operation := &vfs.PathOperation{
		Root: root, Start: start, Path: parsed, FollowFinalSymlink: true,
	}
	return task.Kernel().VFS().OpenAt(ctx, task.Credentials(), operation, &vfs.OpenOptions{
		Flags: linux.O_RDONLY, FileExec: true,
	})
}

// +stateify savable
type entryFile struct {
	kernfs.DynamicBytesFile
	registry *Registry
	id       uint64
}

var _ vfs.WritableDynamicBytesSource = (*entryFile)(nil)

func (f *entryFile) Generate(_ context.Context, buf *bytes.Buffer) error {
	status, ok := f.registry.LookupID(f.id)
	if !ok {
		return linuxerr.ENOENT
	}
	buf.WriteString(status.String())
	return nil
}

func (f *entryFile) Write(ctx context.Context, _ *vfs.FileDescription, src usermem.IOSequence, _ int64) (int64, error) {
	data, err := payload(ctx, src, 3)
	if err != nil {
		return 0, err
	}
	command, err := ParseCommand(data)
	if err != nil {
		return 0, err
	}
	switch command {
	case 1:
		err = f.registry.SetRuleEnabledID(f.id, false)
	case 2:
		err = f.registry.SetRuleEnabledID(f.id, true)
	case 3:
		err = f.registry.RemoveID(ctx, f.id)
	}
	if err != nil {
		return 0, err
	}
	return src.NumBytes(), nil
}

// Install connects the registry to one Kernel and registers its mountable
// administrative filesystem. Call it before Kernel.Start.
func Install(k *kernel.Kernel, vfsObj *vfs.VirtualFilesystem, owner *auth.Credentials) (*Registry, error) {
	r := NewRegistry()
	if err := k.SetBinaryFormatHandler(r); err != nil {
		return nil, err
	}
	vfsObj.MustRegisterFilesystemType(Name, &FilesystemType{Registry: r, Owner: owner}, &vfs.RegisterFilesystemTypeOptions{
		AllowUserMount: true, AllowUserList: true,
	})
	return r, nil
}
