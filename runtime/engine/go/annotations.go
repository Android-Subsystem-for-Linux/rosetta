package engine

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/containerd/errdefs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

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

type featureDirSpec struct {
	annotation     string
	dirName        string
	rejectSub      bool
	perContainer   bool
	modelsParent   bool
	extraSubdir    string
	extraSubMode   os.FileMode
	socketAnnotKey string
	socketFile     string
}

type preparedFeatureDirs struct {
	runDir    string
	baseDir   string
	socketDir string
	modelsDir string
}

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
	isSubcontainer := shared.netPID != 0
	if err := configureAudio(&spec, dataDir); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := validateBoolAnnotation(&spec, fontsAnnotation); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := validateBoolAnnotation(&spec, caCertsAnnotation); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureGraphics(&spec, dataDir, container, isSubcontainer); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureCodec(&spec, dataDir, isSubcontainer); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureSingletonSocket(&spec, dataDir, isSubcontainer, cameraAnnotation, cameraSocketAnnotation, "camera", "camera"); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureTpm(&spec, dataDir, container, isSubcontainer); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureSingletonSocket(&spec, dataDir, isSubcontainer, bluetoothAnnotation, bluetoothSocketAnnotation, "bluetooth", "bt.sock"); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := validateStandaloneBoolAnnotation(&spec, usbAnnotation, isSubcontainer); err != nil {
		return nil, sharedNamespaces{}, err
	}
	if err := configureInference(&spec, dataDir, container, isSubcontainer); err != nil {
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

func prepareDirWithMode(dir string, mode os.FileMode, chmod bool, label string) error {
	if err := os.MkdirAll(dir, mode); err != nil {
		return fmt.Errorf("creating %s %s: %w", label, dir, err)
	}
	if chmod {
		if err := os.Chmod(dir, mode); err != nil {
			return fmt.Errorf("setting permissions on %s: %w", dir, err)
		}
	}
	return nil
}

// prepareContainerFeatureDirs centralizes annotation validation, subcontainer
// rejection, host dataDir/container checks, and directory creation for dev.asl.*
// features.
func prepareContainerFeatureDirs(
	spec *specs.Spec,
	dataDir, container string,
	isSubcontainer bool,
	cfg featureDirSpec,
) (preparedFeatureDirs, bool, error) {
	value, ok := spec.Annotations[cfg.annotation]
	if !ok || value == "false" {
		return preparedFeatureDirs{}, false, nil
	}
	if value != "true" {
		return preparedFeatureDirs{}, false, fmt.Errorf("invalid %s annotation %q", cfg.annotation, value)
	}
	if cfg.rejectSub && isSubcontainer {
		return preparedFeatureDirs{}, false, fmt.Errorf("%s is not supported on shared-network subcontainers: %w", cfg.annotation, errdefs.ErrNotImplemented)
	}
	if dataDir == "" || (cfg.perContainer && container == "") {
		if cfg.perContainer {
			return preparedFeatureDirs{}, false, fmt.Errorf("%s requested without host data directory or container ID", cfg.annotation)
		}
		return preparedFeatureDirs{}, false, fmt.Errorf("%s requested without host data directory", cfg.annotation)
	}

	out := preparedFeatureDirs{
		runDir: filepath.Join(dataDir, "run", cfg.dirName),
	}
	if err := prepareDirWithMode(out.runDir, 0o700, false, cfg.dirName+" parent directory"); err != nil {
		return preparedFeatureDirs{}, false, err
	}
	out.baseDir = out.runDir
	if cfg.perContainer {
		out.baseDir = containerSocketDir(dataDir, cfg.dirName, container)
		if err := prepareDirWithMode(out.baseDir, 0o700, false, cfg.dirName+" directory"); err != nil {
			return preparedFeatureDirs{}, false, err
		}
	}
	if cfg.extraSubdir != "" {
		out.socketDir = filepath.Join(out.baseDir, cfg.extraSubdir)
		if err := prepareDirWithMode(out.socketDir, cfg.extraSubMode, true, cfg.dirName+" socket directory"); err != nil {
			return preparedFeatureDirs{}, false, err
		}
	}
	if cfg.modelsParent {
		modelsParent := filepath.Join(out.runDir, "models")
		if err := prepareDirWithMode(modelsParent, 0o700, false, cfg.dirName+" models parent directory"); err != nil {
			return preparedFeatureDirs{}, false, err
		}
		out.modelsDir = filepath.Join(modelsParent, filepath.Base(out.baseDir))
		// Keep 0o777 on models/<hex16> so non-root container UIDs can write staged models.
		if err := prepareDirWithMode(out.modelsDir, 0o777, true, cfg.dirName+" models directory"); err != nil {
			return preparedFeatureDirs{}, false, err
		}
	}
	if cfg.socketAnnotKey != "" {
		if _, exists := spec.Annotations[cfg.socketAnnotKey]; !exists {
			spec.Annotations[cfg.socketAnnotKey] = filepath.Join(out.baseDir, cfg.socketFile)
		}
	}
	return out, true, nil
}

func configureAudio(spec *specs.Spec, dataDir string) error {
	dirs, enabled, err := prepareContainerFeatureDirs(spec, dataDir, "", false, featureDirSpec{
		annotation:   audioAnnotation,
		dirName:      "audio",
		extraSubdir:  "pulse",
		extraSubMode: 0o755,
	})
	if err != nil || !enabled {
		return err
	}
	if !hasMountDestination(spec.Mounts, mountspec.PulseRunMount) {
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: mountspec.PulseRunMount,
			Type:        "bind",
			Source:      dirs.socketDir,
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
	if hasDriver {
		if err := validateVulkanDriverSpec(driverPath); err != nil {
			return fmt.Errorf("invalid %s annotation %q: %w", graphicsVulkanDriverAnnotation, driverPath, err)
		}
	}
	dirs, enabled, err := prepareContainerFeatureDirs(spec, dataDir, container, isSubcontainer, featureDirSpec{
		annotation:     graphicsAnnotation,
		dirName:        "graphics",
		rejectSub:      true,
		perContainer:   true,
		extraSubdir:    "s",
		extraSubMode:   0o755,
		socketAnnotKey: virtgpuSocketAnnotation,
		socketFile:     "gpu",
	})
	if err != nil || !enabled {
		return err
	}
	if !hasMountDestination(spec.Mounts, mountspec.GraphicsRunMount) {
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: mountspec.GraphicsRunMount,
			Type:        "bind",
			Source:      dirs.socketDir,
			Options:     []string{"bind", "ro"},
		})
	}
	ensureXDGRuntimeMount(spec)
	if spec.Process != nil {
		applyGraphicsEnv(spec.Process)
	}
	return nil
}

