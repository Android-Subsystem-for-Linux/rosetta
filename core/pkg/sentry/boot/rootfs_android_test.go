//go:build android && arm64

package boot

import (
	"os"
	"path/filepath"
	"slices"
	"testing"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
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
	file, err := g.r.Kernel.VFS().OpenAt(ctx, g.r.SetupCreds, g.path(name), &vfs.OpenOptions{Flags: linux.O_RDONLY})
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
	file, err := g.r.Kernel.VFS().OpenAt(ctx, g.r.SetupCreds, g.path(name), &vfs.OpenOptions{Flags: linux.O_WRONLY | linux.O_TRUNC})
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
	file, err := g.r.Kernel.VFS().OpenAt(ctx, g.r.SetupCreds, g.path(name), &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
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
		"etc/a": "a1", "etc/b": "b1", "dir/x": "x", "opq/y": "y",
	})
	top := writeLayer(t, map[string]string{
		"etc/a": "a2", "etc/.wh.b": "", "opq/z": "z",
	})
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
	runtime, err := New(bootProbePlatform{}, spec, 1, nil, assets.New(nil), t.TempDir(), sources)
	if err != nil {
		t.Fatal(err)
	}
	defer runtime.Close()
	vfsObj := runtime.Kernel.VFS()
	// The differ stores opaque directories as the overlay xattr in decorfs.
	opaque := &vfs.SetXattrOptions{Name: linux.XATTR_TRUSTED_PREFIX + "overlay.opaque", Value: "y"}
	topMount := layerMount(t, runtime, top)
	topRoot := vfs.MakeVirtualDentry(topMount, topMount.Root())
	err = vfsObj.SetXattrAt(runtime.Kernel.SupervisorContext(), runtime.SetupCreds,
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
	if names := g.list("/etc"); !slices.Equal(names, []string{"a"}) {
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
	if err := vfsObj.UnlinkAt(ctx, runtime.SetupCreds, g.path("/dir/x")); err != nil {
		t.Fatal(err)
	}
	if !hostExists(t, filepath.Join(upper, "dir/.wh.x")) || hostExists(t, filepath.Join(upper, "dir/x")) {
		t.Fatal("unlink of a lower file did not write .wh.x")
	}
	if err := vfsObj.RenameAt(ctx, runtime.SetupCreds, g.path("/etc/a"), g.path("/dir/x"), &vfs.RenameOptions{}); err != nil {
		t.Fatal(err)
	}
	if !hostExists(t, filepath.Join(upper, "dir/x")) || hostExists(t, filepath.Join(upper, "dir/.wh.x")) {
		t.Fatal("rename over a whiteout left .wh.x")
	}
	if _, err := vfsObj.OpenAt(ctx, runtime.SetupCreds, g.path("/.wh.new"), &vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_WRONLY, Mode: 0o644}); !linuxerr.Equals(linuxerr.EINVAL, err) {
		t.Fatalf("created a reserved .wh. name: %v", err)
	}
	if err := vfsObj.UnlinkAt(ctx, runtime.SetupCreds, g.path("/opq/z")); err != nil {
		t.Fatal(err)
	}
	if err := vfsObj.RmdirAt(ctx, runtime.SetupCreds, g.path("/opq")); err != nil {
		t.Fatal(err)
	}
	if err := vfsObj.MkdirAt(ctx, runtime.SetupCreds, g.path("/opq"), &vfs.MkdirOptions{Mode: 0o755}); err != nil {
		t.Fatal(err)
	}
	if names := g.list("/opq"); len(names) != 0 {
		t.Fatalf("recreated directory shows lower entries: %v", names)
	}
	// The overlay creates upper files with its own credentials and only the
	// caller's fsuid and fsgid; a sticky /tmp lets only that owner remove them.
	if err := vfsObj.MkdirAt(ctx, runtime.SetupCreds, g.path("/tmp"), &vfs.MkdirOptions{Mode: 0o1777}); err != nil {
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
	value, err := vfsObj.GetXattrAt(ctx, runtime.SetupCreds,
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
