// Package mountspec defines canonical container mount paths and host-namespace
// prefixes for the packaged read-only EROFS resource images.
package mountspec

import (
	"fmt"
	"path"
	"strings"
)

const (
	// CoreImageName is the APK asset name of the read-only EROFS image holding
	// always-present guest core payloads (glibc, init, xta64).
	CoreImageName = "core.erofs"
	// InitResourcePath is the relative path inside core.erofs for the
	// container init binary (tini), bound read-only to /sbin/docker-init when
	// --init is requested.
	InitResourcePath = "opt/init/tini"
	// MountPath is the read-only resource root of every container. It is
	// backed by an internal 0555 tmpfs skeleton sealed read-only after OCI
	// mounts are applied.
	MountPath = "/mnt/asl"
	// OptMountPath holds read-only static payloads (audio, codec, glibc, graphics, inference, init, xta64).
	OptMountPath = MountPath + "/opt"
	// RunMountPath holds runtime mountpoints created as needed (graphics, inference, pulse, ssl, xdg).
	RunMountPath = MountPath + "/run"
	// PulseRunMount is the read-only bind target for the host PulseAudio socket dir.
	PulseRunMount = RunMountPath + "/pulse"
	// GraphicsRunMount is the read-only bind target for the host GraphicsService agent socket dir.
	GraphicsRunMount = RunMountPath + "/graphics"
	// InferenceRunMount is the read-only bind target for the per-container KServe v2 gRPC socket dir.
	InferenceRunMount = RunMountPath + "/inference"
	// SSLRunMount holds the read-only tmpfs projection of Android system and user CA certificates.
	SSLRunMount = RunMountPath + "/ssl"
	// CACertsFilePath is the synthesized PEM CA bundle inside SSLRunMount.
	CACertsFilePath = SSLRunMount + "/ca-certificates.crt"
	// InferenceModelsMount is the read-write bind target for the per-container model repository.
	InferenceModelsMount = "/mnt/inference/models"
	// XDGRuntimeMount is the writable tmpfs XDG_RUNTIME_DIR mountpoint.
	XDGRuntimeMount = RunMountPath + "/xdg"
	// GlibcLibraryPath holds the private AArch64 glibc and dynamic loader for xta64.
	GlibcLibraryPath = OptMountPath + "/glibc/lib"
	// FontsMountPath holds read-only shared host/system fonts and generated fontconfig.
	FontsMountPath = OptMountPath + "/fonts"
	// FontsSystemMountPath is the hostfonts VFS mount exposing Android system fonts.
	FontsSystemMountPath = FontsMountPath + "/system"
	// FontsHostMountPath holds read-only EROFS mounts for app-bundled host font images.
	FontsHostMountPath = FontsMountPath + "/host"
	// FontsConfigPath is the dynamically generated fontconfig configuration file.
	FontsConfigPath = FontsMountPath + "/fonts.conf"
)

// FeatureImageName returns the APK asset name for an optional feature EROFS
// image (e.g. "graphics" -> "features/graphics.erofs").
func FeatureImageName(name string) string {
	if name == "" || name == "." || name == ".." || strings.ContainsAny(name, "/\\") {
		panic(fmt.Sprintf("mountspec: invalid feature image name %q", name))
	}
	return "features/" + name + ".erofs"
}

// SourcePath returns the canonical host-namespace prefix used by OCI bind
// mounts that reference paths inside the packaged EROFS images.
func SourcePath(dataDir string) string {
	return path.Join(dataDir, "assets")
}
