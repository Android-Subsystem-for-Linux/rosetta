package engine

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"
)

type h2ClientStreamConn struct {
	reader io.ReadCloser
	writer *io.PipeWriter
}

func (c *h2ClientStreamConn) Read(p []byte) (int, error)  { return c.reader.Read(p) }
func (c *h2ClientStreamConn) Write(p []byte) (int, error) { return c.writer.Write(p) }
func (c *h2ClientStreamConn) Close() error                { _ = c.writer.Close(); return c.reader.Close() }
func (*h2ClientStreamConn) LocalAddr() net.Addr           { return loopbackDummyAddr }
func (*h2ClientStreamConn) RemoteAddr() net.Addr          { return loopbackDummyAddr }
func (*h2ClientStreamConn) SetDeadline(time.Time) error   { return nil }
func (*h2ClientStreamConn) SetReadDeadline(time.Time) error {
	return nil
}
func (*h2ClientStreamConn) SetWriteDeadline(time.Time) error {
	return nil
}

func openTestConnect(t *testing.T, client *http.Client, addr, authority string) *h2ClientStreamConn {
	t.Helper()
	pr, pw := io.Pipe()
	req, err := http.NewRequestWithContext(context.Background(), http.MethodConnect, "http://"+addr, pr)
	if err != nil {
		t.Fatalf("new CONNECT: %v", err)
	}
	req.Host = authority
	resp, err := client.Do(req)
	if err != nil {
		t.Fatalf("CONNECT %s: %v", authority, err)
	}
	if resp.StatusCode != http.StatusOK {
		_ = resp.Body.Close()
		_ = pw.Close()
		t.Fatalf("CONNECT %s status = %d, want 200", authority, resp.StatusCode)
	}
	return &h2ClientStreamConn{reader: resp.Body, writer: pw}
}

func TestAPITunnelMTLSAndHalfClose(t *testing.T) {
	sockPath := filepath.Join(t.TempDir(), "docker.sock")
	unixLn, err := net.Listen("unix", sockPath)
	if err != nil {
		t.Fatalf("listen unix: %v", err)
	}
	t.Cleanup(func() { _ = unixLn.Close() })

	var dialed atomic.Int32
	go func() {
		for {
			conn, err := unixLn.Accept()
			if err != nil {
				return
			}
			dialed.Add(1)
			go func(c net.Conn) {
				defer func() { _ = c.Close() }()
				reqData, _ := io.ReadAll(c)
				_, _ = c.Write(append([]byte("ECHO:"), reqData...))
			}(conn)
		}
	}()

	tunnel, err := newAPITunnel(sockPath)
	if err != nil {
		t.Fatalf("newAPITunnel: %v", err)
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen tcp: %v", err)
	}
	go func() { _ = tunnel.server.Serve(ln) }()
	t.Cleanup(func() { _ = tunnel.close(); _ = ln.Close() })

	var protocols http.Protocols
	protocols.SetUnencryptedHTTP2(true)
	client := &http.Client{Transport: &http.Transport{Protocols: &protocols}}
	t.Cleanup(client.CloseIdleConnections)
	addr := ln.Addr().String()

	// 1. Fetch ephemeral mTLS bundle over CONNECT :authority=tls.
	tlsStream := openTestConnect(t, client, addr, tlsBundleAuthority)
	_ = tlsStream.writer.Close()
	var bundle tunnelTLSBundle
	if err := json.NewDecoder(tlsStream).Decode(&bundle); err != nil {
		t.Fatalf("decode bundle: %v", err)
	}
	_ = tlsStream.Close()

	caPool := x509.NewCertPool()
	if !caPool.AppendCertsFromPEM([]byte(bundle.CertPEM)) {
		t.Fatal("failed to parse CA/cert PEM")
	}
	clientCert, err := tls.X509KeyPair([]byte(bundle.CertPEM), []byte(bundle.KeyPEM))
	if err != nil {
		t.Fatalf("parse client key pair: %v", err)
	}

	// 2. Unauthenticated peer (no client cert) must fail before dialing docker.sock.
	noCert := tls.Client(openTestConnect(t, client, addr, "docker"), &tls.Config{
		MinVersion: tls.VersionTLS12,
		ServerName: "127.0.0.1",
		RootCAs:    caPool,
	})
	hsErr := noCert.Handshake()
	if hsErr == nil {
		_, hsErr = noCert.Read(make([]byte, 16))
	}
	_ = noCert.Close()
	if hsErr == nil {
		t.Fatal("expected mTLS rejection without client cert")
	}
	if dialed.Load() != 0 {
		t.Fatalf("docker.sock dialed %d times for unauthenticated peer", dialed.Load())
	}

	// 3. Authenticated peer preserves TLS CloseWrite half-close end-to-end.
	tlsConn := tls.Client(openTestConnect(t, client, addr, "docker"), &tls.Config{
		MinVersion:   tls.VersionTLS12,
		ServerName:   "127.0.0.1",
		RootCAs:      caPool,
		Certificates: []tls.Certificate{clientCert},
	})
	defer func() { _ = tlsConn.Close() }()
	if _, err := tlsConn.Write([]byte("attach-stdin")); err != nil {
		t.Fatalf("tls write: %v", err)
	}
	if err := tlsConn.CloseWrite(); err != nil {
		t.Fatalf("tls CloseWrite: %v", err)
	}
	got, err := io.ReadAll(tlsConn)
	if err != nil {
		t.Fatalf("tls read: %v", err)
	}
	if !bytes.Equal(got, []byte("ECHO:attach-stdin")) {
		t.Fatalf("got %q, want %q", got, "ECHO:attach-stdin")
	}
}
