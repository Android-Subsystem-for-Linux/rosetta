//go:build linux || android

package hostdev

import (
	"encoding/binary"
	"errors"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

func TestSeqpacketClientCallEventAndClose(t *testing.T) {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("Socketpair: %v", err)
	}
	clientFD, serverFD := fds[0], fds[1]
	defer func() { _ = unix.Close(serverFD) }()

	eventCh := make(chan []byte, 1)
	discCh := make(chan bool, 1)
	c := NewSeqpacketClient(clientFD, SeqpacketConfig{
		MaxRecvSize: 256,
		MaxRecvFDs:  4,
		OnMessage: func(sc *SeqpacketClient, pkt []byte, rxFDs []int) {
			if len(pkt) < 4 {
				CloseFDs(rxFDs)
				return
			}
			reqID := binary.LittleEndian.Uint32(pkt[:4])
			if reqID == 0 {
				CloseFDs(rxFDs)
				cp := append([]byte(nil), pkt[4:]...)
				eventCh <- cp
				return
			}
			sc.DeliverReply(reqID, pkt[4:], rxFDs, nil)
		},
		OnDisconnect: func(unexpected bool) {
			discCh <- unexpected
		},
	})

	// Server goroutine handles one RPC carrying a reply FD and pushes an event.
	srvErrCh := make(chan error, 1)
	go func() {
		buf := make([]byte, 256)
		n, _, _, _, rerr := unix.Recvmsg(serverFD, buf, nil, 0)
		if rerr != nil {
			srvErrCh <- rerr
			return
		}
		efd, err := unix.Eventfd(1, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
		if err != nil {
			srvErrCh <- err
			return
		}
		// Send unsolicited event (reqID=0) first, then reply with eventfd.
		ev := append([]byte{0, 0, 0, 0}, []byte("ev")...)
		if err := SendMsgRights(serverFD, ev, unix.MSG_NOSIGNAL); err != nil {
			_ = unix.Close(efd)
			srvErrCh <- err
			return
		}
		err = SendMsgRights(serverFD, buf[:n], unix.MSG_NOSIGNAL, efd)
		_ = unix.Close(efd)
		srvErrCh <- err
	}()

	req := make([]byte, 8)
	copy(req[4:], "ping")
	rep, err := c.Call(req, 0)
	if err != nil {
		t.Fatalf("Call: %v", err)
	}
	if err := <-srvErrCh; err != nil {
		t.Fatalf("server: %v", err)
	}
	if string(rep.Data) != "ping" || len(rep.FDs) != 1 {
		CloseFDs(rep.FDs)
		t.Fatalf("unexpected reply: data=%q fds=%v", rep.Data, rep.FDs)
	}
	CloseFDs(rep.FDs)
	if got := string(<-eventCh); got != "ev" {
		t.Fatalf("event = %q, want %q", got, "ev")
	}

	c.Close()
	if !c.Closed() {
		t.Fatalf("expected Closed() after Close()")
	}
	if unexpected := <-discCh; unexpected {
		t.Fatalf("OnDisconnect unexpected = true after explicit Close, want false")
	}
	if _, err := c.Call(req, 0); !errors.Is(err, linuxerr.EPIPE) {
		t.Fatalf("Call after Close err = %v, want EPIPE", err)
	}
}

func TestSeqpacketClientPeerDisconnectWakesCall(t *testing.T) {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("Socketpair: %v", err)
	}
	clientFD, serverFD := fds[0], fds[1]

	discCh := make(chan bool, 1)
	c := NewSeqpacketClient(clientFD, SeqpacketConfig{
		OnDisconnect: func(unexpected bool) {
			discCh <- unexpected
		},
	})
	defer c.Close()

	go func() {
		buf := make([]byte, 64)
		_, _, _, _, _ = unix.Recvmsg(serverFD, buf, nil, 0)
		_ = unix.Close(serverFD)
	}()

	var req [8]byte
	if _, err := c.Call(req[:], 4); !errors.Is(err, linuxerr.EPIPE) {
		t.Fatalf("Call on peer close err = %v, want EPIPE", err)
	}
	if unexpected := <-discCh; !unexpected {
		t.Fatalf("OnDisconnect unexpected = false on peer close, want true")
	}
}

