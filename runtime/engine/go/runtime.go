package engine

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	eventstypes "github.com/containerd/containerd/api/events"
	"github.com/containerd/containerd/v2/core/events"
	"github.com/containerd/containerd/v2/core/runtime"
	"github.com/containerd/containerd/v2/pkg/namespaces"
	"github.com/containerd/containerd/v2/pkg/protobuf"
	"github.com/containerd/containerd/v2/plugins"
	"github.com/containerd/errdefs"
	"github.com/containerd/log"
	"github.com/containerd/plugin"
	"github.com/containerd/plugin/registry"
	ocispec "github.com/opencontainers/image-spec/specs-go/v1"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

// taskRuntime is containerd's task runtime, the RuntimePluginV2 "task" that
// the tasks service drives. Where containerd starts a shim process that runs
// runc, each task here is an ASL container run by Host, and the runtime
// publishes the task events that a shim would.
type taskRuntime struct {
	host      Host
	dataDir   string
	publisher events.Publisher

	mu sync.Mutex
	// tasks is keyed by ASL container ID, which encodes the namespace.
	tasks map[string]*task
}

func newTaskRuntime(host Host, dataDir string) *taskRuntime {
	return &taskRuntime{host: host, dataDir: dataDir, tasks: make(map[string]*task)}
}

func (rt *taskRuntime) register(supported []ocispec.Platform) {
	registry.Register(&plugin.Registration{
		Type:     plugins.RuntimePluginV2,
		ID:       "task",
		Requires: []plugin.Type{plugins.EventPlugin},
		InitFn: func(ic *plugin.InitContext) (any, error) {
			ic.Meta.Platforms = append(ic.Meta.Platforms, supported...)
			ep, err := ic.GetSingle(plugins.EventPlugin)
			if err != nil {
				return nil, err
			}
			rt.publisher = ep.(events.Publisher)
			return rt, nil
		},
	})
}

// containerID returns the ASL container ID of a task. Task IDs are unique
// only within a containerd namespace.
func containerID(namespace, taskID string) string {
	return namespace + ":" + taskID
}

func (*taskRuntime) ID() string {
	return plugins.RuntimePluginV2.String() + ".task"
}

