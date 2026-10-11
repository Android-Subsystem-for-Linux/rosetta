//go:build android && arm64

// runsc 是设备侧测试入口。本进程解析命令行、读取 bundle,再运行本机 gRPC
// 服务,经门铃唤起 SupervisorService 的 RunscEdge 回拨;容器操作留在 app 侧,
// 本进程无需 ART 或 libgojni。
package main

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"strconv"
	"sync"
	"time"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc/v1"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
)

const (
	edgeComponent = "com.github.rosetta.app/com.github.rosetta.workers.SupervisorService"
	tokenMetadata = "x-rosetta-token"
	ioBufferBytes = 16 * 1024
)

type edge struct {
	runscpb.UnimplementedRunscEdgeServer
	start    *runscpb.Start
	token    string
	stdin    io.Reader
	stdout   io.Writer
	stderr   io.Writer
	claimed  sync.Once
	ready    chan struct{}
	finished chan int
}

func (e *edge) Attach(stream runscpb.RunscEdge_AttachServer) (err error) {
	md, _ := metadata.FromIncomingContext(stream.Context())
	tokens := md.Get(tokenMetadata)
	if len(tokens) != 1 || subtle.ConstantTimeCompare([]byte(tokens[0]), []byte(e.token)) != 1 {
		return status.Error(codes.Unauthenticated, "runsc 接入令牌校验失败")
	}
	accepted := false
	e.claimed.Do(func() {
		accepted = true
		close(e.ready)
	})
	if !accepted {
		return status.Error(codes.AlreadyExists, "runsc 接入会话已被占用")
	}
	code := 1
	defer func() {
		if err != nil {
			_, _ = fmt.Fprintf(e.stderr, "runsc 接入流中断: %v\n", err)
		}
		e.finished <- code
	}()
	if err := stream.Send(&runscpb.DownFrame{Kind: &runscpb.DownFrame_Start{
		Start: e.start,
	}}); err != nil {
		return err
	}
	go e.sendInput(stream)
	failed := false
	for {
		frame, err := stream.Recv()
		if err != nil {
			return err
		}
		switch payload := frame.Kind.(type) {
		case *runscpb.UpFrame_Stdout:
			if err := e.writeOutput(e.stdout, payload.Stdout); err != nil {
				return err
			}
		case *runscpb.UpFrame_Stderr:
			if err := e.writeOutput(e.stderr, payload.Stderr); err != nil {
				return err
			}
		case *runscpb.UpFrame_Error:
			if _, err := fmt.Fprintln(e.stderr, payload.Error.Message); err != nil {
				return err
			}
			failed = true
		case *runscpb.UpFrame_Exit:
			if failed && payload.Exit.Code == 0 {
				return status.Error(codes.InvalidArgument, "runsc 错误之后收到成功退出码")
			}
			code = int(payload.Exit.Code)
			return nil
		default:
			return status.Error(codes.InvalidArgument, "runsc 收到空的输出消息")
		}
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

func ring(port int, token string) error {
	cmd := exec.Command("/system/bin/am", "start-foreground-service", "-n", edgeComponent,
		"--ei", "rosetta.edge.port", strconv.Itoa(port),
		"--es", "rosetta.edge.token", token)
	cmd.Stdout, cmd.Stderr = io.Discard, os.Stderr
	return cmd.Run()
}

func run() int {
	// 用法错误在本地报出,不必唤起 Supervisor。
	start, err := parseCommand(os.Args)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		return 2
	}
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
		start: start, token: tok, stdin: os.Stdin, stdout: os.Stdout, stderr: os.Stderr,
		ready: make(chan struct{}), finished: make(chan int, 1),
	}
	runscpb.RegisterRunscEdgeServer(server, session)
	serveErrors := make(chan error, 1)
	go func() { serveErrors <- server.Serve(listener) }()
	port := listener.Addr().(*net.TCPAddr).Port
	deadline := time.NewTimer(90 * time.Second)
	defer deadline.Stop()
	for {
		if err := ring(port, tok); err != nil {
			fmt.Fprintf(os.Stderr, "runsc 门铃失败: %v\n", err)
		}
		select {
		case <-session.ready:
			code := <-session.finished
			// Let Attach return its final status before closing the transport.
			server.GracefulStop()
			return code
		case err := <-serveErrors:
			fmt.Fprintf(os.Stderr, "runsc 服务终止: %v\n", err)
			return 1
		case <-deadline.C:
			fmt.Fprintln(os.Stderr, "runsc 接入超时")
			return 1
		case <-time.After(3 * time.Second):
		}
	}
}

func main() { os.Exit(run()) }
