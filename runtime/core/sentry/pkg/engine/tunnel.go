package engine

import (
	"context"
	"errors"
	"io"
	"net"
	"net/http"
	"os"
	"slices"

	"github.com/containerd/log"
	"golang.org/x/sys/unix"
)

// aidShell is the UID of adbd on user builds; "adb forward" connections come
// from it.
const aidShell = 2000

// apiTunnel serves the Docker API to "adb forward" clients. adb forwards a
// TCP connection as a whole: when a client shuts down its write side, adbd
// closes the connection in both directions. The Docker CLI does that on every
// attach, so it would lose the container's output. A client therefore opens
// an HTTP/2 connection over the forward and tunnels each Docker API connection
// in a CONNECT stream (RFC 9113, section 8.5), whose request side ends without
// ending the response.
type apiTunnel struct {
	// socket is the path of dockerd's Unix socket.
	socket string
	server *http.Server
}

// startAPITunnel listens on the abstract Unix socket name. Every app shares the
// abstract namespace, so the tunnel accepts only peers running as this app,
// as root, or as the shell user.
func startAPITunnel(name, socket string) (*apiTunnel, error) {
	listener, err := net.Listen("unix", "@"+name)
	if err != nil {
		return nil, err
	}
	var protocols http.Protocols
	protocols.SetUnencryptedHTTP2(true)
	t := &apiTunnel{socket: socket}
	t.server = &http.Server{Handler: t, Protocols: &protocols}
	peers := &peerListener{Listener: listener, allowed: []uint32{uint32(os.Getuid()), 0, aidShell}}
	go func() {
		if err := t.server.Serve(peers); !errors.Is(err, http.ErrServerClosed) {
			log.L.WithError(err).Error("the Docker API tunnel stopped")
		}
	}()
	return t, nil
}

// ServeHTTP connects a CONNECT stream to dockerd. The end of the request
// shuts down writing to dockerd. The stream ends when dockerd closes the
// connection, as dockerd closes its side of an attach once it is done.
func (t *apiTunnel) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodConnect {
		http.Error(w, "the Docker API is tunneled in CONNECT streams", http.StatusMethodNotAllowed)
		return
	}
	api, err := net.Dial("unix", t.socket)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadGateway)
		return
	}
	defer func() { _ = api.Close() }()
	stop := context.AfterFunc(r.Context(), func() { _ = api.Close() })
	defer stop()
	response := http.NewResponseController(w)
	w.WriteHeader(http.StatusOK)
	if err := response.Flush(); err != nil {
		return
	}
	uploadDone := make(chan struct{})
	defer func() {
		_ = api.Close()
		_ = r.Body.Close()
		<-uploadDone
	}()
	go func() {
		defer close(uploadDone)
		// Errors end the stream, which the other direction then reports.
		_, _ = io.Copy(api, r.Body)
		_ = api.(*net.UnixConn).CloseWrite()
	}()
	buffer := make([]byte, 32*1024)
	for {
		n, err := api.Read(buffer)
		if n > 0 {
			if _, err := w.Write(buffer[:n]); err != nil {
				return
			}
			if err := response.Flush(); err != nil {
				return
			}
		}
		if err != nil {
			return
		}
	}
}

func (t *apiTunnel) close() error {
	return t.server.Close()
}

type peerListener struct {
	net.Listener
	allowed []uint32
}

func (l *peerListener) Accept() (net.Conn, error) {
	for {
		conn, err := l.Listener.Accept()
		if err != nil {
			return nil, err
		}
		uid, err := peerUID(conn.(*net.UnixConn))
		if err == nil && slices.Contains(l.allowed, uid) {
			return conn, nil
		}
		log.L.WithError(err).WithField("uid", uid).Warn("rejected a connection to the Docker API tunnel")
		_ = conn.Close()
	}
}

func peerUID(conn *net.UnixConn) (uint32, error) {
	raw, err := conn.SyscallConn()
	if err != nil {
		return 0, err
	}
	var cred *unix.Ucred
	var credErr error
	if err := raw.Control(func(fd uintptr) {
		cred, credErr = unix.GetsockoptUcred(int(fd), unix.SOL_SOCKET, unix.SO_PEERCRED)
	}); err != nil {
		return 0, err
	}
	if credErr != nil {
		return 0, credErr
	}
	return cred.Uid, nil
}
