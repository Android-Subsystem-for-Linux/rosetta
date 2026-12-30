package mountspec

import (
	"crypto/sha256"
	"encoding/hex"
	"path/filepath"
)

// Canonical `dev.asl.*` OCI container annotation keys shared between the container
// engine (`runtime/engine/go`) and Sentry boot (`runtime/sentry/go/pkg/sentry/boot`).
const (
	AnnotationPrefix = "dev.asl."

	// Kernel / sandbox capability annotations.
	AllowSUIDAnnotation      = AnnotationPrefix + "allow-suid"
	MultiContainerAnnotation = AnnotationPrefix + "sandbox.multi-container"
	ExtraNICsAnnotation      = AnnotationPrefix + "network.extra-nics"

	// Optional feature toggles and companion annotations.
	AudioAnnotation                = AnnotationPrefix + "audio"
	GraphicsAnnotation             = AnnotationPrefix + "graphics"
	GraphicsVulkanDriverAnnotation = AnnotationPrefix + "graphics.vulkan-driver"
	VirtgpuSocketAnnotation        = AnnotationPrefix + "virtgpu.socket"
	CodecAnnotation                = AnnotationPrefix + "codec"
	CodecSocketAnnotation          = AnnotationPrefix + "codec.socket"
	CameraAnnotation               = AnnotationPrefix + "camera"
	CameraSocketAnnotation         = AnnotationPrefix + "camera.socket"
	FontsAnnotation                = AnnotationPrefix + "fonts"
	CACertsAnnotation              = AnnotationPrefix + "ca-certs"
	TpmAnnotation                  = AnnotationPrefix + "tpm"
	TpmNameAnnotation              = AnnotationPrefix + "tpm.name"
	TpmSocketAnnotation            = AnnotationPrefix + "tpm.socket"
	BluetoothAnnotation            = AnnotationPrefix + "bluetooth"
	BluetoothSocketAnnotation      = AnnotationPrefix + "bluetooth.socket"
	USBAnnotation                  = AnnotationPrefix + "usb"
	InferenceAnnotation            = AnnotationPrefix + "inference"
	InferenceSocketAnnotation      = AnnotationPrefix + "inference.socket"
)

// ContainerKey returns the deterministic 16-character lowercase hex prefix of
// SHA-256(containerID), matching Kotlin `ContainerPaths.containerKey` and
// `HexIds.sha256Hex16`.
func ContainerKey(containerID string) string {
	sum := sha256.Sum256([]byte(containerID))
	return hex.EncodeToString(sum[:8])
}

// ContainerSocketDir derives `<dataDir>/run/<kind>/<hex16>` so Unix socket
// paths stay well below Linux's 108-byte sun_path limit.
func ContainerSocketDir(dataDir, kind, containerID string) string {
	return filepath.Join(dataDir, "run", kind, ContainerKey(containerID))
}
