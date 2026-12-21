package engine

import (
	"archive/tar"
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/engine/go/internal/layer"
	"github.com/containerd/containerd/v2/core/mount"
	cerrdefs "github.com/containerd/errdefs"
	"github.com/moby/buildkit/cache"
	"github.com/moby/buildkit/cache/contenthash"
	"github.com/moby/buildkit/cache/metadata"
	"github.com/moby/buildkit/session"
	"github.com/moby/buildkit/snapshot"
	"github.com/moby/sys/user"
	digest "github.com/opencontainers/go-digest"
	"github.com/tonistiigi/fsutil"
	fstypes "github.com/tonistiigi/fsutil/types"
)

type testImmutableRef struct {
	cache.ImmutableRef
	si           *metadata.StorageItem
	equalMutable cache.RefMetadata
	mounts       []mount.Mount
}

func newTestImmutableRef(t testing.TB, store *metadata.Store, id string, equalMutable cache.RefMetadata, mounts []mount.Mount) *testImmutableRef {
	t.Helper()
	si, _ := store.Get(id)
	if err := si.GetAndSetValue("init", func(_ *metadata.Value) (*metadata.Value, error) {
		return metadata.NewValue(true)
	}); err != nil {
		t.Fatalf("init metadata bucket %s: %v", id, err)
	}
	return &testImmutableRef{si: si, equalMutable: equalMutable, mounts: mounts}
}

func (r *testImmutableRef) ID() string { return r.si.ID() }

func (r *testImmutableRef) GetEqualMutable() (cache.RefMetadata, bool) {
	if r.equalMutable == nil {
		return nil, false
	}
	return r.equalMutable, true
}

func (r *testImmutableRef) GetExternal(k string) ([]byte, error) { return r.si.GetExternal(k) }
func (r *testImmutableRef) SetExternal(k string, dt []byte) error {
	return r.si.SetExternal(k, dt)
}

func (r *testImmutableRef) Mount(context.Context, bool, session.Group) (snapshot.Mountable, error) {
	return testStaticMountable(r.mounts), nil
}

type testStaticMountable []mount.Mount

func (m testStaticMountable) Mount() ([]mount.Mount, func() error, error) {
	return m, func() error { return nil }, nil
}

func (testStaticMountable) IdentityMapping() *user.IdentityMapping { return nil }

type testHashedFileInfo struct {
	os.FileInfo
	dgst digest.Digest
}

func (h testHashedFileInfo) Digest() digest.Digest { return h.dgst }

func makeHashedChangeInfo(t testing.TB, p string, mode os.FileMode, uid, gid uint32, body string) os.FileInfo {
	t.Helper()
	st := &fstypes.Stat{
		Path: p,
		Mode: uint32(mode),
		Uid:  uid,
		Gid:  gid,
		Size: int64(len(body)),
	}
	h, err := contenthash.NewFromStat(st)
	if err != nil {
		t.Fatalf("NewFromStat(%s): %v", p, err)
	}
	if mode.IsRegular() && len(body) > 0 {
		if _, err := io.WriteString(h, body); err != nil {
			t.Fatalf("WriteString(%s): %v", p, err)
		}
	}
	return testHashedFileInfo{
		FileInfo: &fsutil.StatInfo{Stat: st},
		dgst:     digest.NewDigest(digest.SHA256, h),
	}
}

func waitExternalKey(t testing.TB, ref cache.RefMetadata, key string) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		if dt, err := ref.GetExternal(key); err == nil && len(dt) > 0 {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for external metadata %q on %s", key, ref.ID())
}

