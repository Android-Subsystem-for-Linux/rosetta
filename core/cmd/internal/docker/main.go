// Package docker serves the Docker API of the device's engine on a local endpoint
// and points a docker context at it, so the original docker CLI and compose work
// with `docker --context rosetta`.
package docker

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"strconv"
	"strings"
	"sync"
	"syscall"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/adb"
)

// tunnel is the abstract socket where the device's engine tunnels the Docker API.
const tunnel = "localabstract:com.github.rosetta.app.docker"

const usage = `rose docker [--socket <本机地址>] [--context <名字>]
在本机地址上提供设备 Docker Engine 的 API，并让同名 docker context 指向它，直到中断。
Unix 上缺省监听 ~/.rosetta/docker.sock，Windows 上缺省监听 \\.\pipe\rosetta-docker。`

// Run serves one device's Docker API until the command is interrupted.
func Run(args []string, serial string) int {
	address, err := defaultAddress()
	if err != nil {
		fmt.Fprintf(os.Stderr, "rose docker: %v\n", err)
		return 1
	}
	flags := flag.NewFlagSet("rose docker", flag.ContinueOnError)
	flags.Usage = func() {
		// Help on a closed stderr has nowhere else to go.
		_, _ = fmt.Fprintln(flags.Output(), usage)
		flags.PrintDefaults()
	}
	socket := flags.String("socket", address, "本机 `地址`：Unix socket 路径或 Windows 命名管道")
	name := flags.String("context", "rosetta", "指向该地址的 docker context `名字`")
	if err := flags.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return 0
		}
		return 2
	}
	if flags.NArg() != 0 {
		fmt.Fprintf(os.Stderr, "rose docker: 多余的参数 %q\n", flags.Args())
		return 2
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	forward := &dockerForward{device: adb.Device{Serial: serial}, address: *socket, context: *name}
	if err := forward.run(ctx); err != nil {
		fmt.Fprintf(os.Stderr, "rose docker: %v\n", err)
		return 1
	}
	return 0
}

// dockerForward tunnels each Docker API connection in a CONNECT stream of one
// HTTP/2 connection over adb forward. adb closes a forwarded connection in both
// directions when the host side shuts down writing, which the docker CLI does on
// every attach; in a stream, the end of the request side only shuts down
// writing to dockerd.
type dockerForward struct {
	device  adb.Device
	address string
	context string
}

func (f *dockerForward) run(ctx context.Context) error {
	if err := f.device.Resolve(ctx); err != nil {
		return err
	}
	// The engine is a persistent role that the Supervisor starts.
	if err := f.device.StartSupervisor(ctx); err != nil {
		return err
	}
	port, err := f.device.Forward(ctx, tunnel)
	if err != nil {
		return err
	}
	defer func() {
		if err := f.device.RemoveForward(port); err != nil {
			fmt.Fprintf(os.Stderr, "rose docker: %v\n", err)
		}
	}()
	listener, endpoint, err := listenLocal(f.address)
	if err != nil {
		return err
	}
	// 退出顺序：结束连接生命周期、关闭 listener、等转发退出，最后移除 forward。
	lifetime, cancel := context.WithCancel(ctx)
	stop := context.AfterFunc(lifetime, func() { _ = listener.Close() })
	defer stop()
	var clients sync.WaitGroup
	defer func() {
		cancel()
		clients.Wait()
	}()
	if err := f.useContext(ctx, endpoint); err != nil {
		return err
	}
	fmt.Printf("docker --context %s ...  或  export DOCKER_HOST=%s\n", f.context, endpoint)

	var protocols http.Protocols
	protocols.SetUnencryptedHTTP2(true)
	address := net.JoinHostPort("127.0.0.1", strconv.Itoa(port))
	transport := &http.Transport{
		Protocols: &protocols,
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			var dialer net.Dialer
			return dialer.DialContext(ctx, "tcp", address)
		},
	}
	defer transport.CloseIdleConnections()
	for {
		conn, err := listener.Accept()
		if err != nil {
			if lifetime.Err() != nil {
				return nil
			}
			return err
		}
		clients.Go(func() { f.tunnel(lifetime, transport, conn) })
	}
}

// useContext creates the docker context, or points an existing one at the endpoint.
func (f *dockerForward) useContext(ctx context.Context, endpoint string) error {
	docker := "host=" + endpoint
	action := "update"
	if exec.CommandContext(ctx, "docker", "context", "inspect", f.context).Run() != nil {
		action = "create"
	}
	description := "Rosetta on " + f.device.Serial
	output, err := exec.CommandContext(ctx, "docker", "context", action, f.context,
		"--description", description, "--docker", docker).CombinedOutput()
	if err != nil {
		return fmt.Errorf("docker context %s %s: %w: %s", action, f.context, err, strings.TrimSpace(string(output)))
	}
	return nil
}

func (f *dockerForward) tunnel(ctx context.Context, transport *http.Transport, conn net.Conn) {
	defer func() { _ = conn.Close() }()
	// 客户端不继续读取时 io.Copy 会阻塞在本地写入，取消必须关掉连接才能等到它退出。
	stop := context.AfterFunc(ctx, func() { _ = conn.Close() })
	defer stop()
	body, input := io.Pipe()
	go func() {
		_, err := io.Copy(input, conn)
		// EOF ends the request, and the engine shuts down writing to dockerd.
		input.CloseWithError(err)
	}()
	request, err := http.NewRequestWithContext(ctx, http.MethodConnect, "http://docker", body)
	if err != nil {
		fmt.Fprintf(os.Stderr, "rose docker: %v\n", err)
		return
	}
	response, err := transport.RoundTrip(request)
	if err != nil {
		fmt.Fprintf(os.Stderr, "rose docker: %v\n", err)
		// After the app is reinstalled or stopped nothing listens on the device;
		// starting the Supervisor brings the engine back for the next request.
		if err := f.device.StartSupervisor(ctx); err != nil {
			fmt.Fprintf(os.Stderr, "rose docker: %v\n", err)
		}
		return
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK {
		message, _ := io.ReadAll(io.LimitReader(response.Body, 4096))
		fmt.Fprintf(os.Stderr, "rose docker: 设备拒绝隧道: %s: %s\n",
			response.Status, strings.TrimSpace(string(message)))
		return
	}
	// The stream ends when dockerd closes the connection; closing ours passes
	// that on. Copy errors come from either side closing.
	_, _ = io.Copy(conn, response.Body)
}
