//go:build linux

package boot

import (
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	fslock "gvisor.dev/gvisor/pkg/sentry/fsimpl/lock"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type directoryResources struct {
	assets.Resources
	contents string
	opens    int
}

func (r *directoryResources) ReadDir(name string) ([]assets.Entry, error) {
	switch name {
	case ".":
		return []assets.Entry{{Name: "example", Mode: fs.ModeDir | 0o555}}, nil
	case "example":
		return []assets.Entry{{Name: "new.dir", Mode: fs.ModeDir | 0o555}}, nil
	case "example/new.dir":
		return []assets.Entry{{Name: "empty-extension", Mode: 0o444, Size: 3}}, nil
	default:
		return nil, fs.ErrNotExist
	}
}

func (r *directoryResources) ReadFile(string) ([]byte, error) {
	return nil, fs.ErrNotExist
}

func (r *directoryResources) OpenFD(name string) (int, error) {
	if name != "example/new.dir/empty-extension" {
		return -1, fs.ErrNotExist
	}
	r.opens++
	return unix.Open(r.contents, unix.O_RDONLY|unix.O_CLOEXEC, 0)
}

func TestArbitraryResourceDirectory(t *testing.T) {
	r := &directoryResources{contents: filepath.Join(t.TempDir(), "contents")}
	if err := os.WriteFile(r.contents, []byte("abc"), 0o600); err != nil {
		t.Fatal(err)
	}
	dataDir := t.TempDir()
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, r, dataDir)
	defer runtime.Close()
	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()
	root := runtime.decorfs.SourceRoot(ctx)
	defer root.DecRef(ctx)
	resourcePath := filepath.Join(dataDir, "assets")
	if _, err := os.Stat(resourcePath); !os.IsNotExist(err) {
		t.Fatalf("host resource mountpoint exists: %v", err)
	}
	dir, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(root, resourcePath), &vfs.OpenOptions{Flags: linux.O_DIRECTORY})
	if err != nil {
		t.Fatal(err)
	}
	var listed bool
	err = dir.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(entry vfs.Dirent) error {
		if entry.Name == "example" && entry.Type == linux.DT_DIR {
			listed = true
		}
		return nil
	}))
	dir.DecRef(ctx)
	if err != nil || !listed {
		t.Fatalf("listing %s: example=%t err=%v", resourcePath, listed, err)
	}
	target := decorFSProbePath(root, resourcePath+"/example/new.dir/empty-extension")
	stat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, target, &vfs.StatOptions{})
	if err != nil || stat.Size != 3 || stat.Mode != linux.ModeRegular|0o444 || r.opens != 0 {
		t.Fatalf("resource stat size=%d mode=%#o opens=%d err=%v", stat.Size, stat.Mode, r.opens, err)
	}
	for range 2 {
		file, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, target, &vfs.OpenOptions{})
		if err != nil {
			t.Fatal(err)
		}
		var data [3]byte
		n, err := file.Read(ctx, usermem.BytesIOSequence(data[:]), vfs.ReadOptions{})
		file.DecRef(ctx)
		if n != 3 || err != nil || string(data[:]) != "abc" || r.opens != 1 {
			t.Fatalf("resource read %q n=%d opens=%d err=%v", data, n, r.opens, err)
		}
	}
	// 新增文件只靠打包就出现在容器的资源根下，不需要为它新增挂载代码；
	// 容器里的打开复用源命名空间已取得的同一 inode 与 FD。
	if err := runtime.Stage("resource-probe", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	guest := runtime.rootMount.Root(ctx)
	defer guest.DecRef(ctx)
	file, err := vfsObj.OpenAt(ctx, runtime.SetupCreds,
		decorFSProbePath(guest, assets.MountPath+"/example/new.dir/empty-extension"), &vfs.OpenOptions{})
	if err != nil {
		t.Fatal(err)
	}
	var data [3]byte
	n, err := file.Read(ctx, usermem.BytesIOSequence(data[:]), vfs.ReadOptions{})
	file.DecRef(ctx)
	if n != 3 || err != nil || string(data[:]) != "abc" || r.opens != 1 {
		t.Fatalf("guest resource read %q n=%d opens=%d err=%v", data, n, r.opens, err)
	}
}

