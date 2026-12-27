//go:build linux

package boot

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/dbusmock"
	goerofs "github.com/erofs/go-erofs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

type checkpointProbePlatform struct {
	bootProbePlatform
}

func (checkpointProbePlatform) MaxUserAddress() hostarch.Addr { return 1 << 47 }

func (checkpointProbePlatform) NewAddressSpace(platform.AddressSpaceOptions) (platform.AddressSpace, error) {
	return &deathProbeAddressSpace{}, nil
}

func createCheckpointTestInitProcess(t *testing.T, r *Runtime) {
	t.Helper()
	ctx := r.Kernel.SupervisorContext()
	cgroupNS := r.Kernel.NewCgroupNamespace(ctx, r.Kernel.Cgroup2FS().RootCgroup(), r.UserNS)
	defer cgroupNS.DecRef(ctx)
	args := kernel.CreateProcessArgs{
		Filename:         r.Spec.Process.Args[0],
		Argv:             r.Spec.Process.Args,
		Envv:             r.Spec.Process.Env,
		WorkingDirectory: r.Spec.Process.Cwd,
		Credentials:      r.TaskCreds,
		FDTable:          r.fdTable,
		Umask:            processUmask(r.Spec.Process),
		Limits:           r.limits,
		UTSNamespace:     r.utsNS,
		IPCNamespace:     r.ipcNS,
		PIDNamespace:     r.pidNS,
		MountNamespace:   r.rootMount,
		CgroupNamespace:  cgroupNS,
		ContainerID:      r.ID,
		Origin:           kernel.OriginExec,
		TTY:              r.initTTY,
	}
	r.rootMount.IncRef()
	group, _, err := r.Kernel.CreateProcess(args)
	if err != nil {
		t.Fatalf("CreateProcess: %v", err)
	}
	r.fdTable.DecRef(ctx)
	r.fdTable = nil
	cgroupNS.IncRef()
	r.cgroupNS = cgroupNS
	r.cgroup2 = group.Leader().Cgroup2()
	r.initTG = group
}

type countingResources struct {
	base assets.Resources

	mu    sync.Mutex
	opens map[string]int
}

func newCountingResources(base assets.Resources) *countingResources {
	return &countingResources{
		base:  base,
		opens: make(map[string]int),
	}
}

func (c *countingResources) OpenImage(name string) (assets.ImageSlice, error) {
	c.mu.Lock()
	c.opens[name]++
	c.mu.Unlock()
	return c.base.OpenImage(name)
}

func (c *countingResources) count(name string) int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.opens[name]
}

