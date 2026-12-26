package imageref

import (
	"slices"
	"strconv"
	"strings"

	mobyImage "github.com/moby/moby/api/types/image"
	"kit.getarcane.app/updater/refs"
)

// imageNameAnnotation is set on the descriptor of an image imported from an
// image archive or exported by BuildKit (docker load, --load, Copacetic). The
// containerd image store never sets it on a pulled image.
const (
	imageNameAnnotation  = "io.containerd.image.name"
	ociRefNameAnnotation = "org.opencontainers.image.ref.name"
)

// IsLocalImage reports whether an image exists only on this daemon, so no
// registry holds it to check for updates or to patch from.
//
// The containerd image store gives every image a repo digest, so repo digests
// alone cannot tell a pull from a build. Docker 29+ records where an image came
// from in Identity; images without it fall back to the descriptor annotation
// an import leaves, then to the repo-digest rule of the classic image store.
func IsLocalImage(img mobyImage.InspectResponse) bool {
	return isLocalImage(img, false)
}

// IsLocalImageForAPIVersion extends IsLocalImage when talking to a Docker API
// 1.53+ daemon whose containerd image store populates Identity.Pull on every
// pulled image; a containerd-stored image (Descriptor != nil) without
// Identity.Pull was created or loaded locally.
func IsLocalImageForAPIVersion(img mobyImage.InspectResponse, apiVersion string) bool {
	return isLocalImage(img, apiVersionAtLeast(apiVersion, 1, 53))
}

// IsLocalImageRefForAPIVersion extends IsLocalImageForAPIVersion for a specific
// imageRef. When Docker 29+ records Identity.Pull repositories on a pulled
// image, any local alias tag created via `docker tag` under a different
// repository (for example, re-tagging a mirror-pulled image as `debian:trixie-slim`)
// has no remote pull origin for that repository and is treated as local.
func IsLocalImageRefForAPIVersion(img mobyImage.InspectResponse, imageRef, apiVersion string) bool {
	if IsLocalImageForAPIVersion(img, apiVersion) {
		return true
	}
	if img.Identity == nil || len(img.Identity.Pull) == 0 || strings.TrimSpace(imageRef) == "" {
		return false
	}
	requested, err := refs.NormalizeReference(imageRef)
	if err != nil {
		return false
	}
	hasComparablePull := false
	for _, pull := range img.Identity.Pull {
		pulled, pullErr := refs.NormalizeReference(pull.Repository)
		if pullErr != nil {
			continue
		}
		hasComparablePull = true
		if pulled.RegistryHost == requested.RegistryHost && pulled.Repository == requested.Repository {
			return false
		}
	}
	return hasComparablePull
}

func isLocalImage(img mobyImage.InspectResponse, identitySupported bool) bool {
	switch {
	case img.Identity != nil && len(img.Identity.Pull) > 0:
		return false
	case img.Identity != nil && len(img.Identity.Build) > 0:
		return true
	case img.Descriptor != nil && (img.Descriptor.Annotations[imageNameAnnotation] != "" || img.Descriptor.Annotations[ociRefNameAnnotation] != ""):
		return true
	case identitySupported && img.Descriptor != nil:
		return true
	default:
		return !slices.ContainsFunc(img.RepoDigests, func(repoDigest string) bool { return repoDigest != "<none>@<none>" })
	}
}

func apiVersionAtLeast(version string, wantMajor, wantMinor int) bool {
	trimmed := strings.TrimPrefix(strings.TrimSpace(version), "v")
	majorStr, minorStr, ok := strings.Cut(trimmed, ".")
	if !ok {
		return false
	}
	minorStr, _, _ = strings.Cut(minorStr, ".")
	major, err := strconv.Atoi(majorStr)
	if err != nil {
		return false
	}
	minor, err := strconv.Atoi(minorStr)
	if err != nil {
		return false
	}
	return major > wantMajor || (major == wantMajor && minor >= wantMinor)
}
