//go:build linux

package boot

import (
	"bytes"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/assets"
	goerofs "github.com/erofs/go-erofs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type erofsFileSlice struct {
	path   string
	offset int64
	length int64
}

type erofsFileResources struct {
	images map[string]string
	slices map[string]erofsFileSlice
	opens  map[string]int
}

func (r *erofsFileResources) OpenImage(name string) (assets.ImageSlice, error) {
	if r.opens == nil {
		r.opens = make(map[string]int)
	}
	r.opens[name]++
	if s, ok := r.slices[name]; ok {
		fd, err := unix.Open(s.path, unix.O_RDONLY|unix.O_CLOEXEC, 0)
		if err != nil {
			return assets.ImageSlice{FD: -1}, err
		}
		return assets.ImageSlice{FD: fd, Offset: s.offset, Length: s.length}, nil
	}
	imagePath, ok := r.images[name]
	if !ok {
		return assets.ImageSlice{FD: -1}, &fs.PathError{Op: "openimage", Path: name, Err: fs.ErrNotExist}
	}
	info, err := os.Stat(imagePath)
	if err != nil {
		return assets.ImageSlice{FD: -1}, err
	}
	fd, err := unix.Open(imagePath, unix.O_RDONLY|unix.O_CLOEXEC, 0)
	if err != nil {
		return assets.ImageSlice{FD: -1}, err
	}
	return assets.ImageSlice{FD: fd, Offset: 0, Length: info.Size()}, nil
}

func writePaddedEROFSFile(t *testing.T, raw []byte, prefixPad, suffixPad int64) string {
	t.Helper()
	outPath := filepath.Join(t.TempDir(), "padded.so")
	buf := make([]byte, 0, int(prefixPad)+len(raw)+int(suffixPad))
	buf = append(buf, bytes.Repeat([]byte{0xa5}, int(prefixPad))...)
	buf = append(buf, raw...)
	buf = append(buf, bytes.Repeat([]byte{0x5a}, int(suffixPad))...)
	if err := os.WriteFile(outPath, buf, 0o600); err != nil {
		t.Fatal(err)
	}
	return outPath
}

func assertGuestFileMappingBaseOffset(
	t *testing.T,
	ctx context.Context,
	vfsObj *vfs.VirtualFilesystem,
	creds *auth.Credentials,
	root vfs.VirtualDentry,
	guestPath string,
	wantOffset uint64,
	wantPrefix []byte,
) {
	t.Helper()
	file, err := vfsObj.OpenAt(ctx, creds, decorFSProbePath(root, guestPath), &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatalf("open %s: %v", guestPath, err)
	}
	defer file.DecRef(ctx)
	opts := memmap.MMapOpts{
		Length:   uint64(hostarch.PageSize),
		Perms:    hostarch.Read,
		MaxPerms: hostarch.Read,
		Private:  true,
	}
	if err := file.ConfigureMMap(ctx, &opts); err != nil {
		t.Fatalf("ConfigureMMap %s: %v", guestPath, err)
	}
	if opts.MappingIdentity != nil {
		defer opts.MappingIdentity.DecRef(ctx)
	}
	ts, err := opts.Mappable.Translate(ctx,
		memmap.MappableRange{Start: 0, End: uint64(hostarch.PageSize)},
		memmap.MappableRange{Start: 0, End: uint64(hostarch.PageSize)},
		hostarch.Read,
	)
	if err != nil || len(ts) == 0 {
		t.Fatalf("Translate %s: ts=%v err=%v", guestPath, ts, err)
	}
	bo, ok := ts[0].File.(interface{ BaseOffset() uint64 })
	if !ok {
		t.Fatalf("%s backing file %T does not implement BaseOffset()", guestPath, ts[0].File)
	}
	if got := bo.BaseOffset(); got != wantOffset {
		t.Fatalf("%s BaseOffset()=%#x, want %#x", guestPath, got, wantOffset)
	}
	blocks, err := ts[0].File.MapInternal(memmap.FileRange{Start: ts[0].Offset, End: ts[0].Offset + uint64(len(wantPrefix))}, hostarch.Read)
	if err != nil {
		t.Fatalf("MapInternal %s: %v", guestPath, err)
	}
	got := make([]byte, len(wantPrefix))
	if _, err := safemem.CopySeq(safemem.BlockSeqOf(safemem.BlockFromSafeSlice(got)), blocks); err != nil {
		t.Fatalf("CopySeq %s: %v", guestPath, err)
	}
	if !bytes.Equal(got, wantPrefix) {
		t.Fatalf("%s MapInternal bytes mismatch", guestPath)
	}
}