func TestMultiErofsLazyFeatureMounts(t *testing.T) {
	graphicsImg := mountspec.FeatureImageName("graphics")
	codecImg := mountspec.FeatureImageName("codec")
	audioImg := mountspec.FeatureImageName("audio")
	inferenceImg := mountspec.FeatureImageName("inference")

	t.Run("core-only", func(t *testing.T) {
		res := newCountingResources(testCoreWithFeaturesResources(t, testFeatureImages(t)))
		spec := multiContainerSpec(t.TempDir(), "core-only")
		sources, err := SourcesForSpec(spec, nil)
		if err != nil {
			t.Fatal(err)
		}
		r, err := New(bootProbePlatform{}, spec, 1, nil, res, t.TempDir(), sources)
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if err := r.Stage("core-only", bootProbeStdio(t)); err != nil {
			t.Fatal(err)
		}
		if res.count(mountspec.CoreImageName) != 1 || res.count(graphicsImg) != 0 || res.count(codecImg) != 0 || res.count(audioImg) != 0 || res.count(inferenceImg) != 0 {
			t.Fatalf("unexpected open counts: %v", res.opens)
		}
		ctx := r.Kernel.SupervisorContext()
		vfsObj := r.Kernel.VFS()
		root := r.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		for _, dir := range []string{"/mnt/asl", "/mnt/asl/opt", "/mnt/asl/opt/glibc", "/mnt/asl/opt/init", "/mnt/asl/opt/xta64"} {
			st, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(root, dir), &vfs.StatOptions{})
			if err != nil || st.Mode != linux.ModeDirectory|0o555 {
				t.Fatalf("stat %s mode=%#o err=%v, want dir 0555", dir, st.Mode, err)
			}
		}
		for _, absent := range []string{"/mnt/asl/opt/graphics", "/mnt/asl/opt/codec", "/mnt/asl/opt/audio", "/mnt/asl/opt/inference"} {
			if _, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(root, absent), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
				t.Fatalf("stat %s err=%v, want ENOENT", absent, err)
			}
		}
	})

	t.Run("graphics-with-inactive-codec", func(t *testing.T) {
		emptyCodecSock := filepath.Join(dbusmock.ShortTempDir(t), "empty-codec")
		startMockVideoServer(t, emptyCodecSock, false, false)

		res := newCountingResources(testCoreWithFeaturesResources(t, testFeatureImages(t)))
		spec := multiContainerSpec(t.TempDir(), "graphics-no-codec")
		spec.Annotations["dev.asl.graphics"] = "true"
		spec.Annotations["dev.asl.codec.socket"] = emptyCodecSock
		sources, err := SourcesForSpec(spec, nil)
		if err != nil {
			t.Fatal(err)
		}
		r, err := New(bootProbePlatform{}, spec, 1, nil, res, t.TempDir(), sources)
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if r.devices.codecActive {
			t.Fatal("expected codecActive=false for empty codec probe")
		}
		if err := r.Stage("graphics-no-codec", bootProbeStdio(t)); err != nil {
			t.Fatal(err)
		}
		if res.count(graphicsImg) != 1 || res.count(codecImg) != 0 || res.count(audioImg) != 0 || res.count(inferenceImg) != 0 {
			t.Fatalf("unexpected open counts: %v", res.opens)
		}
		ctx := r.Kernel.SupervisorContext()
		vfsObj := r.Kernel.VFS()
		root := r.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		got, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/mnt/asl/opt/graphics/lib/graphics-marker")
		if err != nil || got != "graphics-ok" {
			t.Fatalf("read graphics marker = %q err=%v", got, err)
		}
		if _, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(root, "/mnt/asl/opt/codec"), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
			t.Fatalf("/mnt/asl/opt/codec err=%v, want ENOENT when codecActive=false", err)
		}
		if _, err := vfsObj.OpenAt(ctx, r.RootCreds, decorFSProbePath(root, "/mnt/asl/opt/graphics/lib/graphics-marker"), &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("write graphics marker err=%v, want EROFS", err)
		}
	})

	t.Run("active-codec-headless", func(t *testing.T) {
		codecSock := filepath.Join(dbusmock.ShortTempDir(t), "active-codec")
		startMockVideoServer(t, codecSock, true, false)

		res := newCountingResources(testCoreWithFeaturesResources(t, testFeatureImages(t)))
		spec := multiContainerSpec(t.TempDir(), "codec-only")
		spec.Annotations["dev.asl.codec.socket"] = codecSock
		sources, err := SourcesForSpec(spec, nil)
		if err != nil {
			t.Fatal(err)
		}
		r, err := New(bootProbePlatform{}, spec, 1, nil, res, t.TempDir(), sources)
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if !r.devices.codecActive {
			t.Fatal("expected codecActive=true")
		}
		if err := r.Stage("codec-only", bootProbeStdio(t)); err != nil {
			t.Fatal(err)
		}
		if res.count(codecImg) != 1 || res.count(graphicsImg) != 0 || res.count(audioImg) != 0 || res.count(inferenceImg) != 0 {
			t.Fatalf("unexpected open counts: %v", res.opens)
		}
		ctx := r.Kernel.SupervisorContext()
		vfsObj := r.Kernel.VFS()
		root := r.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		got, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/mnt/asl/opt/codec/lib/dri/asl_drv_video.so")
		if err != nil || got != "codec-ok" {
			t.Fatalf("read codec marker = %q err=%v", got, err)
		}
		if _, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(root, "/mnt/asl/opt/graphics"), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
			t.Fatalf("/mnt/asl/opt/graphics err=%v, want ENOENT", err)
		}
	})

	t.Run("inference-docs-mount", func(t *testing.T) {
		res := newCountingResources(testCoreWithFeaturesResources(t, testFeatureImages(t)))
		spec := multiContainerSpec(t.TempDir(), "inference-only")
		spec.Annotations["dev.asl.inference"] = "true"
		sources, err := SourcesForSpec(spec, nil)
		if err != nil {
			t.Fatal(err)
		}
		r, err := New(bootProbePlatform{}, spec, 1, nil, res, t.TempDir(), sources)
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if err := r.Stage("inference-only", bootProbeStdio(t)); err != nil {
			t.Fatal(err)
		}
		if res.count(inferenceImg) != 1 || res.count(graphicsImg) != 0 || res.count(codecImg) != 0 || res.count(audioImg) != 0 {
			t.Fatalf("unexpected open counts: %v", res.opens)
		}
		ctx := r.Kernel.SupervisorContext()
		vfsObj := r.Kernel.VFS()
		root := r.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		got, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/mnt/asl/opt/inference/README.md")
		if err != nil || got != "inference-ok" {
			t.Fatalf("read /mnt/asl/opt/inference/README.md = %q err=%v", got, err)
		}
		if _, err := vfsObj.OpenAt(ctx, r.RootCreds, decorFSProbePath(root, "/mnt/asl/opt/inference/README.md"), &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("write inference README.md err=%v, want EROFS", err)
		}
	})
}

