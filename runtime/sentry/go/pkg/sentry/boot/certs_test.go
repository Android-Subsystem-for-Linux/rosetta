//go:build linux

package boot

import (
	"bytes"
	"encoding/pem"
	"io"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func testPEMBundle(label string, count int) []byte {
	var out bytes.Buffer
	payload := bytes.Repeat([]byte(label), 8)
	for range count {
		_ = pem.Encode(&out, &pem.Block{Type: "CERTIFICATE", Bytes: payload})
	}
	return out.Bytes()
}

func readRemainingVFS(ctx context.Context, fd *vfs.FileDescription) (string, error) {
	var out bytes.Buffer
	var chunk [1024]byte
	for {
		n, err := fd.Read(ctx, usermem.BytesIOSequence(chunk[:]), vfs.ReadOptions{})
		if n > 0 {
			out.Write(chunk[:n])
		}
		if err == io.EOF || n == 0 {
			return out.String(), nil
		}
		if err != nil {
			return "", err
		}
	}
}

func stageCACertsRuntime(t *testing.T, id string, enabled bool, pemData []byte) *Runtime {
	t.Helper()
	spec := multiContainerSpec(t.TempDir(), id)
	if enabled {
		spec.Annotations[mountspec.CACertsAnnotation] = "true"
	}
	src, err := SourcesForSpec(spec, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := NewWithOptions(bootProbePlatform{}, spec, 1, nil, testCoreResources(t), t.TempDir(), src, RuntimeOptions{
		CACertsPEM: pemData,
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := r.Stage(id, bootProbeStdio(t)); err != nil {
		r.Close()
		t.Fatal(err)
	}
	return r
}

func TestCACertsMountReadOnlyEnvAndValidation(t *testing.T) {
	pemV1 := testPEMBundle("ROOTV1", 2)

	// Invalid annotation or PEM fails fast.
	if _, err := caCertsEnabled(&specs.Spec{Annotations: map[string]string{mountspec.CACertsAnnotation: "yes"}}); err == nil {
		t.Fatal("invalid dev.asl.ca-certs unexpectedly accepted")
	}
	if err := ValidateCACertsPEM([]byte("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n")); err == nil {
		t.Fatal("non-CERTIFICATE PEM unexpectedly accepted")
	}
	specMissingPEM := multiContainerSpec(t.TempDir(), "ca-no-pem")
	specMissingPEM.Annotations[mountspec.CACertsAnnotation] = "true"
	srcMissing, err := SourcesForSpec(specMissingPEM, nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := NewWithOptions(bootProbePlatform{}, specMissingPEM, 1, nil, testCoreResources(t), t.TempDir(), srcMissing, RuntimeOptions{}); err == nil {
		t.Fatal("NewWithOptions unexpectedly accepted dev.asl.ca-certs=true with empty PEM")
	}

	// Default off: /mnt/asl/run/ssl absent and SSL_CERT_FILE unset.
	rOff := stageCACertsRuntime(t, "ca-off", false, nil)
	defer rOff.Close()
	ctxOff := rOff.Kernel.SupervisorContext()
	rootOff := rOff.rootMount.Root(ctxOff)
	defer rootOff.DecRef(ctxOff)
	if _, err := rOff.Kernel.VFS().StatAt(ctxOff, rOff.RootCreds, decorFSProbePath(rootOff, mountspec.SSLRunMount), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("disabled %s err=%v, want ENOENT", mountspec.SSLRunMount, err)
	}
	envOff, err := rOff.applyContainerEnv(false, rOff.caCertsEnabled, []string{"PATH=/bin"})
	if err != nil || hasEnvVar(envOff, "SSL_CERT_FILE") {
		t.Fatalf("disabled env = (%v, %v), want no SSL_CERT_FILE", envOff, err)
	}

	// Enabled: 0555 dir, 0444 file, EROFS on guest write/create/unlink/rename, non-overwriting env.
	rOn := stageCACertsRuntime(t, "ca-on", true, pemV1)
	defer rOn.Close()
	ctx := vfs.WithMountNamespace(rOn.Kernel.SupervisorContext(), rOn.rootMount)
	vfsObj := rOn.Kernel.VFS()
	root := rOn.rootMount.Root(ctx)
	defer root.DecRef(ctx)

	dirStat, err := vfsObj.StatAt(ctx, rOn.RootCreds, decorFSProbePath(root, mountspec.SSLRunMount), &vfs.StatOptions{})
	if err != nil || dirStat.Mode != linux.ModeDirectory|0o555 {
		t.Fatalf("stat %s mode=%#o err=%v, want dir 0555", mountspec.SSLRunMount, dirStat.Mode, err)
	}
	fileStat, err := vfsObj.StatAt(ctx, rOn.RootCreds, decorFSProbePath(root, mountspec.CACertsFilePath), &vfs.StatOptions{})
	if err != nil || fileStat.Mode != linux.ModeRegular|0o444 || fileStat.Size != uint64(len(pemV1)) {
		t.Fatalf("stat %s mode=%#o size=%d err=%v", mountspec.CACertsFilePath, fileStat.Mode, fileStat.Size, err)
	}
	if body, err := readGuestAllString(ctx, vfsObj, rOn.RootCreds, root, mountspec.CACertsFilePath); err != nil || body != string(pemV1) {
		t.Fatalf("read %s len=%d err=%v, want %d", mountspec.CACertsFilePath, len(body), err, len(pemV1))
	}
	if _, err := vfsObj.OpenAt(ctx, rOn.RootCreds, decorFSProbePath(root, mountspec.CACertsFilePath), &vfs.OpenOptions{Flags: linux.O_WRONLY}); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("open WRONLY err=%v, want EROFS", err)
	}
	if err := vfsObj.UnlinkAt(ctx, rOn.RootCreds, decorFSProbePath(root, mountspec.CACertsFilePath)); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("unlink err=%v, want EROFS", err)
	}
	if err := vfsObj.RenameAt(ctx, rOn.RootCreds, decorFSProbePath(root, mountspec.CACertsFilePath), decorFSProbePath(root, mountspec.SSLRunMount+"/moved.crt"), &vfs.RenameOptions{}); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("rename err=%v, want EROFS", err)
	}

	origEnv := make([]string, 1, 4)
	origEnv[0] = "PATH=/bin"
	injected, err := rOn.applyContainerEnv(false, true, origEnv)
	if err != nil || envValue(injected, "SSL_CERT_FILE") != mountspec.CACertsFilePath || len(origEnv) != 1 {
		t.Fatalf("injected=%v orig=%v err=%v", injected, origEnv, err)
	}
	override, err := rOn.applyContainerEnv(false, true, []string{"SSL_CERT_FILE=/custom/ca.pem"})
	if err != nil || envValue(override, "SSL_CERT_FILE") != "/custom/ca.pem" {
		t.Fatalf("override=%v err=%v", override, err)
	}

	// Ancestor (/mnt) and target (/mnt/asl/run/ssl, /mnt/asl/run/ssl/ca-certificates.crt) mounts rejected.
	for _, dest := range []string{"/mnt", mountspec.SSLRunMount, mountspec.CACertsFilePath} {
		conflictSpec := multiContainerSpec(t.TempDir(), "ca-conflict")
		conflictSpec.Annotations[mountspec.CACertsAnnotation] = "true"
		conflictSpec.Mounts = append(conflictSpec.Mounts, specs.Mount{Destination: dest, Type: "tmpfs", Source: "tmpfs"})
		conflictSrc, err := SourcesForSpec(conflictSpec, nil)
		if err != nil {
			t.Fatal(err)
		}
		rc, err := NewWithOptions(bootProbePlatform{}, conflictSpec, 1, nil, testCoreResources(t), t.TempDir(), conflictSrc, RuntimeOptions{CACertsPEM: pemV1})
		if err != nil {
			t.Fatal(err)
		}
		stageErr := rc.Stage("ca-conflict", bootProbeStdio(t))
		rc.Close()
		if stageErr == nil {
			t.Fatalf("Stage unexpectedly allowed OCI mount shadowing %s", dest)
		}
	}
}

func TestCACertsAtomicUpdateOpenFDIsolationAndMultiContainerSharing(t *testing.T) {
	pemV1, pemV2, pemV3 := testPEMBundle("V1", 2), testPEMBundle("V2", 4), testPEMBundle("V3", 3)

	rootSpec := multiContainerSpec(t.TempDir(), "root-no-ca")
	rootSpec.Process.Args = []string{mountspec.MountPath + "/" + mountspec.InitResourcePath}
	rootSrc, err := SourcesForSpec(rootSpec, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := New(checkpointProbePlatform{}, rootSpec, 1, nil, testCoreResources(t), t.TempDir(), rootSrc)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Stage("root-no-ca", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	createCheckpointTestInitProcess(t, r)
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()
	defer func() {
		r.mu.Lock()
		r.started = false
		r.mu.Unlock()
	}()

	if err := r.UpdateCACerts(pemV1); err != nil {
		t.Fatal(err)
	}
	makeSub := func(id string, enabled bool) *containerState {
		t.Helper()
		s := multiContainerSpec(t.TempDir(), id)
		if enabled {
			s.Annotations[mountspec.CACertsAnnotation] = "true"
		}
		src, err := SourcesForSpec(s, nil)
		if err != nil {
			t.Fatal(err)
		}
		if err := r.CreateSubcontainer(id, s, src, SubcontainerOptions{}); err != nil {
			t.Fatal(err)
		}
		return r.subs[id]
	}

	sub1, sub2, subPlain := makeSub("sub-ca-1", true), makeSub("sub-ca-2", true), makeSub("sub-plain", false)
	ctx := r.Kernel.SupervisorContext()
	vfsObj := r.Kernel.VFS()

	func() {
		plainRoot := subPlain.rootMount.Root(ctx)
		defer plainRoot.DecRef(ctx)
		if _, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(plainRoot, mountspec.SSLRunMount), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
			t.Fatalf("sub-plain %s err=%v, want ENOENT", mountspec.SSLRunMount, err)
		}

		sub1Root := sub1.rootMount.Root(ctx)
		defer sub1Root.DecRef(ctx)
		sub2Root := sub2.rootMount.Root(ctx)
		defer sub2Root.DecRef(ctx)

		st1, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(sub1Root, mountspec.CACertsFilePath), &vfs.StatOptions{})
		if err != nil {
			t.Fatal(err)
		}
		st2, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(sub2Root, mountspec.CACertsFilePath), &vfs.StatOptions{})
		if err != nil || st1.Ino != st2.Ino || st1.DevMinor != st2.DevMinor {
			t.Fatalf("subcontainers did not share CA tmpfs: st1=%+v st2=%+v err=%v", st1, st2, err)
		}

		// Open FD mid-read survives atomic update to pemV2; new opens in both subcontainers read pemV2.
		openFD, err := vfsObj.OpenAt(ctx, r.RootCreds, decorFSProbePath(sub1Root, mountspec.CACertsFilePath), &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		defer openFD.DecRef(ctx)
		var prefix [24]byte
		if n, err := openFD.Read(ctx, usermem.BytesIOSequence(prefix[:]), vfs.ReadOptions{}); err != nil || n != int64(len(prefix)) {
			t.Fatalf("prefix read n=%d err=%v", n, err)
		}
		if err := r.UpdateCACerts(pemV2); err != nil {
			t.Fatal(err)
		}
		if rest, err := readRemainingVFS(ctx, openFD); err != nil || string(prefix[:])+rest != string(pemV1) {
			t.Fatalf("open FD did not preserve pemV1: err=%v", err)
		}
		for _, subRoot := range []vfs.VirtualDentry{sub1Root, sub2Root} {
			stAfter, err := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(subRoot, mountspec.CACertsFilePath), &vfs.StatOptions{})
			if err != nil || stAfter.Ino == st1.Ino || stAfter.Size != uint64(len(pemV2)) {
				t.Fatalf("stat after update = (%+v, %v)", stAfter, err)
			}
			if got, err := readGuestAllString(ctx, vfsObj, r.RootCreds, subRoot, mountspec.CACertsFilePath); err != nil || got != string(pemV2) {
				t.Fatalf("read after update len=%d err=%v, want %d", len(got), err, len(pemV2))
			}
		}

		// Same-content update is a no-op (inode unchanged).
		stNoopBefore, _ := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(sub1Root, mountspec.CACertsFilePath), &vfs.StatOptions{})
		if err := r.UpdateCACerts(pemV2); err != nil {
			t.Fatal(err)
		}
		stNoopAfter, _ := vfsObj.StatAt(ctx, r.RootCreds, decorFSProbePath(sub1Root, mountspec.CACertsFilePath), &vfs.StatOptions{})
		if stNoopAfter.Ino != stNoopBefore.Ino {
			t.Fatalf("same-content update replaced inode: %d -> %d", stNoopBefore.Ino, stNoopAfter.Ino)
		}
	}()

	// Destroy all subcontainers: root checkpoints cleanly without ghost tmpfs, and sub-ca-3 sees pemV3.
	for _, id := range []string{"sub-ca-1", "sub-ca-2", "sub-plain"} {
		if err := r.DestroySubcontainer(id); err != nil {
			t.Fatal(err)
		}
	}
	if err := r.UpdateCACerts(pemV3); err != nil {
		t.Fatal(err)
	}
	ckptPath := saveCheckpointToFile(t, r)
	img, err := OpenImage(ckptPath)
	if err != nil {
		t.Fatal(err)
	}
	if img.Metadata[metadataCACerts] != "false" {
		_ = img.Close()
		t.Fatalf("metadata %s = %q, want false", metadataCACerts, img.Metadata[metadataCACerts])
	}
	_ = img.Close()

	sub3 := makeSub("sub-ca-3", true)
	sub3Root := sub3.rootMount.Root(ctx)
	defer sub3Root.DecRef(ctx)
	if got, err := readGuestAllString(ctx, vfsObj, r.RootCreds, sub3Root, mountspec.CACertsFilePath); err != nil || got != string(pemV3) {
		t.Fatalf("sub-ca-3 read len=%d err=%v, want %d", len(got), err, len(pemV3))
	}
}

