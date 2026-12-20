package engine

import (
	"encoding/json"
	"errors"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/mountspec"
	"github.com/containerd/errdefs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func marshalSpec(t *testing.T, namespaces ...specs.LinuxNamespace) []byte {
	t.Helper()
	spec := specs.Spec{
		Version: "1.0.2",
		Linux:   &specs.Linux{Namespaces: namespaces},
	}
	raw, err := json.Marshal(spec)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

func TestSentrySpecNamespacesAndAnnotations(t *testing.T) {
	// Standalone bridge container enables multi-container mode and network=none.
	spec, shared, err := sentrySpec(marshalSpec(t,
		specs.LinuxNamespace{Type: specs.NetworkNamespace},
		specs.LinuxNamespace{Type: specs.PIDNamespace},
	), "", "moby:bridge")
	if err != nil {
		t.Fatalf("standalone bridge spec: %v", err)
	}
	if shared != (sharedNamespaces{}) {
		t.Fatalf("standalone shared = %+v, want zero", shared)
	}
	if got := spec.Annotations[gateway.NetworkAnnotation]; got != "none" {
		t.Fatalf("network annotation = %q, want none", got)
	}
	if got := spec.Annotations[multiContainerAnnotation]; got != "true" {
		t.Fatalf("multi-container annotation = %q, want true", got)
	}

	// Host-network container uses hostinet and enables multi-container mode.
	hostSpec, shared, err := sentrySpec(marshalSpec(t, specs.LinuxNamespace{Type: specs.PIDNamespace}), "", "moby:host")
	if err != nil {
		t.Fatalf("host network spec: %v", err)
	}
	if shared != (sharedNamespaces{}) || hostSpec.Annotations[gateway.NetworkAnnotation] != "host" {
		t.Fatalf("host network spec = (%+v, %q)", shared, hostSpec.Annotations[gateway.NetworkAnnotation])
	}

	// Joined network+pid+ipc container parses PIDs and omits standalone network/multi-container annotations.
	joinedSpec, shared, err := sentrySpec(marshalSpec(t,
		specs.LinuxNamespace{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"},
		specs.LinuxNamespace{Type: specs.PIDNamespace, Path: "/proc/4242/ns/pid"},
		specs.LinuxNamespace{Type: specs.IPCNamespace, Path: "/proc/4242/ns/ipc"},
	), "", "moby:joined")
	if err != nil {
		t.Fatalf("joined spec: %v", err)
	}
	if shared != (sharedNamespaces{netPID: 4242, pidPID: 4242, ipcPID: 4242}) {
		t.Fatalf("joined shared = %+v, want all 4242", shared)
	}
	if _, ok := joinedSpec.Annotations[gateway.NetworkAnnotation]; ok {
		t.Fatalf("joined spec should not set %s", gateway.NetworkAnnotation)
	}
	if _, ok := joinedSpec.Annotations[multiContainerAnnotation]; ok {
		t.Fatalf("joined spec should not set %s", multiContainerAnnotation)
	}

	// Invalid / non-proc namespace paths are rejected with ErrNotImplemented.
	for _, bad := range []specs.LinuxNamespace{
		{Type: specs.NetworkNamespace, Path: "/var/run/netns/custom"},
		{Type: specs.NetworkNamespace, Path: "/proc/0/ns/net"},
		{Type: specs.UTSNamespace, Path: "/proc/4242/ns/uts"},
	} {
		if _, _, err := sentrySpec(marshalSpec(t, bad), "", "moby:bad"); !errors.Is(err, errdefs.ErrNotImplemented) {
			t.Fatalf("bad namespace %+v: err = %v, want ErrNotImplemented", bad, err)
		}
	}
}

func TestSentrySpecAudioAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	raw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{audioAnnotation: "true"},
		Process:     &specs.Process{Env: []string{"PATH=/usr/bin"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	spec, _, err := sentrySpec(raw, dataDir, "moby:audio")
	if err != nil {
		t.Fatalf("audio enabled spec: %v", err)
	}
	if !hasMountDestination(spec.Mounts, mountspec.PulseRunMount) {
		t.Fatalf("expected %s mount in %+v", mountspec.PulseRunMount, spec.Mounts)
	}
	wantPulseSrc := filepath.Join(dataDir, "run", "audio", "pulse")
	if !slices.ContainsFunc(spec.Mounts, func(m specs.Mount) bool {
		return m.Destination == mountspec.PulseRunMount && m.Source == wantPulseSrc
	}) {
		t.Fatalf("expected %s source %q in %+v", mountspec.PulseRunMount, wantPulseSrc, spec.Mounts)
	}
	if !hasMountDestination(spec.Mounts, mountspec.XDGRuntimeMount) {
		t.Fatalf("expected %s tmpfs mount in %+v", mountspec.XDGRuntimeMount, spec.Mounts)
	}
	if !hasEnvKey(spec.Process.Env, "PULSE_SERVER") {
		t.Fatalf("expected PULSE_SERVER in %v", spec.Process.Env)
	}
	if !hasEnvKey(spec.Process.Env, "XDG_RUNTIME_DIR") {
		t.Fatalf("expected XDG_RUNTIME_DIR in %v", spec.Process.Env)
	}

	badRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{audioAnnotation: "yes"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, "moby:audio-bad"); err == nil {
		t.Fatalf("expected error for invalid %s annotation", audioAnnotation)
	}
}

func TestSentrySpecDisplayAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	raw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{displayAnnotation: "true"},
		Process: &specs.Process{
			User: specs.User{UID: 1000, GID: 1000},
			Env:  []string{"PATH=/usr/bin", "LD_LIBRARY_PATH=/opt/custom/lib"},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	spec, _, err := sentrySpec(raw, dataDir, container)
	if err != nil {
		t.Fatalf("display enabled spec: %v", err)
	}
	if !hasMountDestination(spec.Mounts, mountspec.DisplayRunMount) {
		t.Fatalf("expected %s mount in %+v", mountspec.DisplayRunMount, spec.Mounts)
	}
	wantDisplayDir := displaySocketDir(dataDir, container)
	if !strings.HasPrefix(wantDisplayDir, filepath.Join(dataDir, "run", "display")+string(filepath.Separator)) {
		t.Fatalf("displaySocketDir = %q, want under <dataDir>/run/display", wantDisplayDir)
	}
	wantDisplaySrc := filepath.Join(wantDisplayDir, "s")
	if !slices.ContainsFunc(spec.Mounts, func(m specs.Mount) bool {
		return m.Destination == mountspec.DisplayRunMount && m.Source == wantDisplaySrc
	}) {
		t.Fatalf("expected %s source %q in %+v", mountspec.DisplayRunMount, wantDisplaySrc, spec.Mounts)
	}
	if !hasMountDestination(spec.Mounts, mountspec.XDGRuntimeMount) {
		t.Fatalf("expected %s tmpfs mount in %+v", mountspec.XDGRuntimeMount, spec.Mounts)
	}
	if got, want := spec.Annotations[virtgpuSocketAnnotation], filepath.Join(wantDisplayDir, "gpu"); got != want {
		t.Fatalf("%s = %q, want %q", virtgpuSocketAnnotation, got, want)
	}
	for _, key := range []string{"XDG_RUNTIME_DIR", "LD_LIBRARY_PATH"} {
		if !hasEnvKey(spec.Process.Env, key) {
			t.Fatalf("expected %s in %v", key, spec.Process.Env)
		}
	}
	if hasEnvKey(spec.Process.Env, "WAYLAND_DISPLAY") {
		t.Fatalf("WAYLAND_DISPLAY must not be pre-injected in KMS mode: %v", spec.Process.Env)
	}
	for _, forbidden := range []string{"GFXSTREAM_TRANSPORT", "GFXSTREAM_TESTDATA_PATH", "MG_DIR_PATH"} {
		if hasEnvKey(spec.Process.Env, forbidden) {
			t.Fatalf("private env %s must not be injected into %v", forbidden, spec.Process.Env)
		}
	}
	var gotLD string
	for _, entry := range spec.Process.Env {
		if strings.HasPrefix(entry, "LD_LIBRARY_PATH=") {
			gotLD = entry
		}
	}
	if gotLD != "LD_LIBRARY_PATH=/opt/custom/lib:/mnt/asl/opt/graphics/lib" {
		t.Fatalf("LD_LIBRARY_PATH = %q, want appended path", gotLD)
	}

	// Subcontainers sharing a sandbox network cannot enable an independent display.
	subRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{displayAnnotation: "true"},
		Linux:       &specs.Linux{Namespaces: []specs.LinuxNamespace{{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"}}},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(subRaw, dataDir, "moby:sub"); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("subcontainer display err = %v, want ErrNotImplemented", err)
	}

	// Unknown display values are rejected.
	badRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{displayAnnotation: "1"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, "moby:bad"); err == nil {
		t.Fatalf("expected error for invalid %s annotation", displayAnnotation)
	}

	// Valid custom Vulkan driver annotation is accepted when display is enabled.
	driverSpecRaw, err := json.Marshal(specs.Spec{
		Version: "1.0.2",
		Annotations: map[string]string{
			displayAnnotation:             "true",
			displayVulkanDriverAnnotation: "/data/user/0/app/files/drivers/vulkan.ad07xx.so",
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	driverSpec, _, err := sentrySpec(driverSpecRaw, dataDir, "moby:vk-driver")
	if err != nil {
		t.Fatalf("valid custom vulkan driver spec: %v", err)
	}
	if got := driverSpec.Annotations[displayVulkanDriverAnnotation]; got != "/data/user/0/app/files/drivers/vulkan.ad07xx.so" {
		t.Fatalf("driver annotation = %q", got)
	}

	// Custom Vulkan driver requires display=true and a valid absolute file path.
	for _, annotations := range []map[string]string{
		{displayVulkanDriverAnnotation: "/data/drivers/vulkan.so"},
		{displayAnnotation: "false", displayVulkanDriverAnnotation: "/data/drivers/vulkan.so"},
		{displayAnnotation: "true", displayVulkanDriverAnnotation: ""},
		{displayAnnotation: "true", displayVulkanDriverAnnotation: "relative/vulkan.so"},
		{displayAnnotation: "true", displayVulkanDriverAnnotation: "/data/drivers/"},
		{displayAnnotation: "true", displayVulkanDriverAnnotation: "/data/../vulkan.so"},
	} {
		invalidRaw, err := json.Marshal(specs.Spec{Version: "1.0.2", Annotations: annotations})
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err := sentrySpec(invalidRaw, dataDir, "moby:vk-bad"); err == nil {
			t.Fatalf("expected error for annotations %v", annotations)
		}
	}

	// docker exec inherits audio/display defaults while preserving explicit overrides.
	execTask := &task{audioEnabled: true, displayEnabled: true}
	rawProc, err := json.Marshal(specs.Process{
		Args: []string{"/bin/sh"},
		Env:  []string{"WAYLAND_DISPLAY=/custom/wl", "LD_LIBRARY_PATH=/opt/exec/lib"},
	})
	if err != nil {
		t.Fatal(err)
	}
	prepared, _, err := execTask.prepareExecProcess(rawProc)
	if err != nil {
		t.Fatalf("prepareExecProcess: %v", err)
	}
	var gotProc specs.Process
	if err := json.Unmarshal(prepared, &gotProc); err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{
		guestPulseServerEnv,
		"WAYLAND_DISPLAY=/custom/wl",
		guestXdgRuntimeDirEnv,
		"LD_LIBRARY_PATH=/opt/exec/lib:/mnt/asl/opt/graphics/lib",
	} {
		if !slices.Contains(gotProc.Env, want) {
			t.Fatalf("exec env %v missing %q", gotProc.Env, want)
		}
	}
}

func TestResolveSandboxPlanARules(t *testing.T) {
	rt := &taskRuntime{
		tasks: map[string]*task{
			"moby:root": {id: "root", container: "moby:root", pid: 5000},
			"moby:sub":  {id: "sub", container: "moby:sub", sandbox: "moby:root", pid: 5000},
			"moby:other": {
				id: "other", container: "moby:other", pid: 6000,
			},
		},
	}

	// Standalone container.
	sandbox, pidTarget, ipcTarget, err := rt.resolveSandboxLocked(sharedNamespaces{})
	if err != nil || sandbox != "" || pidTarget != "" || ipcTarget != "" {
		t.Fatalf("standalone = (%q, %q, %q, %v)", sandbox, pidTarget, ipcTarget, err)
	}

	// Network-only join prefers root container as sandbox and keeps PID/IPC isolated.
	sandbox, pidTarget, ipcTarget, err = rt.resolveSandboxLocked(sharedNamespaces{netPID: 5000})
	if err != nil || sandbox != "moby:root" || pidTarget != "" || ipcTarget != "" {
		t.Fatalf("net-only = (%q, %q, %q, %v)", sandbox, pidTarget, ipcTarget, err)
	}

	// Shared net + pid + ipc on same Sentry succeeds.
	sandbox, pidTarget, ipcTarget, err = rt.resolveSandboxLocked(sharedNamespaces{netPID: 5000, pidPID: 5000, ipcPID: 5000})
	if err != nil || sandbox != "moby:root" || pidTarget != "moby:root" || ipcTarget != "moby:root" {
		t.Fatalf("net+pid+ipc = (%q, %q, %q, %v)", sandbox, pidTarget, ipcTarget, err)
	}

	// Plan A: --pid container:<id> or --ipc container:<id> without --network container:<id> is ErrNotImplemented.
	if _, _, _, err := rt.resolveSandboxLocked(sharedNamespaces{pidPID: 5000}); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("pid without net: err = %v, want ErrNotImplemented", err)
	}
	if _, _, _, err := rt.resolveSandboxLocked(sharedNamespaces{ipcPID: 5000}); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("ipc without net: err = %v, want ErrNotImplemented", err)
	}

	// Mismatched net vs pid or ipc target is ErrNotImplemented.
	if _, _, _, err := rt.resolveSandboxLocked(sharedNamespaces{netPID: 5000, pidPID: 6000}); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("mismatched net/pid: err = %v, want ErrNotImplemented", err)
	}
	if _, _, _, err := rt.resolveSandboxLocked(sharedNamespaces{netPID: 5000, ipcPID: 6000}); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("mismatched net/ipc: err = %v, want ErrNotImplemented", err)
	}

	// Unknown net PID returns ErrNotFound.
	if _, _, _, err := rt.resolveSandboxLocked(sharedNamespaces{netPID: 9999}); !errors.Is(err, errdefs.ErrNotFound) {
		t.Fatalf("unknown net PID: err = %v, want ErrNotFound", err)
	}

	// If root task is deleted while subcontainer keeps Sentry alive, containerByPID falls back to live subcontainer.
	delete(rt.tasks, "moby:root")
	got, ok := rt.containerByPID(5000)
	if !ok || got != "moby:sub" {
		t.Fatalf("containerByPID after root removal = (%q, %v), want (moby:sub, true)", got, ok)
	}
}
