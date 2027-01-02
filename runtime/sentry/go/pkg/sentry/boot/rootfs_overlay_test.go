//go:build (linux || android) && arm64

package boot

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"testing"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type guestFS struct {
	t    *testing.T
	r    *Runtime
	root vfs.VirtualDentry
}

func (g *guestFS) path(name string) *vfs.PathOperation {
	return &vfs.PathOperation{Root: g.root, Start: g.root, Path: fspath.Parse(name)}
}

func (g *guestFS) read(name string) (string, error) {
	ctx := g.r.Kernel.SupervisorContext()
	file, err := g.r.Kernel.VFS().OpenAt(ctx, g.r.RootCreds, g.path(name), &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		return "", err
	}
	defer file.DecRef(ctx)
	buf := make([]byte, 64)
	n, err := file.PRead(ctx, usermem.BytesIOSequence(buf), 0, vfs.ReadOptions{})
	return string(buf[:n]), err
}

func (g *guestFS) write(name, content string) {
	g.t.Helper()
	ctx := g.r.Kernel.SupervisorContext()
	file, err := g.r.Kernel.VFS().OpenAt(ctx, g.r.RootCreds, g.path(name), &vfs.OpenOptions{Flags: linux.O_WRONLY | linux.O_TRUNC})
	if err != nil {
		g.t.Fatal(err)
	}
	defer file.DecRef(ctx)
	if _, err := file.PWrite(ctx, usermem.BytesIOSequence([]byte(content)), 0, vfs.WriteOptions{}); err != nil {
		g.t.Fatal(err)
	}
}

func (g *guestFS) list(name string) []string {
	g.t.Helper()
	ctx := g.r.Kernel.SupervisorContext()
	file, err := g.r.Kernel.VFS().OpenAt(ctx, g.r.RootCreds, g.path(name), &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
	if err != nil {
		g.t.Fatal(err)
	}
	defer file.DecRef(ctx)
	var names []string
	if err := file.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(d vfs.Dirent) error {
		if d.Name != "." && d.Name != ".." {
			names = append(names, d.Name)
		}
		return nil
	})); err != nil {
		g.t.Fatal(err)
	}
	slices.Sort(names)
	return names
}

