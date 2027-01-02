package engine

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"math/big"
	"net"
	"net/http"
	"os"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/containerd/log"
	"golang.org/x/sys/unix"
)

// aidShell is the UID of adbd on user builds; "adb forward" connections come
// from it.
const aidShell = 2000

const (
	tlsBundleAuthority  = "tls"
	tlsHandshakeTimeout = 10 * time.Second
)

type tunnelTLSBundle struct {
	CertPEM string `json:"cert_pem"`
	KeyPEM  string `json:"key_pem"`
}

// apiTunnel serves the Docker API to "adb forward" clients. adb forwards a
// TCP connection as a whole: when a client shuts down its write side, adbd
// closes the connection in both directions. The Docker CLI does that on every
// attach, so it would lose the container's output. A client therefore opens
// an HTTP/2 connection over the forward and tunnels each Docker API connection
// in a CONNECT stream (RFC 9113, section 8.5), wrapped end-to-end in ephemeral
// mTLS so a host-side 127.0.0.1 TCP relay stays restricted to the authorized
// client while preserving TLS CloseWrite half-close semantics.
type apiTunnel struct {
	// socket is the path of dockerd's Unix socket.
	socket     string
	tlsConfig  *tls.Config
	bundleJSON []byte
	server     *http.Server
}

func newAPITunnel(socket string) (*apiTunnel, error) {
	tlsCfg, bundleJSON, err := newTunnelTLS()
	if err != nil {
		return nil, err
	}
	var protocols http.Protocols
	protocols.SetUnencryptedHTTP2(true)
	t := &apiTunnel{socket: socket, tlsConfig: tlsCfg, bundleJSON: bundleJSON}
	t.server = &http.Server{Handler: t, Protocols: &protocols}
	return t, nil
}

// startAPITunnel listens on the abstract Unix socket name. Every app shares the
// abstract namespace, so the tunnel accepts only peers running as this app,
// as root, or as the shell user.
func startAPITunnel(name, socket string) (*apiTunnel, error) {
	t, err := newAPITunnel(socket)
	if err != nil {
		return nil, err
	}
	listener, err := net.Listen("unix", "@"+name)
	if err != nil {
		return nil, err
	}
	peers := &peerListener{Listener: listener, allowed: []uint32{uint32(os.Getuid()), 0, aidShell}}
	go func() {
		if err := t.server.Serve(peers); !errors.Is(err, http.ErrServerClosed) {
			log.L.WithError(err).Error("the Docker API tunnel stopped")
		}
	}()
	return t, nil
}

// newTunnelTLS mints one ephemeral self-signed ECDSA P-256 certificate pinned
// as both server cert and mTLS client CA/cert for loopback connections.
func newTunnelTLS() (*tls.Config, []byte, error) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return nil, nil, fmt.Errorf("generate tunnel key: %w", err)
	}
	serial, err := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 128))
	if err != nil {
		return nil, nil, fmt.Errorf("generate tunnel serial: %w", err)
	}
	now := time.Now()
	tmpl := &x509.Certificate{
		SerialNumber:          serial,
		Subject:               pkix.Name{CommonName: "127.0.0.1"},
		NotBefore:             now.Add(-24 * time.Hour),
		NotAfter:              now.Add(365 * 24 * time.Hour),
		KeyUsage:              x509.KeyUsageDigitalSignature | x509.KeyUsageCertSign,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth, x509.ExtKeyUsageClientAuth},
		BasicConstraintsValid: true,
		IsCA:                  true,
		MaxPathLenZero:        true,
		IPAddresses:           []net.IP{net.IPv4(127, 0, 0, 1), net.IPv6loopback},
		DNSNames:              []string{"localhost"},
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &key.PublicKey, key)
	if err != nil {
		return nil, nil, fmt.Errorf("create tunnel cert: %w", err)
	}
	cert, err := x509.ParseCertificate(der)
	if err != nil {
		return nil, nil, fmt.Errorf("parse tunnel cert: %w", err)
	}
	keyDER, err := x509.MarshalPKCS8PrivateKey(key)
	if err != nil {
		return nil, nil, fmt.Errorf("marshal tunnel key: %w", err)
	}
	caPool := x509.NewCertPool()
	caPool.AddCert(cert)
	tlsCfg := &tls.Config{
		MinVersion:   tls.VersionTLS12,
		Certificates: []tls.Certificate{{Certificate: [][]byte{der}, PrivateKey: key}},
		ClientCAs:    caPool,
		ClientAuth:   tls.RequireAndVerifyClientCert,
	}
	bundleJSON, err := json.Marshal(tunnelTLSBundle{
		CertPEM: string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})),
		KeyPEM:  string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: keyDER})),
	})
	if err != nil {
		return nil, nil, fmt.Errorf("marshal tunnel TLS bundle: %w", err)
	}
	return tlsCfg, bundleJSON, nil
}

