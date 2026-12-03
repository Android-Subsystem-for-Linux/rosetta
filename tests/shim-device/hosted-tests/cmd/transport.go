package main

import (
	"fmt"
	"io"
	"os"
	"sync"

	"golang.org/x/sys/unix"
)

// packetConn is only the test replacement for Binder's message/FD delivery.
// Shared syscall, queue, Context and D-Bus messages never pass through it.
type packetConn struct {
	file *os.File
	mu   sync.Mutex
}

func packetPair() (*packetConn, *os.File, error) {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, nil, err
	}
	return &packetConn{file: os.NewFile(uintptr(fds[0]), "hosted-control")}, os.NewFile(uintptr(fds[1]), "hosted-control-child"), nil
}

func (p *packetConn) send(body []byte, fds []int) error {
	var rights []byte
	if len(fds) != 0 {
		rights = unix.UnixRights(fds...)
	}
	for {
		n, err := unix.SendmsgN(int(p.file.Fd()), body, rights, nil, unix.MSG_NOSIGNAL)
		if err == unix.EINTR {
			continue
		}
		if err == nil && n != len(body) {
			err = io.ErrShortWrite
		}
		return err
	}
}

func (p *packetConn) receive() ([]byte, []int, error) {
	body := make([]byte, 65536)
	rights := make([]byte, unix.CmsgSpace(256*4))
	var n, controlN, flags int
	var err error
	for {
		n, controlN, flags, _, err = unix.Recvmsg(int(p.file.Fd()), body, rights, unix.MSG_CMSG_CLOEXEC)
		if err != unix.EINTR {
			break
		}
	}
	if err != nil {
		return nil, nil, err
	}
	var fds []int
	messages, err := unix.ParseSocketControlMessage(rights[:controlN])
	if err == nil {
		for _, message := range messages {
			var received []int
			received, err = unix.ParseUnixRights(&message)
			if err != nil {
				break
			}
			fds = append(fds, received...)
		}
	}
	if flags&(unix.MSG_TRUNC|unix.MSG_CTRUNC) != 0 {
		err = fmt.Errorf("truncated hosted test control packet")
	}
	if err == nil && n == 0 {
		err = io.EOF
	}
	if err != nil {
		closeFDs(fds)
		return nil, nil, err
	}
	return body[:n], fds, nil
}

func (p *packetConn) exchange(body []byte, fds []int) ([]byte, []int, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if err := p.send(body, fds); err != nil {
		return nil, nil, err
	}
	reply, received, err := p.receive()
	if err != nil {
		return nil, nil, err
	}
	if reply[0] != 0 {
		closeFDs(received)
		return nil, nil, fmt.Errorf("hosted child: %s", reply[1:])
	}
	return reply[1:], received, nil
}

func (p *packetConn) reply(body []byte, fds []int, err error) error {
	if err != nil {
		return p.send(append([]byte{1}, []byte(err.Error())...), nil)
	}
	return p.send(append([]byte{0}, body...), fds)
}

func closeFDs(fds []int) {
	for _, fd := range fds {
		_ = unix.Close(fd)
	}
}
