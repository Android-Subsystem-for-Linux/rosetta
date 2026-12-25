package engine

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecUsbAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789"

	spec := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{usbAnnotation: "true"},
	}, dataDir, container)
	wantDir := filepath.Join(dataDir, "run", "usb")
	if _, err := os.Stat(wantDir); err != nil {
		t.Fatalf("usb directory not created: %v", err)
	}
	wantSock := filepath.Join(wantDir, "usb.sock")
	if got := spec.Annotations[usbSocketAnnotation]; got != wantSock {
		t.Fatalf("%s = %q, want %q", usbSocketAnnotation, got, wantSock)
	}

	// Disabled or omitted must leave dev.asl.usb.socket unset.
	specFalse := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{usbAnnotation: "false"},
	}, dataDir, container)
	if _, ok := specFalse.Annotations[usbSocketAnnotation]; ok {
		t.Fatalf("unexpected %s annotation when disabled", usbSocketAnnotation)
	}

	// Invalid annotation value must be rejected.
	badRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{usbAnnotation: "yes"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
		t.Fatal("expected error for invalid dev.asl.usb annotation")
	}

	// Shared-network subcontainers cannot declare dev.asl.usb=true.
	assertSubcontainerRejected(t, usbAnnotation, dataDir)
}
