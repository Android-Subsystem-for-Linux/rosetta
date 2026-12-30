package engine

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecUSBAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789"

	spec := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{mountspec.USBAnnotation: "true"},
	}, dataDir, container)
	if got := spec.Annotations[mountspec.USBAnnotation]; got != "true" {
		t.Fatalf("%s = %q, want \"true\"", mountspec.USBAnnotation, got)
	}
	if _, err := os.Stat(filepath.Join(dataDir, "run", "usb")); !os.IsNotExist(err) {
		t.Fatalf("unexpected run/usb host directory created: err=%v", err)
	}
	if _, ok := spec.Annotations["dev.asl.usb.socket"]; ok {
		t.Fatalf("unexpected legacy dev.asl.usb.socket annotation")
	}

	// Disabled or omitted must remain valid without creating host directories.
	specFalse := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{mountspec.USBAnnotation: "false"},
	}, dataDir, container)
	if got := specFalse.Annotations[mountspec.USBAnnotation]; got != "false" {
		t.Fatalf("%s = %q, want \"false\"", mountspec.USBAnnotation, got)
	}

	// Invalid annotation value must be rejected.
	badRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{mountspec.USBAnnotation: "yes"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
		t.Fatal("expected error for invalid dev.asl.usb annotation")
	}

	// Shared-network subcontainers cannot declare dev.asl.usb=true.
	assertSubcontainerRejected(t, mountspec.USBAnnotation, dataDir)
}
