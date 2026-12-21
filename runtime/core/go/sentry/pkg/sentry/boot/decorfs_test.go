//go:build linux || android

package boot

import (
	"os"
	"slices"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

func mountDecorFSProbe(t *testing.T, source string, readonly, requireDirectory bool, beforeMount func(), verify func(*Runtime)) {
	mountDecorFSProbePolicies(t, source, readonly, requireDirectory, "all", "open", beforeMount, verify)
}

func mountDecorFSProbePolicies(t *testing.T, source string, readonly, requireDirectory bool, hostUDS, hostFIFO string, beforeMount func(), verify func(*Runtime)) {
	mountDecorFSProbeOptions(t, source, readonly, false, requireDirectory, hostUDS, hostFIFO, beforeMount, verify)
}

func mountDecorFSProbeOptions(t testing.TB, source string, readonly, exclusive, requireDirectory bool, hostUDS, hostFIFO string, beforeMount func(), verify func(*Runtime)) {
	t.Helper()
	resources := assets.New(nil)
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, source, readonly, resources, t.TempDir())
	defer runtime.Close()
	fs := runtime.Kernel.VFS()
	ft := runtime.decorfs
	prepared, err := ft.PrepareMount(decorfs.MountOptions{
		Source: source, ReadOnly: readonly, Exclusive: exclusive, RequireDirectory: requireDirectory,
		HostUDS: hostUDS, HostFIFO: hostFIFO,
	})
	if err != nil {
		t.Fatal(err)
	}
	if beforeMount != nil {
		beforeMount()
	}
	ctx := runtime.Kernel.SupervisorContext()
	mns, err := fs.NewMountNamespace(ctx, runtime.RootCreds, "rootfs", tmpfs.Name,
		&vfs.MountOptions{ReadOnly: true, Locked: true}, runtime.Kernel)
	if err != nil {
		t.Fatal(err)
	}
	defer mns.DecRef(ctx)
	mount, err := fs.MountDisconnected(ctx, runtime.RootCreds, "root", decorfs.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true, InternalData: prepared},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer mount.DecRef(ctx)
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	if err := fs.ConnectMountAt(ctx, runtime.RootCreds, mount, &vfs.PathOperation{Root: root, Start: root}); err != nil {
		t.Fatal(err)
	}
	mns.IncRef()
	runtime.rootMount = mns
	verify(runtime)
}

func decorFSProbePath(root vfs.VirtualDentry, path string) *vfs.PathOperation {
	return &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(path)}
}

func decorFSProbeRoot(t testing.TB, runtime *Runtime) vfs.VirtualDentry {
	t.Helper()
	root := runtime.rootMount.Root(runtime.Kernel.SupervisorContext())
	t.Cleanup(func() { root.DecRef(runtime.Kernel.SupervisorContext()) })
	return root
}

func TestDecorFSRegularFiles(t *testing.T) {
	hostRoot := t.TempDir()
	if err := os.WriteFile(hostRoot+"/hello", []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)
		file, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/hello"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		var data [7]byte
		if n, err := file.PRead(ctx, usermem.BytesIOSequence(data[:]), 0, vfs.ReadOptions{}); err != nil || n != 7 || string(data[:]) != "rosetta" {
			t.Fatalf("read: n=%d data=%q err=%v", n, data, err)
		}
		file.DecRef(ctx)

		file, err = fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/new"), &vfs.OpenOptions{
			Flags: linux.O_CREAT | linux.O_EXCL | linux.O_RDWR, Mode: 0o640,
		})
		if err != nil {
			t.Fatal(err)
		}
		if n, err := file.PWrite(ctx, usermem.BytesIOSequence([]byte("payload")), 0, vfs.WriteOptions{}); err != nil || n != 7 {
			t.Fatalf("write: n=%d err=%v", n, err)
		}
		if err := file.Sync(ctx); err != nil {
			t.Fatal(err)
		}
		file.DecRef(ctx)
		if err := fs.SetXattrAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/new"), &vfs.SetXattrOptions{
			Name: "user.decorfs", Value: "shared",
		}); err != nil {
			t.Fatal(err)
		}
		if err := fs.LinkAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/new"), decorFSProbePath(root, "/link")); err != nil {
			t.Fatal(err)
		}
		stat, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/link"), &vfs.StatOptions{})
		if err != nil || stat.Nlink != 2 || stat.Size != 7 || stat.Mode&0o777 != 0o640 {
			t.Fatalf("stat after link: %+v err=%v", stat, err)
		}
		if err := fs.RenameAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/link"), decorFSProbePath(root, "/renamed"), &vfs.RenameOptions{}); err != nil {
			t.Fatal(err)
		}
		value, err := fs.GetXattrAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/renamed"), &vfs.GetXattrOptions{Name: "user.decorfs"})
		if err != nil || value != "shared" {
			t.Fatalf("xattr after rename: %q err=%v", value, err)
		}
		if err := fs.SetStatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/renamed"), &vfs.SetStatOptions{
			Stat: linux.Statx{Mask: linux.STATX_MODE, Mode: 0o600},
		}); err != nil {
			t.Fatal(err)
		}
		if err := fs.UnlinkAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/new")); err != nil {
			t.Fatal(err)
		}
		stat, err = fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/renamed"), &vfs.StatOptions{})
		if err != nil || stat.Nlink != 1 || stat.Mode&0o777 != 0o600 {
			t.Fatalf("stat after unlink/chmod: %+v err=%v", stat, err)
		}
		if err := fs.UnlinkAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/renamed")); err != nil {
			t.Fatal(err)
		}
		if _, err := os.Stat(hostRoot + "/renamed"); !os.IsNotExist(err) {
			t.Fatalf("host name still exists: %v", err)
		}
	})
}