func TestSubcontainerLazyAudioMountAndCacheReuse(t *testing.T) {
	audioImg := mountspec.FeatureImageName("audio")
	res := newCountingResources(testCoreWithFeaturesResources(t, testFeatureImages(t)))

	specRoot := multiContainerSpec(t.TempDir(), "root-no-audio")
	sourcesRoot, err := SourcesForSpec(specRoot, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := New(bootProbePlatform{}, specRoot, 1, nil, res, t.TempDir(), sourcesRoot)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Stage("root-no-audio", bootProbeStdio(t)); err != nil {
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

	if res.count(audioImg) != 0 {
		t.Fatalf("audio image opened without audio enabled: %d", res.count(audioImg))
	}

	// Subcontainer 1 enables audio -> lazily opens features/audio.erofs once.
	specAudio1 := multiContainerSpec(t.TempDir(), "sub-audio-1")
	specAudio1.Annotations["dev.asl.audio"] = "true"
	srcAudio1, err := SourcesForSpec(specAudio1, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-audio-1", specAudio1, srcAudio1, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer sub-audio-1: %v", err)
	}
	if res.count(audioImg) != 1 {
		t.Fatalf("audio image opens after first audio subcontainer = %d, want 1", res.count(audioImg))
	}

	// Subcontainer 2 also enables audio -> reuses cached mount without reopening.
	specAudio2 := multiContainerSpec(t.TempDir(), "sub-audio-2")
	specAudio2.Annotations["dev.asl.audio"] = "true"
	srcAudio2, err := SourcesForSpec(specAudio2, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-audio-2", specAudio2, srcAudio2, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer sub-audio-2: %v", err)
	}
	if res.count(audioImg) != 1 {
		t.Fatalf("audio image opens after second audio subcontainer = %d, want 1", res.count(audioImg))
	}

	// Subcontainer 3 has no audio -> /mnt/asl/opt/audio must remain absent.
	specPlain := multiContainerSpec(t.TempDir(), "sub-plain")
	srcPlain, err := SourcesForSpec(specPlain, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-plain", specPlain, srcPlain, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer sub-plain: %v", err)
	}

	ctx := r.Kernel.SupervisorContext()
	vfsObj := r.Kernel.VFS()

	checkAudioPresent := func(mns *vfs.MountNamespace, want bool) {
		t.Helper()
		root := mns.Root(ctx)
		defer root.DecRef(ctx)
		got, err := readGuestTextFile(ctx, vfsObj, r.RootCreds, root, "/mnt/asl/opt/audio/alsa/pulse.conf")
		if want {
			if err != nil || got != "audio-ok" {
				t.Fatalf("read audio conf = %q err=%v, want audio-ok", got, err)
			}
			return
		}
		if !linuxerr.Equals(linuxerr.ENOENT, err) {
			t.Fatalf("expected ENOENT for /mnt/asl/opt/audio/alsa/pulse.conf, got %q err=%v", got, err)
		}
	}
	checkAudioPresent(r.rootMount, false)
	checkAudioPresent(r.subs["sub-audio-1"].rootMount, true)
	checkAudioPresent(r.subs["sub-audio-2"].rootMount, true)
	checkAudioPresent(r.subs["sub-plain"].rootMount, false)
}

