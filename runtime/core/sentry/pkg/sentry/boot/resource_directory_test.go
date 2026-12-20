//go:build linux

package boot

import (
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	coreassets "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/assets"
	goerofs "github.com/erofs/go-erofs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type erofsFileResources struct {
	imagePath string
	opens     int
}

func (r *erofsFileResources) OpenImageFD() (int, error) {
	r.opens++
	return unix.Open(r.imagePath, unix.O_RDONLY|unix.O_CLOEXEC, 0)
}

func buildTestEROFSResources(t *testing.T, populate func(t *testing.T, w *goerofs.Writer)) *erofsFileResources {
	t.Helper()
	outPath := filepath.Join(t.TempDir(), "test.erofs")
	outFile, err := os.Create(outPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = outFile.Close() }()

	w := goerofs.Create(outFile,
		goerofs.WithBlockSize(16384),
		goerofs.WithBuildTime(0, 0),
		goerofs.WithTempDir(t.TempDir()),
	)
	if err := w.Chmod("/", 0o555); err != nil {
		t.Fatal(err)
	}
	populate(t, w)
	if err := w.Close(); err != nil {
		t.Fatalf("goerofs.Close: %v", err)
	}
	if err := outFile.Close(); err != nil {
		t.Fatal(err)
	}
	return &erofsFileResources{imagePath: outPath}
}

func writeEROFSFile(t *testing.T, w *goerofs.Writer, path, body string, mode fs.FileMode) {
	t.Helper()
	f, err := w.Create(path)
	if err != nil {
		t.Fatalf("create %s: %v", path, err)
	}
	if _, err := f.Write([]byte(body)); err != nil {
		t.Fatalf("write %s: %v", path, err)
	}
	if err := f.Close(); err != nil {
		t.Fatalf("close %s: %v", path, err)
	}
	if err := w.Chmod(path, mode); err != nil {
		t.Fatalf("chmod %s: %v", path, err)
	}
}