type decorFSProbeMappingSpace struct{}

func (*decorFSProbeMappingSpace) Invalidate(hostarch.AddrRange, memmap.InvalidateOpts) {}

func TestDecorFSDirectorySnapshotsAreIndependent(t *testing.T) {
	hostRoot := t.TempDir()
	if err := os.WriteFile(hostRoot+"/a", nil, 0o600); err != nil {
		t.Fatal(err)
	}
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		root := decorFSProbeRoot(t, runtime)
		var directories [2]*vfs.FileDescription
		for index := range directories {
			file, err := runtime.Kernel.VFS().OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/"), &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
			if err != nil {
				t.Fatal(err)
			}
			defer file.DecRef(ctx)
			directories[index] = file
		}
		read := func(file *vfs.FileDescription, want string) {
			t.Helper()
			var names []string
			err := file.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(entry vfs.Dirent) error {
				if entry.Name != "." && entry.Name != ".." {
					names = append(names, entry.Name)
				}
				return nil
			}))
			slices.Sort(names)
			if err != nil || strings.Join(names, ",") != want {
				t.Fatalf("directory entries: got=%v want=%q err=%v", names, want, err)
			}
		}
		for _, file := range directories {
			read(file, "a")
		}
		if err := os.WriteFile(hostRoot+"/b", nil, 0o600); err != nil {
			t.Fatal(err)
		}
		for _, file := range directories {
			read(file, "")
			if _, err := file.Seek(ctx, 0, linux.SEEK_SET); err != nil {
				t.Fatal(err)
			}
			read(file, "a,b")
		}
	})
}

func TestDecorFSUnlinkedFileAndMmap(t *testing.T) {
	hostRoot := t.TempDir()
	if err := os.WriteFile(hostRoot+"/hello", []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)
		file, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/hello"), &vfs.OpenOptions{Flags: linux.O_RDWR})
		if err != nil {
			t.Fatal(err)
		}
		defer file.DecRef(ctx)
		if err := fs.UnlinkAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/hello")); err != nil {
			t.Fatal(err)
		}
		stat, err := file.Stat(ctx, vfs.StatOptions{})
		if err != nil || stat.Nlink != 0 {
			t.Fatalf("stat after unlink: %+v err=%v", stat, err)
		}
		opts := memmap.MMapOpts{Length: 4096, MaxPerms: hostarch.Read, Perms: hostarch.Read}
		if err := file.ConfigureMMap(ctx, &opts); err != nil {
			t.Fatal(err)
		}
		defer opts.MappingIdentity.DecRef(ctx)
		space := &decorFSProbeMappingSpace{}
		ar := hostarch.AddrRange{Start: 0x1000, End: 0x2000}
		if err := opts.Mappable.AddMapping(ctx, space, ar, 0, false); err != nil {
			t.Fatal(err)
		}
		defer opts.Mappable.RemoveMapping(ctx, space, ar, 0, false)
		r := memmap.MappableRange{Start: 0, End: 4096}
		translations, err := opts.Mappable.Translate(ctx, r, r, hostarch.Read)
		if err != nil || len(translations) != 1 {
			t.Fatalf("translate: %v err=%v", translations, err)
		}
		mappedFile := translations[0].File
		fr := translations[0].FileRange()
		mappedFile.IncRef(fr, 0)
		defer mappedFile.DecRef(fr)
		fd, err := mappedFile.DataFD(fr)
		if err != nil {
			t.Fatal(err)
		}
		mapping, err := unix.Mmap(fd, 0, 4096, unix.PROT_READ, unix.MAP_SHARED)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = unix.Munmap(mapping) }()
		if string(mapping[:7]) != "rosetta" {
			t.Fatalf("mapped data: %q", mapping[:7])
		}
	})
}