func makeLayeredTestMounts(t testing.TB, host *decorfs.Host, dataDir string) []mount.Mount {
	t.Helper()
	lowerDir := filepath.Join(dataDir, "lower")
	upperDir := filepath.Join(dataDir, "upper")
	for _, d := range []string{lowerDir, upperDir} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("MkdirAll %s: %v", d, err)
		}
	}
	lowerTar := buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "app/a.txt", Typeflag: tar.TypeReg, Mode: 0o000, Uid: 10, Gid: 20, PAXRecords: map[string]string{"SCHILY.xattr.user.tag": "v1"}}, "alpha-data"},
		{tar.Header{Name: "app/gone.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "removed"},
		{tar.Header{Name: "app/ignored.log", Typeflag: tar.TypeReg, Mode: 0o644}, "log-v1"},
		{tar.Header{Name: "app/link", Typeflag: tar.TypeSymlink, Linkname: "a.txt"}, ""},
	})
	if err := layer.Apply(host, lowerDir, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}
	upperTar := buildTestLayerTar(t, []struct {
		hdr  tar.Header
		body string
	}{
		{tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "app/.wh.gone.txt", Typeflag: tar.TypeReg, Mode: 0o000}, ""},
		{tar.Header{Name: "app/b.txt", Typeflag: tar.TypeReg, Mode: 0o750, Uid: 30, Gid: 40}, "beta-data"},
	})
	if err := layer.Apply(host, upperDir, bytes.NewReader(upperTar)); err != nil {
		t.Fatalf("Apply upper: %v", err)
	}
	return []mount.Mount{{
		Type:    "overlay",
		Source:  "overlay",
		Options: []string{"lowerdir=" + lowerDir, "upperdir=" + upperDir},
	}}
}

func TestBuildkitFSContentHashBoltDBPersistence(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	store, err := metadata.NewStore(filepath.Join(dataDir, "metadata_v2.db"))
	if err != nil {
		t.Fatalf("metadata.NewStore: %v", err)
	}
	defer func() { _ = store.Close() }()

	bk := &buildkitFS{host: host}
	var opens atomic.Int32
	contenthash.SetMountOpener(func(mounts []mount.Mount) (contenthash.SnapshotFS, error) {
		opens.Add(1)
		return bk.OpenSnapshotFS(mounts)
	})
	defer contenthash.SetMountOpener(nil)

	mounts := makeLayeredTestMounts(t, host, dataDir)
	ref := newTestImmutableRef(t, store, "ref-persist-1", nil, mounts)
	defer contenthash.ClearCacheContext(ref)

	ctx := context.Background()
	d1, err := contenthash.Checksum(ctx, ref, "/app/a.txt", contenthash.ChecksumOpts{}, nil)
	if err != nil {
		t.Fatalf("cold Checksum(/app/a.txt): %v", err)
	}
	if opens.Load() != 1 {
		t.Fatalf("cold opens = %d, want 1", opens.Load())
	}

	wantHash, err := contenthash.NewFromStat(&fstypes.Stat{
		Path:   "/app/a.txt",
		Mode:   0o000,
		Uid:    10,
		Gid:    20,
		Size:   int64(len("alpha-data")),
		Xattrs: map[string][]byte{"user.tag": []byte("v1")},
	})
	if err != nil {
		t.Fatalf("NewFromStat: %v", err)
	}
	_, _ = io.WriteString(wantHash, "alpha-data")
	wantDigest := digest.NewDigest(digest.SHA256, wantHash)
	if d1 != wantDigest {
		t.Fatalf("Checksum(/app/a.txt) = %s, want V1 tarsum %s", d1, wantDigest)
	}

	waitExternalKey(t, ref, "buildkit.contenthash.v0")
	contenthash.ClearCacheContext(ref)

	d2, err := contenthash.Checksum(ctx, ref, "/app/a.txt", contenthash.ChecksumOpts{}, nil)
	if err != nil {
		t.Fatalf("warm BoltDB Checksum(/app/a.txt): %v", err)
	}
	if d2 != d1 {
		t.Fatalf("BoltDB reloaded digest = %s, want %s", d2, d1)
	}
	if opens.Load() != 1 {
		t.Fatalf("BoltDB reload opened snapshot %d times, want 1", opens.Load())
	}

	if _, err := contenthash.Checksum(ctx, ref, "/app/gone.txt", contenthash.ChecksumOpts{}, nil); err == nil {
		t.Fatalf("expected error for whiteout-deleted /app/gone.txt")
	}
}