func saveCheckpointToFile(t *testing.T, r *Runtime) string {
	t.Helper()
	var buf bytes.Buffer
	if err := r.Checkpoint(&buf, func() error { return nil }, nil, true); err != nil {
		t.Fatalf("Checkpoint: %v", err)
	}
	ckptPath := filepath.Join(t.TempDir(), "checkpoint.img")
	if err := os.WriteFile(ckptPath, buf.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
	return ckptPath
}

func TestMultiErofsCheckpointAndRestore(t *testing.T) {
	audioImg := mountspec.FeatureImageName("audio")
	graphicsImg := mountspec.FeatureImageName("graphics")
	featureImages := testFeatureImages(t)

	for _, tc := range []struct {
		name           string
		withAudio      bool
		wantHeader     string
		wantAudioOpens int
	}{
		{
			name:           "core-only",
			withAudio:      false,
			wantHeader:     `["core.erofs"]`,
			wantAudioOpens: 0,
		},
		{
			name:           "core-and-audio",
			withAudio:      true,
			wantHeader:     `["core.erofs","features/audio.erofs"]`,
			wantAudioOpens: 1,
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dataDir := t.TempDir()
			rootfs := t.TempDir()
			spec := multiContainerSpec(rootfs, "ckpt-"+tc.name)
			spec.Process.Args = []string{mountspec.MountPath + "/" + mountspec.InitResourcePath}
			if tc.withAudio {
				spec.Annotations["dev.asl.audio"] = "true"
			}
			sources, err := SourcesForSpec(spec, nil)
			if err != nil {
				t.Fatal(err)
			}
			origRes := newCountingResources(testCoreWithFeaturesResources(t, featureImages))
			r, err := New(checkpointProbePlatform{}, spec, 1, nil, origRes, dataDir, sources)
			if err != nil {
				t.Fatal(err)
			}
			if err := r.Stage("ckpt-"+tc.name, bootProbeStdio(t)); err != nil {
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
				t.Fatalf("OpenImage: %v", err)
			}
			defer func() { _ = img.Close() }()
			if got := img.Metadata[metadataResourceImages]; got != tc.wantHeader {
				t.Fatalf("metadata %s = %q, want %q", metadataResourceImages, got, tc.wantHeader)
			}

			memFile, err := newMemoryFile()
			if err != nil {
				t.Fatal(err)
			}
			restoreRes := newCountingResources(testCoreWithFeaturesResources(t, featureImages))
			restored, err := Restore(checkpointProbePlatform{}, spec, memFile, restoreRes, dataDir, sources, img, bootProbeStdio(t))
			if err != nil {
				t.Fatalf("Restore: %v", err)
			}
			defer restored.Close()

			if restoreRes.count(mountspec.CoreImageName) != 1 || restoreRes.count(audioImg) != tc.wantAudioOpens || restoreRes.count(graphicsImg) != 0 {
				t.Fatalf("restore open counts = %v, want core=1 audio=%d graphics=0", restoreRes.opens, tc.wantAudioOpens)
			}
			if restored.resources == nil {
				t.Fatal("restored Runtime lost resources")
			}

			rCtx := restored.Kernel.SupervisorContext()
			rVFS := restored.Kernel.VFS()
			rRoot := restored.rootMount.Root(rCtx)
			defer rRoot.DecRef(rCtx)

			if err := rVFS.MkdirAt(rCtx, restored.RootCreds, decorFSProbePath(rRoot, "/mnt/asl/should-fail"), &vfs.MkdirOptions{Mode: 0o755}); !linuxerr.Equals(linuxerr.EROFS, err) {
				t.Fatalf("restored /mnt/asl mkdir err=%v, want EROFS", err)
			}
			initStat, err := rVFS.StatAt(rCtx, restored.RootCreds, decorFSProbePath(rRoot, mountspec.MountPath+"/"+mountspec.InitResourcePath), &vfs.StatOptions{})
			if err != nil || initStat.Mode != linux.ModeRegular|0o555 {
				t.Fatalf("restored tini stat mode=%#o err=%v", initStat.Mode, err)
			}
			if tc.withAudio {
				got, err := readGuestTextFile(rCtx, rVFS, restored.RootCreds, rRoot, "/mnt/asl/opt/audio/alsa/pulse.conf")
				if err != nil || got != "audio-ok" {
					t.Fatalf("restored audio conf = %q err=%v", got, err)
				}
			}

			// Verify post-Restore CreateSubcontainer works with both --init bindResource
			// (from restored core.erofs) and dev.asl.audio=true (reusing cached audio
			// mount if already restored, or lazily opening via preserved r.resources).
			restored.mu.Lock()
			restored.started = true
			restored.mu.Unlock()
			defer func() {
				restored.mu.Lock()
				restored.started = false
				restored.mu.Unlock()
			}()

			subSpec := multiContainerSpec(t.TempDir(), "post-restore-sub", specs.Mount{
				Type:        "bind",
				Source:      filepath.Join(mountspec.SourcePath(dataDir), mountspec.InitResourcePath),
				Destination: "/sbin/docker-init",
				Options:     []string{"bind", "ro"},
			})
			subSpec.Annotations["dev.asl.audio"] = "true"
			subSources, err := SourcesForSpec(subSpec, nil)
			if err != nil {
				t.Fatal(err)
			}
			if err := restored.CreateSubcontainer("post-restore-sub", subSpec, subSources, SubcontainerOptions{}); err != nil {
				t.Fatalf("post-restore CreateSubcontainer: %v", err)
			}
			// Audio must have been opened exactly once across Restore + CreateSubcontainer.
			if restoreRes.count(audioImg) != 1 {
				t.Fatalf("audio opens after post-restore subcontainer = %d, want 1", restoreRes.count(audioImg))
			}

			subRoot := restored.subs["post-restore-sub"].rootMount.Root(rCtx)
			defer subRoot.DecRef(rCtx)
			subInitStat, err := rVFS.StatAt(rCtx, restored.RootCreds, decorFSProbePath(subRoot, "/sbin/docker-init"), &vfs.StatOptions{})
			if err != nil || subInitStat.DevMajor != initStat.DevMajor || subInitStat.DevMinor != initStat.DevMinor || subInitStat.Ino != initStat.Ino {
				t.Fatalf("post-restore --init bind stat=%+v, want dev/ino matching %+v (err=%v)", subInitStat, initStat, err)
			}
			gotAudio, err := readGuestTextFile(rCtx, rVFS, restored.RootCreds, subRoot, "/mnt/asl/opt/audio/alsa/pulse.conf")
			if err != nil || gotAudio != "audio-ok" {
				t.Fatalf("post-restore subcontainer audio conf = %q err=%v", gotAudio, err)
			}

			// Verify a second checkpoint & restore after destroying the subcontainer
			// preserves all mounted EROFS images without duplicating UniqueIDs.
			if err := restored.DestroySubcontainer("post-restore-sub"); err != nil {
				t.Fatalf("DestroySubcontainer: %v", err)
			}
			ckpt2Path := saveCheckpointToFile(t, restored)
			img2, err := OpenImage(ckpt2Path)
			if err != nil {
				t.Fatalf("OpenImage 2: %v", err)
			}
			defer func() { _ = img2.Close() }()
			if got := img2.Metadata[metadataResourceImages]; got != `["core.erofs","features/audio.erofs"]` {
				t.Fatalf("second checkpoint %s = %q, want both core and audio", metadataResourceImages, got)
			}
			memFile2, err := newMemoryFile()
			if err != nil {
				t.Fatal(err)
			}
			restoreRes2 := newCountingResources(testCoreWithFeaturesResources(t, featureImages))
			restored2, err := Restore(checkpointProbePlatform{}, spec, memFile2, restoreRes2, dataDir, sources, img2, bootProbeStdio(t))
			if err != nil {
				t.Fatalf("second Restore: %v", err)
			}
			defer restored2.Close()
			if restoreRes2.count(mountspec.CoreImageName) != 1 || restoreRes2.count(audioImg) != 1 {
				t.Fatalf("second restore open counts = %v, want core=1 audio=1", restoreRes2.opens)
			}
		})
	}
}

