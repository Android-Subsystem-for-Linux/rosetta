package mountspec

import (
	"path/filepath"
	"strings"
	"testing"
)

func TestImageNames(t *testing.T) {
	if CoreImageName != "core.erofs" {
		t.Fatalf("CoreImageName = %q, want core.erofs", CoreImageName)
	}
	for name, want := range map[string]string{
		"graphics":  "features/graphics.erofs",
		"codec":     "features/codec.erofs",
		"audio":     "features/audio.erofs",
		"inference": "features/inference.erofs",
	} {
		if got := FeatureImageName(name); got != want {
			t.Fatalf("FeatureImageName(%q) = %q, want %q", name, got, want)
		}
	}
	for _, bad := range []string{"", ".", "..", "a/b", `a\b`} {
		func() {
			defer func() {
				if recover() == nil {
					t.Fatalf("FeatureImageName(%q) did not panic", bad)
				}
			}()
			_ = FeatureImageName(bad)
		}()
	}
}

func TestCACertsPaths(t *testing.T) {
	if SSLRunMount != "/mnt/asl/run/ssl" {
		t.Fatalf("SSLRunMount = %q, want /mnt/asl/run/ssl", SSLRunMount)
	}
	if CACertsFilePath != "/mnt/asl/run/ssl/ca-certificates.crt" {
		t.Fatalf("CACertsFilePath = %q, want /mnt/asl/run/ssl/ca-certificates.crt", CACertsFilePath)
	}
}

func TestAnnotationsAndContainerSocketDir(t *testing.T) {
	if got := ContainerKey("abc"); got != "ba7816bf8f01cfea" {
		t.Fatalf("ContainerKey(\"abc\") = %q, want ba7816bf8f01cfea", got)
	}
	wantDir := filepath.Join("/data/app", "run", "graphics", "ba7816bf8f01cfea")
	if got := ContainerSocketDir("/data/app", "graphics", "abc"); got != wantDir {
		t.Fatalf("ContainerSocketDir = %q, want %q", got, wantDir)
	}
	for _, key := range []string{
		AllowSUIDAnnotation,
		MultiContainerAnnotation,
		ExtraNICsAnnotation,
		AudioAnnotation,
		GraphicsAnnotation,
		GraphicsVulkanDriverAnnotation,
		VirtgpuSocketAnnotation,
		CodecAnnotation,
		CodecSocketAnnotation,
		CameraAnnotation,
		CameraSocketAnnotation,
		FontsAnnotation,
		CACertsAnnotation,
		TpmAnnotation,
		TpmNameAnnotation,
		TpmSocketAnnotation,
		BluetoothAnnotation,
		BluetoothSocketAnnotation,
		USBAnnotation,
		InferenceAnnotation,
		InferenceSocketAnnotation,
	} {
		if !strings.HasPrefix(key, AnnotationPrefix) {
			t.Fatalf("annotation %q missing prefix %q", key, AnnotationPrefix)
		}
	}
}
