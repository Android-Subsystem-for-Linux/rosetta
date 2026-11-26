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

const (
	// portTXQueueSize buffers outbound frames ahead of the socketpair so brief
	// EAGAIN backpressure waits in the Go netpoller instead of dropping TCP
	// bursts. A stalled peer still hits a bounded queue and drops cleanly.
	portTXQueueSize = 1024
	portRXBatchSize = 8
)

// portLink is the host end of a link pair. Like a port of a Linux bridge, it
// delivers every frame whatever its destination; fdbased delivers only the
// frames for its own address, which would drop the traffic between
// containers. Reads and writes wait in the Go runtime's poller; writes flow
// through a bounded per-port queue so transient socketpair backpressure does
// not drop packets or block the bridge lock.
type portLink struct {
	file *os.File
	conn syscall.RawConn
	mtu  uint32
	addr tcpip.LinkAddress

	mu         sync.RWMutex
	dispatcher stack.NetworkDispatcher

	txMu   sync.RWMutex
	closed bool
	tx     chan *stack.PacketBuffer
	wg     sync.WaitGroup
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
	l := &portLink{
		file: file,
		conn: conn,
		mtu:  mtu,
		addr: tcpip.GetRandMacAddr(),
		tx:   make(chan *stack.PacketBuffer, portTXQueueSize),
	}
	l.wg.Add(1)
	go l.write()
	return l, nil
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
		l.wg.Add(1)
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
	defer l.wg.Done()
	frameSize := header.EthernetMinimumSize + int(l.mtu)
	backing := make([]byte, portRXBatchSize*frameSize)
	frames := make([][]byte, portRXBatchSize)
	for i := range frames {
		frames[i] = backing[i*frameSize : (i+1)*frameSize]
	}
	var sizes [portRXBatchSize]int
	for {
		count := 0
		var readErr error
		if err := l.conn.Read(func(fd uintptr) bool {
			for count < len(frames) {
				n, err := unix.Read(int(fd), frames[count])
				if err == unix.EAGAIN {
					return count > 0
				}
				if err != nil {
					readErr = err
					return true
				}
				sizes[count] = n
				count++
			}
			return true
		}); err != nil {
			return // Close closed the file.
		}
		l.mu.RLock()
		dispatcher := l.dispatcher
		l.mu.RUnlock()
		for i := range count {
			pkt := stack.NewPacketBuffer(stack.PacketBufferOptions{Payload: buffer.MakeWithData(frames[i][:sizes[i]])})
			if l.ParseHeader(pkt) && dispatcher != nil {
				pkt.RXChecksumValidated = true
				dispatcher.DeliverNetworkPacket(header.Ethernet(pkt.LinkHeader().Slice()).Type(), pkt)
			}
			pkt.DecRef()
		}
		if readErr != nil {
			log.L.WithError(readErr).Warn("network: reading a link")
			return
		}
	}
}

func (l *portLink) write() {
	defer l.wg.Done()
	for pkt := range l.tx {
		var writeErr error
		err := l.conn.Write(func(fd uintptr) bool {
			_, writeErr = unix.Writev(int(fd), pkt.AsSlices())
			return writeErr != unix.EAGAIN
		})
		pkt.DecRef()
		if err != nil {
			for rest := range l.tx {
				rest.DecRef()
			}
			return // Close closed the file.
		}
		if writeErr != nil {
			log.L.WithError(writeErr).Warn("network: writing a link")
		}
	}
}

// Wait implements stack.LinkEndpoint.
func (l *portLink) Wait() { l.wg.Wait() }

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
	l.txMu.RLock()
	defer l.txMu.RUnlock()
	if l.closed {
		return 0, &tcpip.ErrClosedForSend{}
	}
	written := 0
	for _, pkt := range pkts.AsSlice() {
		pkt.IncRef()
		select {
		case l.tx <- pkt:
			written++
		default:
			pkt.DecRef()
			return written, &tcpip.ErrNoBufferSpace{}
		}
	}
	return written, nil
}

// Close implements stack.LinkEndpoint. It stops the reader and writer and
// closes the socket.
func (l *portLink) Close() {
	l.txMu.Lock()
	if l.closed {
		l.txMu.Unlock()
		return
	}
	l.closed = true
	close(l.tx)
	l.txMu.Unlock()
	if err := l.file.Close(); err != nil && !errors.Is(err, os.ErrClosed) {
		log.L.WithError(err).Warn("network: closing a link")
	}
}

// SetOnCloseAction implements stack.LinkEndpoint.
func (l *portLink) SetOnCloseAction(func()) {}
