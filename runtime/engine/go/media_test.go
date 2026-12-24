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

func TestSentrySpecCodecAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789"
	wantSock := filepath.Join(dataDir, "run", "codec", "video")

	// Standalone headless dev.asl.codec=true.
	spec := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{codecAnnotation: "true"},
	}, dataDir, container)
	if _, err := os.Stat(filepath.Dir(wantSock)); err != nil {
		t.Fatalf("codec directory not created: %v", err)
	}
	if got := spec.Annotations[codecSocketAnnotation]; got != wantSock {
		t.Fatalf("%s = %q, want %q", codecSocketAnnotation, got, wantSock)
	}

	// dev.asl.display=true prepares codec socket without overwriting dev.asl.codec="true".
	dispSpec := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{displayAnnotation: "true"},
	}, dataDir, container)
	if got, ok := dispSpec.Annotations[codecAnnotation]; ok {
		t.Fatalf("display auto-enable must not set %s, got %q", codecAnnotation, got)
	}
	if got := dispSpec.Annotations[codecSocketAnnotation]; got != wantSock {
		t.Fatalf("display auto-enable %s = %q, want %q", codecSocketAnnotation, got, wantSock)
	}

	// Explicit dev.asl.codec=false opts out even when dev.asl.display=true.
	optOutSpec := mustSentrySpec(t, specs.Spec{
		Version: "1.0.2",
		Annotations: map[string]string{
			displayAnnotation: "true",
			codecAnnotation:   "false",
		},
	}, dataDir, container)
	if _, ok := optOutSpec.Annotations[codecSocketAnnotation]; ok {
		t.Fatalf("unexpected %s annotation when explicitly opted out", codecSocketAnnotation)
	}

	// Disabled/omitted standalone leaves dev.asl.codec.socket unset.
	offSpec := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{codecAnnotation: "false"},
	}, dataDir, container)
	if _, ok := offSpec.Annotations[codecSocketAnnotation]; ok {
		t.Fatalf("unexpected %s annotation when disabled", codecSocketAnnotation)
	}

	// Unknown annotation value must be rejected even with display=true.
	for _, anns := range []map[string]string{
		{codecAnnotation: "yes"},
		{displayAnnotation: "true", codecAnnotation: "auto"},
	} {
		raw, err := json.Marshal(specs.Spec{Version: "1.0.2", Annotations: anns})
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err := sentrySpec(raw, dataDir, container); err == nil {
			t.Fatalf("expected error for invalid codec annotations %v", anns)
		}
	}

	// Shared-network subcontainers cannot declare dev.asl.codec=true.
	assertSubcontainerRejected(t, codecAnnotation, dataDir)
}

func TestSentrySpecCameraAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789"
	wantSock := filepath.Join(dataDir, "run", "camera", "camera")

	spec := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{cameraAnnotation: "true"},
	}, dataDir, container)
	if _, err := os.Stat(filepath.Dir(wantSock)); err != nil {
		t.Fatalf("camera directory not created: %v", err)
	}
	if got := spec.Annotations[cameraSocketAnnotation]; got != wantSock {
		t.Fatalf("%s = %q, want %q", cameraSocketAnnotation, got, wantSock)
	}

	// Disabled or omitted leaves dev.asl.camera.socket unset (and display=true
	// must NOT auto-enable camera).
	for _, anns := range []map[string]string{
		{cameraAnnotation: "false"},
		{displayAnnotation: "true"},
	} {
		s := mustSentrySpec(t, specs.Spec{Version: "1.0.2", Annotations: anns}, dataDir, container)
		if _, ok := s.Annotations[cameraSocketAnnotation]; ok {
			t.Fatalf("unexpected %s annotation for %v", cameraSocketAnnotation, anns)
		}
	}

	// Invalid annotation value must be rejected.
	badRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{cameraAnnotation: "1"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
		t.Fatalf("expected error for invalid %s annotation", cameraAnnotation)
	}

	// Shared-network subcontainers cannot declare dev.asl.camera=true.
	assertSubcontainerRejected(t, cameraAnnotation, dataDir)
}

func TestSentrySpecFontsAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789"

	// Valid values ("true", "false", unset) pass unchanged without injecting annotations or env.
	for _, anns := range []map[string]string{
		nil,
		{fontsAnnotation: "true"},
		{fontsAnnotation: "false"},
		{displayAnnotation: "true"},
		{displayAnnotation: "true", fontsAnnotation: "false"},
	} {
		out := mustSentrySpec(t, specs.Spec{Version: "1.0.2", Annotations: anns}, dataDir, container)
		wantVal, wantOK := anns[fontsAnnotation]
		gotVal, gotOK := out.Annotations[fontsAnnotation]
		if gotOK != wantOK || gotVal != wantVal {
			t.Fatalf("fonts annotation mutated for %v: got (%q, %t), want (%q, %t)", anns, gotVal, gotOK, wantVal, wantOK)
		}
	}

	// Shared-network subcontainers may opt into dev.asl.fonts=true.
	subRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{fontsAnnotation: "true"},
		Linux: &specs.Linux{
			Namespaces: []specs.LinuxNamespace{{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"}},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(subRaw, dataDir, "moby:sub"); err != nil {
		t.Fatalf("subcontainer %s=true unexpectedly rejected: %v", fontsAnnotation, err)
	}

	// Invalid values fail fast.
	for _, bad := range []string{"", "yes", "1", "auto"} {
		badRaw, err := json.Marshal(specs.Spec{
			Version:     "1.0.2",
			Annotations: map[string]string{fontsAnnotation: bad},
		})
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
			t.Fatalf("expected error for invalid %s=%q", fontsAnnotation, bad)
		}
	}
}

func mustSentrySpec(t *testing.T, in specs.Spec, dataDir, container string) *specs.Spec {
	t.Helper()
	raw, err := json.Marshal(in)
	if err != nil {
		t.Fatal(err)
	}
	out, _, err := sentrySpec(raw, dataDir, container)
	if err != nil {
		t.Fatalf("sentrySpec(%v): %v", in.Annotations, err)
	}
	return out
}

func assertSubcontainerRejected(t *testing.T, annotation, dataDir string) {
	t.Helper()
	raw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{annotation: "true"},
		Linux: &specs.Linux{
			Namespaces: []specs.LinuxNamespace{{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"}},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(raw, dataDir, "moby:sub"); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("subcontainer %s err = %v, want ErrNotImplemented", annotation, err)
	}
}