func (rt *taskRuntime) Create(ctx context.Context, taskID string, opts runtime.CreateOpts) (runtime.Task, error) {
	namespace, err := namespaces.NamespaceRequired(ctx)
	if err != nil {
		return nil, err
	}
	container := containerID(namespace, taskID)
	spec, shared, err := sentrySpec(opts.Spec.GetValue(), rt.dataDir, container)
	if err != nil {
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	encoded, err := json.Marshal(spec)
	if err != nil {
		cleanupContainerSocketDirs(rt.dataDir, container, true)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	rootfs, err := encodeRootfs(opts.Rootfs)
	if err != nil {
		cleanupContainerSocketDirs(rt.dataDir, container, true)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	var consoleSize *specs.Box
	if spec.Process != nil {
		consoleSize = spec.Process.ConsoleSize
	}
	t := &task{
		runtime:          rt,
		namespace:        namespace,
		id:               taskID,
		container:        container,
		io:               opts.IO,
		checkpoint:       opts.Checkpoint,
		removeCheckpoint: opts.Checkpoint != "" && !opts.RestoreFromPath,
		limits:           specLimits(spec),
		audioEnabled:     spec.Annotations[audioAnnotation] == "true",
		graphicsEnabled:  spec.Annotations[graphicsAnnotation] == "true",
		status:           runtime.CreatedStatus,
		creating:         true,
		exited:           make(chan struct{}),
		execs:            make(map[string]*execProcess),
	}
	rt.mu.Lock()
	if _, ok := rt.tasks[t.container]; ok {
		rt.mu.Unlock()
		return nil, fmt.Errorf("task %s: %w", taskID, errdefs.ErrAlreadyExists)
	}
	sandboxID, pidTargetID, ipcTargetID, err := rt.resolveSandboxLocked(shared)
	if err != nil {
		rt.mu.Unlock()
		cleanupContainerSocketDirs(rt.dataDir, t.container, true)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	if sandboxID != "" && opts.Checkpoint != "" {
		rt.mu.Unlock()
		cleanupContainerSocketDirs(rt.dataDir, t.container, true)
		return nil, fmt.Errorf("task %s: checkpoint restore into a shared-network sandbox: %w", taskID, errdefs.ErrNotImplemented)
	}
	t.sandbox, t.pidTarget, t.ipcTarget = sandboxID, pidTargetID, ipcTargetID
	rt.tasks[t.container] = t
	rt.mu.Unlock()
	if err := t.create(ctx, encoded, rootfs, consoleSize); err != nil {
		rt.remove(t)
		t.cleanupCheckpoint()
		cleanupContainerSocketDirs(rt.dataDir, t.container, true)
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	t.finishCreate(ctx)
	return t, nil
}

const (
	// hostUDSAnnotation is the runsc flag --host-uds as an annotation.
	hostUDSAnnotation = "dev.gvisor.flag.host-uds"
	// multiContainerAnnotation mirrors boot.MultiContainerAnnotation so this
	// package builds without importing linux-only boot code.
	multiContainerAnnotation       = "dev.asl.sandbox.multi-container"
	audioAnnotation                = "dev.asl.audio"
	guestPulseServerEnv            = "PULSE_SERVER=unix:" + mountspec.PulseRunMount + "/native"
	graphicsAnnotation             = "dev.asl.graphics"
	graphicsVulkanDriverAnnotation = "dev.asl.graphics.vulkan-driver"
	fontsAnnotation                = "dev.asl.fonts"
	caCertsAnnotation              = "dev.asl.ca-certs"
	virtgpuSocketAnnotation        = "dev.asl.virtgpu.socket"
	tpmAnnotation                  = "dev.asl.tpm"
	tpmNameAnnotation              = "dev.asl.tpm.name"
	tpmSocketAnnotation            = "dev.asl.tpm.socket"
	bluetoothAnnotation            = "dev.asl.bluetooth"
	bluetoothSocketAnnotation      = "dev.asl.bluetooth.socket"
	usbAnnotation                  = "dev.asl.usb"
	inferenceAnnotation            = "dev.asl.inference"
	inferenceSocketAnnotation      = "dev.asl.inference.socket"
	guestXdgRuntimeDirEnv          = "XDG_RUNTIME_DIR=" + mountspec.XDGRuntimeMount
	guestGraphicsLibraryDir        = mountspec.OptMountPath + "/graphics/lib"
)

// sentrySpec decodes the OCI spec of a task, extracts joined namespace targets,
// and sets the runsc/asl annotations that the engine chooses; an annotation
// already present in the spec takes precedence:
//   - for standalone containers: the network (see sentryNetwork) and
//     multi-container PID namespace isolation so later containers can join;
//   - host-uds=open: bind mounts may carry host Unix sockets, such as the
//     Docker API socket of a management UI, which a runc container connects
//     to. Sockets that the container binds stay inside its Sentry;
//   - dev.asl.audio=true: bind-mounts the global AudioRole socket directory
//     and sets PULSE_SERVER when not explicitly overridden;
//   - dev.asl.graphics=true: bind-mounts the per-container GraphicsRole agent
//     socket directory, configures Sentry's virtual /dev/dri/card0 + renderD128
//     KMS/Kumquat and /dev/input/event0..3 bridges, prepares
//     dev.asl.codec.socket unless dev.asl.codec is explicitly set to "false"
//     (leaving dev.asl.codec unset for AUTO linkage), and injects default
//     display environment variables;
//   - dev.asl.codec=true: prepares the shared CodecRole socket directory and
//     configures Sentry's virtual /dev/video32 (decoder) and /dev/video33
//     (encoder) nodes;
//   - dev.asl.camera=true: prepares the shared CameraRole socket directory and
//     configures Sentry's virtual /dev/video0..N capture nodes;
//   - dev.asl.tpm=true: prepares the per-container TpmRole socket directory
//     and configures Sentry's virtual /dev/tpm0 + /dev/tpmrm0 bridge (optional
//     dev.asl.tpm.name selects a named persistent TPM state);
//   - dev.asl.bluetooth=true: ensures the shared BluetoothRole socket
//     directory exists and configures Sentry's virtual AF_BLUETOOTH stack and
//     /sys/class/bluetooth/hci0 controller;
//   - dev.asl.usb=true: validates the USB raw passthrough toggle (rejected on
//     shared-network subcontainers) so Sentry enables its in-process UsbManager
//     bridge and virtual /dev/bus/usb, /sys/bus/usb, /run/udev, and uevent hub;
//   - dev.asl.inference=true: prepares per-container InferenceRole socket and
//     model directories (preserving native tmpfs /dev/shm) and wires Sentry's
//     host-only P2P D-Bus shm exporter socket;
//   - dev.asl.fonts=true|false: validates the optional font-sharing toggle
//     (allowed on both standalone and shared-network subcontainers; Sentry
//     handles mounting /mnt/asl/opt/fonts and injecting FONTCONFIG_FILE);
//   - dev.asl.ca-certs=true|false: validates the optional host CA certificate
//     sync toggle (allowed on both standalone and shared-network subcontainers;
//     Sentry handles projecting /mnt/asl/run/ssl/ca-certificates.crt and
//     injecting SSL_CERT_FILE).
func sentrySpec(raw []byte, dataDir, container string) (*specs.Spec, sharedNamespaces, error) {
	var spec specs.Spec
	if err := json.Unmarshal(raw, &spec); err != nil {
		return nil, sharedNamespaces{}, fmt.Errorf("decoding the OCI spec: %w", err)
	}
	shared, err := parseSharedNamespaces(&spec)
	if err != nil {
		return nil, sharedNamespaces{}, err
	}
	if spec.Annotations == nil {
		spec.Annotations = make(map[string]string)
	}
	if shared.netPID == 0 {
		if _, ok := spec.Annotations[gateway.NetworkAnnotation]; !ok {
			spec.Annotations[gateway.NetworkAnnotation] = sentryNetwork(&spec)
		}
		if _, ok := spec.Annotations[multiContainerAnnotation]; !ok {
			spec.Annotations[multiContainerAnnotation] = "true"
		}
	}
	if rawBind, ok := spec.Annotations[gateway.NetworkBindAnnotation]; ok {
		if shared.netPID != 0 {
			return nil, sharedNamespaces{}, fmt.Errorf("%s is not supported on shared-network subcontainers: %w", gateway.NetworkBindAnnotation, errdefs.ErrNotImplemented)
		}
		if _, err := gateway.ParseNetworkBind(rawBind); err != nil {
			return nil, sharedNamespaces{}, fmt.Errorf("invalid %s annotation %q: %w", gateway.NetworkBindAnnotation, rawBind, err)
		}
	}
	if _, ok := spec.Annotations[hostUDSAnnotation]; !ok {
		spec.Annotations[hostUDSAnnotation] = "open"
	}
	if err := configureAudio(&spec, dataDir); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := validateBoolAnnotation(&spec, fontsAnnotation); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := validateBoolAnnotation(&spec, caCertsAnnotation); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureGraphics(&spec, dataDir, container, shared.netPID != 0); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureCodec(&spec, dataDir, shared.netPID != 0); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureSingletonSocket(&spec, dataDir, shared.netPID != 0, cameraAnnotation, cameraSocketAnnotation, "camera", "camera"); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureTpm(&spec, dataDir, container, shared.netPID != 0); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureSingletonSocket(&spec, dataDir, shared.netPID != 0, bluetoothAnnotation, bluetoothSocketAnnotation, "bluetooth", "bt.sock"); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := validateStandaloneBoolAnnotation(&spec, usbAnnotation, shared.netPID != 0); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureInference(&spec, dataDir, container, shared.netPID != 0); err != nil {
		return nil, sharedNamespaces{}, err
	}
	return &spec, shared, nil
}

func validateBoolAnnotation(spec *specs.Spec, key string) error {
	value, ok := spec.Annotations[key]
	if !ok || value == "true" || value == "false" {
		return nil
	}
	return fmt.Errorf("invalid %s annotation %q", key, value)
}

func validateStandaloneBoolAnnotation(spec *specs.Spec, key string, isSubcontainer bool) error {
	if err := validateBoolAnnotation(spec, key); err != nil {
		return err
	}
	if isSubcontainer && spec.Annotations[key] == "true" {
		return fmt.Errorf("%s is not supported on shared-network subcontainers: %w", key, errdefs.ErrNotImplemented)
	}
	return nil
}

func configureAudio(spec *specs.Spec, dataDir string) error {
	value, ok := spec.Annotations[audioAnnotation]
	if !ok || value == "false" {
		return nil
	}
	if value != "true" {
		return fmt.Errorf("invalid %s annotation %q", audioAnnotation, value)
	}
	if dataDir == "" {
		return fmt.Errorf("%s requested without host data directory", audioAnnotation)
	}
	// Create the permanent audio socket directory before AudioRole starts so
	// bind-mounting the host directory never races on-demand singleton startup.
	audioDir := filepath.Join(dataDir, "run", "audio")
	if err := os.MkdirAll(audioDir, 0o700); err != nil {
		return fmt.Errorf("creating audio parent directory %s: %w", audioDir, err)
	}
	pulseDir := filepath.Join(audioDir, "pulse")
	if err := os.MkdirAll(pulseDir, 0o755); err != nil {
		return fmt.Errorf("creating audio socket directory %s: %w", pulseDir, err)
	}
	if err := os.Chmod(pulseDir, 0o755); err != nil {
		return fmt.Errorf("setting permissions on %s: %w", pulseDir, err)
	}
	if !hasMountDestination(spec.Mounts, mountspec.PulseRunMount) {
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: mountspec.PulseRunMount,
			Type:        "bind",
			Source:      pulseDir,
			Options:     []string{"bind", "ro"},
		})
	}
	ensureXDGRuntimeMount(spec)
	if spec.Process != nil {
		applyAudioEnv(spec.Process)
	}
	return nil
}

func applyAudioEnv(proc *specs.Process) {
	for _, pair := range [][2]string{
		{"PULSE_SERVER", guestPulseServerEnv},
		{"XDG_RUNTIME_DIR", guestXdgRuntimeDirEnv},
	} {
		if !hasEnvKey(proc.Env, pair[0]) {
			proc.Env = append(proc.Env, pair[1])
		}
	}
}

func ensureXDGRuntimeMount(spec *specs.Spec) {
	if hasMountDestination(spec.Mounts, mountspec.XDGRuntimeMount) {
		return
	}
	var uid, gid uint32
	if spec.Process != nil {
		uid = spec.Process.User.UID
		gid = spec.Process.User.GID
	}
	spec.Mounts = append(spec.Mounts, specs.Mount{
		Destination: mountspec.XDGRuntimeMount,
		Type:        "tmpfs",
		Source:      "tmpfs",
		Options: []string{
			"nosuid",
			"nodev",
			"mode=0700",
			fmt.Sprintf("uid=%d", uid),
			fmt.Sprintf("gid=%d", gid),
		},
	})
}

// containerSocketDir derives the deterministic short host directory matching
// sys.graphics.GraphicsSockets.socketDirectory and sys.tpm.TpmPaths.socketDirectory
// so socket paths stay well below Linux's 108-byte sun_path limit.
func containerSocketDir(dataDir, kind, container string) string {
	sum := sha256.Sum256([]byte(container))
	return filepath.Join(dataDir, "run", kind, hex.EncodeToString(sum[:8]))
}

// cleanupContainerSocketDirs removes per-container socket directories created
// by sentrySpec. Delete keeps inference models/<hex16> until docker rm triggers
// InferenceDriver.onContainerRemoved; failed Create removes it immediately.
func cleanupContainerSocketDirs(dataDir, container string, removeModels bool) {
	if dataDir == "" {
		return
	}
	_ = os.RemoveAll(containerSocketDir(dataDir, "graphics", container))
	_ = os.RemoveAll(containerSocketDir(dataDir, "inference", container))
	_ = os.RemoveAll(containerSocketDir(dataDir, "tpm", container))
	if removeModels {
		key := filepath.Base(containerSocketDir(dataDir, "inference", container))
		_ = os.RemoveAll(filepath.Join(dataDir, "run", "inference", "models", key))
	}
}

func configureGraphics(spec *specs.Spec, dataDir, container string, isSubcontainer bool) error {
	driverPath, hasDriver := spec.Annotations[graphicsVulkanDriverAnnotation]
	value, ok := spec.Annotations[graphicsAnnotation]
	if !ok || value == "false" {
		if hasDriver {
			return fmt.Errorf("%s requires %s=true", graphicsVulkanDriverAnnotation, graphicsAnnotation)
		}
		return nil
	}
	if value != "true" {
		return fmt.Errorf("invalid %s annotation %q", graphicsAnnotation, value)
	}
	if hasDriver {
		if err := validateVulkanDriverPath(driverPath); err != nil {
			return fmt.Errorf("invalid %s annotation %q: %w", graphicsVulkanDriverAnnotation, driverPath, err)
		}
	}
	if isSubcontainer {
		return fmt.Errorf("%s is not supported on shared-network subcontainers: %w", graphicsAnnotation, errdefs.ErrNotImplemented)
	}
	if dataDir == "" || container == "" {
		return fmt.Errorf("%s requested without host data directory or container ID", graphicsAnnotation)
	}
	parentDir := filepath.Join(dataDir, "run", "graphics")
	if err := os.MkdirAll(parentDir, 0o700); err != nil {
		return fmt.Errorf("creating graphics parent directory %s: %w", parentDir, err)
	}
	dir := containerSocketDir(dataDir, "graphics", container)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("creating graphics directory %s: %w", dir, err)
	}
	sockDir := filepath.Join(dir, "s")
	if err := os.MkdirAll(sockDir, 0o755); err != nil {
		return fmt.Errorf("creating graphics socket directory %s: %w", sockDir, err)
	}
	if err := os.Chmod(sockDir, 0o755); err != nil {
		return fmt.Errorf("setting permissions on %s: %w", sockDir, err)
	}
	if _, ok := spec.Annotations[virtgpuSocketAnnotation]; !ok {
		spec.Annotations[virtgpuSocketAnnotation] = filepath.Join(dir, "gpu")
	}
	if !hasMountDestination(spec.Mounts, mountspec.GraphicsRunMount) {
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: mountspec.GraphicsRunMount,
			Type:        "bind",
			Source:      sockDir,
			Options:     []string{"bind", "ro"},
		})
	}
	ensureXDGRuntimeMount(spec)
	if spec.Process != nil {
		applyGraphicsEnv(spec.Process)
	}
	return nil
}

