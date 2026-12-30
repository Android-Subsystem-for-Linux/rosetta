package engine

import (
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecInferenceAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"

	spec := mustSentrySpec(t, specs.Spec{
		Version: "1.0.2",
		Annotations: map[string]string{
			mountspec.InferenceAnnotation: "true",
		},
	}, dataDir, container)

	wantDir := mountspec.ContainerSocketDir(dataDir, "inference", container)
	wantSockDir := filepath.Join(wantDir, "s")
	wantModelsDir := filepath.Join(dataDir, "run", "inference", "models", filepath.Base(wantDir))
	wantDbusSock := filepath.Join(wantDir, "dbus.sock")

	if got := spec.Annotations[mountspec.InferenceSocketAnnotation]; got != wantDbusSock {
		t.Fatalf("%s = %q, want %q", mountspec.InferenceSocketAnnotation, got, wantDbusSock)
	}
	for _, tc := range []struct {
		path string
		perm os.FileMode
	}{
		{wantSockDir, 0o755},
		{wantModelsDir, 0o777},
	} {
		info, err := os.Stat(tc.path)
		if err != nil {
			t.Fatalf("stat %s: %v", tc.path, err)
		}
		if got := info.Mode().Perm(); got != tc.perm {
			t.Fatalf("%s perm = %#o, want %#o", tc.path, got, tc.perm)
		}
	}

	var foundRun, foundModels, foundShm bool
	for _, m := range spec.Mounts {
		switch m.Destination {
		case mountspec.InferenceRunMount:
			foundRun = true
			if m.Source != wantSockDir || !slices.Contains(m.Options, "ro") {
				t.Fatalf("unexpected inference run mount: %+v", m)
			}
		case mountspec.InferenceModelsMount:
			foundModels = true
			if m.Source != wantModelsDir || !slices.Contains(m.Options, "rw") {
				t.Fatalf("unexpected inference models mount: %+v", m)
			}
		case "/dev/shm":
			foundShm = true
		}
	}
	if !foundRun || !foundModels {
		t.Fatalf("missing inference mounts: run=%v models=%v", foundRun, foundModels)
	}
	if foundShm {
		t.Fatalf("configureInference must not override container native /dev/shm tmpfs")
	}

	// Invalid value rejected.
	badRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{mountspec.InferenceAnnotation: "maybe"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
		t.Fatalf("expected error for invalid %s value", mountspec.InferenceAnnotation)
	}

	// Subcontainers rejected with ErrNotImplemented.
	assertSubcontainerRejected(t, mountspec.InferenceAnnotation, dataDir)
}
