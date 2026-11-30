//go:build windows

package docker

import (
	"fmt"
	"net"
	"strings"

	"github.com/Microsoft/go-winio"
)

// defaultAddress is the named pipe of the current user's session.
func defaultAddress() (string, error) { return `\\.\pipe\rosetta-docker`, nil }

// listenLocal listens on a named pipe and returns the docker endpoint of it.
// Message mode is required: go-winio ends the client's write direction with a
// zero-length message, which the docker CLI does on every attach. The pipe is
// restricted to the user that created it, because it carries the whole API.
func listenLocal(address string) (net.Listener, string, error) {
	if !strings.HasPrefix(address, `\\.\pipe\`) {
		return nil, "", fmt.Errorf("Windows 上 --socket 须为命名管道 \\\\.\\pipe\\<名字>，收到 %q", address)
	}
	listener, err := winio.ListenPipe(address, &winio.PipeConfig{
		SecurityDescriptor: "D:P(A;;GA;;;OW)",
		MessageMode:        true,
		InputBufferSize:    65536,
		OutputBufferSize:   65536,
	})
	if err != nil {
		return nil, "", err
	}
	return listener, "npipe:///" + strings.ReplaceAll(address, `\`, "/"), nil
}