func TestMultiErofsCrossOffsetCheckpointAndRestore(t *testing.T) {
	largeAudioBody := bytes.Repeat([]byte("audio-cross-offset-"), 2200) // 41800 bytes
	audioName := mountspec.FeatureImageName("audio")
	rawImages := map[string][]byte{
		mountspec.CoreImageName: testCoreImageBytes(t),
		audioName: buildTestEROFSBytes(t, func(t *testing.T, w *goerofs.Writer) {
			if err := w.Mkdir("/alsa", 0o555); err != nil {
				t.Fatal(err)
			}
			writeEROFSFile(t, w, "/alsa/blob.bin", string(largeAudioBody), 0o444)
		}),
	}
	makeOffsetResources := func(offset int64) *erofsFileResources {
		slices := make(map[string]erofsFileSlice, len(rawImages))
		for name, raw := range rawImages {
			slices[name] = erofsFileSlice{
				path:   writePaddedEROFSFile(t, raw, offset, 0x4000),
				offset: offset,
				length: int64(len(raw)),
			}
		}
		return &erofsFileResources{slices: slices}
	}

	dataDir := t.TempDir()
	spec := multiContainerSpec(t.TempDir(), "cross-offset")
	spec.Process.Args = []string{mountspec.MountPath + "/" + mountspec.InitResourcePath}
	spec.Annotations["dev.asl.audio"] = "true"
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}

	// Stage 0: mount at 0x10000 and checkpoint.
	r, err := New(checkpointProbePlatform{}, spec, 1, nil, makeOffsetResources(0x10000), dataDir, sources)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.Stage("cross-offset", bootProbeStdio(t)); err != nil {
		r.Close()
		t.Fatal(err)
	}
	createCheckpointTestInitProcess(t, r)
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()
	ckpt1Path := saveCheckpointToFile(t, r)
	r.mu.Lock()
	r.started = false
	r.mu.Unlock()
	r.Close()

	verifyRestored := func(rt *Runtime, wantOffset uint64) {
		t.Helper()
		ctx := rt.Kernel.SupervisorContext()
		vfsObj := rt.Kernel.VFS()
		root := rt.rootMount.Root(ctx)
		defer root.DecRef(ctx)
		got, err := readGuestAllString(ctx, vfsObj, rt.RootCreds, root, "/mnt/asl/opt/audio/alsa/blob.bin")
		if err != nil || got != string(largeAudioBody) {
			t.Fatalf("offset %#x blob len=%d err=%v, want %d", wantOffset, len(got), err, len(largeAudioBody))
		}
		assertGuestFileMappingBaseOffset(t, ctx, vfsObj, rt.RootCreds, root,
			"/mnt/asl/opt/audio/alsa/blob.bin", wantOffset, largeAudioBody[:1024])
	}

	// Stage 1: restore from 0x10000 into 0x20000 and checkpoint again.
	img1, err := OpenImage(ckpt1Path)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = img1.Close() }()
	mem1, err := newMemoryFile()
	if err != nil {
		t.Fatal(err)
	}
	r1, err := Restore(checkpointProbePlatform{}, spec, mem1, makeOffsetResources(0x20000), dataDir, sources, img1, bootProbeStdio(t))
	if err != nil {
		t.Fatalf("Restore 0x10000 -> 0x20000: %v", err)
	}
	verifyRestored(r1, 0x20000)
	r1.mu.Lock()
	r1.started = true
	r1.mu.Unlock()
	ckpt2Path := saveCheckpointToFile(t, r1)
	r1.mu.Lock()
	r1.started = false
	r1.mu.Unlock()
	r1.Close()

	// Stage 2: restore from 0x20000 into offset 0 (raw cache fallback).
	img2, err := OpenImage(ckpt2Path)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = img2.Close() }()
	mem2, err := newMemoryFile()
	if err != nil {
		t.Fatal(err)
	}
	r2, err := Restore(checkpointProbePlatform{}, spec, mem2, assets.NewMemory(rawImages), dataDir, sources, img2, bootProbeStdio(t))
	if err != nil {
		t.Fatalf("Restore 0x20000 -> 0: %v", err)
	}
	defer r2.Close()
	verifyRestored(r2, 0)
}