func TestResourceBindMount(t *testing.T) {
	dataDir := t.TempDir()
	initSource := filepath.Join(decorfs.ResourcePath(dataDir), assets.InitResourcePath)
	bind := specs.Mount{
		Type:        "bind",
		Source:      initSource,
		Destination: "/sbin/docker-init",
		Options:     []string{"bind", "ro"},
	}
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, dataDir, true, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		sourceRoot := runtime.decorfs.SourceRoot(ctx)
		defer sourceRoot.DecRef(ctx)
		guestRoot := runtime.rootMount.Root(ctx)
		defer guestRoot.DecRef(ctx)
		srcStat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, decorFSProbePath(sourceRoot, initSource), &vfs.StatOptions{})
		if err != nil {
			t.Fatal(err)
		}
		dstStat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.StatOptions{})
		if err != nil {
			t.Fatal(err)
		}
		if srcStat.DevMajor != dstStat.DevMajor || srcStat.DevMinor != dstStat.DevMinor || srcStat.Ino != dstStat.Ino {
			t.Fatalf("source %d:%d/%d, guest %d:%d/%d", srcStat.DevMajor, srcStat.DevMinor, srcStat.Ino, dstStat.DevMajor, dstStat.DevMinor, dstStat.Ino)
		}
		if dstStat.Mode != linux.ModeRegular|0o555 {
			t.Fatalf("docker-init mode=%#o, want regular 0555", dstStat.Mode)
		}
		// Legacy /mnt/asl/init and /mnt/asl/docker paths must not exist.
		for _, legacy := range []string{"/mnt/asl/init", "/mnt/asl/docker"} {
			if _, err := vfsObj.StatAt(ctx, runtime.SetupCreds, decorFSProbePath(guestRoot, legacy), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
				t.Fatalf("legacy init path %s visible in container: err=%v", legacy, err)
			}
		}
		file, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		var magic [4]byte
		n, err := file.PRead(ctx, usermem.BytesIOSequence(magic[:]), 0, vfs.ReadOptions{})
		file.DecRef(ctx)
		if err != nil || n != 4 || string(magic[:]) != "\x7fELF" {
			t.Fatalf("docker-init header=%x n=%d err=%v", magic, n, err)
		}
		if _, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("writable open err=%v, want EROFS", err)
		}
	}, bind)

	rwBind := specs.Mount{
		Type:        "bind",
		Source:      initSource,
		Destination: "/sbin/docker-init",
		Options:     []string{"bind", "rw"},
	}
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, assets.New(nil), dataDir, rwBind)
	defer runtime.Close()
	if err := runtime.Stage("rw-resource-bind", bootProbeStdio(t)); err == nil {
		t.Fatal("writable resource bind succeeded")
	}
}

type mapResources struct {
	dirs  map[string][]assets.Entry
	files map[string][]byte
	root  string
}

func (r *mapResources) ReadDir(name string) ([]assets.Entry, error) {
	entries, ok := r.dirs[name]
	if !ok {
		return nil, fs.ErrNotExist
	}
	return entries, nil
}

func (r *mapResources) ReadFile(name string) ([]byte, error) {
	data, ok := r.files[name]
	if !ok {
		return nil, fs.ErrNotExist
	}
	return append([]byte(nil), data...), nil
}

func (r *mapResources) OpenFD(name string) (int, error) {
	data, ok := r.files[name]
	if !ok {
		return -1, fs.ErrNotExist
	}
	dst := filepath.Join(r.root, filepath.FromSlash(name))
	if err := os.MkdirAll(filepath.Dir(dst), 0o700); err != nil {
		return -1, err
	}
	if err := os.WriteFile(dst, data, 0o600); err != nil {
		return -1, err
	}
	return unix.Open(dst, unix.O_RDONLY|unix.O_CLOEXEC, 0)
}

