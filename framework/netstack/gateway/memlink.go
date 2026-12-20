//go:build linux || android

package gateway

import (
	"sync"
	"sync/atomic"
	"time"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/netring"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

const (
	memLinkQueueSize    = 1024
	memLinkBackpressure = 5 * time.Millisecond
)

type memPacket struct {
	proto tcpip.NetworkProtocolNumber
	pkt   *stack.PacketBuffer
}

type memLinkPairState struct {
	mu      sync.RWMutex
	closed  bool
	closeCh chan struct{}
	wg      sync.WaitGroup
}

// memLink 是同进程内双端内存链路的一端，替代上游 veth：收发各用独立队列
// 与独立投递协程，复用 PacketBuffer 引用计数视图（零 DeepClone）并声明
// HostGSOSupported（64 KiB 超级包）与收发校验和卸载。
type memLink struct {
	pair    *memLinkPairState
	peer    *memLink
	rx      chan memPacket
	spaceCh chan struct{}
	waiters atomic.Int32

	mu            sync.RWMutex
	mtu           uint32
	addr          tcpip.LinkAddress
	workerStarted bool
	onCloseAction func()
}

var (
	_ stack.LinkEndpoint = (*memLink)(nil)
	_ stack.GSOEndpoint  = (*memLink)(nil)
)

func newMemLinkPair(linkMTU uint32) (*memLink, *memLink) {
	state := &memLinkPairState{closeCh: make(chan struct{})}
	addrA := tcpip.GetRandMacAddr()
	addrB := tcpip.GetRandMacAddr()
	for addrB == addrA {
		addrB = tcpip.GetRandMacAddr()
	}
	a := &memLink{pair: state, rx: make(chan memPacket, memLinkQueueSize), spaceCh: make(chan struct{}, 1), mtu: linkMTU, addr: addrA}
	b := &memLink{pair: state, rx: make(chan memPacket, memLinkQueueSize), spaceCh: make(chan struct{}, 1), mtu: linkMTU, addr: addrB}
	a.peer = b
	b.peer = a
	return a, b
}

func (e *memLink) Attach(dispatcher stack.NetworkDispatcher) {
	if dispatcher == nil {
		e.Close()
		return
	}
	e.pair.mu.Lock()
	defer e.pair.mu.Unlock()
	if e.pair.closed {
		return
	}
	e.mu.Lock()
	if !e.workerStarted {
		e.workerStarted = true
		e.pair.wg.Add(1)
		go e.dispatchLoop(dispatcher)
	}
	e.mu.Unlock()
}

func (e *memLink) dispatchLoop(dispatcher stack.NetworkDispatcher) {
	defer e.pair.wg.Done()
	for item := range e.rx {
		if e.waiters.Load() > 0 {
			select {
			case e.spaceCh <- struct{}{}:
			default:
			}
		}
		dispatcher.DeliverNetworkPacket(item.proto, item.pkt)
		item.pkt.DecRef()
	}
}

func (e *memLink) IsAttached() bool {
	e.pair.mu.RLock()
	closed := e.pair.closed
	e.pair.mu.RUnlock()
	if closed {
		return false
	}
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.workerStarted
}

func (e *memLink) Close() {
	e.pair.mu.Lock()
	if e.pair.closed {
		e.pair.mu.Unlock()
		return
	}
	e.pair.closed = true
	close(e.pair.closeCh)
	close(e.rx)
	close(e.peer.rx)
	e.pair.mu.Unlock()
	e.runOnCloseAction()
	e.peer.runOnCloseAction()
	// 若某一端从未 Attach，排空其未消费包避免引用计数泄漏。
	e.drainIfUnattached()
	e.peer.drainIfUnattached()
}

func (e *memLink) runOnCloseAction() {
	e.mu.Lock()
	action := e.onCloseAction
	e.onCloseAction = nil
	e.mu.Unlock()
	if action != nil {
		action()
	}
}

func (e *memLink) drainIfUnattached() {
	e.mu.RLock()
	started := e.workerStarted
	e.mu.RUnlock()
	if started {
		return
	}
	for item := range e.rx {
		item.pkt.DecRef()
	}
}

func (e *memLink) Wait() {
	e.pair.wg.Wait()
}

func (e *memLink) MTU() uint32 {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.mtu
}

func (e *memLink) SetMTU(linkMTU uint32) {
	e.mu.Lock()
	e.mtu = linkMTU
	e.mu.Unlock()
}

func (*memLink) Capabilities() stack.LinkEndpointCapabilities {
	return stack.CapabilityRXChecksumOffload | stack.CapabilityTXChecksumOffload | stack.CapabilitySaveRestore
}

func (*memLink) MaxHeaderLength() uint16 { return 0 }

func (e *memLink) LinkAddress() tcpip.LinkAddress {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.addr
}

func (e *memLink) SetLinkAddress(addr tcpip.LinkAddress) {
	e.mu.Lock()
	e.addr = addr
	e.mu.Unlock()
}

func (*memLink) ARPHardwareType() header.ARPHardwareType { return header.ARPHardwareNone }
func (*memLink) AddHeader(*stack.PacketBuffer)           {}
func (*memLink) ParseHeader(*stack.PacketBuffer) bool    { return true }
func (e *memLink) SetOnCloseAction(action func()) {
	e.mu.Lock()
	e.onCloseAction = action
	e.mu.Unlock()
}

func (*memLink) GSOMaxSize() uint32               { return abi.GSOMaxSize }
func (*memLink) SupportedGSO() stack.SupportedGSO { return stack.HostGSOSupported }

func (e *memLink) WritePackets(pkts stack.PacketBufferList) (int, tcpip.Error) {
	n := 0
	for _, pkt := range pkts.AsSlice() {
		// gateway 栈不启用 iptables/NAT 改写，且 TX 首部由 ReserveHeaderBytes 独立分配，
		// 因此可安全复用引用计数视图（零 DeepClone）向对端投递。
		newPkt := stack.NewPacketBuffer(stack.PacketBufferOptions{
			Payload: pkt.ToBuffer(),
		})
		newPkt.RXChecksumValidated = true
		if pkt.GSOOptions.Type != stack.GSONone {
			newPkt.GROSegmentSize = pkt.GSOOptions.MSS
		}
		ok, closed := e.enqueue(memPacket{proto: pkt.NetworkProtocolNumber, pkt: newPkt})
		if ok {
			n++
			continue
		}
		newPkt.DecRef()
		if closed {
			return n, nil
		}
		return n, &tcpip.ErrNoBufferSpace{}
	}
	return n, nil
}

func (e *memLink) enqueue(item memPacket) (bool, bool) {
	e.pair.mu.RLock()
	if e.pair.closed {
		e.pair.mu.RUnlock()
		return false, true
	}
	select {
	case e.peer.rx <- item:
		e.pair.mu.RUnlock()
		return true, false
	default:
	}
	e.pair.mu.RUnlock()

	// 队列已满时进行有界背压等待，抑制突发 UDP 过度自旋丢包；
	// 期间不持 pair.mu，closeCh 可立即唤醒且超时上限防止双向互锁。
	timer := time.NewTimer(memLinkBackpressure)
	defer timer.Stop()
	e.peer.waiters.Add(1)
	defer e.peer.waiters.Add(-1)
	for {
		e.pair.mu.RLock()
		if e.pair.closed {
			e.pair.mu.RUnlock()
			return false, true
		}
		select {
		case e.peer.rx <- item:
			e.pair.mu.RUnlock()
			return true, false
		default:
		}
		e.pair.mu.RUnlock()

		select {
		case <-e.peer.spaceCh:
		case <-e.pair.closeCh:
			return false, true
		case <-timer.C:
			return false, false
		}
	}
}
