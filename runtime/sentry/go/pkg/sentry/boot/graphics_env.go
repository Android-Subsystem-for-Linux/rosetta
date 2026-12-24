//go:build linux || android

package boot

import (
	"fmt"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/virtgpu"
)

const (
	guestVulkanDriverFilesEnv     = "VK_DRIVER_FILES=" + mountspec.OptMountPath + "/graphics/share/vulkan/icd.d/asl_icd.aarch64.json"
	guestGraphicsLibDir           = mountspec.OptMountPath + "/graphics/lib"
	guestGraphicsZinkLibDir       = guestGraphicsLibDir + "/zink"
	guestGfxstreamTestdataPathEnv = "GFXSTREAM_TESTDATA_PATH=" + guestGraphicsLibDir + "/private"
	guestLibvaDriverNameEnv       = "LIBVA_DRIVER_NAME=asl"
	guestLibvaDriversPathEnv      = "LIBVA_DRIVERS_PATH=" + mountspec.OptMountPath + "/codec/lib/dri"
)

func (r *Runtime) hostGraphicsCaps() virtgpu.HostCaps {
	if !r.devices.virtgpuEnabled() {
		return virtgpu.HostCaps{}
	}
	return r.devices.graphicsCaps
}

// applyContainerEnv injects runtime-managed graphics/VA-API, fontconfig, and
// host CA certificate environment variables on container init and exec without
// overwriting values already provided by the caller.
func (r *Runtime) applyContainerEnv(fontsOn, caCertsOn bool, env []string) ([]string, error) {
	out, err := r.applyGraphicsEnv(env)
	if err != nil {
		return nil, err
	}
	needFonts := fontsOn && !hasEnvVar(out, "FONTCONFIG_FILE")
	needCACerts := caCertsOn && !hasEnvVar(out, "SSL_CERT_FILE")
	if !needFonts && !needCACerts {
		return out, nil
	}
	extra := 0
	if needFonts {
		extra++
	}
	if needCACerts {
		extra++
	}
	copied := make([]string, len(out), len(out)+extra)
	copy(copied, out)
	if needFonts {
		copied = append(copied, guestFontconfigFileEnv)
	}
	if needCACerts {
		copied = append(copied, guestSSLCertFileEnv)
	}
	return copied, nil
}

// applyGraphicsEnv injects VK_DRIVER_FILES, the opt-in Zink LD_LIBRARY_PATH
// routing, and VA-API driver selection on container init and exec. GL/GLES
// default to gfxstream forwarding; Zink is used only for ASL_GL_BACKEND=zink.
func (r *Runtime) applyGraphicsEnv(env []string) ([]string, error) {
	if !r.devices.virtgpuEnabled() {
		return env, nil
	}
	caps := r.hostGraphicsCaps()
	var useZink bool
	switch backend := envValue(env, "ASL_GL_BACKEND"); backend {
	case "":
	case "zink":
		if !caps.HasZink {
			return nil, fmt.Errorf("boot: ASL_GL_BACKEND=zink requires a Zink-capable host Vulkan driver (host caps: vulkan=%t zink=%t)", caps.HasVulkan, caps.HasZink)
		}
		useZink = true
	default:
		return nil, fmt.Errorf("boot: invalid ASL_GL_BACKEND=%q (expected \"zink\" or unset)", backend)
	}

	out := make([]string, len(env))
	copy(out, env)

	if !hasEnvVar(out, "GFXSTREAM_TESTDATA_PATH") {
		out = append(out, guestGfxstreamTestdataPathEnv)
	}
	if caps.HasVulkan && !hasEnvVar(out, "VK_DRIVER_FILES") {
		out = append(out, guestVulkanDriverFilesEnv)
	}
	if r.devices.codecActive {
		if !hasEnvVar(out, "LIBVA_DRIVER_NAME") {
			out = append(out, guestLibvaDriverNameEnv)
		}
		if !hasEnvVar(out, "LIBVA_DRIVERS_PATH") {
			out = append(out, guestLibvaDriversPathEnv)
		}
	}
	if useZink {
		out = upsertEnvPath(out, "LD_LIBRARY_PATH", []string{guestGraphicsZinkLibDir}, []string{guestGraphicsLibDir})
		if !hasEnvVar(out, "MESA_LOADER_DRIVER_OVERRIDE") {
			out = append(out, "MESA_LOADER_DRIVER_OVERRIDE=zink")
		}
	}
	return out, nil
}

func hasEnvVar(env []string, key string) bool {
	prefix := key + "="
	for _, entry := range env {
		if strings.HasPrefix(entry, prefix) {
			return true
		}
	}
	return false
}

func envValue(env []string, key string) string {
	prefix := key + "="
	for i := len(env) - 1; i >= 0; i-- {
		if strings.HasPrefix(env[i], prefix) {
			return strings.TrimPrefix(env[i], prefix)
		}
	}
	return ""
}

func upsertEnvPath(env []string, key string, prepend, appendDirs []string) []string {
	prefix := key + "="
	idx := -1
	var existing []string
	for i, entry := range env {
		if strings.HasPrefix(entry, prefix) {
			idx = i
			existing = strings.Split(strings.TrimPrefix(entry, prefix), ":")
			break
		}
	}
	seen := make(map[string]struct{}, len(prepend)+len(existing)+len(appendDirs))
	merged := make([]string, 0, len(prepend)+len(existing)+len(appendDirs))
	for _, dirs := range [][]string{prepend, existing, appendDirs} {
		for _, d := range dirs {
			if d == "" {
				continue
			}
			if _, ok := seen[d]; ok {
				continue
			}
			seen[d] = struct{}{}
			merged = append(merged, d)
		}
	}
	val := prefix + strings.Join(merged, ":")
	if idx >= 0 {
		env[idx] = val
		return env
	}
	return append(env, val)
}
