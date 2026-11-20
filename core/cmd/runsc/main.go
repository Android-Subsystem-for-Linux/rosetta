// runsc runs on the host; Android is reached through adb and an authenticated gRPC callback.
package main

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"os/signal"
	"sync"
	"syscall"
	"time"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
)

const (
	tokenMetadata = "x-rosetta-token"
	ioBufferBytes = 16 * 1024
)

type edge struct {
	runscpb.UnimplementedRunscEdgeServer
	start           *runscpb.Start
	token           string
	stdin           io.Reader
	stdout          io.Writer
	stderr          io.Writer
	mu              sync.Mutex
	active          bool
	committed       bool
	terminal        bool
	accepted        chan struct{}
	retry           chan struct{}
	startSupervisor func(context.Context) error
	ready           chan struct{}
	finished        chan int
}

func (e *edge) Attach(stream runscpb.RunscEdge_AttachServer) (err error) {
	md, _ := metadata.FromIncomingContext(stream.Context())
	tokens := md.Get(tokenMetadata)
	if len(tokens) != 1 || subtle.ConstantTimeCompare([]byte(tokens[0]), []byte(e.token)) != 1 {
		return status.Error(codes.Unauthenticated, "runsc 接入令牌校验失败")
	}
	e.mu.Lock()
	if e.committed || e.terminal {
		e.mu.Unlock()
		return status.Error(codes.AlreadyExists, "runsc 接入会话已提交或结束")
	}
	if e.active {
		e.mu.Unlock()
		return status.Error(codes.Aborted, "runsc 启动流仍被占用")
	}
	e.active = true
	e.mu.Unlock()
	code, terminal := 1, false
	defer func() {
		e.mu.Lock()
		e.active = false
		terminal = terminal || e.committed
		e.terminal = terminal
		e.mu.Unlock()
		if terminal {
			if err != nil {
				_, _ = fmt.Fprintf(e.stderr, "runsc 接入流中断: %v\n", err)
			}
			e.finished <- code
		} else {
			select {
			case e.retry <- struct{}{}:
			default:
			}
		}
	}()
	started, failed, startRejected := false, false, false
	for {
		frame, recvErr := stream.Recv()
		if recvErr != nil {
			return recvErr
		}
		// Only transport loss before the first Start attempt permits a replacement stream.
		terminal = true
		switch payload := frame.Kind.(type) {
		case *runscpb.UpFrame_StartSupervisor:
			if started || failed || startRejected {
				return status.Error(codes.InvalidArgument, "runsc 启动请求阶段非法")
			}
			result := &runscpb.SupervisorStartResult{Success: true}
			if startErr := e.startSupervisor(stream.Context()); startErr != nil {
				result.Success, result.Error = false, startErr.Error()
				startRejected = true
			}
			terminal = false
			if err := stream.Send(&runscpb.DownFrame{Kind: &runscpb.DownFrame_SupervisorStartResult{SupervisorStartResult: result}}); err != nil {
				return err
			}
		case *runscpb.UpFrame_SupervisorConnected:
			if started || failed || startRejected {
				return status.Error(codes.InvalidArgument, "runsc SupervisorConnected 阶段非法")
			}
			select {
			case <-e.accepted:
			case <-stream.Context().Done():
				terminal = false
				return stream.Context().Err()
			}
			e.mu.Lock()
			e.committed = true
			e.mu.Unlock()
			started = true
			close(e.ready)
			if err := stream.Send(&runscpb.DownFrame{Kind: &runscpb.DownFrame_Start{Start: e.start}}); err != nil {
				return err
			}
			go e.sendInput(stream)
		case *runscpb.UpFrame_Stdout:
			if !started {
				return status.Error(codes.InvalidArgument, "runsc 启动期间收到 stdout")
			}
			if err := e.writeOutput(e.stdout, payload.Stdout); err != nil {
				return err
			}
		case *runscpb.UpFrame_Stderr:
			if !started {
				return status.Error(codes.InvalidArgument, "runsc 启动期间收到 stderr")
			}
			if err := e.writeOutput(e.stderr, payload.Stderr); err != nil {
				return err
			}
		case *runscpb.UpFrame_Error:
			if payload.Error.GetMessage() == "" {
				return status.Error(codes.InvalidArgument, "runsc 错误消息为空")
			}
			if _, err := fmt.Fprintln(e.stderr, payload.Error.Message); err != nil {
				return err
			}
			failed = true
		case *runscpb.UpFrame_Exit:
			if (!started || failed) && payload.Exit.Code == 0 {
				return status.Error(codes.InvalidArgument, "runsc 启动失败或错误之后收到成功退出码")
			}
			code = int(payload.Exit.Code)
			return nil
		default:
			return status.Error(codes.InvalidArgument, "runsc 收到空的输出消息")
		}
		terminal = failed
	}
}