func buildTestEROFSResources(t *testing.T, populate func(t *testing.T, w *goerofs.Writer)) *erofsFileResources {
	t.Helper()
	outPath := filepath.Join(t.TempDir(), "core.erofs")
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
	return &erofsFileResources{
		images: map[string]string{mountspec.CoreImageName: outPath},
		opens:  make(map[string]int),
	}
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
		for _, dir := range []string{
			"/opt",
			"/opt/glibc",
			"/opt/glibc/example",
			"/opt/glibc/example/new.dir",
			"/opt/glibc/bin",
			"/opt/glibc/lib",
			"/opt/glibc/empty",
			"/opt/init",
			"/opt/xta64",
		} {
			if err := w.Mkdir(dir, 0o555); err != nil {
				t.Fatalf("mkdir %s: %v", dir, err)
			}
		}
		writeEROFSFile(t, w, "/opt/glibc/example/new.dir/empty-extension", "abc", 0o444)
		writeEROFSFile(t, w, "/opt/glibc/bin/tool", "script", 0o555)
		writeEROFSFile(t, w, "/opt/glibc/bin/plain", "\x7fELF", 0o444)
		writeEROFSFile(t, w, "/opt/glibc/lib/real.so", "so-bytes", 0o444)
		writeEROFSFile(t, w, "/opt/init/tini", "\x7fELF", 0o555)
		writeEROFSFile(t, w, "/opt/xta64/boot", "\x7fELF", 0o555)
		if err := w.Symlink("tool", "/opt/glibc/bin/tool-alias"); err != nil {
			t.Fatal(err)
		}
		if err := w.Symlink("../lib/real.so", "/opt/glibc/bin/nested"); err != nil {
			t.Fatal(err)
		}
	})

	dataDir := t.TempDir()
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, r, dataDir)
	defer runtime.Close()
	if got := r.opens[mountspec.CoreImageName]; got != 1 {
		t.Fatalf("OpenImage(%s) calls after New=%d, want 1", mountspec.CoreImageName, got)
	}
	if _, err := os.Stat(mountspec.SourcePath(dataDir)); !os.IsNotExist(err) {
		t.Fatalf("host resource mountpoint exists: %v", err)
	}
	if err := runtime.Stage("resource-probe", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	if got := r.opens[mountspec.CoreImageName]; got != 1 {
		t.Fatalf("OpenImage(%s) calls after Stage=%d, want 1", mountspec.CoreImageName, got)
	}

	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()
	guest := runtime.rootMount.Root(ctx)
	defer guest.DecRef(ctx)

	base := mountspec.OptMountPath + "/glibc"
	for range 2 {
		file, err := vfsObj.OpenAt(ctx, runtime.RootCreds,
			decorFSProbePath(guest, base+"/example/new.dir/empty-extension"), &vfs.OpenOptions{})
		if err != nil {
			t.Fatal(err)
		}
		var data [3]byte
		n, err := file.Read(ctx, usermem.BytesIOSequence(data[:]), vfs.ReadOptions{})
		file.DecRef(ctx)
		if n != 3 || err != nil || string(data[:]) != "abc" || r.opens[mountspec.CoreImageName] != 1 {
			t.Fatalf("guest resource read %q n=%d opens=%d err=%v", data, n, r.opens[mountspec.CoreImageName], err)
		}
	}

	dir, err := vfsObj.OpenAt(ctx, runtime.RootCreds, decorFSProbePath(guest, base+"/bin"), &vfs.OpenOptions{Flags: linux.O_DIRECTORY})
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

	toolStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guest, base+"/bin/tool"), &vfs.StatOptions{})
	if err != nil || toolStat.Mode != linux.ModeRegular|0o555 {
		t.Fatalf("tool stat mode=%#o err=%v, want regular 0555", toolStat.Mode, err)
	}
	plainStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guest, base+"/bin/plain"), &vfs.StatOptions{})
	if err != nil || plainStat.Mode != linux.ModeRegular|0o444 {
		t.Fatalf("plain stat mode=%#o err=%v, want regular 0444", plainStat.Mode, err)
	}

	aliasNoFollow := decorFSProbePath(guest, base+"/bin/tool-alias")
	aliasStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, aliasNoFollow, &vfs.StatOptions{})
	if err != nil || aliasStat.Mode != linux.ModeSymlink|0o777 || aliasStat.Size != uint64(len("tool")) {
		t.Fatalf("lstat tool-alias mode=%#o size=%d err=%v", aliasStat.Mode, aliasStat.Size, err)
	}
	target, err := vfsObj.ReadlinkAt(ctx, runtime.RootCreds, aliasNoFollow)
	if err != nil || target != "tool" {
		t.Fatalf("readlink tool-alias=%q err=%v", target, err)
	}

	aliasFollow := decorFSProbePath(guest, base+"/bin/tool-alias")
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

	nestedFollow := decorFSProbePath(guest, base+"/bin/nested")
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

	assertReadOnlyEmptyResourceDir(t, ctx, vfsObj, runtime.RootCreds, guest, base+"/empty")

	// Verify restoreResourceMounts recovers working disconnected core sub-mounts from /mnt/asl/opt/*.
	coreSubs, featMounts, err := restoreResourceMounts(runtime.Kernel, runtime.RootCreds, runtime.rootMount)
	if err != nil {
		t.Fatalf("restoreResourceMounts: %v", err)
	}
	defer func() {
		for _, m := range coreSubs {
			m.DecRef(ctx)
		}
		for _, m := range featMounts {
			m.DecRef(ctx)
		}
	}()
	if len(featMounts) != 0 {
		t.Fatalf("unexpected feature mounts recovered: %v", featMounts)
	}
	glibcRoot := vfs.MakeVirtualDentry(coreSubs["glibc"], coreSubs["glibc"].Root())
	restoredStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(glibcRoot, "/bin/tool"), &vfs.StatOptions{})
	if err != nil || restoredStat.Ino != toolStat.Ino {
		t.Fatalf("restored mount /bin/tool ino=%d err=%v, want ino=%d", restoredStat.Ino, err, toolStat.Ino)
	}
}

