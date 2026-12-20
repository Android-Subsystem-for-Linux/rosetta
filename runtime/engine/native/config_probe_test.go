package engine

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestWriteDaemonConfigAtomically(t *testing.T) {
	dir := t.TempDir()
	cfgPath := filepath.Join(dir, "daemon.json")

	if err := writeDaemonConfigAtomically(cfgPath, `{"registry-mirrors":["https://mirror.example"],"ip":"127.0.0.1"}`); err != nil {
		t.Fatalf("writeDaemonConfigAtomically valid: %v", err)
	}
	raw, err := os.ReadFile(cfgPath)
	if err != nil {
		t.Fatalf("ReadFile: %v", err)
	}
	var parsed map[string]any
	if err := json.Unmarshal(raw, &parsed); err != nil {
		t.Fatalf("Unmarshal written config: %v", err)
	}
	if parsed["ip"] != "127.0.0.1" {
		t.Fatalf("unexpected ip: %v", parsed["ip"])
	}

	// Invalid JSON must be rejected without corrupting daemon.json.
	if err := writeDaemonConfigAtomically(cfgPath, "{broken"); err == nil {
		t.Fatal("expected error for invalid daemon.json")
	}
	after, err := os.ReadFile(cfgPath)
	if err != nil || string(after) != string(raw) {
		t.Fatalf("daemon.json changed after rejected writes: %q vs %q", after, raw)
	}
}

func TestProbeRegistryBearerFlow(t *testing.T) {
	var srv *httptest.Server
	srv = httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/v2/":
			w.Header().Set("Www-Authenticate", `Bearer realm="`+srv.URL+`/token",service="registry.test"`)
			w.WriteHeader(http.StatusUnauthorized)
		case "/token":
			if r.URL.Query().Get("scope") != "repository:library/alpine:pull" {
				http.Error(w, "unexpected scope", http.StatusBadRequest)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"token":"probe-secret-token"}`))
		case "/v2/library/alpine/manifests/latest":
			if r.Header.Get("Authorization") != "Bearer probe-secret-token" {
				http.Error(w, "missing token", http.StatusUnauthorized)
				return
			}
			w.Header().Set("Docker-Content-Digest", "sha256:deadbeef")
			w.WriteHeader(http.StatusOK)
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	baseTransport := srv.Client().Transport.(*http.Transport)
	res, err := probeRegistry(context.Background(), srv.URL, nil, baseTransport)
	if err != nil {
		t.Fatalf("probeRegistry: %v", err)
	}
	if !res.OK || res.FailedStep != "" {
		t.Fatalf("expected OK probe, got %+v", res)
	}
	stepMap := make(map[string]RegistryProbeStep, len(res.Steps))
	for _, s := range res.Steps {
		stepMap[s.Name] = s
	}
	for _, name := range []string{"tcp", "tls", "v2", "auth", "manifest"} {
		s, ok := stepMap[name]
		if !ok || s.Status != "ok" {
			t.Fatalf("step %s = %+v (present=%v), want ok", name, s, ok)
		}
	}
	if !strings.Contains(stepMap["manifest"].Detail, "sha256:deadbeef") {
		t.Fatalf("unexpected manifest detail: %q", stepMap["manifest"].Detail)
	}
}

func TestProbeRegistryReportsFailureStep(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/v2/":
			w.WriteHeader(http.StatusOK)
		case "/v2/library/alpine/manifests/latest":
			w.WriteHeader(http.StatusNotFound)
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	res, err := probeRegistry(context.Background(), srv.URL, nil, srv.Client().Transport.(*http.Transport))
	if err != nil {
		t.Fatalf("probeRegistry: %v", err)
	}
	if res.OK || res.FailedStep != "manifest" {
		t.Fatalf("expected manifest failure, got %+v", res)
	}
}

func TestNormalizeRegistryTarget(t *testing.T) {
	u, err := normalizeRegistryTarget("docker.io")
	if err != nil || u.String() != "https://registry-1.docker.io" {
		t.Fatalf("docker.io normalized to %v, err=%v", u, err)
	}
	if _, err := normalizeRegistryTarget("ftp://example.com"); err == nil {
		t.Fatalf("expected unsupported scheme error")
	}
	if _, err := normalizeRegistryTarget("   "); err == nil {
		t.Fatalf("expected empty target error")
	}
}

func TestProbeRegistryRespectsCallerCancellation(t *testing.T) {
	started := make(chan struct{})
	release := make(chan struct{})
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		close(started)
		select {
		case <-release:
		case <-r.Context().Done():
		}
		w.WriteHeader(http.StatusOK)
	}))
	defer func() {
		close(release)
		srv.Close()
	}()

	ctx, cancel := context.WithCancel(context.Background())
	errCh := make(chan error, 1)
	go func() {
		_, err := probeRegistry(ctx, srv.URL, nil, srv.Client().Transport.(*http.Transport))
		errCh <- err
	}()
	<-started
	cancel()
	if err := <-errCh; !errors.Is(err, context.Canceled) {
		t.Fatalf("got err %v, want context.Canceled", err)
	}
}