func TestEnsureVirtualSysfsDirMergesExisting(t *testing.T) {
	var custom sys.CustomSysfs
	v1 := EnsureVirtualSysfsDir(&custom, "virtual")
	v1.Dirs["input"] = &sys.CustomDir{}
	v2 := EnsureVirtualSysfsDir(&custom, "virtual")
	if v1 != v2 {
		t.Fatalf("EnsureVirtualSysfsDir replaced existing virtual dir")
	}
	if _, ok := v2.Dirs["input"]; !ok {
		t.Fatalf("existing child dir lost")
	}
	busDevs := EnsureSysfsDir(&custom.Bus, "platform", "devices")
	busDevs.Symlinks["virtio_gpu"] = "../../../devices/platform/virtio_gpu"
	if got := custom.Bus["platform"].Dirs["devices"].Symlinks["virtio_gpu"]; got != "../../../devices/platform/virtio_gpu" {
		t.Fatalf("unexpected bus symlink %q", got)
	}
}

func TestSeqpacketClientRejectsTruncatedMessages(t *testing.T) {
	t.Run("MSG_TRUNC", func(t *testing.T) {
		fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
		if err != nil {
			t.Fatalf("Socketpair: %v", err)
		}
		clientFD, serverFD := fds[0], fds[1]
		defer func() { _ = unix.Close(serverFD) }()

		msgCalled := false
		c := NewSeqpacketClient(clientFD, SeqpacketConfig{
			MaxRecvSize: 16,
			MaxRecvFDs:  1,
			OnMessage: func(_ *SeqpacketClient, _ []byte, rxFDs []int) {
				msgCalled = true
				CloseFDs(rxFDs)
			},
		})
		defer c.Close()

		go func() {
			var req [8]byte
			_, _, _, _, _ = unix.Recvmsg(serverFD, req[:], nil, 0)
			oversized := make([]byte, 64)
			_ = SendMsgRights(serverFD, oversized, unix.MSG_NOSIGNAL)
		}()

		var req [8]byte
		if _, err := c.Call(req[:], 0); !errors.Is(err, linuxerr.EPIPE) {
			t.Fatalf("Call on MSG_TRUNC err = %v, want EPIPE", err)
		}
		if msgCalled {
			t.Fatal("OnMessage was invoked for a truncated packet")
		}
	})

	t.Run("MSG_CTRUNC", func(t *testing.T) {
		fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
		if err != nil {
			t.Fatalf("Socketpair: %v", err)
		}
		clientFD, serverFD := fds[0], fds[1]
		defer func() { _ = unix.Close(serverFD) }()

		msgCalled := false
		c := NewSeqpacketClient(clientFD, SeqpacketConfig{
			MaxRecvSize: 64,
			MaxRecvFDs:  1,
			OnMessage: func(_ *SeqpacketClient, _ []byte, rxFDs []int) {
				msgCalled = true
				CloseFDs(rxFDs)
			},
		})
		defer c.Close()

		go func() {
			var req [8]byte
			_, _, _, _, _ = unix.Recvmsg(serverFD, req[:], nil, 0)
			// CmsgSpace(4) is 24 bytes on 64-bit Linux (16B hdr + 8B aligned payload = 2 FDs),
			// so send 4 FDs to guarantee MSG_CTRUNC across 32/64-bit platforms.
			var efds [4]int
			for i := range efds {
				fd, err := unix.Eventfd(0, unix.EFD_CLOEXEC|unix.EFD_NONBLOCK)
				if err != nil {
					for j := range i {
						_ = unix.Close(efds[j])
					}
					return
				}
				efds[i] = fd
			}
			_ = SendMsgRights(serverFD, []byte{1, 0, 0, 0, 9, 9}, unix.MSG_NOSIGNAL, efds[:]...)
			CloseFDs(efds[:])
		}()

		var req [8]byte
		if _, err := c.Call(req[:], 0); !errors.Is(err, linuxerr.EPIPE) {
			t.Fatalf("Call on MSG_CTRUNC err = %v, want EPIPE", err)
		}
		if msgCalled {
			t.Fatal("OnMessage was invoked for a control-truncated packet")
		}
	})
}
