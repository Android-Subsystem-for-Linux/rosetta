//go:build linux

package boot

import (
	"bytes"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/hostfonts"
	goerofs "github.com/erofs/go-erofs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func readGuestAllString(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, root vfs.VirtualDentry, p string) (string, error) {
	fd, err := vfsObj.OpenAt(ctx, creds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse(p), FollowFinalSymlink: true,
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		return "", err
	}
	defer fd.DecRef(ctx)
	var out bytes.Buffer
	var chunk [1024]byte
	for {
		n, rerr := fd.Read(ctx, usermem.BytesIOSequence(chunk[:]), vfs.ReadOptions{})
		if n > 0 {
			out.Write(chunk[:n])
		}
		if rerr == io.EOF || n == 0 {
			return out.String(), nil
		}
		if rerr != nil {
			return "", rerr
		}
	}
}

func TestParseHostFontImagesJSON(t *testing.T) {
	got, err := ParseHostFontImagesJSON("")
	if err != nil || len(got) != 0 {
		t.Fatalf("empty JSON = (%v, %v), want empty nil err", got, err)
	}
	got, err = ParseHostFontImagesJSON(`[{"id":"z-extra","image_name":"features/extra.erofs"},{"id":"bundled","image_name":"fonts.erofs"}]`)
	if err != nil || len(got) != 2 || got[0].ID != "bundled" || got[1].ID != "z-extra" {
		t.Fatalf("sorted parse = (%+v, %v)", got, err)
	}
	for _, bad := range []string{
		`{`,
		`[{"id":"","image_name":"fonts.erofs"}]`,
		`[{"id":"..","image_name":"fonts.erofs"}]`,
		`[{"id":"a/b","image_name":"fonts.erofs"}]`,
		`[{"id":"bundled","image_name":"/fonts.erofs"}]`,
		`[{"id":"bundled","image_name":"../fonts.erofs"}]`,
		`[{"id":"bundled","image_name":"fonts.erofs"},{"id":"bundled","image_name":"other.erofs"}]`,
	} {
		if _, err := ParseHostFontImagesJSON(bad); err == nil {
			t.Fatalf("ParseHostFontImagesJSON(%s) unexpectedly succeeded", bad)
		}
	}
}

func TestFontsEnabledAnnotationRules(t *testing.T) {
	for _, tc := range []struct {
		name    string
		anns    map[string]string
		want    bool
		wantErr bool
	}{
		{name: "unset-no-graphics", anns: nil, want: false},
		{name: "explicit-true", anns: map[string]string{"dev.asl.fonts": "true"}, want: true},
		{name: "explicit-false", anns: map[string]string{"dev.asl.fonts": "false"}, want: false},
		{name: "graphics-auto-enables", anns: map[string]string{"dev.asl.graphics": "true"}, want: true},
		{name: "virtgpu-socket-auto-enables", anns: map[string]string{"dev.asl.virtgpu.socket": "/tmp/gpu"}, want: true},
		{name: "graphics-opt-out", anns: map[string]string{"dev.asl.graphics": "true", "dev.asl.fonts": "false"}, want: false},
		{name: "invalid-value", anns: map[string]string{"dev.asl.fonts": "yes"}, wantErr: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := fontsEnabled(&specs.Spec{Annotations: tc.anns})
			if tc.wantErr {
				if err == nil {
					t.Fatalf("fontsEnabled(%v) = %t, want error", tc.anns, got)
				}
				return
			}
			if err != nil || got != tc.want {
				t.Fatalf("fontsEnabled(%v) = (%t, %v), want (%t, nil)", tc.anns, got, err, tc.want)
			}
		})
	}
}

