package runsc

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"strconv"
	"strings"
	"sync"

	runscpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/runsc"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/adb"
)

type portForward struct {
	localPort int
	unixPath  string
}

type forwardingSocket interface {
	net.Conn
	CloseWrite() error
}

func (c *commandLine) parsePortForward(args []string) (*runscpb.Start, error) {
	flags := flag.NewFlagSet("runsc port-forward", flag.ContinueOnError)
	var forward portForward
	flags.Func("stream", "连接 Mac 上已有的 Unix socket `路径`，仅转发这一条连接", func(path string) error {
		if path == "" {
			return errors.New("本机 Unix socket 路径不能为空")
		}
		forward.unixPath = path
		return nil
	})
	args, err := c.parseFlags(flags, args,
		"runsc port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口")
	if err != nil {
		return nil, err
	}
	if len(args) != 2 || args[0] == "" {
		return nil, fmt.Errorf("runsc port-forward: 需要容器 ID 和端口，收到 %q", args)
	}
	local, remote, hasLocal := strings.Cut(args[1], ":")
	if hasLocal && forward.unixPath != "" {
		return nil, errors.New("runsc port-forward: --stream 只接受 guest 端口")
	}
	if !hasLocal {
		remote = local
	}
	guest, err := strconv.ParseUint(remote, 10, 16)
	if err != nil || guest == 0 {
		return nil, fmt.Errorf("runsc port-forward: 无效的 guest 端口 %q", remote)
	}
	forward.localPort = int(guest)
	if hasLocal {
		host, err := strconv.ParseUint(local, 10, 16)
		if err != nil {
			return nil, fmt.Errorf("runsc port-forward: 无效的本机端口 %q", local)
		}
		forward.localPort = int(host)
	}
	c.forward = &forward
	return &runscpb.Start{Command: &runscpb.Start_PortForward{PortForward: &runscpb.PortForward{
		ContainerId: args[0], Port: uint32(guest),
	}}}, nil
}

func (f *portForward) run(ctx context.Context, serial string, start *runscpb.Start) int {
	device := adbBridge{Device: adb.Device{Serial: serial}}
	if err := device.Resolve(ctx); err != nil {
		fmt.Fprintf(os.Stderr, "runsc port-forward: %v\n", err)
		return 1
	}
	if f.unixPath != "" {
		var dialer net.Dialer
		conn, err := dialer.DialContext(ctx, "unix", f.unixPath)
		if err != nil {
			fmt.Fprintf(os.Stderr, "runsc port-forward: %v\n", err)
			return 1
		}
		return f.relay(ctx, device.Serial, start, conn.(*net.UnixConn))
	}
	return f.listen(ctx, device.Serial, start)
}

func (f *portForward) listen(ctx context.Context, serial string, start *runscpb.Start) int {
	listener, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: f.localPort})
	if err != nil {
		fmt.Fprintf(os.Stderr, "runsc port-forward: %v\n", err)
		return 1
	}
	defer func() { _ = listener.Close() }()
	port := start.GetPortForward()
	if _, err := fmt.Fprintf(os.Stdout, "转发 %s 到容器 %q 的 127.0.0.1:%d\n", listener.Addr(), port.ContainerId, port.Port); err != nil {
		fmt.Fprintf(os.Stderr, "runsc port-forward: %v\n", err)
		return 1
	}

	lifetime, cancel := context.WithCancel(ctx)
	defer cancel()
	stop := context.AfterFunc(lifetime, func() { _ = listener.Close() })
	defer stop()
	exited := make(chan int, 1)
	go func() {
		wait := &edge{
			start: &runscpb.Start{Command: &runscpb.Start_Wait{Wait: &runscpb.ContainerRef{ContainerId: port.ContainerId}}},
			stdin: strings.NewReader(""), stdout: io.Discard, stderr: os.Stderr,
		}
		exited <- wait.run(lifetime, serial)
		cancel()
	}()

	var clients sync.WaitGroup
	for {
		conn, acceptErr := listener.AcceptTCP()
		if acceptErr != nil {
			err = acceptErr
			break
		}
		clients.Go(func() { f.relay(lifetime, serial, start, conn) })
	}
	cancel()
	clients.Wait()
	code := <-exited
	if ctx.Err() != nil {
		return 0
	}
	if !errors.Is(err, net.ErrClosed) {
		fmt.Fprintf(os.Stderr, "runsc port-forward: %v\n", err)
		return 1
	}
	return code
}

func (*portForward) relay(ctx context.Context, serial string, start *runscpb.Start, socket forwardingSocket) int {
	defer func() { _ = socket.Close() }()
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	stop := context.AfterFunc(ctx, func() { _ = socket.Close() })
	defer stop()
	session := &edge{
		start: start, stdin: socket, stdout: socket, stderr: os.Stderr,
		closeOutput: socket.CloseWrite, abortInput: cancel,
	}
	return session.run(ctx, serial)
}