func TestCACertsCheckpointRestoreRefreshAndPostRestoreSubcontainer(t *testing.T) {
	pemV1, pemV2, pemV3 := testPEMBundle("CK1", 2), testPEMBundle("CK2", 3), testPEMBundle("CK3", 4)

	checkpointRoot := func(dataDir, rootfs, id string, enabled bool, pemData []byte, openFDNum int32) (string, *specs.Spec, Sources, []byte) {
		t.Helper()
		spec := multiContainerSpec(rootfs, id)
		spec.Process.Args = []string{mountspec.MountPath + "/" + mountspec.InitResourcePath}
		if enabled {
			spec.Annotations[mountspec.CACertsAnnotation] = "true"
		}
		sources, err := SourcesForSpec(spec, nil)
		if err != nil {
			t.Fatal(err)
		}
		r, err := NewWithOptions(checkpointProbePlatform{}, spec, 1, nil, testCoreResources(t), dataDir, sources, RuntimeOptions{CACertsPEM: pemData})
		if err != nil {
			t.Fatal(err)
		}
		if err := r.Stage(id, bootProbeStdio(t)); err != nil {
			r.Close()
			t.Fatal(err)
		}
		var prefix []byte
		if openFDNum >= 0 {
			ctx := r.Kernel.SupervisorContext()
			root := r.rootMount.Root(ctx)
			caFD, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, decorFSProbePath(root, mountspec.CACertsFilePath), &vfs.OpenOptions{Flags: linux.O_RDONLY})
			root.DecRef(ctx)
			if err != nil {
				r.Close()
				t.Fatal(err)
			}
			prefix = make([]byte, 16)
			if n, err := caFD.Read(ctx, usermem.BytesIOSequence(prefix), vfs.ReadOptions{}); err != nil || n != int64(len(prefix)) {
				caFD.DecRef(ctx)
				r.Close()
				t.Fatalf("prefix read n=%d err=%v", n, err)
			}
			if _, err := r.fdTable.NewFDAt(ctx, openFDNum, caFD, kernel.FDFlags{}); err != nil {
				caFD.DecRef(ctx)
				r.Close()
				t.Fatal(err)
			}
			caFD.DecRef(ctx)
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
		return ckptPath, spec, sources, prefix
	}

	// Enabled root: saved FD retains pemV1 across restore while new open gets pemV2, then hot-updates to pemV3.
	dataDir, rootfs := t.TempDir(), t.TempDir()
	const savedFDNum int32 = 42
	ckptOn, specOn, srcOn, savedPrefix := checkpointRoot(dataDir, rootfs, "ckpt-ca-on", true, pemV1, savedFDNum)

	// Mismatched toggle or missing PEM fails before loading.
	mismatchSpec := multiContainerSpec(rootfs, "ckpt-ca-on")
	mismatchSpec.Process.Args = specOn.Process.Args
	for _, tc := range []struct {
		spec *specs.Spec
		opts RuntimeOptions
	}{
		{mismatchSpec, RuntimeOptions{}},
		{specOn, RuntimeOptions{}},
	} {
		img, err := OpenImage(ckptOn)
		if err != nil {
			t.Fatal(err)
		}
		mem, err := newMemoryFile()
		if err != nil {
			_ = img.Close()
			t.Fatal(err)
		}
		_, rerr := RestoreWithOptions(checkpointProbePlatform{}, tc.spec, mem, testCoreResources(t), dataDir, srcOn, img, bootProbeStdio(t), tc.opts)
		_ = img.Close()
		if rerr == nil {
			t.Fatal("Restore unexpectedly succeeded with mismatched CA config or empty PEM")
		}
	}

	imgOn, err := OpenImage(ckptOn)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = imgOn.Close() }()
	memOn, err := newMemoryFile()
	if err != nil {
		t.Fatal(err)
	}
	restored, err := RestoreWithOptions(checkpointProbePlatform{}, specOn, memOn, testCoreResources(t), dataDir, srcOn, imgOn, bootProbeStdio(t), RuntimeOptions{CACertsPEM: pemV2})
	if err != nil {
		t.Fatalf("RestoreWithOptions: %v", err)
	}
	defer restored.Close()

	rCtx := restored.Kernel.SupervisorContext()
	rVFS := restored.Kernel.VFS()
	savedFD, _ := restored.initTG.Leader().FDTable().Get(savedFDNum)
	if savedFD == nil {
		t.Fatalf("restored init missing FD %d", savedFDNum)
	}
	rest, err := readRemainingVFS(rCtx, savedFD)
	savedFD.DecRef(rCtx)
	if err != nil || string(savedPrefix)+rest != string(pemV1) {
		t.Fatalf("restored open FD did not preserve pemV1: err=%v", err)
	}
	rRoot := restored.rootMount.Root(rCtx)
	defer rRoot.DecRef(rCtx)
	if got, err := readGuestAllString(rCtx, rVFS, restored.RootCreds, rRoot, mountspec.CACertsFilePath); err != nil || got != string(pemV2) {
		t.Fatalf("refreshed bundle len=%d err=%v, want %d", len(got), err, len(pemV2))
	}
	if execEnv, err := restored.applyContainerEnv(false, restored.caCertsEnabled, nil); err != nil || envValue(execEnv, "SSL_CERT_FILE") != mountspec.CACertsFilePath {
		t.Fatalf("post-restore exec env = (%v, %v)", execEnv, err)
	}
	if err := restored.UpdateCACerts(pemV3); err != nil {
		t.Fatal(err)
	}
	if got, err := readGuestAllString(rCtx, rVFS, restored.RootCreds, rRoot, mountspec.CACertsFilePath); err != nil || got != string(pemV3) {
		t.Fatalf("post-restore UpdateCACerts len=%d err=%v, want %d", len(got), err, len(pemV3))
	}

	// Disabled root restored, then post-restore subcontainer opts into dev.asl.ca-certs=true.
	offData, offRoot := t.TempDir(), t.TempDir()
	ckptOff, specOff, srcOff, _ := checkpointRoot(offData, offRoot, "ckpt-ca-off", false, nil, -1)
	imgOff, err := OpenImage(ckptOff)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = imgOff.Close() }()
	memOff, err := newMemoryFile()
	if err != nil {
		t.Fatal(err)
	}
	restoredOff, err := RestoreWithOptions(checkpointProbePlatform{}, specOff, memOff, testCoreResources(t), offData, srcOff, imgOff, bootProbeStdio(t), RuntimeOptions{})
	if err != nil {
		t.Fatal(err)
	}
	defer restoredOff.Close()
	restoredOff.mu.Lock()
	restoredOff.started = true
	restoredOff.mu.Unlock()
	defer func() {
		restoredOff.mu.Lock()
		restoredOff.started = false
		restoredOff.mu.Unlock()
	}()
	if err := restoredOff.UpdateCACerts(pemV2); err != nil {
		t.Fatal(err)
	}
	subSpec := multiContainerSpec(t.TempDir(), "post-restore-ca")
	subSpec.Annotations[mountspec.CACertsAnnotation] = "true"
	subSrc, err := SourcesForSpec(subSpec, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := restoredOff.CreateSubcontainer("post-restore-ca", subSpec, subSrc, SubcontainerOptions{}); err != nil {
		t.Fatal(err)
	}
	offCtx := restoredOff.Kernel.SupervisorContext()
	subRoot := restoredOff.subs["post-restore-ca"].rootMount.Root(offCtx)
	defer subRoot.DecRef(offCtx)
	if got, err := readGuestAllString(offCtx, restoredOff.Kernel.VFS(), restoredOff.RootCreds, subRoot, mountspec.CACertsFilePath); err != nil || got != string(pemV2) {
		t.Fatalf("post-restore subcontainer bundle len=%d err=%v, want %d", len(got), err, len(pemV2))
	}
}