func TestCollectSystemFontEntriesDedupFilterAndCollision(t *testing.T) {
	dir := t.TempDir()
	dirA := filepath.Join(dir, "a")
	dirB := filepath.Join(dir, "b")
	subDir := filepath.Join(dir, "subdir")
	if err := os.MkdirAll(dirA, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(dirB, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(subDir, 0o755); err != nil {
		t.Fatal(err)
	}
	fontA := filepath.Join(dirA, "Roboto.ttf")
	fontB := filepath.Join(dirB, "Roboto.ttf")
	hardlinkA := filepath.Join(dirB, "RobotoAlias.ttf")
	dangling := filepath.Join(dirA, "Dangling.ttf")
	if err := os.WriteFile(fontA, []byte("font-a-bytes"), 0o444); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(fontB, []byte("font-b-different-inode"), 0o444); err != nil {
		t.Fatal(err)
	}
	if err := os.Link(fontA, hardlinkA); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(dirA, "missing.ttf"), dangling); err != nil {
		t.Fatal(err)
	}

	entries := collectSystemFontEntries([]string{
		"",
		"relative/Font.ttf",
		subDir,
		dangling,
		fontB,
		hardlinkA,
		fontA,
		fontA,
	})
	if len(entries) != 2 {
		t.Fatalf("entries = %+v, want 2 entries", entries)
	}
	// Lexicographically earlier dirA/Roboto.ttf keeps unsuffixed name; dirB/Roboto.ttf gets deterministic hash suffix.
	// Final entries are sorted by Name where '-' (0x2d) < '.' (0x2e).
	if !strings.HasPrefix(entries[0].Name, "Roboto-") || !strings.HasSuffix(entries[0].Name, ".ttf") || entries[0].HostPath != fontB {
		t.Fatalf("entries[0] = %+v, want suffixed collision name for fontB", entries[0])
	}
	if entries[1].Name != "Roboto.ttf" || entries[1].HostPath != fontA || entries[1].Size != uint64(len("font-a-bytes")) {
		t.Fatalf("entries[1] = %+v, want canonical Roboto.ttf for fontA", entries[1])
	}

	// Verify /data/fonts/files/ sorts before /system/fonts/.
	if compareSystemFontPaths("/data/fonts/files/1/Roboto.ttf", "/system/fonts/Roboto.ttf") >= 0 {
		t.Fatal("expected /data/fonts/files/ to prioritize ahead of /system/fonts/")
	}
}

func testBundledFontsEROFS(t *testing.T) []byte {
	t.Helper()
	return buildTestEROFSBytes(t, func(t *testing.T, w *goerofs.Writer) {
		if err := w.Mkdir("/jetbrains-mono", 0o555); err != nil {
			t.Fatal(err)
		}
		if err := w.Mkdir("/conf.d", 0o555); err != nil {
			t.Fatal(err)
		}
		writeEROFSFile(t, w, "/jetbrains-mono/JetBrainsMono-Variable.ttf", "jbmono-ttf", 0o444)
		writeEROFSFile(t, w, "/conf.d/60-asl-host-fonts.conf", "<fontconfig/>", 0o444)
	})
}

func TestSharedFontsMountConfigEnvAndIsolation(t *testing.T) {
	sysFontDir := t.TempDir()
	sysFontPath := filepath.Join(sysFontDir, "NotoSans-Regular.ttf")
	sysPayload := bytes.Repeat([]byte("NOTO"), 256)
	if err := os.WriteFile(sysFontPath, sysPayload, 0o444); err != nil {
		t.Fatal(err)
	}
	sysEntries := collectSystemFontEntries([]string{sysFontPath})
	if len(sysEntries) != 1 {
		t.Fatalf("expected 1 system font entry, got %d", len(sysEntries))
	}

	extraImages := testFeatureImages(t)
	extraImages["fonts.erofs"] = testBundledFontsEROFS(t)
	res := newCountingResources(testCoreWithFeaturesResources(t, extraImages))

	rootSpec := multiContainerSpec(t.TempDir(), "root-no-fonts")
	rootSources, err := SourcesForSpec(rootSpec, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := NewWithOptions(bootProbePlatform{}, rootSpec, 1, nil, res, t.TempDir(), rootSources, RuntimeOptions{
		HostFontImages:     []HostFontImage{{ID: "bundled", ImageName: "fonts.erofs"}},
		HostSystemFonts:    sysEntries,
		HostSystemFontsSet: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Stage("root-no-fonts", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	if res.count("fonts.erofs") != 0 || r.fontsMount != nil || r.fontsEverMounted {
		t.Fatalf("fonts eagerly mounted for root without dev.asl.fonts: opens=%v mount=%v ever=%t", res.opens, r.fontsMount, r.fontsEverMounted)
	}

	// Root without fonts must not receive FONTCONFIG_FILE.
	rootEnv, err := r.applyContainerEnv(r.fontsEnabled, r.caCertsEnabled, []string{"PATH=/bin"})
	if err != nil {
		t.Fatal(err)
	}
	if hasEnvVar(rootEnv, "FONTCONFIG_FILE") {
		t.Fatalf("unexpected FONTCONFIG_FILE for root without fonts: %v", rootEnv)
	}

	// Mark started to exercise subcontainers.
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()
	defer func() {
		r.mu.Lock()
		r.started = false
		r.mu.Unlock()
	}()

	// Subcontainer 1 opts in to dev.asl.fonts=true (headless, no virtgpu).
	subSpec1 := multiContainerSpec(t.TempDir(), "sub-fonts-1")
	subSpec1.Annotations["dev.asl.fonts"] = "true"
	subSources1, err := SourcesForSpec(subSpec1, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-fonts-1", subSpec1, subSources1, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer sub-fonts-1: %v", err)
	}
	// Subcontainer 2 also opts in -> reuses both fonts.erofs and single hostfonts mount.
	subSpec2 := multiContainerSpec(t.TempDir(), "sub-fonts-2")
	subSpec2.Annotations["dev.asl.fonts"] = "true"
	subSources2, err := SourcesForSpec(subSpec2, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-fonts-2", subSpec2, subSources2, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer sub-fonts-2: %v", err)
	}
	if res.count("fonts.erofs") != 1 {
		t.Fatalf("fonts.erofs opens = %d, want 1", res.count("fonts.erofs"))
	}
	if r.fontsMount == nil || !r.fontsEverMounted {
		t.Fatal("expected fontsMount and fontsEverMounted after font-enabled subcontainer")
	}

	// Verify headless FONTCONFIG_FILE injection and explicit override preservation.
	sub1 := r.subs["sub-fonts-1"]
	if !sub1.fontsEnabled {
		t.Fatal("sub-fonts-1 fontsEnabled = false, want true")
	}
	subEnv, err := r.applyContainerEnv(sub1.fontsEnabled, sub1.caCertsEnabled, []string{"PATH=/bin"})
	if err != nil {
		t.Fatal(err)
	}
	if got := envValue(subEnv, "FONTCONFIG_FILE"); got != mountspec.FontsConfigPath {
		t.Fatalf("FONTCONFIG_FILE = %q, want %q", got, mountspec.FontsConfigPath)
	}
	overrideEnv, err := r.applyContainerEnv(sub1.fontsEnabled, sub1.caCertsEnabled, []string{"FONTCONFIG_FILE=/custom/fonts.conf"})
	if err != nil {
		t.Fatal(err)
	}
	if got := envValue(overrideEnv, "FONTCONFIG_FILE"); got != "/custom/fonts.conf" {
		t.Fatalf("override FONTCONFIG_FILE = %q, want /custom/fonts.conf", got)
	}

	// Verify VFS layout in root (absent) vs sub-fonts-1 (system + host + 0444 fonts.conf).
	ctx := r.Kernel.SupervisorContext()
	vfsObj := r.Kernel.VFS()
	rootDentry := r.rootMount.Root(ctx)
	defer rootDentry.DecRef(ctx)
	if _, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(rootDentry, mountspec.FontsMountPath), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("root /mnt/asl/opt/fonts err=%v, want ENOENT", err)
	}

	subRoot := sub1.rootMount.Root(ctx)
	defer subRoot.DecRef(ctx)
	gotSys, err := readGuestAllString(ctx, vfsObj, r.RootCreds, subRoot, mountspec.FontsSystemMountPath+"/NotoSans-Regular.ttf")
	if err != nil || gotSys != string(sysPayload) {
		t.Fatalf("read system font len=%d err=%v, want %d", len(gotSys), err, len(sysPayload))
	}
	gotBundled, err := readGuestAllString(ctx, vfsObj, r.RootCreds, subRoot, mountspec.FontsHostMountPath+"/bundled/jetbrains-mono/JetBrainsMono-Variable.ttf")
	if err != nil || gotBundled != "jbmono-ttf" {
		t.Fatalf("read bundled font = %q err=%v", gotBundled, err)
	}
	confStat, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(subRoot, mountspec.FontsConfigPath), &vfs.StatOptions{})
	if err != nil || confStat.Mode != linux.ModeRegular|0o444 {
		t.Fatalf("fonts.conf stat mode=%#o err=%v, want 0444", confStat.Mode, err)
	}
	confBody, err := readGuestAllString(ctx, vfsObj, r.RootCreds, subRoot, mountspec.FontsConfigPath)
	if err != nil {
		t.Fatalf("read fonts.conf: %v", err)
	}
	for _, needle := range []string{
		"<include ignore_missing=\"yes\">/etc/fonts/fonts.conf</include>",
		"<dir>/mnt/asl/opt/fonts/host/bundled</dir>",
		"<include ignore_missing=\"yes\">/mnt/asl/opt/fonts/host/bundled/conf.d</include>",
		"<dir>/mnt/asl/opt/fonts/system</dir>",
		"<cachedir prefix=\"xdg\">fontconfig</cachedir>",
		"<cachedir>/tmp/fontconfig-cache</cachedir>",
	} {
		if !strings.Contains(confBody, needle) {
			t.Fatalf("fonts.conf missing %q:\n%s", needle, confBody)
		}
	}
	if _, err := vfsObj.OpenAt(ctx, r.RootCreds, decorFSProbePath(subRoot, mountspec.FontsConfigPath), &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("open fonts.conf WRONLY err=%v, want EROFS", err)
	}

	// Destroying all font-enabled subcontainers must still reject checkpoint because fontsEverMounted is true.
	if err := r.DestroySubcontainer("sub-fonts-1"); err != nil {
		t.Fatal(err)
	}
	if err := r.DestroySubcontainer("sub-fonts-2"); err != nil {
		t.Fatal(err)
	}
	var buf bytes.Buffer
	if err := r.Checkpoint(&buf, func() error { return nil }, nil, true); err == nil {
		t.Fatal("Checkpoint unexpectedly succeeded after font-enabled subcontainers were mounted")
	}
}

func TestFontsConfOmitsUnmountedDirsAndRejectsCheckpointRestore(t *testing.T) {
	// Only host fonts (no system fonts) -> fonts.conf omits /mnt/asl/opt/fonts/system.
	confHostOnly := renderFontsConf(false, []string{"bundled"})
	if strings.Contains(confHostOnly, mountspec.FontsSystemMountPath) {
		t.Fatalf("host-only fonts.conf unexpectedly listed system dir:\n%s", confHostOnly)
	}
	if !strings.Contains(confHostOnly, mountspec.FontsHostMountPath+"/bundled") {
		t.Fatalf("host-only fonts.conf missing bundled dir:\n%s", confHostOnly)
	}

	// Root container with dev.asl.fonts=true must reject both Checkpoint and Restore.
	rootfs := t.TempDir()
	spec := multiContainerSpec(rootfs, "ckpt-fonts")
	spec.Annotations["dev.asl.fonts"] = "true"
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := NewWithOptions(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), sources, RuntimeOptions{
		HostSystemFonts:    []hostfonts.FontEntry{},
		HostSystemFontsSet: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Stage("ckpt-fonts", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()
	defer func() {
		r.mu.Lock()
		r.started = false
		r.mu.Unlock()
	}()
	var buf bytes.Buffer
	if err := r.Checkpoint(&buf, func() error { return nil }, nil, true); err == nil {
		t.Fatal("Checkpoint unexpectedly succeeded for dev.asl.fonts=true container")
	}

	fp, err := mountFingerprint(spec, sources)
	if err != nil {
		t.Fatal(err)
	}
	memFile, err := newMemoryFile()
	if err != nil {
		t.Fatal(err)
	}
	img := &Image{Metadata: map[string]string{
		metadataContainer:      "ckpt-fonts",
		metadataMounts:         fp,
		metadataResourceImages: `["core.erofs"]`,
		metadataCACerts:        "false",
	}}
	if _, err := Restore(bootProbePlatform{}, spec, memFile, testCoreResources(t), t.TempDir(), sources, img, bootProbeStdio(t)); err == nil {
		t.Fatal("Restore unexpectedly succeeded for dev.asl.fonts=true container")
	}
}

func TestPostRestoreFontSubcontainerMountsHostAndSystemFonts(t *testing.T) {
	sysFontDir := t.TempDir()
	sysFontPath := filepath.Join(sysFontDir, "PostRestore.ttf")
	if err := os.WriteFile(sysFontPath, []byte("sys-after-restore"), 0o444); err != nil {
		t.Fatal(err)
	}
	sysEntries := collectSystemFontEntries([]string{sysFontPath})

	extraImages := testFeatureImages(t)
	extraImages["fonts.erofs"] = testBundledFontsEROFS(t)
	dataDir := t.TempDir()
	rootfs := t.TempDir()
	spec := multiContainerSpec(rootfs, "ckpt-root-no-fonts")
	spec.Process.Args = []string{mountspec.MountPath + "/" + mountspec.InitResourcePath}
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	origRes := testCoreWithFeaturesResources(t, extraImages)
	r, err := New(checkpointProbePlatform{}, spec, 1, nil, origRes, dataDir, sources)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.Stage("ckpt-root-no-fonts", bootProbeStdio(t)); err != nil {
		r.Close()
		t.Fatal(err)
	}
	createCheckpointTestInitProcess(t, r)
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()
	ckptPath := saveCheckpointToFile(t, r)
	r.mu.Lock()
	r.started = false
	r.mu.Unlock()
	r.Close()

	img, err := OpenImage(ckptPath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = img.Close() }()

	memFile, err := newMemoryFile()
	if err != nil {
		t.Fatal(err)
	}
	restoreRes := newCountingResources(testCoreWithFeaturesResources(t, extraImages))
	restored, err := RestoreWithOptions(checkpointProbePlatform{}, spec, memFile, restoreRes, dataDir, sources, img, bootProbeStdio(t), RuntimeOptions{
		HostFontImages:     []HostFontImage{{ID: "bundled", ImageName: "fonts.erofs"}},
		HostSystemFonts:    sysEntries,
		HostSystemFontsSet: true,
	})
	if err != nil {
		t.Fatalf("RestoreWithOptions: %v", err)
	}
	defer restored.Close()

	restored.mu.Lock()
	restored.started = true
	restored.mu.Unlock()
	defer func() {
		restored.mu.Lock()
		restored.started = false
		restored.mu.Unlock()
	}()

	subSpec := multiContainerSpec(t.TempDir(), "post-restore-fonts")
	subSpec.Annotations["dev.asl.fonts"] = "true"
	subSources, err := SourcesForSpec(subSpec, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := restored.CreateSubcontainer("post-restore-fonts", subSpec, subSources, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer: %v", err)
	}
	ctx := restored.Kernel.SupervisorContext()
	vfsObj := restored.Kernel.VFS()
	subRoot := restored.subs["post-restore-fonts"].rootMount.Root(ctx)
	defer subRoot.DecRef(ctx)
	gotHost, err := readGuestAllString(ctx, vfsObj, restored.RootCreds, subRoot, mountspec.FontsHostMountPath+"/bundled/jetbrains-mono/JetBrainsMono-Variable.ttf")
	if err != nil || gotHost != "jbmono-ttf" {
		t.Fatalf("post-restore bundled font = %q err=%v", gotHost, err)
	}
	gotSys, err := readGuestAllString(ctx, vfsObj, restored.RootCreds, subRoot, mountspec.FontsSystemMountPath+"/PostRestore.ttf")
	if err != nil || gotSys != "sys-after-restore" {
		t.Fatalf("post-restore system font = %q err=%v", gotSys, err)
	}
	if err := restored.DestroySubcontainer("post-restore-fonts"); err != nil {
		t.Fatal(err)
	}
	var buf bytes.Buffer
	if err := restored.Checkpoint(&buf, func() error { return nil }, nil, true); err == nil {
		t.Fatal("Checkpoint unexpectedly succeeded after post-restore font subcontainer")
	}
}