func TestArbitraryResourceImage(t *testing.T) {
	r := buildTestEROFSResources(t, func(t *testing.T, w *goerofs.Writer) {
		for _, dir := range []string{"/example", "/example/new.dir", "/bin", "/lib", "/empty"} {
			if err := w.Mkdir(dir, 0o555); err != nil {
				t.Fatalf("mkdir %s: %v", dir, err)
			}
		}
		writeEROFSFile(t, w, "/example/new.dir/empty-extension", "abc", 0o444)
		writeEROFSFile(t, w, "/bin/tool", "script", 0o555)
		writeEROFSFile(t, w, "/bin/plain", "\x7fELF", 0o444)
		writeEROFSFile(t, w, "/lib/real.so", "so-bytes", 0o444)
		if err := w.Symlink("tool", "/bin/tool-alias"); err != nil {
			t.Fatal(err)
		}
		if err := w.Symlink("../lib/real.so", "/bin/nested"); err != nil {
			t.Fatal(err)
		}
	})

	dataDir := t.TempDir()
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, r, dataDir)
	defer runtime.Close()
	if r.opens != 1 {
		t.Fatalf("OpenImageFD calls after New=%d, want 1", r.opens)
	}
	if _, err := os.Stat(coreassets.SourcePath(dataDir)); !os.IsNotExist(err) {
		t.Fatalf("host resource mountpoint exists: %v", err)
	}
	if err := runtime.Stage("resource-probe", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	if r.opens != 1 {
		t.Fatalf("OpenImageFD calls after Stage=%d, want 1", r.opens)
	}

	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()
	guest := runtime.rootMount.Root(ctx)
	defer guest.DecRef(ctx)

	for range 2 {
		file, err := vfsObj.OpenAt(ctx, runtime.RootCreds,
			decorFSProbePath(guest, coreassets.MountPath+"/example/new.dir/empty-extension"), &vfs.OpenOptions{})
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

	dir, err := vfsObj.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(guest, coreassets.MountPath+"/bin"), &vfs.OpenOptions{Flags: linux.O_DIRECTORY})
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

	toolStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guest, coreassets.MountPath+"/bin/tool"), &vfs.StatOptions{})
	if err != nil || toolStat.Mode != linux.ModeRegular|0o555 {
		t.Fatalf("tool stat mode=%#o err=%v, want regular 0555", toolStat.Mode, err)
	}
	plainStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guest, coreassets.MountPath+"/bin/plain"), &vfs.StatOptions{})
	if err != nil || plainStat.Mode != linux.ModeRegular|0o444 {
		t.Fatalf("plain stat mode=%#o err=%v, want regular 0444", plainStat.Mode, err)
	}

	aliasNoFollow := decorFSProbePath(guest, coreassets.MountPath+"/bin/tool-alias")
	aliasStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, aliasNoFollow, &vfs.StatOptions{})
	if err != nil || aliasStat.Mode != linux.ModeSymlink|0o777 || aliasStat.Size != uint64(len("tool")) {
		t.Fatalf("lstat tool-alias mode=%#o size=%d err=%v", aliasStat.Mode, aliasStat.Size, err)
	}
	target, err := vfsObj.ReadlinkAt(ctx, runtime.RootCreds, aliasNoFollow)
	if err != nil || target != "tool" {
		t.Fatalf("readlink tool-alias=%q err=%v", target, err)
	}

	aliasFollow := decorFSProbePath(guest, coreassets.MountPath+"/bin/tool-alias")
	aliasFollow.FollowFinalSymlink = true
	f, err := vfsObj.OpenAt(ctx, runtime.RootCreds, aliasFollow, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatal(err)
	}
	var toolBuf [6]byte
	n, err := f.Read(ctx, usermem.BytesIOSequence(toolBuf[:]), vfs.ReadOptions{})
	f.DecRef(ctx)
	if err != nil || n != 6 || string(toolBuf[:]) != "script" {
		t.Fatalf("read via symlink=%q n=%d err=%v", toolBuf, n, err)
	}

	nestedFollow := decorFSProbePath(guest, coreassets.MountPath+"/bin/nested")
	nestedFollow.FollowFinalSymlink = true
	f, err = vfsObj.OpenAt(ctx, runtime.RootCreds, nestedFollow, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatal(err)
	}
	var libBuf [8]byte
	n, err = f.Read(ctx, usermem.BytesIOSequence(libBuf[:]), vfs.ReadOptions{})
	f.DecRef(ctx)
	if err != nil || n != 8 || string(libBuf[:]) != "so-bytes" {
		t.Fatalf("read via relative symlink=%q n=%d err=%v", libBuf, n, err)
	}
	if _, err := vfsObj.OpenAt(ctx, runtime.RootCreds, aliasFollow, &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("writable open via symlink err=%v, want EROFS", err)
	}

	assertReadOnlyEmptyResourceDir(t, ctx, vfsObj, runtime.RootCreds, guest, coreassets.MountPath+"/empty")

	// Verify restoreResourceMount recovers a working disconnected mount from /mnt/asl.
	restoredMount, err := restoreResourceMount(runtime.Kernel, runtime.RootCreds, runtime.rootMount)
	if err != nil {
		t.Fatalf("restoreResourceMount: %v", err)
	}
	defer restoredMount.DecRef(ctx)
	restoredRoot := vfs.MakeVirtualDentry(restoredMount, restoredMount.Root())
	restoredStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(restoredRoot, "/bin/tool"), &vfs.StatOptions{})
	if err != nil || restoredStat.Ino != toolStat.Ino {
		t.Fatalf("restored mount /bin/tool ino=%d err=%v, want ino=%d", restoredStat.Ino, err, toolStat.Ino)
	}
}

