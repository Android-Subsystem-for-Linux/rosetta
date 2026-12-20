// Package mountspec defines canonical container mount paths and host-namespace
// prefixes for the packaged read-only EROFS resource image.
package mountspec

import "path"

const (
	// ImageName is the APK asset name of the read-only EROFS image holding all
	// packaged guest payloads and empty runtime mountpoints.
	ImageName = "mnt.erofs"
	// InitResourcePath is the relative path inside the EROFS image for the
	// container init binary (tini), bound read-only to /sbin/docker-init when
	// --init is requested.
	InitResourcePath = "opt/init/tini"
	// MountPath is the read-only resource root of every container. Relative names
	// inside the EROFS image keep their 1:1 path under MountPath.
	MountPath = "/mnt/asl"
	// OptMountPath holds read-only static payloads (audio, glibc, graphics, init, xta64).
	OptMountPath = MountPath + "/opt"
	// RunMountPath holds pre-created empty runtime mountpoints (display, pulse, xdg).
	RunMountPath = MountPath + "/run"
	// PulseRunMount is the read-only bind target for the host PulseAudio socket dir.
	PulseRunMount = RunMountPath + "/pulse"
	// DisplayRunMount is the read-only bind target for the host DisplayTrade agent socket dir.
	DisplayRunMount = RunMountPath + "/display"
	// XDGRuntimeMount is the writable tmpfs XDG_RUNTIME_DIR mountpoint.
	XDGRuntimeMount = RunMountPath + "/xdg"
	// GlibcLibraryPath holds the private AArch64 glibc and dynamic loader for xta64.
	GlibcLibraryPath = OptMountPath + "/glibc/lib"
)

// SourcePath returns the canonical host-namespace prefix used by OCI bind
// mounts that reference paths inside the packaged EROFS image.
func SourcePath(dataDir string) string {
	return path.Join(dataDir, "assets")
}