func TestResourceBindMount(t *testing.T) {
	dataDir := t.TempDir()
	initSource := filepath.Join(mountspec.SourcePath(dataDir), mountspec.InitResourcePath)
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
		srcStat, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guestRoot, mountspec.MountPath+"/"+mountspec.InitResourcePath), &vfs.StatOptions{})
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
	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, testCoreResources(t), dataDir, rwBind)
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
	badRes := &erofsFileResources{images: map[string]string{mountspec.CoreImageName: badPath}}
	r, err := New(bootProbePlatform{}, spec, 1, nil, badRes, t.TempDir(), sources)
	if err == nil {
		r.Close()
		t.Fatal("expected boot error for corrupt EROFS image, got nil")
	}
}

func TestNonZeroOffsetResourceImage(t *testing.T) {
	if got := erofsMountData(assets.ImageSlice{FD: 7, Offset: 0x10000, Length: 32768}); got != "ifd=7,ioff=65536,isize=32768" {
		t.Fatalf("erofsMountData()=%q, want ifd=7,ioff=65536,isize=32768", got)
	}

	largeBody := bytes.Repeat([]byte("rosetta-nonzero-erofs-"), 2000) // 44000 bytes
	raw := buildTestEROFSBytes(t, func(t *testing.T, w *goerofs.Writer) {
		for _, dir := range []string{"/opt", "/opt/glibc", "/opt/glibc/bin", "/opt/init", "/opt/xta64"} {
			if err := w.Mkdir(dir, 0o555); err != nil {
				t.Fatalf("mkdir %s: %v", dir, err)
			}
		}
		writeEROFSFile(t, w, "/opt/glibc/bin/tool", "inline-ok", 0o555)
		writeEROFSFile(t, w, "/opt/glibc/bin/large", string(largeBody), 0o444)
		writeEROFSFile(t, w, "/opt/init/tini", "\x7fELF", 0o555)
		writeEROFSFile(t, w, "/opt/xta64/boot", "\x7fELF", 0o555)
	})
	const offset = int64(0x10000)
	wrappedPath := writePaddedEROFSFile(t, raw, offset, 0x4000)
	res := &erofsFileResources{
		slices: map[string]erofsFileSlice{
			mountspec.CoreImageName: {path: wrappedPath, offset: offset, length: int64(len(raw))},
		},
	}

	runtime := newBootProbeRuntime(t, bootProbePlatform{}, t.TempDir(), false, res, t.TempDir())
	defer runtime.Close()
	if err := runtime.Stage("nonzero-offset-probe", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}

	ctx := runtime.Kernel.SupervisorContext()
	vfsObj := runtime.Kernel.VFS()
	guest := runtime.rootMount.Root(ctx)
	defer guest.DecRef(ctx)

	gotInline, err := readGuestTextFile(ctx, vfsObj, runtime.RootCreds, guest, mountspec.OptMountPath+"/glibc/bin/tool")
	if err != nil || gotInline != "inline-ok" {
		t.Fatalf("inline file = %q err=%v", gotInline, err)
	}
	gotLarge, err := readGuestAllString(ctx, vfsObj, runtime.RootCreds, guest, mountspec.OptMountPath+"/glibc/bin/large")
	if err != nil || gotLarge != string(largeBody) {
		t.Fatalf("large file len=%d err=%v, want len=%d", len(gotLarge), err, len(largeBody))
	}
	assertGuestFileMappingBaseOffset(t, ctx, vfsObj, runtime.RootCreds, guest,
		mountspec.OptMountPath+"/glibc/bin/large", uint64(offset), largeBody[:1024])

	// Invalid ioff/isize mount options must close ifd instead of leaking it.
	for _, badOpt := range []string{"ioff=-1", "isize=bad"} {
		fd, err := unix.Open(wrappedPath, unix.O_RDONLY|unix.O_CLOEXEC, 0)
		if err != nil {
			t.Fatal(err)
		}
		_, err = vfsObj.MountDisconnected(ctx, runtime.RootCreds, "bad", "erofs", &vfs.MountOptions{
			ReadOnly: true,
			GetFilesystemOptions: vfs.GetFilesystemOptions{
				InternalMount: true,
				Data:          fmt.Sprintf("ifd=%d,%s", fd, badOpt),
			},
		})
		if err == nil {
			t.Fatalf("MountDisconnected(%s) unexpectedly succeeded", badOpt)
		}
		if _, ferr := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0); !errors.Is(ferr, unix.EBADF) {
			t.Fatalf("ifd %d leaked after %s (err=%v)", fd, badOpt, ferr)
		}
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

		for _, dirPath := range []string{
			mountspec.MountPath,
			mountspec.OptMountPath,
			mountspec.RunMountPath,
		} {
			st, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guest, dirPath), &vfs.StatOptions{})
			if err != nil || st.Mode != linux.ModeDirectory|0o555 {
				t.Fatalf("stat %s mode=%#o err=%v, want dir 0555", dirPath, st.Mode, err)
			}
			if err := vfsObj.MkdirAt(ctx, runtime.RootCreds, decorFSProbePath(guest, dirPath+"/should-fail"), &vfs.MkdirOptions{Mode: 0o755}); !linuxerr.Equals(linuxerr.EROFS, err) {
				t.Fatalf("mkdir under read-only %s err=%v, want EROFS", dirPath, err)
			}
		}
		assertReadOnlyEmptyResourceDir(t, ctx, vfsObj, runtime.RootCreds, guest, mountspec.RunMountPath)
		for _, absent := range []string{
			mountspec.PulseRunMount,
			mountspec.GraphicsRunMount,
			mountspec.XDGRuntimeMount,
			mountspec.OptMountPath + "/graphics",
			mountspec.OptMountPath + "/codec",
			mountspec.OptMountPath + "/audio",
		} {
			if _, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guest, absent), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
				t.Fatalf("unexpected entry %s err=%v, want ENOENT", absent, err)
			}
		}
	})

	hostSockDir := t.TempDir()
	bootProbePlatform{}.stageDecorFSRootWithDataDir(t, t.TempDir(), true, func(runtime *Runtime, _ string) {
		ctx := runtime.Kernel.SupervisorContext()
		vfsObj := runtime.Kernel.VFS()
		guest := runtime.rootMount.Root(ctx)
		defer guest.DecRef(ctx)

		st, err := vfsObj.StatAt(ctx, runtime.RootCreds, decorFSProbePath(guest, mountspec.RunMountPath), &vfs.StatOptions{})
		if err != nil || st.Mode != linux.ModeDirectory|0o555 {
			t.Fatalf("stat %s mode=%#o err=%v, want dir 0555", mountspec.RunMountPath, st.Mode, err)
		}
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
			Destination: mountspec.GraphicsRunMount,
			Type:        "bind",
			Source:      hostSockDir,
			Options:     []string{"bind", "ro"},
		},
		specs.Mount{
			Destination: mountspec.XDGRuntimeMount,
			Type:        "tmpfs",
			Source:      "tmpfs",
			Options:     []string{"nosuid", "nodev", "mode=0700"},
		},
	)
}