func writeLayer(t *testing.T, files map[string]string) string {
	t.Helper()
	dir := t.TempDir()
	for name, content := range files {
		path := filepath.Join(dir, name)
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	return dir
}

func hostExists(t *testing.T, path string) bool {
	t.Helper()
	_, err := os.Lstat(path)
	if err != nil && !os.IsNotExist(err) {
		t.Fatal(err)
	}
	return err == nil
}

// TestStageOverlayRootfs assembles a containerd overlay rootfs and checks the
// guest view and the OCI layer format written to the upper layer.
func TestStageOverlayRootfs(t *testing.T) {
	bottom := writeLayer(t, map[string]string{
		"etc/a": "a1", "etc/b": "b1", "etc/keep": "k1", "dir/x": "x", "dir/y": "y1", "opq/y": "y",
	})
	top := writeLayer(t, map[string]string{
		"etc/a": "a2", "etc/.wh.b": "", "opq/z": "z",
	})
	// Non-regular .wh.<name> (directory) must NOT white out lower etc/keep.
	if err := os.MkdirAll(filepath.Join(top, "etc/.wh.keep"), 0o755); err != nil {
		t.Fatal(err)
	}
	upper := t.TempDir()
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/work/sub", Args: []string{"/bin/true"}},
		Root:    &specs.Root{Path: "/unused"},
	}
	rootfs := &hostedpb.Rootfs{Mounts: []*hostedpb.Mount{{
		Type: "overlay", Source: "overlay",
		Options: []string{"index=off", "workdir=" + t.TempDir(), "upperdir=" + upper, "lowerdir=" + top + ":" + bottom},
	}}}
	sources, err := SourcesForSpec(spec, rootfs)
	if err != nil {
		t.Fatal(err)
	}
	runtime, err := New(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), sources)
	if err != nil {
		t.Fatal(err)
	}
	defer runtime.Close()
	vfsObj := runtime.Kernel.VFS()
	// The differ stores opaque directories as the overlay xattr in decorfs.
	opaque := &vfs.SetXattrOptions{Name: linux.XATTR_TRUSTED_PREFIX + "overlay.opaque", Value: "y"}
	topMount := layerMount(t, runtime, top)
	topRoot := vfs.MakeVirtualDentry(topMount, topMount.Root())
	err = vfsObj.SetXattrAt(runtime.Kernel.SupervisorContext(), runtime.RootCreds,
		&vfs.PathOperation{Root: topRoot, Start: topRoot, Path: fspath.Parse("opq")}, opaque)
	topMount.DecRef(runtime.Kernel.SupervisorContext())
	if err != nil {
		t.Fatal(err)
	}
	if err := runtime.Stage("overlay", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	// Name removal resolves the mount namespace from the context.
	ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
	g := &guestFS{t: t, r: runtime, root: runtime.rootMount.Root(ctx)}
	defer g.root.DecRef(ctx)

	if content, err := g.read("/etc/a"); err != nil || content != "a2" {
		t.Fatalf("upper lower layer wins: %q %v", content, err)
	}
	if _, err := g.read("/etc/b"); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("whiteout in a lower layer: %v", err)
	}
	// Negative lookups across stacked decorfs lowers return ENOENT while
	// whited-out /etc/b stays hidden and /etc/a remains readable.
	for i := 0; i < 6; i++ {
		if _, err := g.read(fmt.Sprintf("/etc/missing-%d", i)); !linuxerr.Equals(linuxerr.ENOENT, err) {
			t.Fatalf("negative lookup %d: %v", i, err)
		}
	}
	if _, err := g.read("/etc/b"); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("whiteout after negative lookups: %v", err)
	}
	if content, err := g.read("/etc/keep"); err != nil || content != "k1" {
		t.Fatalf("non-regular .wh.keep hid lower /etc/keep: (%q, %v)", content, err)
	}
	if names := g.list("/etc"); !slices.Equal(names, []string{"a", "keep"}) {
		t.Fatalf("readdir shows a whited-out or .wh. entry: %v", names)
	}
	if names := g.list("/opq"); !slices.Equal(names, []string{"z"}) {
		t.Fatalf("opaque directory merged lower entries: %v", names)
	}
	if !hostExists(t, filepath.Join(upper, "work/sub")) {
		t.Fatal("working directory was not created in the upper layer")
	}

	g.write("/etc/a", "a3")
	if data, err := os.ReadFile(filepath.Join(upper, "etc/a")); err != nil || string(data) != "a3" {
		t.Fatalf("copy-up: %q %v", data, err)
	}
	if data, _ := os.ReadFile(filepath.Join(top, "etc/a")); string(data) != "a2" {
		t.Fatalf("lower layer modified: %q", data)
	}
	if err := vfsObj.UnlinkAt(ctx, runtime.RootCreds, g.path("/dir/x")); err != nil {
		t.Fatal(err)
	}
	if !hostExists(t, filepath.Join(upper, "dir/.wh.x")) || hostExists(t, filepath.Join(upper, "dir/x")) {
		t.Fatal("unlink of a lower file did not write .wh.x")
	}
	if err := vfsObj.RenameAt(ctx, runtime.RootCreds, g.path("/etc/a"), g.path("/dir/x"), &vfs.RenameOptions{}); err != nil {
		t.Fatal(err)
	}
	if !hostExists(t, filepath.Join(upper, "dir/x")) || hostExists(t, filepath.Join(upper, "dir/.wh.x")) {
		t.Fatal("rename over a whiteout left .wh.x")
	}
	// Rename a merged directory containing an upper whiteout, drain the overlay
	// dentry cache so it reloads as pure-upper (opaque), then recreate the
	// whited-out name and verify the leftover upper .wh.y is removed.
	if err := vfsObj.UnlinkAt(ctx, runtime.RootCreds, g.path("/dir/y")); err != nil {
		t.Fatal(err)
	}
	if err := vfsObj.RenameAt(ctx, runtime.RootCreds, g.path("/dir"), g.path("/dir-moved"), &vfs.RenameOptions{}); err != nil {
		t.Fatal(err)
	}
	if err := g.root.Mount().Filesystem().Impl().DrainDentryCache(ctx); err != nil {
		t.Fatalf("DrainDentryCache: %v", err)
	}
	recreated, err := vfsObj.OpenAt(ctx, runtime.RootCreds, g.path("/dir-moved/y"), &vfs.OpenOptions{
		Flags: linux.O_CREAT | linux.O_EXCL | linux.O_WRONLY, Mode: 0o644,
	})
	if err != nil {
		t.Fatalf("recreate whited-out file in renamed opaque dir: %v", err)
	}
	recreated.DecRef(ctx)
	if !hostExists(t, filepath.Join(upper, "dir-moved/y")) || hostExists(t, filepath.Join(upper, "dir-moved/.wh.y")) {
		t.Fatal("recreating file in renamed opaque dir left stale .wh.y")
	}
	if _, err := vfsObj.OpenAt(ctx, runtime.RootCreds, g.path("/.wh.new"), &vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_WRONLY, Mode: 0o644}); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("created a reserved .wh. name: %v", err)
	}
	if err := vfsObj.UnlinkAt(ctx, runtime.RootCreds, g.path("/opq/z")); err != nil {
		t.Fatal(err)
	}
	if err := vfsObj.RmdirAt(ctx, runtime.RootCreds, g.path("/opq")); err != nil {
		t.Fatal(err)
	}
	if err := vfsObj.MkdirAt(ctx, runtime.RootCreds, g.path("/opq"), &vfs.MkdirOptions{Mode: 0o755}); err != nil {
		t.Fatal(err)
	}
	if names := g.list("/opq"); len(names) != 0 {
		t.Fatalf("recreated directory shows lower entries: %v", names)
	}
	// The overlay creates upper files with its own credentials and only the
	// caller's fsuid and fsgid; a sticky /tmp lets only that owner remove them.
	if err := vfsObj.MkdirAt(ctx, runtime.RootCreds, g.path("/tmp"), &vfs.MkdirOptions{Mode: 0o1777}); err != nil {
		t.Fatal(err)
	}
	nobody := auth.NewUserCredentials(65534, 65534, nil, nil, runtime.UserNS)
	created, err := vfsObj.OpenAt(ctx, nobody, g.path("/tmp/file"), &vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_EXCL | linux.O_WRONLY, Mode: 0o644})
	if err != nil {
		t.Fatal(err)
	}
	created.DecRef(ctx)
	if err := vfsObj.MkdirAt(ctx, nobody, g.path("/tmp/dir"), &vfs.MkdirOptions{Mode: 0o755}); err != nil {
		t.Fatal(err)
	}
	if err := vfsObj.SymlinkAt(ctx, nobody, g.path("/tmp/link"), "file"); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"/tmp/file", "/tmp/dir", "/tmp/link"} {
		stat, err := vfsObj.StatAt(ctx, nobody, g.path(name), &vfs.StatOptions{Mask: linux.STATX_UID | linux.STATX_GID})
		if err != nil || stat.UID != 65534 || stat.GID != 65534 {
			t.Fatalf("%s created by 65534:65534: %+v %v", name, stat, err)
		}
	}
	upperMount := layerMount(t, runtime, upper)
	defer upperMount.DecRef(ctx)
	upperRoot := vfs.MakeVirtualDentry(upperMount, upperMount.Root())
	value, err := vfsObj.GetXattrAt(ctx, runtime.RootCreds,
		&vfs.PathOperation{Root: upperRoot, Start: upperRoot, Path: fspath.Parse("opq")},
		&vfs.GetXattrOptions{Name: opaque.Name, Size: 1})
	if err != nil || value != "y" {
		t.Fatalf("directory created over a whiteout is not opaque in the upper layer: %q %v", value, err)
	}
}

