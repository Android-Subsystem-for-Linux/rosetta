package engine

import (
	"context"
	"net"
	"net/http"
	"path/filepath"
	"testing"
	"time"
)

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