func validateVulkanDriverPath(path string) error {
	if path == "" || strings.ContainsRune(path, 0) {
		return fmt.Errorf("path must be non-empty without NUL bytes")
	}
	if !strings.HasPrefix(path, "/") || strings.HasSuffix(path, "/") {
		return fmt.Errorf("path must be an absolute file path")
	}
	parts := strings.Split(path, "/")
	for _, seg := range parts {
		if seg == ".." {
			return fmt.Errorf("path must not contain '..'")
		}
	}
	last := parts[len(parts)-1]
	if last == "" || last == "." {
		return fmt.Errorf("path must reference a driver file")
	}
	return nil
}

func configureTpm(spec *specs.Spec, dataDir, container string, isSubcontainer bool) error {
	stateName, hasName := spec.Annotations[tpmNameAnnotation]
	value, ok := spec.Annotations[tpmAnnotation]
	if !ok || value == "false" {
		if hasName {
			return fmt.Errorf("%s requires %s=true", tpmNameAnnotation, tpmAnnotation)
		}
		return nil
	}
	if value != "true" {
		return fmt.Errorf("invalid %s annotation %q", tpmAnnotation, value)
	}
	if hasName {
		if err := validateTpmName(stateName); err != nil {
			return fmt.Errorf("invalid %s annotation %q: %w", tpmNameAnnotation, stateName, err)
		}
	}
	if isSubcontainer {
		return fmt.Errorf("%s is not supported on shared-network subcontainers: %w", tpmAnnotation, errdefs.ErrNotImplemented)
	}
	if dataDir == "" || container == "" {
		return fmt.Errorf("%s requested without host data directory or container ID", tpmAnnotation)
	}
	parentDir := filepath.Join(dataDir, "run", "tpm")
	if err := os.MkdirAll(parentDir, 0o700); err != nil {
		return fmt.Errorf("creating tpm parent directory %s: %w", parentDir, err)
	}
	dir := containerSocketDir(dataDir, "tpm", container)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("creating tpm directory %s: %w", dir, err)
	}
	if _, ok := spec.Annotations[tpmSocketAnnotation]; !ok {
		spec.Annotations[tpmSocketAnnotation] = filepath.Join(dir, "tpm")
	}
	return nil
}