func TestDecorFSRenameNoReplace(t *testing.T) {
	hostRoot := t.TempDir()
	for _, name := range []string{"source", "target"} {
		if err := os.WriteFile(hostRoot+"/"+name, []byte(name), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)
		opts := &vfs.RenameOptions{Flags: linux.RENAME_NOREPLACE}
		if err := fs.RenameAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/source"), decorFSProbePath(root, "/target"), opts); !linuxerr.Equals(linuxerr.EEXIST, err) {
			t.Fatalf("rename over existing target: %v", err)
		}
		if value, err := os.ReadFile(hostRoot + "/target"); err != nil || string(value) != "target" {
			t.Fatalf("existing target changed: %q %v", value, err)
		}
		if err := fs.RenameAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/source"), decorFSProbePath(root, "/new"), opts); err != nil {
			t.Fatal(err)
		}
		if value, err := os.ReadFile(hostRoot + "/new"); err != nil || string(value) != "source" {
			t.Fatalf("renamed contents: %q %v", value, err)
		}
	})
}

func TestDecorFSMountSourceSurvivesRename(t *testing.T) {
	hostRoot := t.TempDir()
	if err := os.WriteFile(hostRoot+"/hello", []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	mountDecorFSProbe(t, hostRoot, false, true, func() {
		if err := os.Rename(hostRoot, hostRoot+"-moved"); err != nil {
			t.Fatal(err)
		}
	}, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		root := decorFSProbeRoot(t, runtime)
		file, err := runtime.Kernel.VFS().OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/hello"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		defer file.DecRef(ctx)
		var data [7]byte
		if n, err := file.PRead(ctx, usermem.BytesIOSequence(data[:]), 0, vfs.ReadOptions{}); err != nil || n != 7 || string(data[:]) != "rosetta" {
			t.Fatalf("read after source rename: n=%d data=%q err=%v", n, data, err)
		}
	})
}

func TestDecorFSSyntheticMountpoint(t *testing.T) {
	hostRoot := t.TempDir()
	mountDecorFSProbe(t, hostRoot, true, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)
		if err := fs.MkdirAllAt(ctx, "/synthetic", root, runtime.RootCreds, &vfs.MkdirOptions{
			Mode: 0o755, ForSyntheticMountpoint: true,
		}, false); err != nil {
			t.Fatal(err)
		}
		stat, err := fs.StatAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/synthetic"), &vfs.StatOptions{})
		if err != nil || stat.Mode&linux.FileTypeMask != linux.ModeDirectory {
			t.Fatalf("synthetic mountpoint: %+v err=%v", stat, err)
		}
		file, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/"), &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
		if err != nil {
			t.Fatal(err)
		}
		defer file.DecRef(ctx)
		found := false
		err = file.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(dirent vfs.Dirent) error {
			if dirent.Name == "synthetic" {
				found = true
			}
			return nil
		}))
		if err != nil || !found {
			t.Fatalf("synthetic dirent: found=%t err=%v", found, err)
		}
	})
}

func newDecorFSUDSListener(t *testing.T, runtime *Runtime, path string) transport.Endpoint {
	t.Helper()
	ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
	endpoint := transport.NewConnectioned(ctx, linux.SOCK_STREAM, runtime.Kernel)
	root := decorFSProbeRoot(t, runtime)
	if err := runtime.Kernel.VFS().MknodAt(ctx, runtime.RootCreds, decorFSProbePath(root, path), &vfs.MknodOptions{
		Mode: linux.ModeSocket | 0o600, Endpoint: endpoint.(transport.BoundEndpoint),
	}); err != nil {
		t.Fatal(err)
	}
	if err := endpoint.Bind(transport.Address{Addr: path}); err != nil {
		t.Fatal(err)
	}
	if err := endpoint.Listen(ctx, 1); err != nil {
		t.Fatal(err)
	}
	return endpoint
}