func validateVulkanDriverSpec(spec string) error {
	if spec == "" || strings.ContainsRune(spec, 0) {
		return fmt.Errorf("driver spec must be non-empty without NUL bytes")
	}
	if spec == "system" {
		return nil
	}
	if id, ok := strings.CutPrefix(spec, "builtin:"); ok {
		if !isValidBuiltinVulkanDriverID(id) {
			return fmt.Errorf("invalid builtin driver ID %q", id)
		}
		return nil
	}
	if id, ok := strings.CutPrefix(spec, "custom:"); ok {
		if !isLowerHex16(id) {
			return fmt.Errorf("invalid custom driver ID %q", id)
		}
		return nil
	}
	if !strings.HasPrefix(spec, "/") || strings.HasSuffix(spec, "/") {
		return fmt.Errorf("driver spec must be \"system\", \"builtin:<id>\", \"custom:<hex16>\", or an absolute file path")
	}
	parts := strings.Split(spec, "/")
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

func isValidBuiltinVulkanDriverID(id string) bool {
	if len(id) == 0 || len(id) > 64 {
		return false
	}
	for i := range len(id) {
		c := id[i]
		isAlphaNum := (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')
		if i == 0 && !isAlphaNum {
			return false
		}
		if !isAlphaNum && c != '-' {
			return false
		}
	}
	return true
}

func isLowerHex16(s string) bool {
	if len(s) != 16 {
		return false
	}
	for i := range len(s) {
		c := s[i]
		if (c < '0' || c > '9') && (c < 'a' || c > 'f') {
			return false
		}
	}
	return true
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
	if hasName {
		if err := validateTpmName(stateName); err != nil {
			return fmt.Errorf("invalid %s annotation %q: %w", tpmNameAnnotation, stateName, err)
		}
	}
	_, _, err := prepareContainerFeatureDirs(spec, dataDir, container, isSubcontainer, featureDirSpec{
		annotation:     tpmAnnotation,
		dirName:        "tpm",
		rejectSub:      true,
		perContainer:   true,
		socketAnnotKey: tpmSocketAnnotation,
		socketFile:     "tpm",
	})
	return err
}

func configureInference(spec *specs.Spec, dataDir, container string, isSubcontainer bool) error {
	dirs, enabled, err := prepareContainerFeatureDirs(spec, dataDir, container, isSubcontainer, featureDirSpec{
		annotation:     inferenceAnnotation,
		dirName:        "inference",
		rejectSub:      true,
		perContainer:   true,
		extraSubdir:    "s",
		extraSubMode:   0o755,
		modelsParent:   true,
		socketAnnotKey: inferenceSocketAnnotation,
		socketFile:     "dbus.sock",
	})
	if err != nil || !enabled {
		return err
	}
	if !hasMountDestination(spec.Mounts, mountspec.InferenceRunMount) {
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: mountspec.InferenceRunMount,
			Type:        "bind",
			Source:      dirs.socketDir,
			Options:     []string{"bind", "ro"},
		})
	}
	if !hasMountDestination(spec.Mounts, mountspec.InferenceModelsMount) {
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: mountspec.InferenceModelsMount,
			Type:        "bind",
			Source:      dirs.modelsDir,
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
	_, _, err := prepareContainerFeatureDirs(spec, dataDir, "", isSubcontainer, featureDirSpec{
		annotation:     annotation,
		dirName:        dirName,
		rejectSub:      true,
		socketAnnotKey: socketAnnotation,
		socketFile:     socketName,
	})
	return err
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