// layerMount mounts one layer directory alone through decorfs, as the differ
// sees it.
func layerMount(t *testing.T, r *Runtime, dir string) *vfs.Mount {
	t.Helper()
	source, err := r.decorfs.PrepareMount(decorfs.MountOptions{Source: dir, RequireDirectory: true})
	if err != nil {
		t.Fatal(err)
	}
	mount, err := r.mountDecorFS(source, false)
	if err != nil {
		source.Close()
		t.Fatal(err)
	}
	return mount
}

func readTranslatedPrefix(t *testing.T, ctx context.Context, mappable memmap.Mappable, length int) (memmap.File, string) {
	t.Helper()
	r := memmap.MappableRange{Start: 0, End: 4096}
	translations, err := mappable.Translate(ctx, r, r, hostarch.Read)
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
	return mappedFile, string(mapping[:length])
}

func mapOverlayFile(t *testing.T, ctx context.Context, g *guestFS, name string, ar hostarch.AddrRange) (memmap.Mappable, func()) {
	t.Helper()
	file, err := g.r.Kernel.VFS().OpenAt(ctx, g.r.RootCreds, g.path(name), &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatal(err)
	}
	opts := memmap.MMapOpts{Length: uint64(ar.Length()), MaxPerms: hostarch.ReadExecute, Perms: hostarch.ReadExecute, Private: true}
	if err := file.ConfigureMMap(ctx, &opts); err != nil {
		file.DecRef(ctx)
		t.Fatal(err)
	}
	space := &decorFSProbeMappingSpace{}
	if err := opts.Mappable.AddMapping(ctx, space, ar, 0, false); err != nil {
		opts.MappingIdentity.DecRef(ctx)
		file.DecRef(ctx)
		t.Fatal(err)
	}
	return opts.Mappable, func() {
		opts.Mappable.RemoveMapping(ctx, space, ar, 0, false)
		opts.MappingIdentity.DecRef(ctx)
		file.DecRef(ctx)
	}
}

