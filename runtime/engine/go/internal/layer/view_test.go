package layer

import (
	"archive/tar"
	"bytes"
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/containerd/errdefs"
	"github.com/moby/go-archive"
	"golang.org/x/sys/unix"
)

type tarEntry struct {
	hdr  tar.Header
	body string
}

func buildTar(t testing.TB, entries []tarEntry) []byte {
	t.Helper()
	var buf bytes.Buffer
	tw := tar.NewWriter(&buf)
	now := time.Date(2025, 5, 6, 7, 8, 9, 0, time.UTC)
	for _, e := range entries {
		hdr := e.hdr
		if hdr.ModTime.IsZero() {
			hdr.ModTime = now
		}
		if hdr.AccessTime.IsZero() {
			hdr.AccessTime = now
		}
		hdr.Format = tar.FormatPAX
		if hdr.Typeflag == tar.TypeReg {
			hdr.Size = int64(len(e.body))
		}
		if err := tw.WriteHeader(&hdr); err != nil {
			t.Fatalf("WriteHeader %s: %v", hdr.Name, err)
		}
		if e.body != "" {
			if _, err := tw.Write([]byte(e.body)); err != nil {
				t.Fatalf("Write %s: %v", hdr.Name, err)
			}
		}
	}
	if err := tw.Close(); err != nil {
		t.Fatalf("tw.Close: %v", err)
	}
	return buf.Bytes()
}

func readTarMap(t *testing.T, data []byte) (map[string]*tar.Header, map[string]string) {
	t.Helper()
	tr := tar.NewReader(bytes.NewReader(data))
	hdrs := make(map[string]*tar.Header)
	bodies := make(map[string]string)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			t.Fatalf("tr.Next: %v", err)
		}
		h := *hdr
		hdrs[hdr.Name] = &h
		if hdr.Typeflag == tar.TypeReg {
			b, err := io.ReadAll(tr)
			if err != nil {
				t.Fatalf("ReadAll %s: %v", hdr.Name, err)
			}
			bodies[hdr.Name] = string(b)
		}
	}
	return hdrs, bodies
}

