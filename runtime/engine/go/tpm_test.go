package engine

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/containerd/errdefs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecTpmAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

	raw, err := json.Marshal(specs.Spec{
		Version: "1.0.2",
		Annotations: map[string]string{
			tpmAnnotation:     "true",
			tpmNameAnnotation: "win11-key_01.main",
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	spec, _, err := sentrySpec(raw, dataDir, container)
	if err != nil {
		t.Fatalf("tpm enabled spec: %v", err)
	}
	wantDir := tpmSocketDir(dataDir, container)
	if !strings.HasPrefix(wantDir, filepath.Join(dataDir, "run", "tpm")+string(filepath.Separator)) {
		t.Fatalf("tpmSocketDir = %q, want under <dataDir>/run/tpm", wantDir)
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
	subRaw, err := json.Marshal(specs.Spec{
		Version:     "1.0.2",
		Annotations: map[string]string{tpmAnnotation: "true"},
		Linux: &specs.Linux{
			Namespaces: []specs.LinuxNamespace{{Type: specs.NetworkNamespace, Path: "/proc/4242/ns/net"}},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := sentrySpec(subRaw, dataDir, "moby:sub"); !errors.Is(err, errdefs.ErrNotImplemented) {
		t.Fatalf("subcontainer TPM err = %v, want ErrNotImplemented", err)
	}
}

func TestWatchContainerDestroys(t *testing.T) {
	sockPath := filepath.Join(t.TempDir(), "docker.sock")
	listener, err := net.Listen("unix", sockPath)
	if err != nil {
		t.Fatalf("listen unix: %v", err)
	}
	srv := &http.Server{
		Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path != "/events" {
				http.NotFound(w, r)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			flusher, _ := w.(http.Flusher)
			_, _ = w.Write([]byte(`{"Type":"container","Action":"stop","Actor":{"ID":"ignored"}}` + "\n"))
			_, _ = w.Write([]byte(`{"Type":"container","Action":"destroy","Actor":{"ID":"abc123"}}` + "\n"))
			if flusher != nil {
				flusher.Flush()
			}
			<-r.Context().Done()
		}),
	}
	go func() { _ = srv.Serve(listener) }()
	t.Cleanup(func() {
		_ = srv.Close()
		_ = listener.Close()
	})

	ctx, cancel := context.WithCancel(context.Background())
	destroyed := make(chan string, 2)
	done := make(chan struct{})
	go func() {
		defer close(done)
		watchContainerDestroys(ctx, sockPath, func(id string) {
			destroyed <- id
		})
	}()

	select {
	case got := <-destroyed:
		if got != "moby:abc123" {
			t.Fatalf("destroyed = %q, want moby:abc123", got)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for container destroy event")
	}

	cancel()
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("watchContainerDestroys did not exit on cancel")
	}
}