func TestResourceBindMount(t *testing.T) {
	dataDir := t.TempDir()
	initSource := filepath.Join(coreassets.SourcePath(dataDir), coreassets.InitResourcePath)
	bind := specs.Mount{
		Type:        "bind",
		Source:      initSource,
		Destination: "/sbin/docker-init",
		Options:     []string{"bind", "ro"},
	}
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, dataDir, true, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		guestRoot := runtime.rootMount.Root(ctx)
		defer guestRoot.DecRef(ctx)
		srcStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guestRoot, coreassets.MountPath+"/"+coreassets.InitResourcePath), &vfs.StatOptions{})
		if err != nil {
			t.Fatal(err)
		}
		dstStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.StatOptions{})
		if err != nil {
			t.Fatal(err)
		}
		if srcStat.DevMajor != dstStat.DevMajor || srcStat.DevMinor != dstStat.DevMinor || srcStat.Ino != dstStat.Ino {
			t.Fatalf("source %d:%d/%d, guest %d:%d/%d", srcStat.DevMajor, srcStat.DevMinor, srcStat.Ino, dstStat.DevMajor, dstStat.DevMinor, dstStat.Ino)
		}
		if dstStat.Mode != linux.ModeRegular|0o555 {
			t.Fatalf("docker-init mode=%#o, want regular 0555", dstStat.Mode)
		}
		for _, legacy := range []string{"/mnt/asl/init", "/mnt/asl/docker"} {
			if _, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guestRoot, legacy), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
				t.Fatalf("legacy init path %s visible in container: err=%v", legacy, err)
			}
		}
		file, err := vfsObj.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		var magic [4]byte
		n, err := file.PRead(ctx, usermem.BytesIOSequence(magic[:]), 0, vfs.ReadOptions{})
		file.DecRef(ctx)
		if err != nil || n != 4 || string(magic[:]) != "\x7fELF" {
			t.Fatalf("docker-init header=%x n=%d err=%v", magic, n, err)
		}
		if _, err := vfsObj.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(guestRoot, "/sbin/docker-init"), &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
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

func TestInvalidResourceImageFailsBoot(t *testing.T) {
	badPath := filepath.Join(t.TempDir(), "corrupt.erofs")
	if err := os.WriteFile(badPath, []byte("not-an-erofs-image"), 0o600); err != nil {
		t.Fatal(err)
	}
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
	r, err := New(bootProbePlatform{}, spec, 1, nil, &erofsFileResources{imagePath: badPath}, t.TempDir(), sources)
	if err == nil {
		r.Close()
		t.Fatal("expected boot error for corrupt EROFS image, got nil")
	}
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
	if _, err := vfsObj.OpenAt(ctx, creds, decorFSProbePath(guest, dirPath+"/probe"), &vfs.OpenOptions{
		Flags: linux.O_RDWR | linux.O_CREAT,
		Mode:  0o600,
	}); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("create inside %s err=%v, want EROFS", dirPath, err)
	}
}

func TestASLMountLayoutAndWaylandLock(t *testing.T) {
	dataDir := t.TempDir()
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, dataDir, true, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		guest := runtime.rootMount.Root(ctx)
		defer guest.DecRef(ctx)

		if err := vfsObj.MkdirAt(ctx, runtime.RootCreds, decorFSProbePath(guest, "/mnt/asl/should-fail"), &vfs.MkdirOptions{Mode: 0o755}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("mkdir under read-only /mnt/asl err=%v, want EROFS", err)
		}
		if err := vfsObj.MkdirAt(ctx, runtime.RootCreds, decorFSProbePath(guest, "/mnt/asl/run/should-fail"), &vfs.MkdirOptions{Mode: 0o755}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("mkdir under read-only /mnt/asl/run err=%v, want EROFS", err)
		}
		for _, dirPath := range []string{
			coreassets.PulseRunMount,
			coreassets.DisplayRunMount,
			coreassets.XDGRuntimeMount,
		} {
			assertReadOnlyEmptyResourceDir(t, ctx, vfsObj, runtime.RootCreds, guest, dirPath)
		}
	})

	hostSockDir := t.TempDir()
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, t.TempDir(), true, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		guest := runtime.rootMount.Root(ctx)
		defer guest.DecRef(ctx)

		if err := vfsObj.MkdirAt(ctx, runtime.RootCreds, decorFSProbePath(guest, "/mnt/asl/run/should-fail"), &vfs.MkdirOptions{Mode: 0o755}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("mkdir under read-only /mnt/asl/run err=%v, want EROFS", err)
		}
		tmpFile, err := vfsObj.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(guest, "/mnt/asl/run/xdg/probe"), &vfs.OpenOptions{
			Flags: linux.O_RDWR | linux.O_CREAT,
			Mode:  0o600,
		})
		if err != nil {
			t.Fatalf("create file in writable XDG_RUNTIME_DIR: %v", err)
		}
		tmpFile.DecRef(ctx)
	},
		specs.Mount{
			Destination: coreassets.DisplayRunMount,
			Type:        "bind",
			Source:      hostSockDir,
			Options:     []string{"bind", "ro"},
		},
		specs.Mount{
			Destination: coreassets.XDGRuntimeMount,
			Type:        "tmpfs",
			Source:      "tmpfs",
			Options:     []string{"nosuid", "nodev", "mode=0700"},
		},
	)
}
