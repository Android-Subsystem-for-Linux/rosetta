// Command pier serves the Docker API of the device's engine on a Mac
// Unix socket and points a docker context at it, so the original docker CLI
// and compose work with `docker --context rosetta`.
package main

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
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/cmd/internal/adb"
)

// tunnel is the abstract socket where the device's engine tunnels the Docker API.
const tunnel = "localabstract:com.github.rosetta.app.docker"

const usage = `pier [--device <序列号>] [--socket <Mac Unix socket>] [--context <名字>]
在 Mac 的 Unix socket 上提供设备 Docker Engine 的 API，并让同名 docker context 指向它，直到中断。`

func main() {
	os.Exit(run(os.Args[1:]))
}

func run(args []string) int {
	home, err := os.UserHomeDir()
	if err != nil {
		fmt.Fprintf(os.Stderr, "pier: %v\n", err)
		return 1
	}
	flags := flag.NewFlagSet("pier", flag.ContinueOnError)
	flags.Usage = func() {
		// Help on a closed stderr has nowhere else to go.
		_, _ = fmt.Fprintln(flags.Output(), usage)
		flags.PrintDefaults()
	}
	device := flags.String("device", os.Getenv("ANDROID_SERIAL"), "adb 设备`序列号`，缺省由 adb 选择")
	socket := flags.String("socket", filepath.Join(home, ".rosetta", "docker.sock"), "Mac 上的 Unix socket `路径`")
	name := flags.String("context", "rosetta", "指向 socket 的 docker context `名字`")
	if err := flags.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return 0
		}
		return 2
	}
	if flags.NArg() != 0 {
		fmt.Fprintf(os.Stderr, "pier: 多余的参数 %q\n", flags.Args())
		return 2
	}
	path, err := filepath.Abs(*socket)
	if err != nil {
		fmt.Fprintf(os.Stderr, "pier: %v\n", err)
		return 1
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	forward := &dockerForward{device: adb.Device{Serial: *device}, path: path, context: *name}
	if err := forward.run(ctx); err != nil {
		fmt.Fprintf(os.Stderr, "pier: %v\n", err)
		return 1
	}
	return 0
}

// dockerForward tunnels each Docker API connection in a CONNECT stream of one
// HTTP/2 connection over adb forward. adb closes a forwarded connection in both
// directions when the Mac side shuts down writing, which the docker CLI does on
// every attach; in a stream, the end of the request side only shuts down
// writing to dockerd.
type dockerForward struct {
	device  adb.Device
	path    string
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
			fmt.Fprintf(os.Stderr, "pier: %v\n", err)
		}
	}()
	listener, err := f.listen()
	if err != nil {
		return err
	}
	closeOnCancel := context.AfterFunc(ctx, func() { _ = listener.Close() })
	defer closeOnCancel()
	if err := f.useContext(ctx); err != nil {
		return err
	}
	fmt.Printf("docker --context %s ...  或  export DOCKER_HOST=unix://%s\n", f.context, f.path)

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
	var clients sync.WaitGroup
	defer clients.Wait()
	for {
		conn, err := listener.AcceptUnix()
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
			return err
		}
		clients.Go(func() { f.tunnel(ctx, transport, conn) })
	}
}

func (f *dockerForward) listen() (*net.UnixListener, error) {
	if err := os.MkdirAll(filepath.Dir(f.path), 0o700); err != nil {
		return nil, err
	}
	// A socket left by an earlier run would make the listen fail.
	if info, err := os.Lstat(f.path); err == nil && info.Mode()&os.ModeSocket != 0 {
		if err := os.Remove(f.path); err != nil {
			return nil, err
		}
	}
	return net.ListenUnix("unix", &net.UnixAddr{Name: f.path, Net: "unix"})
}

// useContext creates the docker context, or points an existing one at the socket.
func (f *dockerForward) useContext(ctx context.Context) error {
	endpoint := "host=unix://" + f.path
	action := "update"
	if exec.CommandContext(ctx, "docker", "context", "inspect", f.context).Run() != nil {
		action = "create"
	}
	description := "Rosetta on " + f.device.Serial
	output, err := exec.CommandContext(ctx, "docker", "context", action, f.context,
		"--description", description, "--docker", endpoint).CombinedOutput()
	if err != nil {
		return fmt.Errorf("docker context %s %s: %w: %s", action, f.context, err, strings.TrimSpace(string(output)))
	}
	return nil
}

func (f *dockerForward) tunnel(ctx context.Context, transport *http.Transport, conn *net.UnixConn) {
	defer func() { _ = conn.Close() }()
	body, input := io.Pipe()
	go func() {
		_, err := io.Copy(input, conn)
		// EOF ends the request, and the engine shuts down writing to dockerd.
		input.CloseWithError(err)
	}()
	request, err := http.NewRequestWithContext(ctx, http.MethodConnect, "http://docker", body)
	if err != nil {
		fmt.Fprintf(os.Stderr, "pier: %v\n", err)
		return
	}
	response, err := transport.RoundTrip(request)
	if err != nil {
		fmt.Fprintf(os.Stderr, "pier: %v\n", err)
		// After the app is reinstalled or stopped nothing listens on the device;
		// starting the Supervisor brings the engine back for the next request.
		if err := f.device.StartSupervisor(ctx); err != nil {
			fmt.Fprintf(os.Stderr, "pier: %v\n", err)
		}
		return
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK {
		message, _ := io.ReadAll(io.LimitReader(response.Body, 4096))
		fmt.Fprintf(os.Stderr, "pier: 设备拒绝隧道: %s: %s\n",
			response.Status, strings.TrimSpace(string(message)))
		return
	}
	// The stream ends when dockerd closes the connection; closing ours passes
	// that on. Copy errors come from either side closing.
	_, _ = io.Copy(conn, response.Body)
}
