package runsc

import (
	"bytes"
	"context"
	"io"
	"net"
	"reflect"
	"strings"
	"testing"
	"time"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
	"google.golang.org/grpc/test/bufconn"
)

func startEdge(t *testing.T, input []byte, argv []string) (*edge, runscpb.RunscEdgeClient, *bytes.Buffer, *bytes.Buffer) {
	t.Helper()
	return startEdgeReceipt(t, input, argv, true)
}

func startEdgeReceipt(t *testing.T, input []byte, argv []string, accepted bool) (*edge, runscpb.RunscEdgeClient, *bytes.Buffer, *bytes.Buffer) {
	t.Helper()
	var stdout, stderr bytes.Buffer
	command := commandLine{output: io.Discard}
	start, err := command.parse(argv[1:])
	if err != nil {
		t.Fatal(err)
	}
	session := &edge{
		start: start, token: "session-token", stdin: bytes.NewReader(input), stdout: &stdout, stderr: &stderr,
		ready: make(chan struct{}), finished: make(chan int, 1),
		accepted: make(chan struct{}), retry: make(chan struct{}, 1),
		startSupervisor: func(context.Context) error { return nil },
	}
	if accepted {
		close(session.accepted)
	}
	listener := bufconn.Listen(64 * 1024)
	server := grpc.NewServer()
	runscpb.RegisterRunscEdgeServer(server, session)
	go func() { _ = server.Serve(listener) }()
	connection, err := grpc.NewClient("passthrough:///runsc",
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return listener.DialContext(ctx)
		}), grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_ = connection.Close()
		server.Stop()
		_ = listener.Close()
	})
	return session, runscpb.NewRunscEdgeClient(connection), &stdout, &stderr
}

func edgeContext(t *testing.T, tokens ...string) context.Context {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	t.Cleanup(cancel)
	values := make([]string, 0, len(tokens)*2)
	for _, token := range tokens {
		values = append(values, tokenMetadata, token)
	}
	return metadata.AppendToOutgoingContext(ctx, values...)
}

func finishEdge(t *testing.T, session *edge) int {
	t.Helper()
	select {
	case code := <-session.finished:
		return code
	case <-time.After(5 * time.Second):
		t.Fatal("runsc session did not finish")
		return -1
	}
}

func sendExit(t *testing.T, stream runscpb.RunscEdge_AttachClient, code int32) {
	t.Helper()
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_Exit{Exit: &runscpb.Exit{Code: code}}}); err != nil {
		t.Fatal(err)
	}
}

func TestAttachRelaysSocketHalfClose(t *testing.T) {
	listener, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = listener.Close() }()
	peer, err := net.DialTCP("tcp4", nil, listener.Addr().(*net.TCPAddr))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = peer.Close() }()
	socket, err := listener.AcceptTCP()
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = socket.Close() }()
	if err := peer.SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	session, client, _, _ := startEdge(t, nil, []string{"runsc", "port-forward", "container", "8080"})
	session.stdin, session.stdout, session.closeOutput = socket, socket, socket.CloseWrite
	stream, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	for _, frame := range []*runscpb.UpFrame{
		{Kind: &runscpb.UpFrame_SupervisorConnected{SupervisorConnected: &runscpb.SupervisorConnected{}}},
		{Kind: &runscpb.UpFrame_Stdout{Stdout: []byte("response")}},
		{Kind: &runscpb.UpFrame_StdoutEof{StdoutEof: true}},
	} {
		if err := stream.Send(frame); err != nil {
			t.Fatal(err)
		}
	}
	if start, err := stream.Recv(); err != nil || start.GetStart().GetPortForward().GetPort() != 8080 {
		t.Fatalf("port-forward Start = %v, err = %v", start, err)
	}
	if data, err := io.ReadAll(peer); err != nil || string(data) != "response" {
		t.Fatalf("response before EOF = %q, err = %v", data, err)
	}
	if _, err := io.WriteString(peer, "request after EOF"); err != nil {
		t.Fatal(err)
	}
	if err := peer.CloseWrite(); err != nil {
		t.Fatal(err)
	}
	var input []byte
	for {
		frame, err := stream.Recv()
		if err != nil {
			t.Fatal(err)
		}
		if frame.GetStdinEof() {
			break
		}
		input = append(input, frame.GetStdin()...)
	}
	if string(input) != "request after EOF" {
		t.Fatalf("forwarded request = %q", input)
	}
	sendExit(t, stream, 0)
	if code := finishEdge(t, session); code != 0 {
		t.Fatalf("exit = %d, want 0", code)
	}
}

