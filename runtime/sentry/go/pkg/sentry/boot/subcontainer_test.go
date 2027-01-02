//go:build linux || android

package boot

import (
	stdcontext "context"
	"os"
	"path/filepath"
	"testing"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func multiContainerSpec(root, hostname string, mounts ...specs.Mount) *specs.Spec {
	baseMounts := []specs.Mount{
		{Type: "proc", Source: "proc", Destination: "/proc"},
		{Type: "tmpfs", Source: "tmpfs", Destination: "/dev"},
		{Type: "tmpfs", Source: "tmpfs", Destination: "/tmp"},
	}
	baseMounts = append(baseMounts, mounts...)
	return &specs.Spec{
		Version:  "1.0.2",
		Hostname: hostname,
		Process: &specs.Process{
			User: specs.User{UID: 0, GID: 0},
			Cwd:  "/",
			Args: []string{"/hello"},
		},
		Root:   &specs.Root{Path: root},
		Mounts: baseMounts,
		Linux: &specs.Linux{
			Namespaces: []specs.LinuxNamespace{
				{Type: specs.PIDNamespace},
				{Type: specs.UTSNamespace},
				{Type: specs.IPCNamespace},
				{Type: specs.MountNamespace},
			},
		},
		Annotations: map[string]string{
			mountspec.MultiContainerAnnotation: "true",
		},
	}
}

func TestMultiContainerSubcontainerNamespacesAndMounts(t *testing.T) {
	dataDir := t.TempDir()
	rootA := t.TempDir()
	rootB := t.TempDir()
	rootC := t.TempDir()
	if err := os.WriteFile(filepath.Join(rootA, "marker"), []byte("container-a"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(rootB, "marker"), []byte("container-b"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(rootC, "marker"), []byte("container-c"), 0o644); err != nil {
		t.Fatal(err)
	}

	specA := multiContainerSpec(rootA, "host-a",
		specs.Mount{Type: "cgroup", Destination: "/sys/fs/cgroup", Options: []string{"ro"}},
		specs.Mount{Type: "mqueue", Source: "mqueue", Destination: "/dev/mqueue"},
	)
	sourcesA, err := SourcesForSpec(specA, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := New(bootProbePlatform{}, specA, 1, nil, testCoreResources(t), dataDir, sourcesA)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()

	if r.pidNS == r.Kernel.RootPIDNamespace() {
		t.Fatal("multi-container root must run in a child PID namespace")
	}
	if err := r.Stage("root-a", bootProbeStdio(t)); err != nil {
		t.Fatal(err)
	}
	// bootProbePlatform does not execute guest code; mark kernel started to
	// exercise subcontainer staging, namespace isolation, and teardown.
	r.mu.Lock()
	r.started = true
	r.mu.Unlock()

	// Subcontainer B: isolated PID, UTS, IPC, and Mount namespaces.
	specB := multiContainerSpec(rootB, "host-b",
		specs.Mount{Type: "cgroup", Destination: "/sys/fs/cgroup", Options: []string{"ro"}},
		specs.Mount{Type: "mqueue", Source: "mqueue", Destination: "/dev/mqueue"},
	)
	sourcesB, err := SourcesForSpec(specB, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-b", specB, sourcesB, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer sub-b: %v", err)
	}

	// Subcontainer C: shares PID and IPC namespaces with root-a.
	specC := multiContainerSpec(rootC, "host-c")
	sourcesC, err := SourcesForSpec(specC, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-c", specC, sourcesC, SubcontainerOptions{
		SharePID: "root-a",
		ShareIPC: "root-a",
	}); err != nil {
		t.Fatalf("CreateSubcontainer sub-c: %v", err)
	}

	subB := r.subs["sub-b"]
	subC := r.subs["sub-c"]
	if subB.pidNS == r.pidNS || subB.pidNS == r.Kernel.RootPIDNamespace() {
		t.Fatal("sub-b must have its own child PID namespace")
	}
	if subB.utsNS == r.utsNS || subB.utsNS.HostName() != "host-b" {
		t.Fatalf("sub-b UTS = %q, want isolated host-b", subB.utsNS.HostName())
	}
	if subB.ipcNS == r.ipcNS {
		t.Fatal("sub-b must have its own IPC namespace")
	}
	if subC.pidNS != r.pidNS {
		t.Fatal("sub-c must share root-a PID namespace")
	}
	if subC.ipcNS != r.ipcNS {
		t.Fatal("sub-c must share root-a IPC namespace")
	}
	if subC.utsNS == r.utsNS || subC.utsNS.HostName() != "host-c" {
		t.Fatalf("sub-c UTS = %q, want isolated host-c", subC.utsNS.HostName())
	}

	// Each container's MountNamespace reads its own /marker file.
	readMarker := func(mns *vfs.MountNamespace) string {
		t.Helper()
		ctx := r.Kernel.SupervisorContext()
		root := mns.Root(ctx)
		defer root.DecRef(ctx)
		pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse("/marker")}
		fd, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, pop, &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatalf("open /marker: %v", err)
		}
		defer fd.DecRef(ctx)
		buf := make([]byte, 32)
		n, err := fd.PRead(ctx, usermem.BytesIOSequence(buf), 0, vfs.ReadOptions{})
		if err != nil {
			t.Fatalf("read /marker: %v", err)
		}
		return string(buf[:n])
	}
	if got := readMarker(r.rootMount); got != "container-a" {
		t.Fatalf("root-a /marker = %q, want container-a", got)
	}
	if got := readMarker(subB.rootMount); got != "container-b" {
		t.Fatalf("sub-b /marker = %q, want container-b", got)
	}
	if got := readMarker(subC.rootMount); got != "container-c" {
		t.Fatalf("sub-c /marker = %q, want container-c", got)
	}

	// Subcontainer B has its own cgroup /sub-b under every controller.
	groupsB, err := r.initialCgroupsFor("sub-b", specB)
	if err != nil || len(groupsB) != len(kernel.CgroupCtrls) {
		t.Fatalf("sub-b cgroups: %v %v", groupsB, err)
	}
	for g := range groupsB {
		if g.Path() != "/sub-b" {
			t.Fatalf("sub-b cgroup path = %q, want /sub-b", g.Path())
		}
	}

	// DestroySubcontainer releases sub-b cleanly while leaving sub-c intact.
	if err := r.DestroySubcontainer("sub-b"); err != nil {
		t.Fatalf("DestroySubcontainer sub-b: %v", err)
	}
	if _, exists := r.subs["sub-b"]; exists {
		t.Fatal("sub-b still registered after DestroySubcontainer")
	}
	if _, err := r.Kernel.CgroupRegistry().FindCgroup(r.Kernel.SupervisorContext(), kernel.CgroupControllerPIDs, "/sub-b"); err == nil {
		t.Fatal("sub-b cgroup directory still exists after DestroySubcontainer")
	}
	if _, exists := r.subs["sub-c"]; !exists {
		t.Fatal("sub-c disappeared after destroying sub-b")
	}
	// Reset started before Close() so Close does not call WaitExited on unstarted Kernel.
	r.mu.Lock()
	r.started = false
	r.mu.Unlock()
}

