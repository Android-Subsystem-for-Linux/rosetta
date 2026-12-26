package imageref

import (
	"testing"

	ocispec "github.com/opencontainers/image-spec/specs-go/v1"

	mobyImage "github.com/moby/moby/api/types/image"
)

func TestIsLocalImage(t *testing.T) {
	const repoDigest = "alpine@sha256:51b67269f354137895d43f3b3d810bfacd3945438e94dc5ac55fdac340352f48"
	imported := &ocispec.Descriptor{Annotations: map[string]string{imageNameAnnotation: "docker.io/library/app:dev"}}

	tests := []struct {
		img  mobyImage.InspectResponse
		name string
		want bool
	}{
		{
			name: "pulled image",
			img: mobyImage.InspectResponse{
				RepoDigests: []string{repoDigest},
				Identity:    &mobyImage.Identity{Pull: []mobyImage.PullIdentity{{Repository: "docker.io/library/alpine"}}},
			},
		},
		{
			name: "built then pushed image",
			img: mobyImage.InspectResponse{
				RepoDigests: []string{repoDigest},
				Descriptor:  imported,
				Identity: &mobyImage.Identity{
					Pull:  []mobyImage.PullIdentity{{Repository: "docker.io/library/app"}},
					Build: []mobyImage.BuildIdentity{{Ref: "build-ref"}},
				},
			},
		},
		{
			name: "image built on this daemon",
			img: mobyImage.InspectResponse{
				RepoDigests: []string{repoDigest},
				Identity:    &mobyImage.Identity{Build: []mobyImage.BuildIdentity{{Ref: "build-ref"}}},
			},
			want: true,
		},
		{
			name: "loaded or BuildKit-exported image",
			img:  mobyImage.InspectResponse{RepoDigests: []string{repoDigest}, Descriptor: imported},
			want: true,
		},
		{
			name: "image pulled before Docker recorded identity",
			img:  mobyImage.InspectResponse{RepoDigests: []string{repoDigest}, Descriptor: &ocispec.Descriptor{}},
		},
		{
			name: "classic store image without repo digests",
			img:  mobyImage.InspectResponse{RepoDigests: []string{"<none>@<none>"}},
			want: true,
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			if got := IsLocalImage(tt.img); got != tt.want {
				t.Fatalf("IsLocalImage() = %v, want %v", got, tt.want)
			}
		})
	}
}

func TestIsLocalImageForAPIVersion(t *testing.T) {
	const repoDigest = "rosetta-phosh@sha256:51b67269f354137895d43f3b3d810bfacd3945438e94dc5ac55fdac340352f48"
	unannotatedLocal := mobyImage.InspectResponse{
		RepoDigests: []string{repoDigest},
		Descriptor:  &ocispec.Descriptor{MediaType: "application/vnd.oci.image.index.v1+json"},
	}
	pulled := mobyImage.InspectResponse{
		RepoDigests: []string{repoDigest},
		Descriptor:  &ocispec.Descriptor{MediaType: "application/vnd.oci.image.index.v1+json"},
		Identity:    &mobyImage.Identity{Pull: []mobyImage.PullIdentity{{Repository: "docker.io/library/alpine"}}},
	}

	if !IsLocalImageForAPIVersion(unannotatedLocal, "1.57") {
		t.Fatal("expected unannotated containerd image without Identity.Pull on API 1.57 to be local")
	}
	if IsLocalImageForAPIVersion(unannotatedLocal, "1.47") {
		t.Fatal("expected pre-1.53 daemon without Identity support to preserve legacy heuristic")
	}
	if IsLocalImageForAPIVersion(pulled, "1.57") {
		t.Fatal("expected pulled image with Identity.Pull on API 1.57 to be remote")
	}
}

func TestIsLocalImageRefForAPIVersion(t *testing.T) {
	const repoDigest = "docker.m.daocloud.io/library/debian@sha256:51b67269f354137895d43f3b3d810bfacd3945438e94dc5ac55fdac340352f48"
	mirrorPulled := mobyImage.InspectResponse{
		RepoTags:    []string{"debian:trixie-slim", "docker.m.daocloud.io/library/debian:trixie-slim"},
		RepoDigests: []string{repoDigest},
		Descriptor:  &ocispec.Descriptor{MediaType: "application/vnd.oci.image.index.v1+json"},
		Identity:    &mobyImage.Identity{Pull: []mobyImage.PullIdentity{{Repository: "docker.m.daocloud.io/library/debian"}}},
	}

	if IsLocalImageRefForAPIVersion(mirrorPulled, "docker.m.daocloud.io/library/debian:trixie-slim", "1.57") {
		t.Fatal("expected mirror-pulled canonical tag to be remote")
	}
	if !IsLocalImageRefForAPIVersion(mirrorPulled, "debian:trixie-slim", "1.57") {
		t.Fatal("expected locally re-tagged alias of mirror-pulled image to be treated as local")
	}

	hubPulled := mobyImage.InspectResponse{
		RepoTags:    []string{"alpine:latest"},
		RepoDigests: []string{"alpine@sha256:51b67269f354137895d43f3b3d810bfacd3945438e94dc5ac55fdac340352f48"},
		Descriptor:  &ocispec.Descriptor{MediaType: "application/vnd.oci.image.index.v1+json"},
		Identity:    &mobyImage.Identity{Pull: []mobyImage.PullIdentity{{Repository: "docker.io/library/alpine"}}},
	}
	if IsLocalImageRefForAPIVersion(hubPulled, "alpine:latest", "1.57") {
		t.Fatal("expected Docker Hub pulled image to match canonical short ref")
	}
}
