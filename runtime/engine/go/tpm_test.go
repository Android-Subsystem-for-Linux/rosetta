package engine

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecTpmAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

	spec := mustSentrySpec(t, specs.Spec{
		Version: "1.0.2",
		Annotations: map[string]string{
			tpmAnnotation:     "true",
			tpmNameAnnotation: "win11-key_01.main",
		},
	}, dataDir, container)
	wantDir := containerSocketDir(dataDir, "tpm", container)
	if !strings.HasPrefix(wantDir, filepath.Join(dataDir, "run", "tpm")+string(filepath.Separator)) {
		t.Fatalf("containerSocketDir(tpm) = %q, want under <dataDir>/run/tpm", wantDir)
	}
	if _, err := os.Stat(wantDir); err != nil {
		t.Fatalf("tpm socket directory not created: %v", err)
	}
	wantSock := filepath.Join(wantDir, "tpm")
	if got := spec.Annotations[tpmSocketAnnotation]; got != wantSock {
		t.Fatalf("%s = %q, want %q", tpmSocketAnnotation, got, wantSock)
	}

	// Invalid dev.asl.tpm values, orphan dev.asl.tpm.name, and invalid names must be rejected.
	invalidSpecs := []map[string]string{
		{tpmAnnotation: "yes"},
		{tpmNameAnnotation: "orphan"},
		{tpmAnnotation: "false", tpmNameAnnotation: "orphan"},
		{tpmAnnotation: "true", tpmNameAnnotation: ""},
		{tpmAnnotation: "true", tpmNameAnnotation: "."},
		{tpmAnnotation: "true", tpmNameAnnotation: ".."},
		{tpmAnnotation: "true", tpmNameAnnotation: "bad/name"},
		{tpmAnnotation: "true", tpmNameAnnotation: strings.Repeat("a", 65)},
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
	assertSubcontainerRejected(t, tpmAnnotation, dataDir)
}