func TestMultiContainerSharedShmAndReadPathFor(t *testing.T) {
	dataDir := t.TempDir()
	rootA := t.TempDir()
	rootB := t.TempDir()
	rootC := t.TempDir()
	rootRO := t.TempDir()
	if err := os.WriteFile(filepath.Join(rootA, "etc_passwd"), []byte("root:x:0:0::/root:/bin/sh\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("/etc_passwd", filepath.Join(rootA, "passwd_link")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(rootC, "sub_only"), []byte("hello-sub-c"), 0o644); err != nil {
		t.Fatal(err)
	}

	shmMount := specs.Mount{Type: "tmpfs", Source: "shm", Destination: "/dev/shm", Options: []string{"rw", "size=67108864"}}
	shmROMount := specs.Mount{Type: "tmpfs", Source: "shm", Destination: "/dev/shm", Options: []string{"ro", "size=67108864"}}

	specA := multiContainerSpec(rootA, "host-a", shmMount)
	sourcesA, err := SourcesForSpec(specA, nil)
	if err != nil {
		t.Fatal(err)
	}
	r, err := New(bootProbePlatform{}, specA, 1, nil, testCoreResources(t), dataDir, sourcesA)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if err := r.Stage("root-a", bootProbeStdio(t)); err != nil {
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

	// Isolated sub-b gets its own /dev/shm tmpfs.
	specB := multiContainerSpec(rootB, "host-b", shmMount)
	sourcesB, err := SourcesForSpec(specB, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-b", specB, sourcesB, SubcontainerOptions{}); err != nil {
		t.Fatalf("CreateSubcontainer sub-b: %v", err)
	}
	// Shared-IPC sub-c connects to root-a's native /dev/shm tmpfs.
	specC := multiContainerSpec(rootC, "host-c", shmMount)
	sourcesC, err := SourcesForSpec(specC, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-c", specC, sourcesC, SubcontainerOptions{ShareIPC: "root-a"}); err != nil {
		t.Fatalf("CreateSubcontainer sub-c: %v", err)
	}
	// Shared-IPC sub-ro connects to root-a's /dev/shm read-only.
	specRO := multiContainerSpec(rootRO, "host-ro", shmROMount)
	sourcesRO, err := SourcesForSpec(specRO, nil)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.CreateSubcontainer("sub-ro", specRO, sourcesRO, SubcontainerOptions{ShareIPC: "root-a"}); err != nil {
		t.Fatalf("CreateSubcontainer sub-ro: %v", err)
	}

	ctx := r.Kernel.SupervisorContext()
	rootAView := r.rootMount.Root(ctx)
	defer rootAView.DecRef(ctx)
	if err := r.writeVFSFile(ctx, rootAView, "/dev/shm/token", "shared-shm-42", 0o644); err != nil {
		t.Fatalf("write root-a /dev/shm/token: %v", err)
	}

	// Mark subcontainers started so ReadPathFor exercises container lookup.
	r.mu.Lock()
	r.subs["sub-b"].started = true
	r.subs["sub-c"].started = true
	r.subs["sub-ro"].started = true
	r.mu.Unlock()
	defer func() {
		r.mu.Lock()
		for _, sub := range r.subs {
			sub.started = false
		}
		r.mu.Unlock()
	}()

	// sub-c and sub-ro observe root-a's /dev/shm/token; isolated sub-b does not.
	gotC, err := r.ReadPathFor(stdcontext.Background(), "sub-c", "/dev/shm/token", 64)
	if err != nil || string(gotC.GetData()) != "shared-shm-42" {
		t.Fatalf("sub-c /dev/shm/token = (%v, %v), want shared-shm-42", gotC, err)
	}
	gotRO, err := r.ReadPathFor(stdcontext.Background(), "sub-ro", "/dev/shm/token", 64)
	if err != nil || string(gotRO.GetData()) != "shared-shm-42" {
		t.Fatalf("sub-ro /dev/shm/token = (%v, %v), want shared-shm-42", gotRO, err)
	}
	gotB, err := r.ReadPathFor(stdcontext.Background(), "sub-b", "/dev/shm/token", 64)
	if err != nil || gotB.GetError().GetStatus() != hostedpb.FileStatus_FILE_STATUS_NOT_FOUND {
		t.Fatalf("isolated sub-b /dev/shm/token = (%v, %v), want NOT_FOUND", gotB, err)
	}
	// sub-ro honors read-only mount options independently of root-a's rw mount.
	subRORoot := r.subs["sub-ro"].rootMount.Root(ctx)
	defer subRORoot.DecRef(ctx)
	if err := r.writeVFSFile(ctx, subRORoot, "/dev/shm/ro-fail", "x", 0o644); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("write sub-ro /dev/shm/ro-fail err = %v, want EROFS", err)
	}

	// ReadPathFor edge cases: symlink follow, subcontainer rootfs, size cap, non-regular file.
	gotLink, err := r.ReadPathFor(stdcontext.Background(), "root-a", "/passwd_link", 64)
	if err != nil || string(gotLink.GetData()) != "root:x:0:0::/root:/bin/sh\n" {
		t.Fatalf("ReadPathFor(/passwd_link) = (%v, %v)", gotLink, err)
	}
	gotSub, err := r.ReadPathFor(stdcontext.Background(), "sub-c", "/sub_only", 64)
	if err != nil || string(gotSub.GetData()) != "hello-sub-c" {
		t.Fatalf("ReadPathFor(sub-c, /sub_only) = (%v, %v)", gotSub, err)
	}
	tooSmall, err := r.ReadPathFor(stdcontext.Background(), "sub-c", "/sub_only", 4)
	if err != nil || tooSmall.GetError().GetStatus() != hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT {
		t.Fatalf("ReadPathFor exceeding maxBytes = (%v, %v), want INVALID_ARGUMENT", tooSmall, err)
	}
	overCap, err := r.ReadPathFor(stdcontext.Background(), "sub-c", "/sub_only", maxReadPathBytes+1)
	if err != nil || overCap.GetError().GetStatus() != hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT {
		t.Fatalf("ReadPathFor > 512KiB = (%v, %v), want INVALID_ARGUMENT", overCap, err)
	}
	dirRes, err := r.ReadPathFor(stdcontext.Background(), "root-a", "/dev/shm", 64)
	if err != nil || dirRes.GetError().GetStatus() != hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT {
		t.Fatalf("ReadPathFor(dir) = (%v, %v), want INVALID_ARGUMENT", dirRes, err)
	}
}
