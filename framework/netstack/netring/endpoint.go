//go:build linux || android

package netring

import (
	"sync"
	"sync/atomic"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/netring"
	"gvisor.dev/gvisor/pkg/buffer"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// Options configures a netring-backed stack.LinkEndpoint.
type Options struct {
	FDs         RingFDs
	Role        Role
	MTU         uint32
	LinkAddress tcpip.LinkAddress
	// HostGSO enables 64 KiB HostGSOSupported super-frames and TX checksum
	// offload. Only enable when the remote peer accepts unsegmented 64 KiB
	// frames without IP forwarding/iptables rewriting.
	HostGSO bool
}

// Endpoint implements stack.LinkEndpoint and stack.GSOEndpoint over a netring Channel.
type Endpoint struct {
	ch      *Channel
	hostGSO bool
	caps    stack.LinkEndpointCapabilities

	mu            sync.RWMutex
	addr          tcpip.LinkAddress
	mtu           uint32
	workerStarted bool
	closed        atomic.Bool
	wg            sync.WaitGroup
}

var (
	_ stack.LinkEndpoint = (*Endpoint)(nil)
	_ stack.GSOEndpoint  = (*Endpoint)(nil)
)

// NewEndpoint opens a netring Channel and wraps it as an Ethernet LinkEndpoint.
// On success, Endpoint owns opts.FDs and releases them during Wait() after Close().
func NewEndpoint(opts Options) (*Endpoint, error) {
	ch, err := Open(opts.FDs, opts.Role)
	if err != nil {
		return nil, err
	}
	caps := stack.CapabilityResolutionRequired | stack.CapabilityRXChecksumOffload
	if opts.HostGSO {
		caps |= stack.CapabilityTXChecksumOffload
	}
	return &Endpoint{
		ch:      ch,
		hostGSO: opts.HostGSO,
		caps:    caps,
		addr:    opts.LinkAddress,
		mtu:     opts.MTU,
	}, nil
}

// Attach implements stack.LinkEndpoint.
func (e *Endpoint) Attach(dispatcher stack.NetworkDispatcher) {
	if dispatcher == nil {
		e.Close()
		return
	}
	e.mu.Lock()
	if !e.workerStarted && !e.closed.Load() {
		e.workerStarted = true
		e.wg.Add(1)
		go e.dispatchLoop(dispatcher)
	}
	e.mu.Unlock()
}

// IsAttached implements stack.LinkEndpoint.
func (e *Endpoint) IsAttached() bool {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.workerStarted && !e.closed.Load()
}

// Close stops packet dispatch and signals the peer. Call Wait() to finish cleanup.
func (e *Endpoint) Close() {
	if !e.closed.CompareAndSwap(false, true) {
		return
	}
	e.ch.Shutdown()
	e.mu.Lock()
	started := e.workerStarted
	e.mu.Unlock()
	if !started {
		e.ch.Release()
	}
}

// Wait implements stack.LinkEndpoint.
func (e *Endpoint) Wait() {
	e.wg.Wait()
}

// MTU implements stack.LinkEndpoint.
func (e *Endpoint) MTU() uint32 {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.mtu
}

// SetMTU implements stack.LinkEndpoint.
func (e *Endpoint) SetMTU(mtu uint32) {
	e.mu.Lock()
	e.mtu = mtu
	e.mu.Unlock()
}

// Capabilities implements stack.LinkEndpoint.
func (e *Endpoint) Capabilities() stack.LinkEndpointCapabilities {
	return e.caps
}

// MaxHeaderLength implements stack.LinkEndpoint.
func (*Endpoint) MaxHeaderLength() uint16 {
	return header.EthernetMinimumSize
}

// LinkAddress implements stack.LinkEndpoint.
func (e *Endpoint) LinkAddress() tcpip.LinkAddress {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.addr
}

// SetLinkAddress implements stack.LinkEndpoint.
func (e *Endpoint) SetLinkAddress(addr tcpip.LinkAddress) {
	e.mu.Lock()
	e.addr = addr
	e.mu.Unlock()
}

// ARPHardwareType implements stack.LinkEndpoint.
func (*Endpoint) ARPHardwareType() header.ARPHardwareType {
	return header.ARPHardwareEther
}

// AddHeader implements stack.LinkEndpoint.
func (*Endpoint) AddHeader(pkt *stack.PacketBuffer) {
	eth := header.Ethernet(pkt.LinkHeader().Push(header.EthernetMinimumSize))
	eth.Encode(&header.EthernetFields{
		SrcAddr: pkt.EgressRoute.LocalLinkAddress,
		DstAddr: pkt.EgressRoute.RemoteLinkAddress,
		Type:    pkt.NetworkProtocolNumber,
	})
}

// ParseHeader implements stack.LinkEndpoint.
func (*Endpoint) ParseHeader(pkt *stack.PacketBuffer) bool {
	_, ok := pkt.LinkHeader().Consume(header.EthernetMinimumSize)
	return ok
}

// SetOnCloseAction implements stack.LinkEndpoint.
func (*Endpoint) SetOnCloseAction(func()) {}

// GSOMaxSize implements stack.GSOEndpoint.
func (e *Endpoint) GSOMaxSize() uint32 {
	if e.hostGSO {
		return abi.GSOMaxSize
	}
	return tcpip.GVisorGSOMaxSize
}

// SupportedGSO implements stack.GSOEndpoint.
func (e *Endpoint) SupportedGSO() stack.SupportedGSO {
	if e.hostGSO {
		return stack.HostGSOSupported
	}
	return stack.GVisorGSOSupported
}

// WritePackets implements stack.LinkEndpoint.
func (e *Endpoint) WritePackets(pkts stack.PacketBufferList) (int, tcpip.Error) {
	if e.closed.Load() {
		return 0, &tcpip.ErrClosedForSend{}
	}
	n := e.ch.SendBatch(pkts)
	if n == 0 && pkts.Len() > 0 {
		return 0, &tcpip.ErrWouldBlock{}
	}
	return n, nil
}

func (e *Endpoint) dispatchLoop(dispatcher stack.NetworkDispatcher) {
	defer func() {
		e.ch.Release()
		e.wg.Done()
	}()
	for !e.closed.Load() {
		_, ok := e.ch.RecvBatch(defaultRecvBatch, func(hdr abi.FrameHeader, frame []byte) {
			DeliverEthernetFrame(dispatcher, e.LinkAddress(), hdr, frame)
		})
		if !ok {
			return
		}
	}
}

// DeliverEthernetFrame decodes one Ethernet frame carrying optional GRO/GSO
// metadata from a netring slot and delivers it into a gVisor NetworkDispatcher.
func DeliverEthernetFrame(dispatcher stack.NetworkDispatcher, localMAC tcpip.LinkAddress, hdr abi.FrameHeader, frame []byte) {
	if dispatcher == nil || len(frame) < header.EthernetMinimumSize {
		return
	}
	view := buffer.NewViewWithData(frame)
	pkt := stack.NewPacketBuffer(stack.PacketBufferOptions{
		Payload: buffer.MakeWithView(view),
	})
	if _, consumed := pkt.LinkHeader().Consume(header.EthernetMinimumSize); !consumed {
		pkt.DecRef()
		return
	}
	pkt.RXChecksumValidated = true
	if hdr.GSOSize > 0 {
		pkt.GROSegmentSize = hdr.GSOSize
	}
	eth := header.Ethernet(pkt.LinkHeader().Slice())
	pkt.PktType = classifyPacketType(eth.DestinationAddress(), localMAC)
	dispatcher.DeliverNetworkPacket(eth.Type(), pkt)
	pkt.DecRef()
}

func classifyPacketType(dst, local tcpip.LinkAddress) tcpip.PacketType {
	switch {
	case dst == header.EthernetBroadcastAddress:
		return tcpip.PacketBroadcast
	case header.IsMulticastEthernetAddress(dst):
		return tcpip.PacketMulticast
	case dst == local:
		return tcpip.PacketHost
	default:
		return tcpip.PacketOtherHost
	}
}