func connectDecorFSUDS(t *testing.T, runtime *Runtime, path string) transport.Endpoint {
	t.Helper()
	ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
	client := transport.NewConnectioned(ctx, linux.SOCK_STREAM, runtime.Kernel)
	root := decorFSProbeRoot(t, runtime)
	bound, err := runtime.Kernel.VFS().BoundEndpointAt(ctx, runtime.RootCreds, decorFSProbePath(root, path), &vfs.BoundEndpointOptions{Addr: path})
	if err != nil {
		t.Fatal(err)
	}
	connectErr := client.Connect(ctx, bound)
	bound.Release(ctx)
	if connectErr != nil {
		t.Fatal(connectErr)
	}
	return client
}

func exerciseDecorFSUDS(t *testing.T, runtime *Runtime, hostRoot string, expectHostNode bool) {
	t.Helper()
	listener := newDecorFSUDSListener(t, runtime, "/sock")
	defer listener.Close(vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount))
	client := connectDecorFSUDS(t, runtime, "/sock")
	ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
	defer client.Close(ctx)
	hostInfo, hostErr := os.Stat(hostRoot + "/sock")
	if expectHostNode && (hostErr != nil || hostInfo.Mode()&os.ModeSocket == 0) {
		t.Fatalf("host socket: info=%v err=%v", hostInfo, hostErr)
	}
	if !expectHostNode && !os.IsNotExist(hostErr) {
		t.Fatalf("synthetic socket has a host node: info=%v err=%v", hostInfo, hostErr)
	}
	root := decorFSProbeRoot(t, runtime)
	if err := runtime.Kernel.VFS().UnlinkAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/sock")); err != nil {
		t.Fatal(err)
	}
	accepted, err := listener.Accept(ctx, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer accepted.Close(ctx)
	n, notify, err := client.SendMsg(ctx, [][]byte{[]byte("ping")}, transport.ControlMessages{}, nil)
	if notify != nil {
		notify()
	}
	if err != nil || n != 4 {
		t.Fatalf("send: n=%d err=%v", n, err)
	}
	var buf [4]byte
	out, notify, err := accepted.RecvMsg(ctx, [][]byte{buf[:]}, transport.RecvArgs{})
	if notify != nil {
		notify()
	}
	if err != nil || out.RecvLen != 4 || string(buf[:]) != "ping" {
		t.Fatalf("recv: out=%+v data=%q err=%v", out, buf, err)
	}
}

func TestDecorFSHostUDS(t *testing.T) {
	hostRoot := t.TempDir()
	mountDecorFSProbePolicies(t, hostRoot, false, true, "all", "open", nil, func(runtime *Runtime) {
		exerciseDecorFSUDS(t, runtime, hostRoot, true)
	})
}

func TestDecorFSSyntheticUDS(t *testing.T) {
	hostRoot := t.TempDir()
	mountDecorFSProbePolicies(t, hostRoot, false, true, "none", "open", nil, func(runtime *Runtime) {
		exerciseDecorFSUDS(t, runtime, hostRoot, false)
	})
}

func TestDecorFSHostFIFO(t *testing.T) {
	hostRoot := t.TempDir()
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)
		if err := fs.MknodAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/fifo"), &vfs.MknodOptions{Mode: linux.ModeNamedPipe | 0o600}); err != nil {
			t.Fatal(err)
		}
		reader, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/fifo"), &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_NONBLOCK})
		if err != nil {
			t.Fatal(err)
		}
		defer reader.DecRef(ctx)
		writer, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/fifo"), &vfs.OpenOptions{Flags: linux.O_WRONLY | linux.O_NONBLOCK})
		if err != nil {
			t.Fatal(err)
		}
		defer writer.DecRef(ctx)
		if n, err := writer.Write(ctx, usermem.BytesIOSequence([]byte("fifo-data")), vfs.WriteOptions{}); err != nil || n != 9 {
			t.Fatalf("fifo write: n=%d err=%v", n, err)
		}
		if ready := reader.Readiness(waiter.ReadableEvents); ready&waiter.ReadableEvents == 0 {
			t.Fatalf("fifo is not readable: %#x", ready)
		}
		var data [9]byte
		if n, err := reader.Read(ctx, usermem.BytesIOSequence(data[:]), vfs.ReadOptions{}); err != nil || n != 9 || string(data[:]) != "fifo-data" {
			t.Fatalf("fifo read: n=%d data=%q err=%v", n, data, err)
		}
		if !reader.Epollable() {
			t.Fatal("FIFO is not epollable")
		}
		if info, err := os.Stat(hostRoot + "/fifo"); err != nil || info.Mode()&os.ModeNamedPipe == 0 {
			t.Fatalf("host FIFO: info=%v err=%v", info, err)
		}
	})
}