func assertReadOnlyEmptyResourceDir(
	t *testing.T,
	ctx context.Context,
	vfsObj *vfs.VirtualFilesystem,
	creds *auth.Credentials,
	guest vfs.VirtualDentry,
	dirPath string,
) {
	t.Helper()
	st, err := vfsObj.StatAt(ctx, creds, decorFSProbePath(guest, dirPath), &vfs.StatOptions{})
	if err != nil || st.Mode != linux.ModeDirectory|0o555 {
		t.Fatalf("stat %s mode=%#o err=%v, want dir 0555", dirPath, st.Mode, err)
	}
	dir, err := vfsObj.OpenAt(ctx, creds, decorFSProbePath(guest, dirPath), &vfs.OpenOptions{Flags: linux.O_DIRECTORY})
	if err != nil {
		t.Fatalf("open %s: %v", dirPath, err)
	}
	var entries []string
	err = dir.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(entry vfs.Dirent) error {
		if entry.Name != "." && entry.Name != ".." {
			entries = append(entries, entry.Name)
		}
		return nil
	}))
	dir.DecRef(ctx)
	if err != nil || len(entries) != 0 {
		t.Fatalf("readdir %s entries=%v err=%v, want empty", dirPath, entries, err)
	}
	metaPath := decorFSProbePath(guest, dirPath+"/.metadata")
	if _, err := vfsObj.StatAt(ctx, creds, metaPath, &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("stat %s/.metadata err=%v, want ENOENT", dirPath, err)
	}
	if _, err := vfsObj.OpenAt(ctx, creds, metaPath, &vfs.OpenOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("open %s/.metadata err=%v, want ENOENT", dirPath, err)
	}
	if _, err := vfsObj.ReadlinkAt(ctx, creds, metaPath); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("readlink %s/.metadata err=%v, want ENOENT", dirPath, err)
	}
	if _, err := vfsObj.OpenAt(ctx, creds, decorFSProbePath(guest, dirPath+"/probe"), &vfs.OpenOptions{
		Flags: linux.O_RDWR | linux.O_CREAT,
		Mode:  0o600,
	}); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("create inside %s err=%v, want EROFS", dirPath, err)
	}
}

