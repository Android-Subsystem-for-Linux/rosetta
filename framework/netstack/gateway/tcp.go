//go:build linux || android

package gateway

import (
	"errors"
	"net"
	"sync"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/adapters/gonet"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
	"gvisor.dev/gvisor/pkg/tcpip/transport/tcp"
	"gvisor.dev/gvisor/pkg/waiter"
)

// maxPendingConnects 限制同时等待 Android connect 的 guest SYN，与 Linux
// 默认的 tcp_max_syn_backlog 相同；超出的 SYN 丢弃，由 guest 重传。
const maxPendingConnects = 1024

type pendingSYN struct {
	nic    tcpip.NICID
	quoted []byte
}

// tcpNAT 终结 guest 的 TCP：先以 Android socket 连接目的地址，连上后才与
// guest 完成握手，随后双向转发。
type tcpNAT struct {
	g         *Gateway
	forwarder *tcp.Forwarder
	// Android 不使用 KeepAlive 探测，与 Linux socket 的缺省一致。
	dialer net.Dialer

	mu sync.Mutex
	// pending 保存正在连接的 SYN 的入口 NIC 与 IP/TCP 头，连接失败时
	// 引用进 ICMP 错误，guest 据此按序号匹配连接。
	pending map[stack.TransportEndpointID]pendingSYN
}

func (t *tcpNAT) init(g *Gateway) {
	t.g = g
	t.forwarder = tcp.NewForwarder(g.stack, 0, maxPendingConnects, t.connect)
	t.dialer.KeepAlive = -1
	t.pending = make(map[stack.TransportEndpointID]pendingSYN)
}

func (t *tcpNAT) handle(id stack.TransportEndpointID, pkt *stack.PacketBuffer) bool {
	switch t.g.classifyPacket(pkt.NICID, id.Remote.Addr(), id.Local.Addr()) {
	case DestLocal:
		return false
	case DestUnroutable:
		return true
	}
	if flags := header.TCP(pkt.TransportHeader().Slice()).Flags(); flags&(header.TCPFlagSyn|header.TCPFlagAck) != header.TCPFlagSyn {
		return false // 没有对应连接的段，由网关栈回 RST。
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if _, ok := t.pending[id]; ok || len(t.pending) >= maxPendingConnects || !t.g.acquire() {
		return true
	}
	t.pending[id] = pendingSYN{nic: pkt.NICID, quoted: quote(pkt)}
	// 未完成的 SYN 由 forwarder 交给 connect，pending 与 forwarder 的
	// 在途表同步增删，forwarder 不会因在途重复而不调用 connect。
	if !t.forwarder.HandlePacket(id, pkt) {
		delete(t.pending, id)
		t.g.tasks.Done()
		return false
	}
	return true
}

func (t *tcpNAT) connect(request *tcp.ForwarderRequest) {
	defer t.g.tasks.Done()
	id := request.ID()
	t.mu.Lock()
	syn := t.pending[id]
	t.mu.Unlock()
	// forwarder 在 Complete 时删除在途记录，此后才能删除 pending。
	complete := func(reset bool) {
		request.Complete(reset)
		t.mu.Lock()
		delete(t.pending, id)
		t.mu.Unlock()
	}
	binding := t.g.bindingFor(id.Remote.Addr())
	if binding.Pinned && binding.Handle == 0 {
		complete(false)
		t.g.sendUnreachable(syn.nic, networkUnreachable, syn.quoted)
		return
	}
	if !t.g.acquireSocket() {
		complete(false)
		return
	}
	defer t.g.releaseSocket()
	destination := id.Local
	dialer := t.dialer
	if binding.Pinned {
		dialer.Control = binding.DialControl()
	}
	host, err := dialer.DialContext(t.g.ctx, "tcp", destination.String())
	if err != nil {
		reason, unreachable := unreachableReason(err)
		switch {
		case errors.Is(err, unix.ECONNREFUSED):
			complete(true)
		case unreachable:
			complete(false)
			t.g.sendUnreachable(syn.nic, reason, syn.quoted)
		case errors.Is(err, unix.ETIMEDOUT) || t.g.ctx.Err() != nil:
			complete(false) // 不回包，guest 按自己的重传超时结束。
		default:
			complete(true)
			limitedLog.Warningf("gateway: 连接 %v: %v", destination, err)
			return
		}
		log.Debugf("gateway: 连接 %v: %v", destination, err)
		return
	}
	var queue waiter.Queue
	endpoint, tcpErr := request.CreateEndpoint(&queue)
	complete(false)
	if tcpErr != nil {
		_ = host.Close() // guest 已放弃握手，这条连接没有读写过。
		log.Debugf("gateway: 与 guest 握手 %v: %v", destination, tcpErr)
		return
	}
	if err := Relay(t.g.ctx, host.(*net.TCPConn), gonet.NewTCPConn(&queue, endpoint), endpoint); err != nil {
		log.Debugf("gateway: 转发 %v: %v", destination, err)
	}
}