func (e *edge) sendInput(stream runscpb.RunscEdge_AttachServer) {
	buf := make([]byte, ioBufferBytes)
	for {
		n, err := e.stdin.Read(buf)
		if n > 0 {
			if sendErr := stream.Send(&runscpb.DownFrame{Kind: &runscpb.DownFrame_Stdin{
				Stdin: append([]byte(nil), buf[:n]...),
			}}); sendErr != nil {
				return
			}
		}
		if err != nil {
			_ = stream.Send(&runscpb.DownFrame{Kind: &runscpb.DownFrame_StdinEof{StdinEof: true}})
			return
		}
	}
}

func (e *edge) writeOutput(writer io.Writer, data []byte) error {
	n, err := writer.Write(data)
	if err == nil && n != len(data) {
		return io.ErrShortWrite
	}
	return err
}

func token() (string, error) {
	var b [8]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(b[:]), nil
}

func run() (code int) {
	command := commandLine{output: os.Stdout}
	start, err := command.parse(os.Args[1:])
	if errors.Is(err, flag.ErrHelp) {
		return 0
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		return 2
	}
	if command.local != nil {
		if err := command.local(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			return 1
		}
		return 0
	}
	var output io.Writer = os.Stdout
	if command.stdoutPath != "" {
		file, err := os.Create(command.stdoutPath)
		if err != nil {
			fmt.Fprintf(os.Stderr, "runsc: %v\n", err)
			return 1
		}
		defer func() {
			if err := file.Close(); err != nil && code == 0 {
				fmt.Fprintf(os.Stderr, "runsc: %v\n", err)
				code = 1
			}
		}()
		output = file
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		fmt.Fprintf(os.Stderr, "runsc 监听失败: %v\n", err)
		return 1
	}
	defer func() { _ = listener.Close() }()
	tok, err := token()
	if err != nil {
		fmt.Fprintf(os.Stderr, "runsc 令牌失败: %v\n", err)
		return 1
	}
	server := grpc.NewServer()
	defer server.Stop()
	session := &edge{
		start: start, token: tok, stdin: os.Stdin, stdout: output, stderr: os.Stderr,
		ready: make(chan struct{}), finished: make(chan int, 1),
		accepted: make(chan struct{}), retry: make(chan struct{}, 1),
	}
	bridge := adbBridge{serial: command.device}
	session.startSupervisor = bridge.startSupervisor
	runscpb.RegisterRunscEdgeServer(server, session)
	serveErrors := make(chan error, 1)
	go func() { serveErrors <- server.Serve(listener) }()
	bootstrap, cancel := context.WithTimeout(ctx, 90*time.Second)
	defer cancel()
	if err := bridge.open(bootstrap, listener.Addr().(*net.TCPAddr).Port); err != nil {
		fmt.Fprintf(os.Stderr, "runsc adb 接入失败: %v\n", err)
		return 1
	}
	defer func() {
		if err := bridge.close(); err != nil {
			fmt.Fprintf(os.Stderr, "runsc 隧道释放失败: %v\n", err)
		}
	}()
	if err := bridge.attach(bootstrap, tok); err != nil {
		fmt.Fprintf(os.Stderr, "runsc 引导失败: %v\n", err)
		return 1
	}
	close(session.accepted)
	return session.wait(ctx, bootstrap, cancel, &bridge, server, serveErrors)
}

func (e *edge) wait(ctx, bootstrap context.Context, cancel context.CancelFunc, bridge *adbBridge, server *grpc.Server, serveErrors <-chan error) int {
bootstrapLoop:
	for {
		select {
		case <-e.ready:
			cancel()
			break bootstrapLoop
		case code := <-e.finished:
			server.GracefulStop()
			return code
		case <-e.retry:
			timer := time.NewTimer(250 * time.Millisecond)
			select {
			case <-e.ready:
				timer.Stop()
				cancel()
				break bootstrapLoop
			case <-bootstrap.Done():
				timer.Stop()
				fmt.Fprintf(os.Stderr, "runsc 回拨未接入: %v\n", bootstrap.Err())
				return 1
			case <-timer.C:
			}
			if err := bridge.attach(bootstrap, e.token); err != nil {
				select {
				case <-e.ready:
					cancel()
					break bootstrapLoop
				default:
				}
				fmt.Fprintf(os.Stderr, "runsc 重新接入失败: %v\n", err)
				return 1
			}
		case <-bootstrap.Done():
			fmt.Fprintf(os.Stderr, "runsc 回拨未接入: %v\n", bootstrap.Err())
			return 1
		case err := <-serveErrors:
			fmt.Fprintf(os.Stderr, "runsc 服务终止: %v\n", err)
			return 1
		}
	}
	select {
	case code := <-e.finished:
		server.GracefulStop()
		return code
	case <-ctx.Done():
		return 1
	case err := <-serveErrors:
		fmt.Fprintf(os.Stderr, "runsc 服务终止: %v\n", err)
		return 1
	}
}

func main() { os.Exit(run()) }
