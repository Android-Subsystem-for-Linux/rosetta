//go:build linux || android

package fdcourier

import (
	"context"
	"fmt"
	"net"
	"os"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func receiveOne(t *testing.T, conn *net.UnixConn) string {
	t.Helper()
	var data [1]byte
	oob := make([]byte, unix.CmsgSpace(4))
	n, oobn, flags, _, err := conn.ReadMsgUnix(data[:], oob)
	if err != nil {
		t.Fatal(err)
	}
	if n != 1 || data[0] != 1 || flags&unix.MSG_CTRUNC != 0 {
		t.Fatalf("invalid FD message: n=%d data=%v flags=%d", n, data, flags)
	}
	msgs, err := unix.ParseSocketControlMessage(oob[:oobn])
	if err != nil || len(msgs) != 1 {
		t.Fatalf("control messages: %d, %v", len(msgs), err)
	}
	fds, err := unix.ParseUnixRights(&msgs[0])
	if err != nil || len(fds) != 1 {
		t.Fatalf("received FDs: %v, %v", fds, err)
	}
	defer unix.Close(fds[0])
	var buf [1]byte
	if _, err := unix.Pread(fds[0], buf[:], 0); err != nil {
		t.Fatal(err)
	}
	return string(buf[:])
}

func TestDescriptorOrder(t *testing.T) {
	name := fmt.Sprintf("rosetta.fd.test.%d", os.Getpid())
	listener, err := Listen(name)
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	client, err := DialSameUID(ctx, name)
	if err != nil {
		t.Fatal(err)
	}
	defer client.Close()
	server, err := AcceptSameUID(listener)
	if err != nil {
		t.Fatal(err)
	}
	defer server.Close()
	sender := NewSender(server)
	for _, value := range []byte{'a', 'b'} {
		fd, err := unix.MemfdCreate("fd-courier-test", unix.MFD_CLOEXEC)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := unix.Write(fd, []byte{value}); err != nil {
			t.Fatal(err)
		}
		if err := sender.Send(fd); err != nil {
			t.Fatal(err)
		}
		unix.Close(fd)
	}
	if got := receiveOne(t, client); got != "a" {
		t.Fatalf("first FD = %q", got)
	}
	if got := receiveOne(t, client); got != "b" {
		t.Fatalf("second FD = %q", got)
	}
}
