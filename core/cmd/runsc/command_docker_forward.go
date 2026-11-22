package main

import (
	"context"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
)

// dockerTunnel is the abstract socket where the device's engine tunnels the
// Docker API.
const dockerTunnel = "localabstract:com.github.rosetta.app.docker"

// dockerForward serves the Docker API of the device's engine on a Mac Unix
// socket. adb closes a forwarded connection in both directions when the Mac
// side shuts down writing, which the Docker CLI does on every attach, so each
// connection is tunneled in a CONNECT stream of one HTTP/2 connection over
// the forward instead; the end of the request side only shuts down writing to
// dockerd.
type dockerForward struct {
	path string
}

func (c *commandLine) parseDockerForward(args []string) error {
	flags := flag.NewFlagSet("runsc docker-forward", flag.ContinueOnError)
	args, err := c.parseFlags(flags, args,
		"runsc [全局选项] docker-forward <Mac Unix socket>\n在 Mac 的 Unix socket 上提供设备 Docker Engine 的 API，直到中断。")
	if err != nil {
		return err
	}
	if len(args) != 1 || args[0] == "" {
		return fmt.Errorf("runsc docker-forward: 需要一个 Mac Unix socket 路径，收到 %q", args)
	}
	path, err := filepath.Abs(args[0])
	if err != nil {
		return fmt.Errorf("runsc docker-forward: %w", err)
	}
	c.dockerForward = &dockerForward{path: path}
	return nil
}

func (f *dockerForward) run(ctx context.Context, serial string, output io.Writer) error {
	device := adbBridge{serial: serial}
	if err := device.resolve(ctx); err != nil {
		return err
	}
	// The engine runs in the Supervisor; starting a running service does nothing.
	if err := device.startSupervisor(ctx); err != nil {
		return err
	}
	port, err := device.forward(ctx, dockerTunnel)
	if err != nil {
		return err
	}
	defer func() {
		if err := device.removeForward(port); err != nil {
			fmt.Fprintf(os.Stderr, "runsc docker-forward: %v\n", err)
		}
	}()
	if err := os.MkdirAll(filepath.Dir(f.path), 0o700); err != nil {
		return err
	}
	// A socket left by an earlier run would make the listen fail.
	if info, err := os.Lstat(f.path); err == nil && info.Mode()&os.ModeSocket != 0 {
		if err := os.Remove(f.path); err != nil {
			return err
		}
	}
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: f.path, Net: "unix"})
	if err != nil {
		return err
	}
	stop := context.AfterFunc(ctx, func() { _ = listener.Close() })
	defer stop()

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
	if _, err := fmt.Fprintf(output, "export DOCKER_HOST=unix://%s\n", f.path); err != nil {
		return err
	}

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
		clients.Go(func() { tunnelDocker(ctx, transport, conn) })
	}
}

func tunnelDocker(ctx context.Context, transport *http.Transport, conn *net.UnixConn) {
	defer func() { _ = conn.Close() }()
	body, input := io.Pipe()
	go func() {
		_, err := io.Copy(input, conn)
		// EOF ends the request, and the engine shuts down writing to dockerd.
		input.CloseWithError(err)
	}()
	request, err := http.NewRequestWithContext(ctx, http.MethodConnect, "http://docker", body)
	if err != nil {
		fmt.Fprintf(os.Stderr, "runsc docker-forward: %v\n", err)
		return
	}
	response, err := transport.RoundTrip(request)
	if err != nil {
		fmt.Fprintf(os.Stderr, "runsc docker-forward: %v\n", err)
		return
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK {
		message, _ := io.ReadAll(io.LimitReader(response.Body, 4096))
		fmt.Fprintf(os.Stderr, "runsc docker-forward: 设备拒绝隧道: %s: %s\n",
			response.Status, strings.TrimSpace(string(message)))
		return
	}
	// The stream ends when dockerd closes the connection; closing ours passes
	// that on. Copy errors come from either side closing.
	_, _ = io.Copy(conn, response.Body)
}