func configureInference(spec *specs.Spec, dataDir, container string, isSubcontainer bool) error {
	value, ok := spec.Annotations[inferenceAnnotation]
	if !ok || value == "false" {
		return nil
	}
	if value != "true" {
		return fmt.Errorf("invalid %s annotation %q", inferenceAnnotation, value)
	}
	if isSubcontainer {
		return fmt.Errorf("%s is not supported on shared-network subcontainers: %w", inferenceAnnotation, errdefs.ErrNotImplemented)
	}
	if dataDir == "" || container == "" {
		return fmt.Errorf("%s requested without host data directory or container ID", inferenceAnnotation)
	}
	runParent := filepath.Join(dataDir, "run", "inference")
	if err := os.MkdirAll(runParent, 0o700); err != nil {
		return fmt.Errorf("creating inference parent directory %s: %w", runParent, err)
	}
	modelsParent := filepath.Join(runParent, "models")
	if err := os.MkdirAll(modelsParent, 0o700); err != nil {
		return fmt.Errorf("creating inference models parent directory %s: %w", modelsParent, err)
	}
	dir := containerSocketDir(dataDir, "inference", container)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("creating inference directory %s: %w", dir, err)
	}
	sockDir := filepath.Join(dir, "s")
	if err := os.MkdirAll(sockDir, 0o755); err != nil {
		return fmt.Errorf("creating inference socket directory %s: %w", sockDir, err)
	}
	if err := os.Chmod(sockDir, 0o755); err != nil {
		return fmt.Errorf("setting permissions on %s: %w", sockDir, err)
	}
	modelsDir := filepath.Join(modelsParent, filepath.Base(dir))
	if err := os.MkdirAll(modelsDir, 0o777); err != nil {
		return fmt.Errorf("creating inference models directory %s: %w", modelsDir, err)
	}
	if err := os.Chmod(modelsDir, 0o777); err != nil {
		return fmt.Errorf("setting permissions on %s: %w", modelsDir, err)
	}
	if _, ok := spec.Annotations[inferenceSocketAnnotation]; !ok {
		spec.Annotations[inferenceSocketAnnotation] = filepath.Join(dir, "dbus.sock")
	}
	if !hasMountDestination(spec.Mounts, mountspec.InferenceRunMount) {
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: mountspec.InferenceRunMount,
			Type:        "bind",
			Source:      sockDir,
			Options:     []string{"bind", "ro"},
		})
	}
	if !hasMountDestination(spec.Mounts, mountspec.InferenceModelsMount) {
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: mountspec.InferenceModelsMount,
			Type:        "bind",
			Source:      modelsDir,
			Options:     []string{"bind", "rw"},
		})
	}
	return nil
}

