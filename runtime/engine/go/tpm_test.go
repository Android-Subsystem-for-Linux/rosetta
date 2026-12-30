package engine

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecTpmAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

	spec := mustSentrySpec(t, specs.Spec{
		Version: "1.0.2",
		Annotations: map[string]string{
			mountspec.TpmAnnotation:     "true",
			mountspec.TpmNameAnnotation: "win11-key_01.main",
		},
	}, dataDir, container)
	wantDir := mountspec.ContainerSocketDir(dataDir, "tpm", container)
	if !strings.HasPrefix(wantDir, filepath.Join(dataDir, "run", "tpm")+string(filepath.Separator)) {
		t.Fatalf("ContainerSocketDir(tpm) = %q, want under <dataDir>/run/tpm", wantDir)
	}
	if _, err := os.Stat(wantDir); err != nil {
		t.Fatalf("tpm socket directory not created: %v", err)
	}
	wantSock := filepath.Join(wantDir, "tpm")
	if got := spec.Annotations[mountspec.TpmSocketAnnotation]; got != wantSock {
		t.Fatalf("%s = %q, want %q", mountspec.TpmSocketAnnotation, got, wantSock)
	}

	// Invalid dev.asl.tpm values, orphan dev.asl.tpm.name, and invalid names must be rejected.
	invalidSpecs := []map[string]string{
		{mountspec.TpmAnnotation: "yes"},
		{mountspec.TpmNameAnnotation: "orphan"},
		{mountspec.TpmAnnotation: "false", mountspec.TpmNameAnnotation: "orphan"},
		{mountspec.TpmAnnotation: "true", mountspec.TpmNameAnnotation: ""},
		{mountspec.TpmAnnotation: "true", mountspec.TpmNameAnnotation: "."},
		{mountspec.TpmAnnotation: "true", mountspec.TpmNameAnnotation: ".."},
		{mountspec.TpmAnnotation: "true", mountspec.TpmNameAnnotation: "bad/name"},
		{mountspec.TpmAnnotation: "true", mountspec.TpmNameAnnotation: strings.Repeat("a", 65)},
	}
	for _, ann := range invalidSpecs {
		badRaw, err := json.Marshal(specs.Spec{Version: "1.0.2", Annotations: ann})
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
			t.Fatalf("expected error for invalid TPM annotations %v", ann)
		}
	}

	// Subcontainers sharing a network namespace cannot enable dev.asl.tpm.
	assertSubcontainerRejected(t, mountspec.TpmAnnotation, dataDir)
}