// ServeHTTP serves the ephemeral mTLS bundle on CONNECT :authority=tls and
// bridges mTLS-authenticated CONNECT streams to dockerd.
func (t *apiTunnel) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodConnect {
		http.Error(w, "the Docker API is tunneled in CONNECT streams", http.StatusMethodNotAllowed)
		return
	}
	if r.Host == tlsBundleAuthority {
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write(t.bundleJSON)
		return
	}
	response := http.NewResponseController(w)
	w.WriteHeader(http.StatusOK)
	if err := response.Flush(); err != nil {
		return
	}

	stream := &h2StreamConn{reader: r.Body, writer: w, flusher: response}
	tlsConn := tls.Server(stream, t.tlsConfig)
	hsCtx, cancelHS := context.WithTimeout(r.Context(), tlsHandshakeTimeout)
	stopHS := context.AfterFunc(hsCtx, func() { _ = stream.Close() })
	err := tlsConn.HandshakeContext(hsCtx)
	stopped := stopHS()
	cancelHS()
	if !stopped || err != nil {
		_ = stream.Close()
		return
	}

	api, err := net.Dial("unix", t.socket)
	if err != nil {
		_ = tlsConn.Close()
		return
	}
	stop := context.AfterFunc(r.Context(), func() {
		_ = api.Close()
		_ = stream.Close()
	})
	defer stop()

	uploadDone := make(chan struct{})
	defer func() {
		_ = api.Close()
		_ = stream.Close()
		<-uploadDone
	}()
	go func() {
		defer close(uploadDone)
		_, _ = io.Copy(api, tlsConn)
		_ = api.(*net.UnixConn).CloseWrite()
	}()
	_, _ = io.Copy(tlsConn, api)
	_ = tlsConn.CloseWrite()
}

func (t *apiTunnel) close() error { return t.server.Close() }

type h2StreamConn struct {
	reader  io.ReadCloser
	writer  http.ResponseWriter
	flusher *http.ResponseController
	writeMu sync.Mutex
	closed  atomic.Bool
}

var loopbackDummyAddr = &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)}

func (c *h2StreamConn) Read(p []byte) (int, error) { return c.reader.Read(p) }
func (c *h2StreamConn) Close() error               { c.closed.Store(true); return c.reader.Close() }
func (*h2StreamConn) LocalAddr() net.Addr          { return loopbackDummyAddr }
func (*h2StreamConn) RemoteAddr() net.Addr         { return loopbackDummyAddr }
func (*h2StreamConn) SetDeadline(time.Time) error  { return nil }
func (*h2StreamConn) SetReadDeadline(time.Time) error {
	return nil
}
func (*h2StreamConn) SetWriteDeadline(time.Time) error {
	return nil
}

func (c *h2StreamConn) Write(p []byte) (int, error) {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	if c.closed.Load() {
		return 0, net.ErrClosed
	}
	n, err := c.writer.Write(p)
	if err != nil {
		return n, err
	}
	if err := c.flusher.Flush(); err != nil {
		return n, err
	}
	return n, nil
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