func TestBuildkitFSContentHashHandleChangeInvalidation(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	store, err := metadata.NewStore(filepath.Join(dataDir, "metadata_v2.db"))
	if err != nil {
		t.Fatalf("metadata.NewStore: %v", err)
	}
	defer func() { _ = store.Close() }()

	bk := &buildkitFS{host: host}
	var opens atomic.Int32
	contenthash.SetMountOpener(func(mounts []mount.Mount) (contenthash.SnapshotFS, error) {
		opens.Add(1)
		return bk.OpenSnapshotFS(mounts)
	})
	defer contenthash.SetMountOpener(nil)

	mutable := newTestImmutableRef(t, store, "local-mutable-1", nil, nil)
	defer contenthash.ClearCacheContext(mutable)

	ctx := context.Background()
	cc, err := contenthash.GetCacheContext(ctx, mutable)
	if err != nil {
		t.Fatalf("GetCacheContext: %v", err)
	}
	if err := cc.HandleChange(fsutil.ChangeKindAdd, "src", makeHashedChangeInfo(t, "src", os.ModeDir|0o755, 0, 0, ""), nil); err != nil {
		t.Fatalf("HandleChange add dir: %v", err)
	}
	if err := cc.HandleChange(fsutil.ChangeKindAdd, "src/main.go", makeHashedChangeInfo(t, "src/main.go", 0o644, 501, 20, "v1"), nil); err != nil {
		t.Fatalf("HandleChange add file: %v", err)
	}
	if err := contenthash.SetCacheContext(ctx, mutable, cc); err != nil {
		t.Fatalf("SetCacheContext: %v", err)
	}

	snap1 := newTestImmutableRef(t, store, "local-immut-1", mutable, nil)
	d1, err := contenthash.Checksum(ctx, snap1, "/src", contenthash.ChecksumOpts{}, nil)
	if err != nil {
		t.Fatalf("Checksum snap1: %v", err)
	}
	if opens.Load() != 0 {
		t.Fatalf("HandleChange-populated local ref opened disk %d times, want 0", opens.Load())
	}

	cc2, err := contenthash.GetCacheContext(ctx, mutable)
	if err != nil {
		t.Fatalf("GetCacheContext 2: %v", err)
	}
	if err := cc2.HandleChange(fsutil.ChangeKindModify, "src/main.go", makeHashedChangeInfo(t, "src/main.go", 0o644, 501, 20, "v2"), nil); err != nil {
		t.Fatalf("HandleChange modify: %v", err)
	}
	if err := contenthash.SetCacheContext(ctx, mutable, cc2); err != nil {
		t.Fatalf("SetCacheContext 2: %v", err)
	}

	snap2 := newTestImmutableRef(t, store, "local-immut-2", mutable, nil)
	d2, err := contenthash.Checksum(ctx, snap2, "/src", contenthash.ChecksumOpts{}, nil)
	if err != nil {
		t.Fatalf("Checksum snap2: %v", err)
	}
	if d2 == d1 {
		t.Fatalf("Modify failed to invalidate directory checksum: %s == %s", d2, d1)
	}
	if opens.Load() != 0 {
		t.Fatalf("incremental local ref opened disk %d times, want 0", opens.Load())
	}

	cc3, err := contenthash.GetCacheContext(ctx, mutable)
	if err != nil {
		t.Fatalf("GetCacheContext 3: %v", err)
	}
	if err := cc3.HandleChange(fsutil.ChangeKindDelete, "src/main.go", nil, nil); err != nil {
		t.Fatalf("HandleChange delete: %v", err)
	}
	if err := contenthash.SetCacheContext(ctx, mutable, cc3); err != nil {
		t.Fatalf("SetCacheContext 3: %v", err)
	}
	d3, err := contenthash.Checksum(ctx, snap2, "/src", contenthash.ChecksumOpts{}, nil)
	if err != nil {
		t.Fatalf("Checksum after delete: %v", err)
	}
	if d3 == d2 {
		t.Fatalf("Delete failed to invalidate directory checksum: %s == %s", d3, d2)
	}
}