func configureSingletonSocket(
	spec *specs.Spec,
	dataDir string,
	isSubcontainer bool,
	annotation, socketAnnotation, dirName, socketName string,
) error {
	value, ok := spec.Annotations[annotation]
	if !ok || value == "false" {
		return nil
	}
	if value != "true" {
		return fmt.Errorf("invalid %s annotation %q", annotation, value)
	}
	if isSubcontainer {
		return fmt.Errorf("%s is not supported on shared-network subcontainers: %w", annotation, errdefs.ErrNotImplemented)
	}
	if dataDir == "" {
		return fmt.Errorf("%s requested without host data directory", annotation)
	}
	dir := filepath.Join(dataDir, "run", dirName)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("creating %s directory %s: %w", dirName, dir, err)
	}
	if _, ok := spec.Annotations[socketAnnotation]; !ok {
		spec.Annotations[socketAnnotation] = filepath.Join(dir, socketName)
	}
	return nil
}

func validateTpmName(name string) error {
	if len(name) == 0 || len(name) > 64 {
		return fmt.Errorf("name length must be 1..64")
	}
	if name == "." || name == ".." {
		return fmt.Errorf("name must not be '.' or '..'")
	}
	for i := range len(name) {
		c := name[i]
		isValid := (c >= 'a' && c <= 'z') ||
			(c >= 'A' && c <= 'Z') ||
			(c >= '0' && c <= '9') ||
			c == '.' || c == '_' || c == '-'
		if !isValid {
			return fmt.Errorf("name contains unsupported character %q", c)
		}
	}
	return nil
}

