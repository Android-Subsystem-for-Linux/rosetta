//go:build linux || android

package dbusmock

import (
	"bufio"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// FindRunfile locates a Bazel test runfile relative path under TEST_SRCDIR or RUNFILES_DIR.
func FindRunfile(rel string) string {
	for _, env := range []string{"TEST_SRCDIR", "RUNFILES_DIR"} {
		if base := os.Getenv(env); base != "" {
			cand := filepath.Join(base, rel)
			if _, err := os.Stat(cand); err == nil {
				return cand
			}
		}
	}
	return ""
}

// StartRustInteropServer launches a Rust P2P D-Bus interop test binary from
// runfilesRel against a temporary socket named "<sockName>.sock", waits up to
// 5s for a "READY" line on stdout, registers t.Cleanup to send "QUIT\n" and
// wait for exit, and returns the socket path and the child's stdin writer.
// If the runfile is unavailable on this test target, the test is skipped.
func StartRustInteropServer(t *testing.T, runfilesRel, sockName string) (string, io.Writer) {
	t.Helper()
	bin := FindRunfile(runfilesRel)
	if bin == "" {
		t.Skipf("%s runfile not available on this target", filepath.Base(runfilesRel))
	}
	sockPath := filepath.Join(ShortTempDir(t), sockName+".sock")
	cmd := exec.Command(bin, sockPath)
	cmd.Stderr = os.Stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatalf("stdin pipe: %v", err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatalf("stdout pipe: %v", err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatalf("start %s: %v", filepath.Base(runfilesRel), err)
	}
	ready := make(chan string, 1)
	go func() {
		sc := bufio.NewScanner(stdout)
		if sc.Scan() {
			ready <- sc.Text()
		}
		close(ready)
	}()
	t.Cleanup(func() {
		_, _ = io.WriteString(stdin, "QUIT\n")
		_ = stdin.Close()
		_ = cmd.Wait()
	})
	select {
	case line, ok := <-ready:
		if !ok || strings.TrimSpace(line) != "READY" {
			t.Fatalf("unexpected %s banner: %q (ok=%v)", filepath.Base(runfilesRel), line, ok)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for %s READY", filepath.Base(runfilesRel))
	}
	return sockPath, stdin
}
