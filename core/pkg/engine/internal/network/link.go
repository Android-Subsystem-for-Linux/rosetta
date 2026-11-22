package network

import (
	"errors"
	"os"
	"sync"
	"syscall"

	"github.com/containerd/log"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/buffer"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// portLink is the host end of a link pair. Like a port of a Linux bridge, it
// delivers every frame whatever its destination; fdbased delivers only the
// frames for its own address, which would drop the traffic between
// containers. Reads wait in the Go runtime's poller, and writes that find the
// socket full drop the frame, as a NIC whose queue is full does.
type portLink struct {
	file *os.File
	conn syscall.RawConn
	mtu  uint32
	addr tcpip.LinkAddress

	mu         sync.RWMutex
	dispatcher stack.NetworkDispatcher
	reading    sync.WaitGroup
}

var _ stack.LinkEndpoint = (*portLink)(nil)

// newPortLink takes ownership of fd.
func newPortLink(fd int, mtu uint32) (*portLink, error) {
	if err := unix.SetNonblock(fd, true); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	file := os.NewFile(uintptr(fd), "link")
	conn, err := file.SyscallConn()
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	return &portLink{file: file, conn: conn, mtu: mtu, addr: tcpip.GetRandMacAddr()}, nil
}

// MTU implements stack.LinkEndpoint.
func (l *portLink) MTU() uint32 { return l.mtu }

// SetMTU implements stack.LinkEndpoint. The MTU of a link pair is fixed when
// it is created.
func (l *portLink) SetMTU(uint32) {}

// MaxHeaderLength implements stack.LinkEndpoint.
func (l *portLink) MaxHeaderLength() uint16 { return header.EthernetMinimumSize }

// LinkAddress implements stack.LinkEndpoint.
func (l *portLink) LinkAddress() tcpip.LinkAddress { return l.addr }

// SetLinkAddress implements stack.LinkEndpoint. Only bridges address the
// ports, and they never change the address.
func (l *portLink) SetLinkAddress(tcpip.LinkAddress) {}

// Capabilities implements stack.LinkEndpoint. The peer is the netstack of a
// Sentry, which computes the checksums of what it sends.
func (l *portLink) Capabilities() stack.LinkEndpointCapabilities {
	return stack.CapabilityResolutionRequired | stack.CapabilityRXChecksumOffload
}

// Attach implements stack.LinkEndpoint. A bridge attaches itself to its ports
// in place of their NICs, so the reader takes the current dispatcher for each
// frame.
func (l *portLink) Attach(dispatcher stack.NetworkDispatcher) {
	l.mu.Lock()
	start := l.dispatcher == nil && dispatcher != nil
	l.dispatcher = dispatcher
	l.mu.Unlock()
	if start {
		l.reading.Add(1)
		go l.read()
	}
}

// IsAttached implements stack.LinkEndpoint.
func (l *portLink) IsAttached() bool {
	l.mu.RLock()
	defer l.mu.RUnlock()
	return l.dispatcher != nil
}

func (l *portLink) read() {
	defer l.reading.Done()
	frame := make([]byte, header.EthernetMinimumSize+int(l.mtu))
	for {
		var n int
		var readErr error
		if err := l.conn.Read(func(fd uintptr) bool {
			n, readErr = unix.Read(int(fd), frame)
			return readErr != unix.EAGAIN
		}); err != nil {
			return // Close closed the file.
		}
		if readErr != nil {
			log.L.WithError(readErr).Warn("network: reading a link")
			return
		}
		pkt := stack.NewPacketBuffer(stack.PacketBufferOptions{Payload: buffer.MakeWithData(frame[:n])})
		if l.ParseHeader(pkt) {
			pkt.RXChecksumValidated = true
			l.mu.RLock()
			dispatcher := l.dispatcher
			l.mu.RUnlock()
			if dispatcher != nil {
				dispatcher.DeliverNetworkPacket(header.Ethernet(pkt.LinkHeader().Slice()).Type(), pkt)
			}
		}
		pkt.DecRef()
	}
}

// Wait implements stack.LinkEndpoint.
func (l *portLink) Wait() { l.reading.Wait() }

// ARPHardwareType implements stack.LinkEndpoint.
func (l *portLink) ARPHardwareType() header.ARPHardwareType { return header.ARPHardwareEther }

// AddHeader implements stack.LinkEndpoint.
func (l *portLink) AddHeader(pkt *stack.PacketBuffer) {
	header.Ethernet(pkt.LinkHeader().Push(header.EthernetMinimumSize)).Encode(&header.EthernetFields{
		SrcAddr: pkt.EgressRoute.LocalLinkAddress,
		DstAddr: pkt.EgressRoute.RemoteLinkAddress,
		Type:    pkt.NetworkProtocolNumber,
	})
}

// ParseHeader implements stack.LinkEndpoint.
func (l *portLink) ParseHeader(pkt *stack.PacketBuffer) bool {
	_, ok := pkt.LinkHeader().Consume(header.EthernetMinimumSize)
	return ok
}

// WritePackets implements stack.LinkWriter.
func (l *portLink) WritePackets(pkts stack.PacketBufferList) (int, tcpip.Error) {
	written := 0
	for _, pkt := range pkts.AsSlice() {
		var writeErr error
		if err := l.conn.Write(func(fd uintptr) bool {
			_, writeErr = unix.Writev(int(fd), pkt.AsSlices())
			return true
		}); err != nil {
			return written, &tcpip.ErrClosedForSend{}
		}
		switch {
		case errors.Is(writeErr, unix.EAGAIN):
			return written, &tcpip.ErrWouldBlock{}
		case writeErr != nil:
			return written, &tcpip.ErrClosedForSend{}
		}
		written++
	}
	return written, nil
}

// Close implements stack.LinkEndpoint. It stops the reader and closes the
// socket.
func (l *portLink) Close() {
	if err := l.file.Close(); err != nil && !errors.Is(err, os.ErrClosed) {
		log.L.WithError(err).Warn("network: closing a link")
	}
}

// SetOnCloseAction implements stack.LinkEndpoint.
func (l *portLink) SetOnCloseAction(func()) {}
