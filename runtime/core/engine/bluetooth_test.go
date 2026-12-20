package engine

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"testing"

	"github.com/containerd/errdefs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecBluetoothAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789"

	raw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{bluetoothAnnotation: "true"},
	})
	if err != nil {
		t.Fatal(err)
	}
	spec, _, err := sentrySpec(raw, dataDir, container)
	if err != nil {
		t.Fatalf("bluetooth enabled spec: %v", err)
	}
	wantDir := filepath.Join(dataDir, "run", "bluetooth")
	if _, err := os.Stat(wantDir); err != nil {
		t.Fatalf("bluetooth directory not created: %v", err)
	}
	wantSock := filepath.Join(wantDir, "bt.sock")
	if got := spec.Annotations[bluetoothSocketAnnotation]; got != wantSock {
		t.Fatalf("%s = %q, want %q", bluetoothSocketAnnotation, got, wantSock)
	}

	// Disabled or omitted must leave dev.asl.bluetooth.socket unset.
	falseRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{bluetoothAnnotation: "false"},
	})
	if err != nil {
		t.Fatal(err)
	}
	specFalse, _, err := sentrySpec(falseRaw, dataDir, container)
	if err != nil {
		t.Fatalf("bluetooth false spec: %v", err)
	}
	if _, ok := specFalse.Annotations[bluetoothSocketAnnotation]; ok {
		t.Fatalf("unexpected %s annotation when disabled", bluetoothSocketAnnotation)
	}

	// Invalid annotation value must be rejected.
	badRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{bluetoothAnnotation: "yes"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
		t.Fatal("expected error for invalid dev.asl.bluetooth annotation")
	}

	// Shared-network subcontainers cannot declare dev.asl.bluetooth=true.
	subRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{bluetoothAnnotation: "true"},
		Linux: &specs.Linux{
			Namespaces: []specs.LinuxNamespace{{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"}},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(subRaw, dataDir, "moby:sub"); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("subcontainer bluetooth err = %v, want ErrNotImplemented", err)
	}
}
