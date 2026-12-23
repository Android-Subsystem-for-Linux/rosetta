//go:build linux || android

// Package dbusmock provides a test-only peer-to-peer AF_UNIX D-Bus server
// built directly on godbus's wire message encoder/decoder. It enables in-process
// Sentry unit and boot tests on both Linux hosts and standalone Android binaries.
package dbusmock

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
)

const serverGUID = "0123456789abcdef0123456789abcdef"

// Handler processes one incoming D-Bus method call on conn.
// Any received Unix FDs in body are closed automatically when Handler returns;
// handlers that wish to retain an FD beyond the call must dup it.
type Handler func(conn *Conn, iface, member string, body []any) ([]any, *dbus.Error)

// ErrnoError builds a dev.asl.Error.<NAME> D-Bus error reply matching asl_dbus.
func ErrnoError(errno unix.Errno, msg string) *dbus.Error {
	name := unix.ErrnoName(errno)
	if name == "" {
		name = fmt.Sprintf("E%d", int(errno))
	}
	return &dbus.Error{
		Name: hostdev.DbusErrorPrefix + name,
		Body: []any{msg},
	}
}

// Server accepts P2P D-Bus Unix connections for tests.
type Server struct {
	listener *net.UnixListener
	handler  Handler

	mu     sync.Mutex
	closed bool
	conns  map[*Conn]struct{}
	wg     sync.WaitGroup
}

