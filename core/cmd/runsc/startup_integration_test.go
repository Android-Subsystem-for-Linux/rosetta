package main

import (
	"bytes"
	"context"
	"net"
	"os"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/adb"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

type startupFixtureServer struct {
	runscpb.UnimplementedRunscEdgeServer
	session  *edge
	dropped  atomic.Bool
	attempts atomic.Int32
	commands atomic.Int32
}

func (f *startupFixtureServer) Attach(stream runscpb.RunscEdge_AttachServer) error {
	f.attempts.Add(1)
	return f.session.Attach(&startupFixtureStream{RunscEdge_AttachServer: stream, fixture: f})
}

type startupFixtureStream struct {
	runscpb.RunscEdge_AttachServer
	fixture *startupFixtureServer
}

func (f *startupFixtureStream) Send(frame *runscpb.DownFrame) error {
	if frame.GetSupervisorStartResult() != nil && f.fixture.dropped.CompareAndSwap(false, true) {
		return status.Error(codes.Unavailable, "fixture dropped startup ACK")
	}
	if frame.GetStart() != nil {
		f.fixture.commands.Add(1)
	}
	return f.RunscEdge_AttachServer.Send(frame)
}

func TestAndroidStartupRetry(t *testing.T) {
	serial := os.Getenv("RUNSC_ANDROID_DEVICE")
	if serial == "" {
		t.Skip("set RUNSC_ANDROID_DEVICE for installed-APK startup retry validation")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 90*time.Second)
	defer cancel()
	bridge := adbBridge{Device: adb.Device{Serial: serial}}
	processes, err := bridge.Run(ctx, "shell", "ps", "-A")
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(processes), "com.github.rosetta.app:worker") {
		t.Fatal("active Worker; do not stop the application")
	}
	if _, err := bridge.Run(ctx, "shell", "am", "force-stop", "com.github.rosetta.app"); err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = listener.Close() }()
	tok, err := token()
	if err != nil {
		t.Fatal(err)
	}
	var stdout, stderr bytes.Buffer
	var fgs atomic.Int32
	session := &edge{
		start: &runscpb.Start{Command: &runscpb.Start_ListContainers{
			ListContainers: &runscpb.ListContainers{Format: runscpb.ListContainers_JSON},
		}},
		token: tok, stdin: bytes.NewReader(nil), stdout: &stdout, stderr: &stderr,
		ready: make(chan struct{}), finished: make(chan int, 1), retry: make(chan struct{}, 1), accepted: make(chan struct{}),
		startSupervisor: func(ctx context.Context) error { fgs.Add(1); return bridge.StartSupervisor(ctx) },
	}
	fixture := &startupFixtureServer{session: session}
	server := grpc.NewServer()
	runscpb.RegisterRunscEdgeServer(server, fixture)
	go func() { _ = server.Serve(listener) }()
	defer server.Stop()
	if err := bridge.open(ctx, listener.Addr().(*net.TCPAddr).Port); err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := bridge.close(); err != nil {
			t.Error(err)
		}
	}()
	if err := bridge.attach(ctx, tok); err != nil {
		t.Fatal(err)
	}
	close(session.accepted)
	select {
	case code := <-session.finished:
		if code != 0 || stdout.String() != "[]\n" || stderr.Len() != 0 {
			t.Fatalf("retry exit=%d stdout=%q stderr=%q", code, stdout.String(), stderr.String())
		}
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
	if !fixture.dropped.Load() || fixture.attempts.Load() < 2 || fixture.commands.Load() != 1 || fgs.Load() < 1 {
		t.Fatalf("dropped=%v streams=%d Start=%d FGS=%d", fixture.dropped.Load(), fixture.attempts.Load(), fixture.commands.Load(), fgs.Load())
	}
	t.Logf("lost ACK recovered: streams=%d Start=%d FGS=%d", fixture.attempts.Load(), fixture.commands.Load(), fgs.Load())
}