func TestViewOverlayReadExportChangesAndCopyDir(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	lowerDir := filepath.Join(dataDir, "lower")
	upperDir := filepath.Join(dataDir, "upper")
	volDir := filepath.Join(dataDir, "vol")
	for _, d := range []string{lowerDir, upperDir, volDir} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("MkdirAll %s: %v", d, err)
		}
	}

	lowerTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "etc/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "etc/passwd", Typeflag: tar.TypeReg, Mode: 0o644}, "root:x:0:0::/root:/bin/sh\nnobody:x:65534:65534::/:/sbin/nologin\n"},
		{tar.Header{Name: "etc/motd", Typeflag: tar.TypeReg, Mode: 0o644}, "welcome\n"},
		{tar.Header{Name: "etc/link-passwd", Typeflag: tar.TypeSymlink, Linkname: "../../../etc/passwd"}, ""},
		{tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "app/old.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "old"},
		{tar.Header{Name: "app/keep.txt", Typeflag: tar.TypeReg, Mode: 0o640, Uid: 100, Gid: 200}, "lower-keep"},
	})
	if err := Apply(host, lowerDir, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}

	upperTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "etc/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "etc/.wh.motd", Typeflag: tar.TypeReg, Mode: 0}, ""},
		{tar.Header{Name: "etc/added.txt", Typeflag: tar.TypeReg, Mode: 0o600, Uid: 50, Gid: 60}, "upper-added"},
		{tar.Header{Name: "app/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "app/.wh..wh..opq", Typeflag: tar.TypeReg, Mode: 0}, ""},
		{tar.Header{Name: "app/fresh.txt", Typeflag: tar.TypeReg, Mode: 0o644, Uid: 77, Gid: 88}, "fresh"},
	})
	if err := Apply(host, upperDir, bytes.NewReader(upperTar)); err != nil {
		t.Fatalf("Apply upper: %v", err)
	}

	view, err := OpenView(host, []string{upperDir, lowerDir}, true, nil)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer view.Close()

	// ReadFile follows clamped symlinks into lower layers.
	gotPasswd, err := view.ReadFile("/etc/link-passwd")
	if err != nil || !bytes.Contains(gotPasswd, []byte("nobody:x:65534")) {
		t.Fatalf("ReadFile symlink = (%q, %v)", gotPasswd, err)
	}
	// Whiteout hides lower file.
	if _, err := view.ReadFile("/etc/motd"); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("ReadFile whited-out = %v, want ErrNotExist", err)
	}
	// Opaque dir hides lower siblings.
	if _, err := view.ReadFile("/app/old.txt"); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("ReadFile opaque-hidden = %v, want ErrNotExist", err)
	}
	if got, err := view.ReadFile("/app/fresh.txt"); err != nil || string(got) != "fresh" {
		t.Fatalf("ReadFile fresh = (%q, %v)", got, err)
	}

	// ExportRootfs omits whiteout files and opaque xattrs while merging layers.
	var exported bytes.Buffer
	if err := view.ExportRootfs(&exported); err != nil {
		t.Fatalf("ExportRootfs: %v", err)
	}
	hdrs, bodies := readTarMap(t, exported.Bytes())
	if _, ok := hdrs["etc/.wh.motd"]; ok {
		t.Fatalf("whiteout leaked into ExportRootfs")
	}
	if _, ok := hdrs["etc/motd"]; ok {
		t.Fatalf("whited-out file leaked into ExportRootfs")
	}
	if _, ok := hdrs["app/old.txt"]; ok {
		t.Fatalf("opaque-hidden file leaked into ExportRootfs")
	}
	if bodies["etc/added.txt"] != "upper-added" || hdrs["etc/added.txt"].Uid != 50 || hdrs["etc/added.txt"].Gid != 60 {
		t.Fatalf("unexpected etc/added.txt: hdr=%+v body=%q", hdrs["etc/added.txt"], bodies["etc/added.txt"])
	}
	if bodies["app/fresh.txt"] != "fresh" || hdrs["app/"].PAXRecords[xattrRecord+OpaqueXattr] != "" {
		t.Fatalf("unexpected app/: hdr=%+v", hdrs["app/"])
	}

	// Changes reports Add/Modify/Delete accurately.
	changes, err := view.Changes()
	if err != nil {
		t.Fatalf("Changes: %v", err)
	}
	wantChanges := []archive.Change{
		{Path: "/app", Kind: archive.ChangeModify},
		{Path: "/app/fresh.txt", Kind: archive.ChangeAdd},
		{Path: "/app/keep.txt", Kind: archive.ChangeDelete},
		{Path: "/app/old.txt", Kind: archive.ChangeDelete},
		{Path: "/etc", Kind: archive.ChangeModify},
		{Path: "/etc/added.txt", Kind: archive.ChangeAdd},
		{Path: "/etc/motd", Kind: archive.ChangeDelete},
	}
	if !slices.Equal(changes, wantChanges) {
		t.Fatalf("Changes = %+v, want %+v", changes, wantChanges)
	}

	// CopyDir populates an empty volume directory preserving virtual owner.
	if err := view.CopyDir("/app", volDir); err != nil {
		t.Fatalf("CopyDir: %v", err)
	}
	volView, err := OpenView(host, []string{volDir}, false, nil)
	if err != nil {
		t.Fatalf("OpenView vol: %v", err)
	}
	defer volView.Close()
	if got, err := volView.ReadFile("/fresh.txt"); err != nil || string(got) != "fresh" {
		t.Fatalf("copied volume fresh.txt = (%q, %v)", got, err)
	}
}