func applyGraphicsEnv(proc *specs.Process) {
	if !hasEnvKey(proc.Env, "XDG_RUNTIME_DIR") {
		proc.Env = append(proc.Env, guestXdgRuntimeDirEnv)
	}
	appendEnvPath(proc, "LD_LIBRARY_PATH", guestGraphicsLibraryDir)
}

func appendEnvPath(proc *specs.Process, key, dir string) {
	prefix := key + "="
	for i, entry := range proc.Env {
		if !strings.HasPrefix(entry, prefix) {
			continue
		}
		val := strings.TrimPrefix(entry, prefix)
		if val == "" {
			proc.Env[i] = prefix + dir
			return
		}
		for _, part := range strings.Split(val, ":") {
			if part == dir {
				return
			}
		}
		proc.Env[i] = entry + ":" + dir
		return
	}
	proc.Env = append(proc.Env, prefix+dir)
}

func hasMountDestination(mounts []specs.Mount, destination string) bool {
	for _, mount := range mounts {
		if filepath.Clean(mount.Destination) == destination {
			return true
		}
	}
	return false
}

func hasEnvKey(env []string, key string) bool {
	prefix := key + "="
	for _, entry := range env {
		if strings.HasPrefix(entry, prefix) {
			return true
		}
	}
	return false
}