func TestAttachAuthenticatesBeforeClaimAndStart(t *testing.T) {
	session, client, _, _ := startEdge(t, nil, []string{"runsc", "state", "container"})
	for _, tokens := range [][]string{nil, {"wrong"}, {session.token, session.token}} {
		stream, err := client.Attach(edgeContext(t, tokens...))
		if err != nil {
			t.Fatal(err)
		}
		if frame, err := stream.Recv(); status.Code(err) != codes.Unauthenticated || frame != nil {
			t.Fatalf("unauthorized Attach = (%v, %v), want no Start and Unauthenticated", frame, err)
		}
		select {
		case <-session.ready:
			t.Fatal("unauthorized Attach claimed the session")
		default:
		}
	}
	stream, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_SupervisorConnected{SupervisorConnected: &runscpb.SupervisorConnected{}}}); err != nil {
		t.Fatal(err)
	}
	if frame, err := stream.Recv(); err != nil || frame.GetStart() == nil {
		t.Fatalf("authorized Attach first message = (%v, %v)", frame, err)
	}
	duplicate, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := duplicate.Recv(); status.Code(err) != codes.AlreadyExists {
		t.Fatalf("duplicate Attach error = %v, want AlreadyExists", err)
	}
	sendExit(t, stream, 0)
	if code := finishEdge(t, session); code != 0 {
		t.Fatalf("exit = %d, want 0", code)
	}
}

func TestAttachPreservesArgvAndBinaryStdio(t *testing.T) {
	argv := []string{"runsc", "exec", "container", "", "two words", "last"}
	want := []string{"", "two words", "last"}
	input := bytes.Repeat([]byte{0, 0xff, '\n', 'x'}, ioBufferBytes)
	session, client, stdout, stderr := startEdge(t, input, argv)
	stream, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_SupervisorConnected{SupervisorConnected: &runscpb.SupervisorConnected{}}}); err != nil {
		t.Fatal(err)
	}
	start, err := stream.Recv()
	exec := start.GetStart().GetExec()
	if err != nil || exec.GetContainerId() != "container" || !reflect.DeepEqual(exec.GetRequest().GetOverrides().GetArgv(), want) {
		t.Fatalf("exec = %v, error = %v, want %v", start, err, want)
	}
	var received bytes.Buffer
	for {
		frame, err := stream.Recv()
		if err != nil {
			t.Fatal(err)
		}
		if frame.GetStdinEof() {
			break
		}
		chunk, ok := frame.Kind.(*runscpb.DownFrame_Stdin)
		if !ok || len(chunk.Stdin) > ioBufferBytes {
			t.Fatalf("invalid stdin chunk: %v", frame)
		}
		_, _ = received.Write(chunk.Stdin)
	}
	if !bytes.Equal(received.Bytes(), input) {
		t.Fatal("stdin bytes changed")
	}
	output := bytes.Repeat([]byte{0xff, 0, '\n'}, ioBufferBytes)
	for range 70 {
		if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_Stdout{Stdout: output}}); err != nil {
			t.Fatal(err)
		}
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_Stderr{Stderr: []byte("diagnostic\n")}}); err != nil {
		t.Fatal(err)
	}
	sendExit(t, stream, 23)
	if code := finishEdge(t, session); code != 23 {
		t.Fatalf("exit = %d, want 23", code)
	}
	if !bytes.Equal(stdout.Bytes(), bytes.Repeat(output, 70)) || stderr.String() != "diagnostic\n" {
		t.Fatal("output bytes changed or output was not drained before Exit")
	}
}

func TestAttachEmptyInputEOFAndErrorExit(t *testing.T) {
	session, client, _, stderr := startEdge(t, nil, []string{"runsc", "list"})
	stream, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_SupervisorConnected{SupervisorConnected: &runscpb.SupervisorConnected{}}}); err != nil {
		t.Fatal(err)
	}
	if _, err := stream.Recv(); err != nil {
		t.Fatal(err)
	}
	if frame, err := stream.Recv(); err != nil || !frame.GetStdinEof() {
		t.Fatalf("empty input next message = (%v, %v), want EOF", frame, err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_Error{
		Error: &runscpb.EdgeError{Message: "command failed"},
	}}); err != nil {
		t.Fatal(err)
	}
	sendExit(t, stream, 7)
	if code := finishEdge(t, session); code != 7 {
		t.Fatalf("exit after Error = %d, want terminal Exit 7", code)
	}
	if stderr.String() != "command failed\n" {
		t.Fatalf("stderr = %q", stderr.String())
	}
}

func TestAttachDisconnectWithoutExitFails(t *testing.T) {
	session, client, _, stderr := startEdge(t, nil, []string{"runsc", "state", "container"})
	stream, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_SupervisorConnected{SupervisorConnected: &runscpb.SupervisorConnected{}}}); err != nil {
		t.Fatal(err)
	}
	if _, err := stream.Recv(); err != nil {
		t.Fatal(err)
	}
	if err := stream.CloseSend(); err != nil {
		t.Fatal(err)
	}
	if code := finishEdge(t, session); code != 1 {
		t.Fatalf("exit without Exit frame = %d, want 1", code)
	}
	if !strings.Contains(stderr.String(), io.EOF.Error()) {
		t.Fatalf("missing disconnect diagnostic: %q", stderr.String())
	}
}