func TestRestoreRejectsInvalidResourceImagesMetadata(t *testing.T) {
	rootfs := t.TempDir()
	spec := &specs.Spec{
		Version: "1.0.2",
		Root:    &specs.Root{Path: rootfs},
		Process: &specs.Process{Args: []string{"/bin/sh"}, Cwd: "/"},
	}
	sources, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	fp, err := mountFingerprint(spec, sources)
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name string
		raw  string
	}{
		{name: "missing", raw: ""},
		{name: "invalid-json", raw: "{"},
		{name: "empty-list", raw: "[]"},
		{name: "duplicate", raw: `["core.erofs","core.erofs"]`},
		{name: "parent-escape", raw: `["../core.erofs"]`},
		{name: "absolute", raw: `["/core.erofs"]`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			memFile, err := newMemoryFile()
			if err != nil {
				t.Fatal(err)
			}
			res := newCountingResources(testCoreResources(t))
			img := &Image{Metadata: map[string]string{
				metadataContainer:      "bad-meta",
				metadataMounts:         fp,
				metadataResourceImages: tc.raw,
				metadataCACerts:        "false",
			}}
			if _, err := Restore(bootProbePlatform{}, spec, memFile, res, t.TempDir(), sources, img, bootProbeStdio(t)); err == nil {
				t.Fatalf("Restore unexpectedly succeeded for %s=%q", metadataResourceImages, tc.raw)
			} else if strings.Contains(err.Error(), metadataCACerts) {
				t.Fatalf("Restore failed on %s instead of %s: %v", metadataCACerts, metadataResourceImages, err)
			}
			if len(res.opens) != 0 {
				t.Fatalf("Restore opened images %v despite invalid metadata", res.opens)
			}
		})
	}
}