// resolveSandboxLocked validates namespace joins under ASL's single-netns
// Sentry model (matching runsc's pod sandbox): sharing PID or IPC namespaces
// requires also sharing the same target container's network namespace.
func (rt *taskRuntime) resolveSandboxLocked(shared sharedNamespaces) (sandboxID, pidTargetID, ipcTargetID string, err error) {
	if shared.netPID == 0 {
		if shared.pidPID != 0 {
			return "", "", "", fmt.Errorf("sharing PID namespace of PID %d requires sharing its network namespace (--network container:<id>): %w", shared.pidPID, errdefs.ErrNotImplemented)
		}
		if shared.ipcPID != 0 {
			return "", "", "", fmt.Errorf("sharing IPC namespace of PID %d requires sharing its network namespace (--network container:<id>): %w", shared.ipcPID, errdefs.ErrNotImplemented)
		}
		return "", "", "", nil
	}
	sandboxID, ok := rt.containerByPIDLocked(shared.netPID)
	if !ok {
		return "", "", "", fmt.Errorf("joining network namespace of PID %d: target container not found: %w", shared.netPID, errdefs.ErrNotFound)
	}
	if shared.pidPID != 0 {
		if shared.pidPID != shared.netPID {
			return "", "", "", fmt.Errorf("sharing PID namespace of PID %d with network namespace of different container PID %d: %w", shared.pidPID, shared.netPID, errdefs.ErrNotImplemented)
		}
		pidTargetID = sandboxID
	}
	if shared.ipcPID != 0 {
		if shared.ipcPID != shared.netPID {
			return "", "", "", fmt.Errorf("sharing IPC namespace of PID %d with network namespace of different container PID %d: %w", shared.ipcPID, shared.netPID, errdefs.ErrNotImplemented)
		}
		ipcTargetID = sandboxID
	}
	return sandboxID, pidTargetID, ipcTargetID, nil
}

