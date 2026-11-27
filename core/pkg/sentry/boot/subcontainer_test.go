//go:build linux || android

package boot

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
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
			MultiContainerAnnotation: "true",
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
	r, err := New(bootProbePlatform{}, specA, 1, nil, assets.New(nil), dataDir, sourcesA)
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
		fd, err := r.Kernel.VFS().OpenAt(ctx, r.SetupCreds, pop, &vfs.OpenOptions{Flags: linux.O_RDONLY})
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

func TestSingleContainerRuntimeRejectsSubcontainer(t *testing.T) {
	bootProbePlatform{}.stageDecorFSRoot(t, false, func(r *Runtime, root string) {
		r.mu.Lock()
		r.started = true
		r.mu.Unlock()
		defer func() {
			r.mu.Lock()
			r.started = false
			r.mu.Unlock()
		}()
		spec := multiContainerSpec(root, "sub")
		sources, err := SourcesForSpec(spec, nil)
		if err != nil {
			t.Fatal(err)
		}
		if err := r.CreateSubcontainer("sub", spec, sources, SubcontainerOptions{}); err == nil {
			t.Fatal("CreateSubcontainer succeeded on non-multi-container Runtime")
		}
	})
}