type partialFaultIO struct {
	usermem.BytesIO
	limit int64
}

func (p *partialFaultIO) CopyInTo(ctx context.Context, ars hostarch.AddrRangeSeq, dst safemem.Writer, opts usermem.IOOpts) (int64, error) {
	if ars.NumBytes() > p.limit {
		n, err := p.BytesIO.CopyInTo(ctx, ars.TakeFirst64(p.limit), dst, opts)
		if err != nil {
			return n, err
		}
		return n, linuxerr.EFAULT
	}
	return p.BytesIO.CopyInTo(ctx, ars, dst, opts)
}

func TestDecorFSPartialWriteClearsSUIDAndOpenCreatFollowsSymlink(t *testing.T) {
	hostRoot := t.TempDir()
	mountDecorFSProbe(t, hostRoot, false, true, nil, func(runtime *Runtime) {
		ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
		fs := runtime.Kernel.VFS()
		root := decorFSProbeRoot(t, runtime)

		// 1. Partial write (n > 0 + EFAULT) must still clear SUID/SGID bits.
		fd, err := fs.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(root, "/suid"), &vfs.OpenOptions{
			Flags: linux.O_RDWR | linux.O_CREAT | linux.O_EXCL,
			Mode:  0o755,
		})
		if err != nil {
			t.Fatal(err)
		}
		defer fd.DecRef(ctx)
		if err := fd.SetStat(ctx, vfs.SetStatOptions{
			Stat: linux.Statx{Mask: linux.STATX_MODE, Mode: 0o6755},
		}); err != nil {
			t.Fatal(err)
		}
		src := usermem.IOSequence{
			IO:    &partialFaultIO{BytesIO: usermem.BytesIO{Bytes: []byte("12345678")}, limit: 4},
			Addrs: hostarch.AddrRangeSeqOf(hostarch.AddrRange{Start: 0, End: 8}),
		}
		n, werr := fd.Write(ctx, src, vfs.WriteOptions{})
		if n != 4 || !linuxerr.Equals(linuxerr.EFAULT, werr) {
			t.Fatalf("partial Write = (%d, %v), want (4, EFAULT)", n, werr)
		}
		st, err := fd.Stat(ctx, vfs.StatOptions{Mask: linux.STATX_MODE})
		if err != nil {
			t.Fatal(err)
		}
		if st.Mode&(linux.ModeSetUID|linux.ModeSetGID) != 0 {
			t.Fatalf("SUID/SGID not stripped after partial write: mode=%#o", st.Mode)
		}

		// 2. O_CREAT racing with an existing symlink must follow it instead of returning ELOOP.
		if err := os.WriteFile(hostRoot+"/target", []byte("ok"), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink("target", hostRoot+"/sym"); err != nil {
			t.Fatal(err)
		}
		pop := decorFSProbePath(root, "/sym")
		pop.FollowFinalSymlink = true
		sfd, err := fs.OpenAt(ctx, runtime.RootCreds, pop, &vfs.OpenOptions{
			Flags: linux.O_RDWR | linux.O_CREAT,
			Mode:  0o600,
		})
		if err != nil {
			t.Fatalf("O_CREAT open of symlink failed: %v", err)
		}
		defer sfd.DecRef(ctx)
		var out [2]byte
		if rn, rerr := sfd.Read(ctx, usermem.BytesIOSequence(out[:]), vfs.ReadOptions{}); rerr != nil || rn != 2 || string(out[:]) != "ok" {
			t.Fatalf("read via symlink = (%d, %q, %v)", rn, out, rerr)
		}
	})
}
