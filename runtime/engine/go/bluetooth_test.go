package engine

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecBluetoothAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789"

	spec := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{mountspec.BluetoothAnnotation: "true"},
	}, dataDir, container)
	wantDir := filepath.Join(dataDir, "run", "bluetooth")
	if _, err := os.Stat(wantDir); err != nil {
		t.Fatalf("bluetooth directory not created: %v", err)
	}
	wantSock := filepath.Join(wantDir, "bt.sock")
	if got := spec.Annotations[mountspec.BluetoothSocketAnnotation]; got != wantSock {
		t.Fatalf("%s = %q, want %q", mountspec.BluetoothSocketAnnotation, got, wantSock)
	}

	// Disabled or omitted must leave dev.asl.bluetooth.socket unset.
	specFalse := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{mountspec.BluetoothAnnotation: "false"},
	}, dataDir, container)
	if _, ok := specFalse.Annotations[mountspec.BluetoothSocketAnnotation]; ok {
		t.Fatalf("unexpected %s annotation when disabled", mountspec.BluetoothSocketAnnotation)
	}

	// Invalid annotation value must be rejected.
	badRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{mountspec.BluetoothAnnotation: "yes"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
		t.Fatal("expected error for invalid dev.asl.bluetooth annotation")
	}

	// Shared-network subcontainers cannot declare dev.asl.bluetooth=true.
	assertSubcontainerRejected(t, mountspec.BluetoothAnnotation, dataDir)
}