func TestBuildkitFSContentHashWildcardAndFilters(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	store, err := metadata.NewStore(filepath.Join(dataDir, "metadata_v2.db"))
	if err != nil {
		t.Fatalf("metadata.NewStore: %v", err)
	}
	defer func() { _ = store.Close() }()

	bk := &buildkitFS{host: host}
	contenthash.SetMountOpener(bk.OpenSnapshotFS)
	defer contenthash.SetMountOpener(nil)

	mounts := makeLayeredTestMounts(t, host, dataDir)
	ref := newTestImmutableRef(t, store, "ref-filter-1", nil, mounts)
	defer contenthash.ClearCacheContext(ref)

	ctx := context.Background()
	opts := contenthash.ChecksumOpts{
		ExcludePatterns: []string{"*.log"},
		RequiredPaths:   []string{"/app/a.txt"},
	}
	d1, err := contenthash.Checksum(ctx, ref, "/app", opts, nil)
	if err != nil {
		t.Fatalf("Checksum exclude: %v", err)
	}
	d2, err := contenthash.Checksum(ctx, ref, "/app", opts, nil)
	if err != nil || d2 != d1 {
		t.Fatalf("Checksum determinism: %s vs %s (err=%v)", d1, d2, err)
	}

	if _, err := contenthash.Checksum(ctx, ref, "/app", contenthash.ChecksumOpts{
		IncludePatterns: []string{"*.txt"},
		RequiredPaths:   []string{"/app/missing.txt"},
	}, nil); !errors.Is(err, cerrdefs.ErrNotFound) {
		t.Fatalf("missing RequiredPaths = %v, want ErrNotFound", err)
	}

	dw, err := contenthash.Checksum(ctx, ref, "/app/*.txt", contenthash.ChecksumOpts{Wildcard: true}, nil)
	if err != nil || dw == "" {
		t.Fatalf("Checksum wildcard = %s, err = %v", dw, err)
	}

	dTarget, err := contenthash.Checksum(ctx, ref, "/app/a.txt", contenthash.ChecksumOpts{}, nil)
	if err != nil {
		t.Fatalf("Checksum(/app/a.txt): %v", err)
	}
	dFollow, err := contenthash.Checksum(ctx, ref, "/app/link", contenthash.ChecksumOpts{FollowLinks: true}, nil)
	if err != nil || dFollow != dTarget {
		t.Fatalf("FollowLinks(/app/link) = %s, want %s (err=%v)", dFollow, dTarget, err)
	}
}

func BenchmarkContentHashColdVsWarm(b *testing.B) {
	dataDir := b.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		b.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	store, err := metadata.NewStore(filepath.Join(dataDir, "metadata_v2.db"))
	if err != nil {
		b.Fatalf("metadata.NewStore: %v", err)
	}
	defer func() { _ = store.Close() }()

	layerDir := filepath.Join(dataDir, "layer")
	if err := os.MkdirAll(layerDir, 0o755); err != nil {
		b.Fatalf("MkdirAll: %v", err)
	}
	entries := []struct {
		hdr  tar.Header
		body string
	}{{tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}, ""}}
	payload := string(bytes.Repeat([]byte("a"), 1024))
	for i := range 200 {
		entries = append(entries, struct {
			hdr  tar.Header
			body string
		}{tar.Header{Name: fmt.Sprintf("app/f%03d.dat", i), Typeflag: tar.TypeReg, Mode: 0o644}, payload})
	}
	if err := layer.Apply(host, layerDir, bytes.NewReader(buildTestLayerTar(b, entries))); err != nil {
		b.Fatalf("Apply: %v", err)
	}
	mounts := []mount.Mount{{Type: "bind", Source: layerDir}}

	bk := &buildkitFS{host: host}
	contenthash.SetMountOpener(bk.OpenSnapshotFS)
	defer contenthash.SetMountOpener(nil)
	ctx := context.Background()

	b.Run("cold", func(b *testing.B) {
		for i := 0; b.Loop(); i++ {
			ref := newTestImmutableRef(b, store, fmt.Sprintf("cold-%d", i), nil, mounts)
			if _, err := contenthash.Checksum(ctx, ref, "/app", contenthash.ChecksumOpts{}, nil); err != nil {
				b.Fatalf("Checksum cold: %v", err)
			}
			contenthash.ClearCacheContext(ref)
		}
	})

	warmRef := newTestImmutableRef(b, store, "warm-ref", nil, mounts)
	defer contenthash.ClearCacheContext(warmRef)
	if _, err := contenthash.Checksum(ctx, warmRef, "/app", contenthash.ChecksumOpts{}, nil); err != nil {
		b.Fatalf("prime warm: %v", err)
	}
	waitExternalKey(b, warmRef, "buildkit.contenthash.v0")

	b.Run("warm_lru", func(b *testing.B) {
		for b.Loop() {
			if _, err := contenthash.Checksum(ctx, warmRef, "/app", contenthash.ChecksumOpts{}, nil); err != nil {
				b.Fatalf("Checksum warm_lru: %v", err)
			}
		}
	})

	b.Run("warm_boltdb", func(b *testing.B) {
		for b.Loop() {
			contenthash.ClearCacheContext(warmRef)
			if _, err := contenthash.Checksum(ctx, warmRef, "/app", contenthash.ChecksumOpts{}, nil); err != nil {
				b.Fatalf("Checksum warm_boltdb: %v", err)
			}
		}
	})
}