func TestResourceMetadataAndSymlinks(t *testing.T) {
	metaJSON := []byte(`{"executables":["tool"],"symlinks":{"tool-alias":"tool","nested":"../lib/real.so"}}`)
	emptyMetaJSON := []byte("{}\n")
	r := &mapResources{
		root: t.TempDir(),
		dirs: map[string][]assets.Entry{
			".": {
				{Name: "bin", Mode: fs.ModeDir | 0o555},
				{Name: "lib", Mode: fs.ModeDir | 0o555},
				{Name: "empty", Mode: fs.ModeDir | 0o555},
			},
			"bin": {
				{Name: ".metadata", Mode: 0o444, Size: int64(len(metaJSON))},
				{Name: "tool", Mode: 0o444, Size: 6},
				{Name: "plain", Mode: 0o444, Size: 4},
			},
			"lib": {
				{Name: "real.so", Mode: 0o444, Size: 8},
			},
			"empty": {
				{Name: ".metadata", Mode: 0o444, Size: int64(len(emptyMetaJSON))},
			},
		},
		files: map[string][]byte{
			"bin/.metadata": metaJSON,
			// Non-ELF payload proves execute bit comes solely from .metadata.
			"bin/tool": []byte("script"),
			// ELF header unlisted in .metadata must stay 0444.
			"bin/plain":       []byte("\x7fELF"),
			"lib/real.so":     []byte("so-bytes"),
			"empty/.metadata": emptyMetaJSON,
		},
	}
	dataDir := t.TempDir()
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, r, dataDir)
	defer runtime.Close()
	if err := runtime.Stage("metadata-probe", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()
	guest := runtime.rootMount.Root(ctx)
	defer guest.DecRef(ctx)

	// .metadata must be completely invisible to stat, open, readlink, and readdir.
	metaPath := decorFSProbePath(guest, assets.MountPath+"/bin/.metadata")
	if _, err := vfsObj.StatAt(ctx, runtime.SetupCreds, metaPath, &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("stat .metadata err=%v, want ENOENT", err)
	}
	if _, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, metaPath, &vfs.OpenOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("open .metadata err=%v, want ENOENT", err)
	}
	if _, err := vfsObj.ReadlinkAt(ctx, runtime.SetupCreds, metaPath); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("readlink .metadata err=%v, want ENOENT", err)
	}

	dir, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, assets.MountPath+"/bin"), &vfs.OpenOptions{Flags: linux.O_DIRECTORY})
	if err != nil {
		t.Fatal(err)
	}
	dirents := make(map[string]uint8)
	err = dir.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(entry vfs.Dirent) error {
		dirents[entry.Name] = entry.Type
		return nil
	}))
	dir.DecRef(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if _, leaked := dirents[".metadata"]; leaked {
		t.Fatalf(".metadata appeared in readdir: %v", dirents)
	}
	for name, wantType := range map[string]uint8{
		"tool":       linux.DT_REG,
		"plain":      linux.DT_REG,
		"tool-alias": linux.DT_LNK,
		"nested":     linux.DT_LNK,
	} {
		if got := dirents[name]; got != wantType {
			t.Fatalf("dirent %q type=%d, want %d", name, got, wantType)
		}
	}

	toolStat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, assets.MountPath+"/bin/tool"), &vfs.StatOptions{})
	if err != nil || toolStat.Mode != linux.ModeRegular|0o555 {
		t.Fatalf("tool stat mode=%#o err=%v, want regular 0555", toolStat.Mode, err)
	}
	plainStat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, assets.MountPath+"/bin/plain"), &vfs.StatOptions{})
	if err != nil || plainStat.Mode != linux.ModeRegular|0o444 {
		t.Fatalf("plain stat mode=%#o err=%v, want regular 0444", plainStat.Mode, err)
	}

	aliasNoFollow := decorFSProbePath(guest, assets.MountPath+"/bin/tool-alias")
	aliasStat, err := vfsObj.StatAt(ctx, runtime.SetupCreds, aliasNoFollow, &vfs.StatOptions{})
	if err != nil || aliasStat.Mode != linux.ModeSymlink|0o777 || aliasStat.Size != uint64(len("tool")) {
		t.Fatalf("lstat tool-alias mode=%#o size=%d err=%v", aliasStat.Mode, aliasStat.Size, err)
	}
	target, err := vfsObj.ReadlinkAt(ctx, runtime.SetupCreds, aliasNoFollow)
	if err != nil || target != "tool" {
		t.Fatalf("readlink tool-alias=%q err=%v", target, err)
	}

	aliasFollow := decorFSProbePath(guest, assets.MountPath+"/bin/tool-alias")
	aliasFollow.FollowFinalSymlink = true
	f, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, aliasFollow, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatal(err)
	}
	var toolBuf [6]byte
	n, err := f.Read(ctx, usermem.BytesIOSequence(toolBuf[:]), vfs.ReadOptions{})
	f.DecRef(ctx)
	if err != nil || n != 6 || string(toolBuf[:]) != "script" {
		t.Fatalf("read via symlink=%q n=%d err=%v", toolBuf, n, err)
	}

	nestedFollow := decorFSProbePath(guest, assets.MountPath+"/bin/nested")
	nestedFollow.FollowFinalSymlink = true
	f, err = vfsObj.OpenAt(ctx, runtime.SetupCreds, nestedFollow, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatal(err)
	}
	var libBuf [8]byte
	n, err = f.Read(ctx, usermem.BytesIOSequence(libBuf[:]), vfs.ReadOptions{})
	f.DecRef(ctx)
	if err != nil || n != 8 || string(libBuf[:]) != "so-bytes" {
		t.Fatalf("read via relative symlink=%q n=%d err=%v", libBuf, n, err)
	}
	if _, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, aliasFollow, &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("writable open via symlink err=%v, want EROFS", err)
	}

	// A directory containing only an empty {} .metadata materializes as a 0555 read-only empty dir.
	assertReadOnlyEmptyResourceDir(t, ctx, vfsObj, runtime.SetupCreds, guest, assets.MountPath+"/empty")
}

func TestResourceMetadataValidationErrors(t *testing.T) {
	for _, tc := range []struct {
		name string
		meta string
	}{
		{name: "unknown-field", meta: `{"unknown":true}`},
		{name: "missing-exec", meta: `{"executables":["ghost"]}`},
		{name: "symlink-collision", meta: `{"symlinks":{"real":"other"}}`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			r := &mapResources{
				root: t.TempDir(),
				dirs: map[string][]assets.Entry{
					".": {
						{Name: ".metadata", Mode: 0o444, Size: int64(len(tc.meta))},
						{Name: "real", Mode: 0o444, Size: 1},
					},
				},
				files: map[string][]byte{
					".metadata": []byte(tc.meta),
					"real":      []byte("x"),
				},
			}
			_, err := newDecorFSBootError(t, r)
			if err == nil {
				t.Fatalf("expected mount error for %s, got nil", tc.name)
			}
		})
	}
}