func TestBootstrapRequestsFGSBeforeStart(t *testing.T) {
	session, client, _, _ := startEdge(t, nil, []string{"runsc", "list"})
	stream, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_StartSupervisor{StartSupervisor: &runscpb.StartSupervisor{}}}); err != nil {
		t.Fatal(err)
	}
	frame, err := stream.Recv()
	if err != nil || !frame.GetSupervisorStartResult().GetSuccess() {
		t.Fatalf("startup result = %v, %v", frame, err)
	}
	select {
	case <-session.ready:
		t.Fatal("FGS ACK committed the command before Binder connection")
	default:
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_SupervisorConnected{SupervisorConnected: &runscpb.SupervisorConnected{}}}); err != nil {
		t.Fatal(err)
	}
	if frame, err := stream.Recv(); err != nil || frame.GetStart() == nil {
		t.Fatalf("Start = %v, %v", frame, err)
	}
	sendExit(t, stream, 0)
	if code := finishEdge(t, session); code != 0 {
		t.Fatalf("exit = %d", code)
	}
}

func TestLostStartupStreamMayReconnectWithoutReplayingStart(t *testing.T) {
	session, client, _, stderr := startEdge(t, nil, []string{"runsc", "list"})
	ctx, cancel := context.WithCancel(edgeContext(t, session.token))
	stream, err := client.Attach(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_StartSupervisor{StartSupervisor: &runscpb.StartSupervisor{}}}); err != nil {
		t.Fatal(err)
	}
	if frame, err := stream.Recv(); err != nil || !frame.GetSupervisorStartResult().GetSuccess() {
		t.Fatalf("ACK = %v, %v", frame, err)
	}
	cancel()
	select {
	case <-session.retry:
	case <-time.After(5 * time.Second):
		t.Fatal("lost startup stream was not released")
	}
	select {
	case <-session.finished:
		t.Fatal("transient startup disconnect terminated the CLI")
	default:
	}
	replacement, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if err := replacement.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_SupervisorConnected{SupervisorConnected: &runscpb.SupervisorConnected{}}}); err != nil {
		t.Fatal(err)
	}
	if frame, err := replacement.Recv(); err != nil || frame.GetStart() == nil {
		t.Fatalf("replacement Start = %v, %v", frame, err)
	}
	if err := replacement.CloseSend(); err != nil {
		t.Fatal(err)
	}
	if code := finishEdge(t, session); code != 1 {
		t.Fatalf("post-Start disconnect exit = %d", code)
	}
	third, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := third.Recv(); status.Code(err) != codes.AlreadyExists {
		t.Fatalf("committed replacement = %v", err)
	}
	if strings.Count(stderr.String(), "runsc 接入流中断") != 1 {
		t.Fatalf("transient error leaked into stderr: %q", stderr.String())
	}
}

func TestBootstrapFailureUsesExistingErrorExit(t *testing.T) {
	session, client, _, stderr := startEdge(t, nil, []string{"runsc", "list"})
	stream, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_Error{Error: &runscpb.EdgeError{Message: "binding denied"}}}); err != nil {
		t.Fatal(err)
	}
	sendExit(t, stream, 1)
	if code := finishEdge(t, session); code != 1 || stderr.String() != "binding denied\n" {
		t.Fatalf("startup failure = %d, %q", code, stderr.String())
	}
	select {
	case <-session.ready:
		t.Fatal("failure committed Start")
	default:
	}
}

func TestBootstrapRejectsBusinessOutputAndSuccessExit(t *testing.T) {
	for name, frame := range map[string]*runscpb.UpFrame{
		"stdout":  {Kind: &runscpb.UpFrame_Stdout{Stdout: []byte("premature")}},
		"success": {Kind: &runscpb.UpFrame_Exit{Exit: &runscpb.Exit{Code: 0}}},
		"empty":   {},
	} {
		t.Run(name, func(t *testing.T) {
			session, client, _, _ := startEdge(t, nil, []string{"runsc", "list"})
			stream, err := client.Attach(edgeContext(t, session.token))
			if err != nil {
				t.Fatal(err)
			}
			if err := stream.Send(frame); err != nil {
				t.Fatal(err)
			}
			if _, err := stream.Recv(); status.Code(err) != codes.InvalidArgument {
				t.Fatalf("phase error = %v", err)
			}
			if code := finishEdge(t, session); code != 1 {
				t.Fatalf("invalid phase exit = %d", code)
			}
		})
	}
}

func TestBusinessStartWaitsForContentReceipt(t *testing.T) {
	session, client, _, _ := startEdgeReceipt(t, nil, []string{"runsc", "list"}, false)
	stream, err := client.Attach(edgeContext(t, session.token))
	if err != nil {
		t.Fatal(err)
	}
	if err := stream.Send(&runscpb.UpFrame{Kind: &runscpb.UpFrame_SupervisorConnected{SupervisorConnected: &runscpb.SupervisorConnected{}}}); err != nil {
		t.Fatal(err)
	}
	select {
	case <-session.ready:
		t.Fatal("Start committed before positive content receipt")
	case <-time.After(100 * time.Millisecond):
	}
	close(session.accepted)
	if frame, err := stream.Recv(); err != nil || frame.GetStart() == nil {
		t.Fatalf("Start after receipt = %v, %v", frame, err)
	}
	sendExit(t, stream, 0)
	if code := finishEdge(t, session); code != 0 {
		t.Fatalf("exit=%d", code)
	}
}
