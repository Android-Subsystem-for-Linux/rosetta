package engine

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
)

func TestWriteConfigDefaultsToLoopbackIP(t *testing.T) {
	dir := t.TempDir()
	sockPath := filepath.Join(dir, "run", "docker.sock")

	cfgPath, err := writeConfig(dir)
	if err != nil {
		t.Fatalf("writeConfig: %v", err)
	}
	raw, err := os.ReadFile(cfgPath)
	if err != nil {
		t.Fatalf("ReadFile: %v", err)
	}
	var parsed map[string]any
	if err := json.Unmarshal(raw, &parsed); err != nil {
		t.Fatalf("Unmarshal initial daemon.json: %v", err)
	}
	if parsed["ip"] != "127.0.0.1" {
		t.Fatalf("initial daemon.json ip = %v, want 127.0.0.1", parsed["ip"])
	}
	if err := validateDaemonConfig(context.Background(), cfgPath, dir, dir, sockPath, raw); err != nil {
		t.Fatalf("initial daemon.json failed validation: %v", err)
	}

	// Re-running writeConfig must not overwrite an existing user daemon.json.
	custom := "{\n  \"ip\": \"0.0.0.0\"\n}\n"
	if err := os.WriteFile(cfgPath, []byte(custom), 0o600); err != nil {
		t.Fatalf("WriteFile custom: %v", err)
	}
	if _, err := writeConfig(dir); err != nil {
		t.Fatalf("second writeConfig: %v", err)
	}
	after, err := os.ReadFile(cfgPath)
	if err != nil || string(after) != custom {
		t.Fatalf("existing daemon.json changed: got %q, want %q", after, custom)
	}
}

func TestWriteValidatedDaemonConfig(t *testing.T) {
	dir := t.TempDir()
	cfgPath := filepath.Join(dir, "daemon.json")
	sockPath := filepath.Join(dir, "run", "docker.sock")
	ctx := context.Background()

	valid := `{"registry-mirrors":["https://mirror.example"],"insecure-registries":["192.168.1.10:5000"],"ip":"127.0.0.1"}`
	if err := writeValidatedDaemonConfig(ctx, cfgPath, dir, dir, sockPath, valid); err != nil {
		t.Fatalf("writeValidatedDaemonConfig valid: %v", err)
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

	invalidCases := []struct {
		name string
		raw  string
	}{
		{name: "broken_json", raw: "{broken"},
		{name: "invalid_ip", raw: `{"ip":"127.0.0.256"}`},
		{name: "schemeless_mirror", raw: `{"registry-mirrors":["mirror.example"],"ip":"127.0.0.1"}`},
		{name: "invalid_insecure_scheme", raw: `{"insecure-registries":["ftp://bad"],"ip":"127.0.0.1"}`},
		{name: "invalid_insecure_host", raw: `{"insecure-registries":["bad host"],"ip":"127.0.0.1"}`},
		{name: "invalid_insecure_port", raw: `{"insecure-registries":["192.168.1.10:99999"],"ip":"127.0.0.1"}`},
		{name: "unknown_key", raw: `{"ip-typo":"127.0.0.1"}`},
		{name: "flag_conflict", raw: `{"userland-proxy":true,"ip":"127.0.0.1"}`},
	}
	for _, tc := range invalidCases {
		if err := writeValidatedDaemonConfig(ctx, cfgPath, dir, dir, sockPath, tc.raw); err == nil {
			t.Fatalf("%s: expected validation error", tc.name)
		}
		after, err := os.ReadFile(cfgPath)
		if err != nil || string(after) != string(raw) {
			t.Fatalf("%s: daemon.json changed after rejected write: %q vs %q", tc.name, after, raw)
		}
	}
}

func TestUpdateConfigRejectsStoppedDaemonWithoutWriting(t *testing.T) {
	dir := t.TempDir()
	cfgPath := filepath.Join(dir, "daemon.json")
	sockPath := filepath.Join(dir, "run", "docker.sock")
	initial := "{\n  \"ip\": \"127.0.0.1\"\n}\n"
	if err := os.WriteFile(cfgPath, []byte(initial), 0o600); err != nil {
		t.Fatalf("WriteFile: %v", err)
	}

	done := make(chan struct{})
	close(done)
	d := &Daemon{
		root:       dir,
		dataDir:    dir,
		configFile: cfgPath,
		socketPath: sockPath,
		done:       done,
	}
	err := d.UpdateConfig(context.Background(), `{"ip":"0.0.0.0"}`)
	if err == nil || !strings.Contains(err.Error(), "stopped") {
		t.Fatalf("UpdateConfig on stopped daemon = %v, want stopped error", err)
	}
	after, err := os.ReadFile(cfgPath)
	if err != nil || string(after) != initial {
		t.Fatalf("stopped daemon UpdateConfig mutated daemon.json: %q vs %q", after, initial)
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

func TestProbeTimingsHappyEyeballsWinnerPreserved(t *testing.T) {
	var timings probeTimings
	tr := timings.trace()

	tr.ConnectStart("tcp", "[2001:db8::1]:443")
	tr.ConnectStart("tcp", "192.0.2.1:443")
	// IPv4 wins first; losing IPv6 leg cancels afterward.
	tr.ConnectDone("tcp", "192.0.2.1:443", nil)
	tr.ConnectDone("tcp", "[2001:db8::1]:443", context.Canceled)

	probeURL := &url.URL{Scheme: "https", Host: "registry.example"}
	steps := appendTransportSteps(nil, &timings, probeURL)
	var tcpStep *RegistryProbeStep
	for i := range steps {
		if steps[i].Name == "tcp" {
			tcpStep = &steps[i]
			break
		}
	}
	if tcpStep == nil || tcpStep.Status != "ok" || tcpStep.Detail != "192.0.2.1:443" {
		t.Fatalf("tcp step = %+v, want status=ok detail=192.0.2.1:443", tcpStep)
	}
	if got := classifyTransportFailure(&timings); got == "tcp" {
		t.Fatalf("classifyTransportFailure returned tcp despite winning connection")
	}

	// Concurrent ConnectStart/ConnectDone callbacks must remain race-free.
	var concurrent probeTimings
	ctr := concurrent.trace()
	var wg sync.WaitGroup
	for _, addr := range []string{"[2001:db8::1]:443", "192.0.2.1:443", "198.51.100.1:443"} {
		wg.Add(1)
		go func(a string) {
			defer wg.Done()
			ctr.ConnectStart("tcp", a)
			if a == "192.0.2.1:443" {
				ctr.ConnectDone("tcp", a, nil)
			} else {
				ctr.ConnectDone("tcp", a, context.Canceled)
			}
		}(addr)
	}
	wg.Wait()
	cSteps := appendTransportSteps(nil, &concurrent, probeURL)
	if len(cSteps) != 1 || cSteps[0].Name != "tcp" || cSteps[0].Status != "ok" || cSteps[0].Detail != "192.0.2.1:443" {
		t.Fatalf("concurrent Happy Eyeballs tcp step = %+v, want ok 192.0.2.1:443", cSteps)
	}
}
