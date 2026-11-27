package main

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/adb"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
)

// The fixture only selects test streams; each runs the production host state machine.
type bindingFixtureServer struct {
	runscpb.UnimplementedRunscEdgeServer
	sessions map[string]*edge
}

func (f *bindingFixtureServer) Attach(stream runscpb.RunscEdge_AttachServer) error {
	md, _ := metadata.FromIncomingContext(stream.Context())
	tokens := md.Get(tokenMetadata)
	if len(tokens) != 1 || f.sessions[tokens[0]] == nil {
		return status.Error(codes.Unauthenticated, "unknown fixture token")
	}
	return f.sessions[tokens[0]].Attach(stream)
}

func TestAndroidBindingCallbacks(t *testing.T) {
	serial := os.Getenv("RUNSC_ANDROID_DEVICE")
	if serial == "" {
		t.Skip("set RUNSC_ANDROID_DEVICE for installed-APK callback validation")
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = listener.Close() })
	prefix, err := token()
	if err != nil {
		t.Fatal(err)
	}
	labels := []string{"shared1", "shared2", "reconnect", "dead", "false", "security", "null"}
	fixture := &bindingFixtureServer{sessions: make(map[string]*edge)}
	diagnostics := make(map[string]*bytes.Buffer)
	starts := make(map[string]*atomic.Int32)
	for _, label := range labels {
		stderr := &bytes.Buffer{}
		count := &atomic.Int32{}
		session := &edge{
			start: &runscpb.Start{Command: &runscpb.Start_ListContainers{
				ListContainers: &runscpb.ListContainers{Format: runscpb.ListContainers_TEXT},
			}},
			token: prefix + "." + label, stdin: bytes.NewReader(nil), stdout: io.Discard, stderr: stderr,
			ready: make(chan struct{}), finished: make(chan int, 1), retry: make(chan struct{}, 1), accepted: make(chan struct{}),
			startSupervisor: func(context.Context) error { count.Add(1); return nil },
		}
		close(session.accepted)
		fixture.sessions[session.token], diagnostics[label], starts[label] = session, stderr, count
	}
	server := grpc.NewServer()
	runscpb.RegisterRunscEdgeServer(server, fixture)
	go func() { _ = server.Serve(listener) }()
	t.Cleanup(server.Stop)
	ctx, cancel := context.WithTimeout(t.Context(), 90*time.Second)
	defer cancel()
	bridge := adbBridge{Device: adb.Device{Serial: serial}}
	if err := bridge.open(ctx, listener.Addr().(*net.TCPAddr).Port); err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := bridge.close(); err != nil {
			t.Error(err)
		}
	}()
	completed := make(chan struct{})
	var output []byte
	var instrumentError error
	go func() {
		output, instrumentError = exec.CommandContext(ctx, "adb", "-s", serial, "shell", "am", "instrument", "-w", "-e", "class", "com.github.rosetta.app.RunscEdgeBindingTest", "-e", "runsc_port", fmt.Sprint(bridge.port), "-e", "runsc_token", prefix, "com.github.rosetta.app.test/androidx.test.runner.AndroidJUnitRunner").CombinedOutput()
		close(completed)
	}()
	for _, label := range labels {
		select {
		case code := <-fixture.sessions[prefix+"."+label].finished:
			expected := 0
			if label == "security" || label == "null" {
				expected = 1
			}
			if code != expected {
				t.Errorf("%s exit=%d stderr=%s", label, code, diagnostics[label])
			}
			if expected == 0 && diagnostics[label].Len() != 0 {
				t.Errorf("%s unexpected stderr: %s", label, diagnostics[label])
			}
			t.Logf("%s: exit=%d FGS requests=%d", label, code, starts[label].Load())
		case <-completed:
			t.Fatalf("instrumentation ended before %s: %v\n%s", label, instrumentError, output)
		case <-ctx.Done():
			t.Fatalf("%s did not finish: %v", label, ctx.Err())
		}
	}
	if starts["security"].Load() != 0 {
		t.Error("permission failure requested FGS")
	}
	if starts["false"].Load() < 1 || starts["false"].Load() > 2 {
		t.Error("false binding did not retry within bounds")
	}
	if _, err := bridge.Run(ctx, "shell", "run-as", "com.github.rosetta.app", "touch", "cache/runsc-binding-"+prefix+".done"); err != nil {
		t.Fatal(err)
	}
	select {
	case <-completed:
		if instrumentError != nil || !strings.Contains(string(output), "OK (1 test)") {
			t.Fatalf("callback instrumentation: %v\n%s", instrumentError, output)
		}
		t.Log(string(output))
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
}