func TestViewArchiveAndExtractWithMountsAndOverwriteRules(t *testing.T) {
	dataDir := t.TempDir()
	host, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	defer func() { _ = host.Close() }()

	lowerDir := filepath.Join(dataDir, "lower")
	upperDir := filepath.Join(dataDir, "upper")
	rwVol := filepath.Join(dataDir, "rw-vol")
	roVol := filepath.Join(dataDir, "ro-vol")
	for _, d := range []string{lowerDir, upperDir, rwVol, roVol} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("MkdirAll %s: %v", d, err)
		}
	}
	if err := os.WriteFile(filepath.Join(roVol, "ro.txt"), []byte("readonly"), 0o644); err != nil {
		t.Fatalf("WriteFile ro.txt: %v", err)
	}

	lowerTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "sub/", Typeflag: tar.TypeDir, Mode: 0o750, Uid: 10, Gid: 20}, ""},
		{tar.Header{Name: "sub/base.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "base"},
		{tar.Header{Name: "sub/broken", Typeflag: tar.TypeSymlink, Linkname: "../missing/target"}, ""},
	})
	if err := Apply(host, lowerDir, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}

	mounts := []Mount{
		{Destination: "/data", Source: rwVol, ReadOnly: false},
		{Destination: "/ro", Source: roVol, ReadOnly: true},
	}
	view, err := OpenView(host, []string{upperDir, lowerDir}, true, mounts)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer view.Close()

	// Stat resolves broken symlink LinkTarget inside container root.
	st, err := view.Stat("/sub/broken")
	if err != nil {
		t.Fatalf("Stat broken symlink: %v", err)
	}
	if st.Mode&os.ModeSymlink == 0 || st.LinkTarget != "/missing/target" {
		t.Fatalf("broken symlink stat = %+v", st)
	}

	// Extract into lower-only dir copies up parent and applies ChownUID/GID.
	uid, gid := 1000, 1001
	inTar := buildTar(t, []tarEntry{
		{tar.Header{Name: "copied.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "from-host"},
	})
	if err := view.ExtractToDir("/sub", false, ExtractOptions{ChownUID: &uid, ChownGID: &gid}, bytes.NewReader(inTar)); err != nil {
		t.Fatalf("ExtractToDir /sub: %v", err)
	}

	// ArchivePath on "/sub" includes "sub/" prefix and both lower & upper files.
	var archBuf bytes.Buffer
	if err := view.ArchivePath("/sub", &archBuf); err != nil {
		t.Fatalf("ArchivePath /sub: %v", err)
	}
	hdrs, bodies := readTarMap(t, archBuf.Bytes())
	if bodies["sub/base.txt"] != "base" || bodies["sub/copied.txt"] != "from-host" {
		t.Fatalf("unexpected /sub archive bodies: %v", bodies)
	}
	if hdrs["sub/copied.txt"].Uid != 1000 || hdrs["sub/copied.txt"].Gid != 1001 {
		t.Fatalf("chown not applied: %+v", hdrs["sub/copied.txt"])
	}

	// Extract into writable mount reaches host mount dir.
	if err := view.ExtractToDir("/data", true /* readonlyRootfs */, ExtractOptions{}, bytes.NewReader(inTar)); err != nil {
		t.Fatalf("ExtractToDir writable mount on ro rootfs: %v", err)
	}
	if got, err := os.ReadFile(filepath.Join(rwVol, "copied.txt")); err != nil || string(got) != "from-host" {
		t.Fatalf("rw mount file = (%q, %v)", got, err)
	}

	// Read-only mount and read-only rootfs reject extraction with ErrInvalidArgument.
	if err := view.ExtractToDir("/ro", false, ExtractOptions{}, bytes.NewReader(inTar)); !errors.Is(err, errdefs.ErrInvalidArgument) {
		t.Fatalf("ExtractToDir /ro = %v, want ErrInvalidArgument", err)
	}
	if err := view.ExtractToDir("/sub", true, ExtractOptions{}, bytes.NewReader(inTar)); !errors.Is(err, errdefs.ErrInvalidArgument) {
		t.Fatalf("ExtractToDir ro rootfs = %v, want ErrInvalidArgument", err)
	}

	// Replacing a directory with a file fails unless AllowOverwriteDirWithFile is set.
	dirAsFile := buildTar(t, []tarEntry{
		{tar.Header{Name: "sub", Typeflag: tar.TypeReg, Mode: 0o644}, "now-a-file"},
	})
	if err := view.ExtractToDir("/", false, ExtractOptions{AllowOverwriteDirWithFile: false}, bytes.NewReader(dirAsFile)); !errors.Is(err, errdefs.ErrInvalidArgument) {
		t.Fatalf("overwrite dir with file (disallowed) = %v, want ErrInvalidArgument", err)
	}
	if err := view.ExtractToDir("/", false, ExtractOptions{AllowOverwriteDirWithFile: true}, bytes.NewReader(dirAsFile)); err != nil {
		t.Fatalf("overwrite dir with file (allowed): %v", err)
	}
	if got, err := view.ReadFile("/sub"); err != nil || string(got) != "now-a-file" {
		t.Fatalf("overwritten /sub = (%q, %v)", got, err)
	}
}

func TestViewReadDirEntriesAndResolveEdgeCases(t *testing.T) {
	host, dataDir := openTestHost(t)
	dirs := makeLayerDirs(t, dataDir, "l2", "l1", "l0", "mnt", "nested")
	l2, l1, l0, mntDir, nestedDir := dirs[0], dirs[1], dirs[2], dirs[3], dirs[4]

	if err := os.WriteFile(filepath.Join(mntDir, "m.txt"), []byte("mnt"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(nestedDir, "n.txt"), []byte("nested"), 0o644); err != nil {
		t.Fatal(err)
	}

	if err := Apply(host, l2, bytes.NewReader(buildTar(t, []tarEntry{
		{tar.Header{Name: "d/sub/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/base.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "base"},
		{tar.Header{Name: "d/sub/shadow_dir/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/shadow_dir/deep.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "deep"},
		{tar.Header{Name: "d/sub/shadow_file", Typeflag: tar.TypeReg, Mode: 0o644}, "file"},
		{tar.Header{Name: "d/sub/wh.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "wh"},
	}))); err != nil {
		t.Fatal(err)
	}
	if err := Apply(host, l1, bytes.NewReader(buildTar(t, []tarEntry{
		{tar.Header{Name: "d/sub/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/shadow_dir", Typeflag: tar.TypeReg, Mode: 0o644}, "now-file"},
		{tar.Header{Name: "d/sub/shadow_file/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/shadow_file/in.txt", Typeflag: tar.TypeReg, Mode: 0o644}, "inside"},
		{tar.Header{Name: "d/sub/.wh.wh.txt", Typeflag: tar.TypeReg, Mode: 0}, ""},
	}))); err != nil {
		t.Fatal(err)
	}
	if err := Apply(host, l0, bytes.NewReader(buildTar(t, []tarEntry{
		{tar.Header{Name: "d/sub/", Typeflag: tar.TypeDir, Mode: 0o755}, ""},
		{tar.Header{Name: "d/sub/rel", Typeflag: tar.TypeSymlink, Linkname: "base.txt"}, ""},
		{tar.Header{Name: "d/sub/loopA", Typeflag: tar.TypeSymlink, Linkname: "loopB"}, ""},
		{tar.Header{Name: "d/sub/loopB", Typeflag: tar.TypeSymlink, Linkname: "loopA"}, ""},
		{tar.Header{Name: "d/sub/abs", Typeflag: tar.TypeSymlink, Linkname: "/d/sub/mount/sub/n.txt"}, ""},
	}))); err != nil {
		t.Fatal(err)
	}

	v, err := OpenView(host, []string{l0, l1, l2}, true, []Mount{
		{Destination: "/d/sub/mount", Source: mntDir},
		{Destination: "/d/sub/mount/sub", Source: nestedDir},
	})
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer v.Close()

	entries, err := v.ReadDirEntries("/d/sub")
	if err != nil {
		t.Fatalf("ReadDirEntries /d/sub: %v", err)
	}
	gotNames := make([]string, len(entries))
	byName := make(map[string]*EntryInfo, len(entries))
	for i, e := range entries {
		gotNames[i] = e.Name
		byName[e.Name] = e
	}
	wantNames := []string{"abs", "base.txt", "loopA", "loopB", "mount", "rel", "shadow_dir", "shadow_file"}
	if !slices.Equal(gotNames, wantNames) {
		t.Fatalf("ReadDirEntries names = %v, want %v", gotNames, wantNames)
	}
	if !byName["shadow_dir"].IsRegular() || !byName["shadow_file"].IsDir() || !byName["mount"].IsDir() {
		t.Fatalf("unexpected entry kinds: shadow_dir=%+v shadow_file=%+v mount=%+v", byName["shadow_dir"], byName["shadow_file"], byName["mount"])
	}

	if got, err := v.ReadFile("/d/sub/rel"); err != nil || string(got) != "base" {
		t.Fatalf("ReadFile rel = (%q, %v)", got, err)
	}
	if got, err := v.ReadFile("/d/sub/abs"); err != nil || string(got) != "nested" {
		t.Fatalf("ReadFile abs nested mount = (%q, %v)", got, err)
	}
	if got, err := v.ReadFile("/d/sub/../../d/sub/mount/m.txt"); err != nil || string(got) != "mnt" {
		t.Fatalf("ReadFile .. across mount = (%q, %v)", got, err)
	}
	if _, err := v.StatRaw("/d/sub/base.txt/", true); !errors.Is(err, unix.ENOTDIR) {
		t.Fatalf("StatRaw file with trailing slash = %v, want ENOTDIR", err)
	}
	if _, err := v.StatRaw("/d/sub/base.txt/..", false); !errors.Is(err, unix.ENOTDIR) {
		t.Fatalf("StatRaw /file/.. = %v, want ENOTDIR", err)
	}
	if _, err := v.StatRaw("/d/sub/loopA", true); !errors.Is(err, unix.ELOOP) {
		t.Fatalf("StatRaw symlink loop = %v, want ELOOP", err)
	}
}

func TestOpenOrCopyUpDirPreservesLowerXattrsAndTimes(t *testing.T) {
	host, dataDir := openTestHost(t)
	dirs := makeLayerDirs(t, dataDir, "upper", "lower")
	upperDir, lowerDir := dirs[0], dirs[1]
	wantTime := time.Date(2024, 3, 4, 5, 6, 7, 0, time.UTC)

	lowerTar := buildTar(t, []tarEntry{
		{tar.Header{
			Name:       "cfg/",
			Typeflag:   tar.TypeDir,
			Mode:       0o750,
			Uid:        12,
			Gid:        34,
			ModTime:    wantTime,
			AccessTime: wantTime,
			PAXRecords: map[string]string{xattrRecord + "user.meta": "kept"},
		}, ""},
	})
	if err := Apply(host, lowerDir, bytes.NewReader(lowerTar)); err != nil {
		t.Fatalf("Apply lower: %v", err)
	}

	view, err := OpenView(host, []string{upperDir, lowerDir}, true, nil)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer view.Close()

	// Copy-up /cfg directly so subsequent child creation does not overwrite /cfg's mtime.
	copied, _, err := view.openOrCopyUpDir("/cfg", false)
	if err != nil {
		t.Fatalf("openOrCopyUpDir /cfg: %v", err)
	}
	defer copied.Close()
	if got, err := copied.GetXattr("user.meta", 0); err != nil || got != "kept" {
		t.Fatalf("copied dir user.meta = (%q, %v), want (kept, nil)", got, err)
	}
	var st unix.Statx_t
	if err := copied.Stat(copied.FD(), &st); err != nil {
		t.Fatalf("Stat upper cfg: %v", err)
	}
	if st.Uid != 12 || st.Gid != 34 || st.Mode&0o7777 != 0o750 {
		t.Fatalf("copied dir owner/mode = (%d:%d %#o), want (12:34 0750)", st.Uid, st.Gid, st.Mode&0o7777)
	}
	if got := statTime(st.Mtime); !got.Equal(wantTime) {
		t.Fatalf("copied dir mtime = %v, want %v", got, wantTime)
	}
}

func TestDirCouldMatchInclude(t *testing.T) {
	patterns := []string{"app/*.go", "docs/guide/intro.md"}
	for _, tc := range []struct {
		rel  string
		want bool
	}{
		{"app", true},
		{"app/sub", true},
		{"docs", true},
		{"docs/guide", true},
		{"node_modules", false},
		{"node_modules/pkg", false},
		{"docs/other", false},
	} {
		if got := dirCouldMatchInclude(tc.rel, patterns); got != tc.want {
			t.Fatalf("dirCouldMatchInclude(%q, %v) = %v, want %v", tc.rel, patterns, got, tc.want)
		}
	}
	if !dirCouldMatchInclude("anything", []string{"**/*.go"}) {
		t.Fatal("expected **/*.go to recurse into arbitrary dirs")
	}
	if !dirCouldMatchInclude("pkg", []string{"*/main.go"}) {
		t.Fatal("expected */main.go to recurse into top-level dirs")
	}
}