// TestCopyUpMappedLowerFile verifies that copying up a memory-mapped lower
// regular file (such as ld-linux during dpkg backup linking or chmod) opens the
// upper decorfs file read-write so ConfigureMMap switches the mapping instead
// of failing with ENODEV.
func TestCopyUpMappedLowerFile(t *testing.T) {
	const ldData = "ld-linux-payload"
	const libcData = "libc-payload"
	lower := writeLayer(t, map[string]string{
		"lib/ld.so":   ldData,
		"lib/libc.so": libcData,
	})
	if err := os.Chmod(filepath.Join(lower, "lib/ld.so"), 0o555); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(filepath.Join(lower, "lib/libc.so"), 0o444); err != nil {
		t.Fatal(err)
	}
	upper := t.TempDir()
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/", Args: []string{"/bin/true"}},
		Root:    &specs.Root{Path: "/unused"},
	}
	rootfs := &hostedpb.Rootfs{Mounts: []*hostedpb.Mount{{
		Type: "overlay", Source: "overlay",
		Options: []string{"index=off", "workdir=" + t.TempDir(), "upperdir=" + upper, "lowerdir=" + lower},
	}}}
	sources, err := SourcesForSpec(spec, rootfs)
	if err != nil {
		t.Fatal(err)
	}
	runtime, err := New(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), sources)
	if err != nil {
		t.Fatal(err)
	}
	defer runtime.Close()
	if err := runtime.Stage("overlay-mmap-copyup", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	ctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
	g := &guestFS{t: t, r: runtime, root: runtime.rootMount.Root(ctx)}
	defer g.root.DecRef(ctx)
	vfsObj := runtime.Kernel.VFS()

	ldMap, cleanupLD := mapOverlayFile(t, ctx, g, "/lib/ld.so", hostarch.AddrRange{Start: 0x1000, End: 0x2000})
	defer cleanupLD()
	lowerLDFile, got := readTranslatedPrefix(t, ctx, ldMap, len(ldData))
	if got != ldData {
		t.Fatalf("lower ld.so data: %q", got)
	}
	if err := vfsObj.LinkAt(ctx, runtime.RootCreds, g.path("/lib/ld.so"), g.path("/lib/ld.so.dpkg-tmp")); err != nil {
		t.Fatalf("LinkAt mapped lower file failed: %v", err)
	}
	if content, err := g.read("/lib/ld.so.dpkg-tmp"); err != nil || content != ldData {
		t.Fatalf("linked backup content: %q %v", content, err)
	}
	upperLDFile, got := readTranslatedPrefix(t, ctx, ldMap, len(ldData))
	if got != ldData {
		t.Fatalf("upper ld.so data after copy-up: %q", got)
	}
	if upperLDFile == lowerLDFile {
		t.Fatal("overlay mapping did not switch from lower file to upper file on copy-up")
	}

	libcMap, cleanupLibc := mapOverlayFile(t, ctx, g, "/lib/libc.so", hostarch.AddrRange{Start: 0x3000, End: 0x4000})
	defer cleanupLibc()
	lowerLibcFile, got := readTranslatedPrefix(t, ctx, libcMap, len(libcData))
	if got != libcData {
		t.Fatalf("lower libc.so data: %q", got)
	}
	if err := vfsObj.SetStatAt(ctx, runtime.RootCreds, g.path("/lib/libc.so"), &vfs.SetStatOptions{
		Stat: linux.Statx{Mask: linux.STATX_MODE, Mode: 0o644},
	}); err != nil {
		t.Fatalf("SetStatAt mapped lower file failed: %v", err)
	}
	upperLibcFile, got := readTranslatedPrefix(t, ctx, libcMap, len(libcData))
	if got != libcData {
		t.Fatalf("upper libc.so data after chmod copy-up: %q", got)
	}
	if upperLibcFile == lowerLibcFile {
		t.Fatal("overlay mapping did not switch to upper file on chmod copy-up")
	}
}
