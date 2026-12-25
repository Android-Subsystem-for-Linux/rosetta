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

	// dev.asl.graphics=true prepares codec socket without overwriting dev.asl.codec="true".
	gfxSpec := mustSentrySpec(t, specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{graphicsAnnotation: "true"},
	}, dataDir, container)
	if got, ok := gfxSpec.Annotations[codecAnnotation]; ok {
		t.Fatalf("graphics auto-enable must not set %s, got %q", codecAnnotation, got)
	}
	if got := gfxSpec.Annotations[codecSocketAnnotation]; got != wantSock {
		t.Fatalf("graphics auto-enable %s = %q, want %q", codecSocketAnnotation, got, wantSock)
	}

	// Explicit dev.asl.codec=false opts out even when dev.asl.graphics=true.
	optOutSpec := mustSentrySpec(t, specs.Spec{
		Version: "1.0.2",
		Annotations: map[string]string{
			graphicsAnnotation: "true",
			codecAnnotation:    "false",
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

	// Unknown annotation value must be rejected even with graphics=true.
	for _, anns := range []map[string]string{
		{codecAnnotation: "yes"},
		{graphicsAnnotation: "true", codecAnnotation: "auto"},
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

	// Disabled or omitted leaves dev.asl.camera.socket unset (and graphics=true
	// must NOT auto-enable camera).
	for _, anns := range []map[string]string{
		{cameraAnnotation: "false"},
		{graphicsAnnotation: "true"},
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
		{graphicsAnnotation: "true"},
		{graphicsAnnotation: "true", fontsAnnotation: "false"},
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

func TestSentrySpecCACertsAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:abcdef0123456789"

	for _, anns := range []map[string]string{nil, {caCertsAnnotation: "true"}, {caCertsAnnotation: "false"}} {
		out := mustSentrySpec(t, specs.Spec{Version: "1.0.2", Annotations: anns}, dataDir, container)
		if got, ok := out.Annotations[caCertsAnnotation]; ok != (anns != nil) || got != anns[caCertsAnnotation] {
			t.Fatalf("ca-certs annotation mutated for %v: got (%q, %t)", anns, got, ok)
		}
	}

	subRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{caCertsAnnotation: "true"},
		Linux:       &specs.Linux{Namespaces: []specs.LinuxNamespace{{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"}}},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(subRaw, dataDir, "moby:sub"); err != nil {
		t.Fatalf("subcontainer %s=true unexpectedly rejected: %v", caCertsAnnotation, err)
	}

	badRaw, err := json.Marshal(specs.Spec{Version: "1.0.2", Annotations: map[string]string{caCertsAnnotation: "yes"}})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(badRaw, dataDir, container); err == nil {
		t.Fatalf("expected error for invalid %s", caCertsAnnotation)
	}
}

func TestConfigureEngineCACerts(t *testing.T) {
	run := t.TempDir()
	t.Setenv("SSL_CERT_FILE", "")
	t.Setenv("SSL_CERT_DIR", "")

	pemBytes := []byte("-----BEGIN CERTIFICATE-----\nMIIBAQ==\n-----END CERTIFICATE-----\n")
	if err := configureEngineCACerts(run, pemBytes); err != nil {
		t.Fatalf("configureEngineCACerts(valid): %v", err)
	}
	wantFile := filepath.Join(run, "ca-certificates.crt")
	wantDir := filepath.Join(run, "no-ca-cert-dir")
	if os.Getenv("SSL_CERT_FILE") != wantFile || os.Getenv("SSL_CERT_DIR") != wantDir {
		t.Fatalf("env = (%q, %q), want (%q, %q)", os.Getenv("SSL_CERT_FILE"), os.Getenv("SSL_CERT_DIR"), wantFile, wantDir)
	}
	info, err := os.Stat(wantFile)
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatalf("stat %s = (%v, %v), want perm 0600", wantFile, info, err)
	}
	if got, err := os.ReadFile(wantFile); err != nil || string(got) != string(pemBytes) {
		t.Fatalf("read %s = (%q, %v)", wantFile, got, err)
	}

	// Empty or invalid PEM removes stale bundle and leaves SSL_CERT_* untouched.
	for _, raw := range [][]byte{nil, []byte("invalid-pem")} {
		if err := os.WriteFile(wantFile, pemBytes, 0o600); err != nil {
			t.Fatal(err)
		}
		t.Setenv("SSL_CERT_FILE", "")
		t.Setenv("SSL_CERT_DIR", "")
		if err := configureEngineCACerts(run, raw); err != nil {
			t.Fatalf("configureEngineCACerts(%q): %v", raw, err)
		}
		if _, err := os.Stat(wantFile); !os.IsNotExist(err) {
			t.Fatalf("stale %s not removed for %q: err=%v", wantFile, raw, err)
		}
		if os.Getenv("SSL_CERT_FILE") != "" || os.Getenv("SSL_CERT_DIR") != "" {
			t.Fatalf("unexpected SSL_CERT_* set for %q", raw)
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