func newDecorFSBootError(t *testing.T, r assets.Resources) (*Runtime, error) {
	t.Helper()
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{
			User: specs.User{UID: 0, GID: 0},
			Cwd:  "/", Args: []string{"/hello"},
		},
		Root: &specs.Root{Path: t.TempDir()},
	}
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	return New(bootProbePlatform{}, spec, 1, nil, r, t.TempDir(), sources)
}

func TestASLMountLayoutAndWaylandLock(t *testing.T) {
	// 1. Default container without audio/display mounts has read-only /mnt/asl and
	// pre-created empty read-only mountpoints at /mnt/asl/run/{pulse,wayland,xdg}.
	dataDir := t.TempDir()
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, dataDir, true, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		guest := runtime.rootMount.Root(ctx)
		defer guest.DecRef(ctx)

		if err := vfsObj.MkdirAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, "/mnt/asl/should-fail"), &vfs.MkdirOptions{Mode: 0o755}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("mkdir under read-only /mnt/asl err=%v, want EROFS", err)
		}
		if err := vfsObj.MkdirAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, "/mnt/asl/run/should-fail"), &vfs.MkdirOptions{Mode: 0o755}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("mkdir under read-only /mnt/asl/run err=%v, want EROFS", err)
		}
		for _, dirPath := range []string{
			assets.PulseRunMount,
			assets.WaylandRunMount,
			assets.XDGRuntimeMount,
		} {
			assertReadOnlyEmptyResourceDir(t, ctx, vfsObj, runtime.SetupCreds, guest, dirPath)
		}
	})

	// 2. Display container overlays /mnt/asl/run/wayland (ro bind) and /mnt/asl/run/xdg
	// (writable tmpfs) while /mnt/asl/run stays read-only, with relative wayland-0 ->
	// ../wayland/wayland-0 symlink and a BSD-locked wayland-0.lock.
	hostSockDir := t.TempDir()
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, t.TempDir(), true, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		guest := runtime.rootMount.Root(ctx)
		defer guest.DecRef(ctx)

		if err := vfsObj.MkdirAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, "/mnt/asl/run/should-fail"), &vfs.MkdirOptions{Mode: 0o755}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("mkdir under read-only /mnt/asl/run err=%v, want EROFS", err)
		}
		tmpFile, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, "/mnt/asl/run/xdg/probe"), &vfs.OpenOptions{
			Flags: linux.O_RDWR | linux.O_CREAT,
			Mode:  0o600,
		})
		if err != nil {
			t.Fatalf("create file in writable XDG_RUNTIME_DIR: %v", err)
		}
		tmpFile.DecRef(ctx)

		target, err := vfsObj.ReadlinkAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, "/mnt/asl/run/xdg/wayland-0"))
		if err != nil || target != "../wayland/wayland-0" {
			t.Fatalf("readlink wayland-0 = (%q, %v), want ../wayland/wayland-0", target, err)
		}

		// A guest compositor (libwayland-server) attempting flock(LOCK_EX|LOCK_NB) on
		// wayland-0.lock must get EWOULDBLOCK so it skips to wayland-1 without unlinking.
		secondFD, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, decorFSProbePath(guest, "/mnt/asl/run/xdg/wayland-0.lock"), &vfs.OpenOptions{
			Flags: linux.O_RDWR | linux.O_CREAT,
			Mode:  0o600,
		})
		if err != nil {
			t.Fatalf("open wayland-0.lock: %v", err)
		}
		defer secondFD.DecRef(ctx)
		if err := secondFD.LockBSD(ctx, 42, fslock.WriteLock, false); err != linuxerr.ErrWouldBlock {
			t.Fatalf("second LockBSD on wayland-0.lock err=%v, want ErrWouldBlock", err)
		}
	},
		specs.Mount{
			Destination: assets.WaylandRunMount,
			Type:        "bind",
			Source:      hostSockDir,
			Options:     []string{"bind", "ro"},
		},
		specs.Mount{
			Destination: assets.XDGRuntimeMount,
			Type:        "tmpfs",
			Source:      "tmpfs",
			Options:     []string{"nosuid", "nodev", "mode=0700"},
		},
	)
}
