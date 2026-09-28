//go:build android && arm64

// runsc 是设备侧测试入口。它只在本机打开一条 gRPC 管道，容器语义由
// Android gateway 进程处理；这样测试进程无需加载 ART 或 libgojni。
package main

import (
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
)

const edgeService = "com.github.rosetta.app/com.github.rosetta.workers.RunscEdgeService"

type edge struct {
	runscpb.UnimplementedRunscEdgeServer
	argv     []string
	claimed  sync.Once
	ready    chan struct{}
	finished chan int
}

func (e *edge) Attach(stream runscpb.RunscEdge_AttachServer) error {
	accepted := false
	e.claimed.Do(func() {
		accepted = true
		close(e.ready)
	})
	if !accepted {
		return fmt.Errorf("runsc 接入会话已被占用")
	}
	if err := stream.Send(&runscpb.DownFrame{Kind: &runscpb.DownFrame_Start{
		Start: &runscpb.Start{Argv: e.argv},
	}}); err != nil {
		e.finished <- 1
		return err
	}
	go func() {
		buf := make([]byte, 16*1024)
		for {
			n, err := os.Stdin.Read(buf)
			if n != 0 {
				frame := &runscpb.DownFrame{Kind: &runscpb.DownFrame_Stdin{
					Stdin: append([]byte(nil), buf[:n]...),
				}}
				if sendErr := stream.Send(frame); sendErr != nil {
					return
				}
			}
			if err != nil {
				_ = stream.Send(&runscpb.DownFrame{Kind: &runscpb.DownFrame_StdinEof{StdinEof: true}})
				return
			}
		}
	}()
	for {
		frame, err := stream.Recv()
		if err != nil {
			fmt.Fprintf(os.Stderr, "runsc 接入流中断: %v\n", err)
			e.finished <- 1
			return err
		}
		switch payload := frame.Kind.(type) {
		case *runscpb.UpFrame_Stdout:
			_, _ = os.Stdout.Write(payload.Stdout)
		case *runscpb.UpFrame_Stderr:
			_, _ = os.Stderr.Write(payload.Stderr)
		case *runscpb.UpFrame_Exit:
			e.finished <- int(payload.Exit.Code)
			return nil
		case *runscpb.UpFrame_Error:
			fmt.Fprintln(os.Stderr, payload.Error.Message)
			e.finished <- 1
			return nil
		}
	}
}

func ring(port int) error {
	cmd := exec.Command("/system/bin/am", "start-foreground-service", "-n", edgeService,
		"--ei", "rosetta.edge.port", strconv.Itoa(port))
	cmd.Stdout, cmd.Stderr = io.Discard, os.Stderr
	return cmd.Run()
}

func run() int {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		fmt.Fprintf(os.Stderr, "runsc 监听失败: %v\n", err)
		return 1
	}
	defer listener.Close()
	server := grpc.NewServer()
	defer server.Stop()
	edge := &edge{argv: os.Args, ready: make(chan struct{}), finished: make(chan int, 1)}
	runscpb.RegisterRunscEdgeServer(server, edge)
	go func() { _ = server.Serve(listener) }()
	port := listener.Addr().(*net.TCPAddr).Port
	deadline := time.NewTimer(90 * time.Second)
	defer deadline.Stop()
	for {
		if err := ring(port); err != nil {
			fmt.Fprintf(os.Stderr, "runsc 门铃失败: %v\n", err)
		}
		select {
		case <-edge.ready:
			return <-edge.finished
		case <-deadline.C:
			fmt.Fprintln(os.Stderr, "runsc 接入超时")
			return 1
		case <-time.After(3 * time.Second):
		}
	}
}

func main() { os.Exit(run()) }