func (rt *taskRuntime) Get(ctx context.Context, taskID string) (runtime.Task, error) {
	namespace, err := namespaces.NamespaceRequired(ctx)
	if err != nil {
		return nil, err
	}
	rt.mu.Lock()
	defer rt.mu.Unlock()
	t, ok := rt.tasks[containerID(namespace, taskID)]
	if !ok {
		return nil, fmt.Errorf("task %s: %w", taskID, errdefs.ErrNotFound)
	}
	return t, nil
}

func (rt *taskRuntime) Tasks(ctx context.Context, all bool) ([]runtime.Task, error) {
	namespace, _ := namespaces.Namespace(ctx)
	rt.mu.Lock()
	defer rt.mu.Unlock()
	var result []runtime.Task
	for _, t := range rt.tasks {
		if all || t.namespace == namespace {
			result = append(result, t)
		}
	}
	return result, nil
}

func (rt *taskRuntime) Delete(ctx context.Context, taskID string) (*runtime.Exit, error) {
	value, err := rt.Get(ctx, taskID)
	if err != nil {
		return nil, err
	}
	t := value.(*task)
	if !t.beginDelete() {
		return nil, fmt.Errorf("task %s: %w", taskID, errdefs.ErrNotFound)
	}
	if err := rt.host.Delete(ctx, t.container); err != nil {
		t.abortDelete()
		return nil, fmt.Errorf("task %s: %w", taskID, err)
	}
	rt.remove(t)
	exit := t.exitOrNow()
	t.cleanupExecs(exit.Timestamp)
	t.closePTY()
	t.cleanupCheckpoint()
	cleanupContainerSocketDirs(rt.dataDir, t.container, false)
	t.eventMu.Lock()
	t.mu.Lock()
	t.deleted = true
	t.pendingExit = false
	t.mu.Unlock()
	rt.publish(ctx, runtime.TaskDeleteEventTopic, &eventstypes.TaskDelete{
		ContainerID: taskID,
		Pid:         exit.Pid,
		ExitStatus:  exit.Status,
		ExitedAt:    protobuf.ToTimestamp(exit.Timestamp),
	})
	t.eventMu.Unlock()
	return exit, nil
}

// containerByPID returns an ASL container whose Sentry has pid, preferring
// the sandbox's root container when still present.
func (rt *taskRuntime) containerByPID(pid uint32) (string, bool) {
	rt.mu.Lock()
	defer rt.mu.Unlock()
	return rt.containerByPIDLocked(pid)
}

func (rt *taskRuntime) containerByPIDLocked(pid uint32) (string, bool) {
	var fallback string
	for id, t := range rt.tasks {
		t.mu.Lock()
		match := t.pid == pid
		t.mu.Unlock()
		if !match {
			continue
		}
		if t.sandbox == "" {
			return id, true
		}
		if fallback == "" {
			fallback = id
		}
	}
	return fallback, fallback != ""
}

// containerByTaskID returns the ASL container ID of the active task with taskID.
func (rt *taskRuntime) containerByTaskID(taskID string) (string, bool) {
	rt.mu.Lock()
	defer rt.mu.Unlock()
	for id, t := range rt.tasks {
		if t.id == taskID {
			return id, true
		}
	}
	return "", false
}

func (rt *taskRuntime) remove(t *task) {
	rt.mu.Lock()
	defer rt.mu.Unlock()
	if rt.tasks[t.container] == t {
		delete(rt.tasks, t.container)
	}
}

// exited records the exit of a container's init process.
func (rt *taskRuntime) exited(container string, status uint32) {
	rt.mu.Lock()
	t, ok := rt.tasks[container]
	rt.mu.Unlock()
	if !ok {
		log.L.WithField("container", container).Warn("exit of a container without a task")
		return
	}
	exit, publishNow := t.recordExit(status, time.Now())
	if !publishNow {
		return
	}
	t.killExecs(exit.Timestamp)
	t.eventMu.Lock()
	t.publishExitLocked(exit)
	t.eventMu.Unlock()
}

func (rt *taskRuntime) publish(ctx context.Context, topic string, event events.Event) {
	if err := rt.publisher.Publish(ctx, topic, event); err != nil {
		log.G(ctx).WithError(err).WithField("topic", topic).Error("publishing a task event")
	}
}