// ShortTempDir creates a short temporary directory suitable for AF_UNIX socket
// paths so Android sandboxes (whose TMPDIR is long) stay below UNIX_PATH_MAX (108).
func ShortTempDir(t testing.TB) string {
	t.Helper()
	dir, err := os.MkdirTemp("", "d")
	if err != nil {
		t.Fatalf("ShortTempDir: %v", err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	return dir
}

// Start binds sockPath as a P2P D-Bus Unix stream server and registers t.Cleanup.
func Start(t *testing.T, sockPath string, handler Handler) *Server {
	t.Helper()
	_ = os.Remove(sockPath)
	ln, err := net.ListenUnix("unix", &net.UnixAddr{Name: sockPath, Net: "unix"})
	if err != nil {
		t.Fatalf("dbusmock listen %s: %v", sockPath, err)
	}
	s := &Server{
		listener: ln,
		handler:  handler,
		conns:    make(map[*Conn]struct{}),
	}
	s.wg.Add(1)
	go s.acceptLoop()
	t.Cleanup(s.Close)
	return s
}

// Close shuts down the listener and all active connections, waiting for exit.
func (s *Server) Close() {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return
	}
	s.closed = true
	_ = s.listener.Close()
	for c := range s.conns {
		_ = c.uconn.Close()
	}
	s.mu.Unlock()
	s.wg.Wait()
}

// Emit broadcasts a D-Bus signal to every currently connected client.
func (s *Server) Emit(path dbus.ObjectPath, iface, member string, body ...any) {
	s.mu.Lock()
	targets := make([]*Conn, 0, len(s.conns))
	for c := range s.conns {
		targets = append(targets, c)
	}
	s.mu.Unlock()
	for _, c := range targets {
		_ = c.Emit(path, iface, member, body...)
	}
}

func (s *Server) acceptLoop() {
	defer s.wg.Done()
	for {
		uconn, err := s.listener.AcceptUnix()
		if err != nil {
			return
		}
		c := &Conn{
			uconn:   uconn,
			pending: make(map[uint32]chan callReply),
		}
		s.mu.Lock()
		if s.closed {
			s.mu.Unlock()
			_ = uconn.Close()
			return
		}
		s.conns[c] = struct{}{}
		s.wg.Add(1)
		s.mu.Unlock()
		go s.serveConn(c)
	}
}

func (s *Server) serveConn(c *Conn) {
	defer s.wg.Done()
	defer func() {
		s.mu.Lock()
		delete(s.conns, c)
		s.mu.Unlock()
		c.failAllPending(errors.New("dbusmock: connection closed"))
		_ = c.uconn.Close()
	}()
	if err := serverHandshake(c.uconn); err != nil {
		return
	}
	for {
		msg, fds, err := readMessage(c.uconn)
		if err != nil {
			hostdev.CloseFDs(fds)
			return
		}
		if msg.Type == dbus.TypeMethodReply || msg.Type == dbus.TypeError {
			c.deliverReply(msg, fds)
			continue
		}
		s.dispatch(c, msg, fds)
	}
}

func (s *Server) dispatch(c *Conn, msg *dbus.Message, fds []int) {
	defer hostdev.CloseFDs(fds)
	if msg.Type != dbus.TypeMethodCall {
		return
	}
	iface, _ := msg.Headers[dbus.FieldInterface].Value().(string)
	member, _ := msg.Headers[dbus.FieldMember].Value().(string)
	ret, derr := s.handler(c, iface, member, msg.Body)
	if msg.Flags&dbus.FlagNoReplyExpected != 0 {
		return
	}
	if derr != nil {
		reply := &dbus.Message{
			Type: dbus.TypeError,
			Headers: map[dbus.HeaderField]dbus.Variant{
				dbus.FieldErrorName:   dbus.MakeVariant(derr.Name),
				dbus.FieldReplySerial: dbus.MakeVariant(msg.Serial()),
			},
			Body: derr.Body,
		}
		_ = c.sendMessage(reply)
		return
	}
	reply := &dbus.Message{
		Type: dbus.TypeMethodReply,
		Headers: map[dbus.HeaderField]dbus.Variant{
			dbus.FieldReplySerial: dbus.MakeVariant(msg.Serial()),
		},
		Body: ret,
	}
	_ = c.sendMessage(reply)
}

type callReply struct {
	body []any
	fds  []int
	derr *dbus.Error
	err  error
}

// Conn represents one authenticated client connection on a mock Server.
type Conn struct {
	uconn      *net.UnixConn
	writeMu    sync.Mutex
	nextSerial atomic.Uint32

	pendingMu sync.Mutex
	pending   map[uint32]chan callReply
}

// Call invokes a D-Bus method on the connected peer and awaits its reply or error.
func (c *Conn) Call(ctx context.Context, path dbus.ObjectPath, iface, member string, body ...any) ([]any, []int, *dbus.Error, error) {
	serial := c.nextSerial.Add(1)
	ch := make(chan callReply, 1)
	c.pendingMu.Lock()
	c.pending[serial] = ch
	c.pendingMu.Unlock()

	msg := &dbus.Message{
		Type: dbus.TypeMethodCall,
		Headers: map[dbus.HeaderField]dbus.Variant{
			dbus.FieldPath:      dbus.MakeVariant(path),
			dbus.FieldInterface: dbus.MakeVariant(iface),
			dbus.FieldMember:    dbus.MakeVariant(member),
		},
		Body: body,
	}
	if err := c.sendMessageWithSerial(msg, serial); err != nil {
		c.pendingMu.Lock()
		delete(c.pending, serial)
		c.pendingMu.Unlock()
		return nil, nil, nil, err
	}
	select {
	case <-ctx.Done():
		c.pendingMu.Lock()
		delete(c.pending, serial)
		c.pendingMu.Unlock()
		return nil, nil, nil, ctx.Err()
	case rep := <-ch:
		return rep.body, rep.fds, rep.derr, rep.err
	}
}

func (c *Conn) deliverReply(msg *dbus.Message, fds []int) {
	replySerial, _ := msg.Headers[dbus.FieldReplySerial].Value().(uint32)
	c.pendingMu.Lock()
	ch, ok := c.pending[replySerial]
	if ok {
		delete(c.pending, replySerial)
	}
	c.pendingMu.Unlock()
	if !ok {
		hostdev.CloseFDs(fds)
		return
	}
	if msg.Type == dbus.TypeError {
		name, _ := msg.Headers[dbus.FieldErrorName].Value().(string)
		hostdev.CloseFDs(fds)
		ch <- callReply{derr: &dbus.Error{Name: name, Body: msg.Body}}
		return
	}
	ch <- callReply{body: msg.Body, fds: fds}
}

func (c *Conn) failAllPending(err error) {
	c.pendingMu.Lock()
	defer c.pendingMu.Unlock()
	for serial, ch := range c.pending {
		delete(c.pending, serial)
		ch <- callReply{err: err}
	}
}

// Emit sends a D-Bus signal to this client.
func (c *Conn) Emit(path dbus.ObjectPath, iface, member string, body ...any) error {
	sig := &dbus.Message{
		Type: dbus.TypeSignal,
		Headers: map[dbus.HeaderField]dbus.Variant{
			dbus.FieldPath:      dbus.MakeVariant(path),
			dbus.FieldInterface: dbus.MakeVariant(iface),
			dbus.FieldMember:    dbus.MakeVariant(member),
		},
		Body: body,
	}
	return c.sendMessage(sig)
}

func (c *Conn) sendMessage(msg *dbus.Message) error {
	return c.sendMessageWithSerial(msg, c.nextSerial.Add(1))
}

func (c *Conn) sendMessageWithSerial(msg *dbus.Message, serial uint32) error {
	if len(msg.Body) > 0 {
		msg.Headers[dbus.FieldSignature] = dbus.MakeVariant(dbus.SignatureOf(msg.Body...))
	}
	fdCnt, err := msg.CountFds()
	if err != nil {
		return err
	}
	if fdCnt > 0 {
		msg.Headers[dbus.FieldUnixFDs] = dbus.MakeVariant(uint32(fdCnt))
	}
	var buf bytes.Buffer
	fds, err := msg.EncodeToWithFDs(&buf, binary.LittleEndian)
	if err != nil {
		return err
	}
	raw := buf.Bytes()
	if len(raw) < 12 {
		return errors.New("dbusmock: encoded message shorter than header")
	}
	binary.LittleEndian.PutUint32(raw[8:12], serial)

	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	if len(fds) > 0 {
		oob := unix.UnixRights(fds...)
		n, oobn, werr := c.uconn.WriteMsgUnix(raw, oob, nil)
		if werr != nil {
			return werr
		}
		if n != len(raw) || oobn != len(oob) {
			return io.ErrShortWrite
		}
		return nil
	}
	_, err = c.uconn.Write(raw)
	return err
}

func serverHandshake(uconn *net.UnixConn) error {
	var nul [1]byte
	if _, err := io.ReadFull(uconn, nul[:]); err != nil {
		return err
	}
	if nul[0] != 0 {
		return errors.New("dbusmock: missing leading NUL byte")
	}
	for {
		line, err := readCRLFLine(uconn)
		if err != nil {
			return err
		}
		switch {
		case line == "AUTH":
			if _, err := io.WriteString(uconn, "REJECTED EXTERNAL ANONYMOUS\r\n"); err != nil {
				return err
			}
		case strings.HasPrefix(line, "AUTH EXTERNAL") || strings.HasPrefix(line, "AUTH ANONYMOUS") || strings.HasPrefix(line, "DATA"):
			if _, err := io.WriteString(uconn, "OK "+serverGUID+"\r\n"); err != nil {
				return err
			}
		case line == "NEGOTIATE_UNIX_FD":
			if _, err := io.WriteString(uconn, "AGREE_UNIX_FD\r\n"); err != nil {
				return err
			}
		case line == "BEGIN":
			return nil
		default:
			if _, err := io.WriteString(uconn, "ERROR\r\n"); err != nil {
				return err
			}
		}
	}
}

func readCRLFLine(r io.Reader) (string, error) {
	var line []byte
	var b [1]byte
	for len(line) < 4096 {
		if _, err := io.ReadFull(r, b[:]); err != nil {
			return "", err
		}
		line = append(line, b[0])
		if len(line) >= 2 && line[len(line)-2] == '\r' && line[len(line)-1] == '\n' {
			return string(line[:len(line)-2]), nil
		}
	}
	return "", errors.New("dbusmock: SASL line too long")
}

func readMessage(uconn *net.UnixConn) (*dbus.Message, []int, error) {
	var fds []int
	var hdr [16]byte
	if err := readUnixExact(uconn, hdr[:], &fds); err != nil {
		return nil, fds, err
	}
	var order binary.ByteOrder
	switch hdr[0] {
	case 'l':
		order = binary.LittleEndian
	case 'B':
		order = binary.BigEndian
	default:
		return nil, fds, fmt.Errorf("dbusmock: invalid endian byte %q", hdr[0])
	}
	bodyLen := order.Uint32(hdr[4:8])
	hdrLen := order.Uint32(hdr[12:16])
	paddedHdrLen := (hdrLen + 7) &^ 7
	total := uint64(16) + uint64(paddedHdrLen) + uint64(bodyLen)
	if total > 1<<27 {
		return nil, fds, errors.New("dbusmock: message too large")
	}
	frame := make([]byte, total)
	copy(frame[:16], hdr[:])
	if err := readUnixExact(uconn, frame[16:], &fds); err != nil {
		return nil, fds, err
	}
	decodeFDs := fds
	if decodeFDs == nil {
		decodeFDs = []int{}
	}
	msg, err := dbus.DecodeMessageWithFDs(bytes.NewReader(frame), decodeFDs)
	if err != nil {
		return nil, fds, err
	}
	return msg, fds, nil
}

func readUnixExact(uconn *net.UnixConn, dst []byte, fds *[]int) error {
	var oob [4096]byte
	for off := 0; off < len(dst); {
		n, oobn, _, _, err := uconn.ReadMsgUnix(dst[off:], oob[:])
		if oobn > 0 {
			if scms, cerr := unix.ParseSocketControlMessage(oob[:oobn]); cerr == nil {
				for _, cm := range scms {
					if rfds, rerr := unix.ParseUnixRights(&cm); rerr == nil {
						for _, fd := range rfds {
							unix.CloseOnExec(fd)
						}
						*fds = append(*fds, rfds...)
					}
				}
			}
		}
		off += n
		if err != nil {
			return err
		}
		if n == 0 {
			return io.ErrUnexpectedEOF
		}
	}
	return nil
}
