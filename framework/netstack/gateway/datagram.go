//go:build linux || android

package gateway

import (
	"encoding/binary"
	"errors"
	"fmt"
	"net/netip"
	"os"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// 映射的老化时间取 Linux nf_conntrack 的缺省值：未见应答的 UDP 流与 ICMP
// 为 30 秒；收到应答 2 秒后仍有往来的 UDP 流视为数据流，为 120 秒。
const (
	unrepliedTimeout = 30 * time.Second
	streamTimeout    = 120 * time.Second
	streamDelay      = 2 * time.Second
	maxDatagram      = 65535
)

var (
	errClosing     = errors.New("网关正在关闭")
	errSocketLimit = errors.New("已达 Android socket 上限")
)

// flowKey 是 guest 的一个数据报来源；id 是 UDP 源端口或 ICMP echo 标识符。
type flowKey struct {
	nic   tcpip.NICID
	guest netip.Addr
	id    uint16
}

// datagramNAT 为 guest 的每个数据报来源分配一个 Android socket：映射与
// 目的地址无关，过滤依赖对端地址与端口（RFC 4787），对外表现与 Linux 的
// 源地址伪装一致。
type datagramNAT struct {
	g *Gateway
	// udp 区分 UDP 与 ICMP echo 的映射；socket 的地址族随 guest 的地址。
	udp     bool
	deliver func(m *mapping, from netip.AddrPort, message []byte, ttl uint8)

	mu       sync.RWMutex
	mappings map[flowKey]*mapping
}

func (n *datagramNAT) init(g *Gateway, udp bool, deliver func(*mapping, netip.AddrPort, []byte, uint8)) {
	n.g, n.udp, n.deliver = g, udp, deliver
	n.mappings = make(map[flowKey]*mapping)
}

// send 经 key 的映射把 guest 报文发往 to。pkt 是 guest 的原包，宿主报告
// 不可达时引用进 ICMP 错误。
func (n *datagramNAT) send(key flowKey, to netip.AddrPort, message []byte, pkt *stack.PacketBuffer) {
	now := n.g.now()
	n.mu.RLock()
	m := n.mappings[key]
	if m != nil {
		m.age.touch(now)
	}
	n.mu.RUnlock()
	if m == nil {
		n.mu.Lock()
		m = n.mappings[key]
		if m == nil {
			var err error
			if m, err = n.open(key, now); err != nil {
				n.mu.Unlock()
				if reason, ok := unreachableReason(err); ok {
					n.g.sendUnreachable(key.nic, reason, quote(pkt))
					return
				}
				if !errors.Is(err, errClosing) && !errors.Is(err, errSocketLimit) {
					limitedLog.Warningf("gateway: 为 %v:%d 打开 Android socket: %v", key.guest, key.id, err)
				}
				return
			}
			n.mappings[key] = m
		}
		m.age.touch(now)
		n.mu.Unlock()
	}
	m.allow(to, now)
	if n.udp {
		m.sendUDP(to, message, pkt)
		return
	}
	if err := m.write(message, to); err != nil {
		m.handleWriteErr(to, err, pkt)
	}
}

func (m *mapping) handleWriteErr(to netip.AddrPort, err error, pkt *stack.PacketBuffer) {
	if reason, ok := unreachableReason(err); ok {
		m.nat.g.sendUnreachable(m.key.nic, reason, quote(pkt))
		return
	}
	// 发送队列已满等错误按路由器丢包处理。
	log.Debugf("gateway: 发往 %v: %v", to, err)
}

// open 创建映射与它的接收 goroutine；调用者持有 n.mu。
func (n *datagramNAT) open(key flowKey, now time.Duration) (*mapping, error) {
	binding := n.g.bindingFor(key.guest)
	if binding.Pinned && binding.Handle == 0 {
		return nil, unix.ENETUNREACH
	}
	if !n.g.acquireSocket() {
		return nil, errSocketLimit
	}
	file, err := n.socket(familyOf(key.guest) == &ipv6Family, binding)
	if err != nil {
		n.g.releaseSocket()
		return nil, err
	}
	conn, err := file.SyscallConn()
	if err != nil {
		_ = file.Close() // 尚未使用的 socket。
		n.g.releaseSocket()
		return nil, err
	}
	m := &mapping{nat: n, key: key, file: file, conn: conn, peers: make(map[netip.AddrPort]time.Duration), prune: minPrune}
	m.age.touch(now)
	if !n.g.spawn(m.receive) {
		m.close()
		return nil, errClosing
	}
	return m, nil
}

// socket 打开一个报告收到的 TTL 或跳数限制的数据报 socket，并按需绑定到目标 Android 网络。
func (n *datagramNAT) socket(v6 bool, binding NetworkBinding) (*os.File, error) {
	domain, protocol, level, option := unix.AF_INET, unix.IPPROTO_ICMP, unix.IPPROTO_IP, unix.IP_RECVTTL
	if v6 {
		domain, protocol, level, option = unix.AF_INET6, unix.IPPROTO_ICMPV6, unix.IPPROTO_IPV6, unix.IPV6_RECVHOPLIMIT
	}
	if n.udp {
		protocol = unix.IPPROTO_UDP
	}
	fd, err := unix.Socket(domain, unix.SOCK_DGRAM|unix.SOCK_NONBLOCK|unix.SOCK_CLOEXEC, protocol)
	if err != nil {
		return nil, err
	}
	if err := unix.SetsockoptInt(fd, level, option, 1); err != nil {
		_ = unix.Close(fd) // 尚未使用的 socket。
		return nil, fmt.Errorf("接收 TTL 选项 %d/%d: %w", level, option, err)
	}
	if err := binding.BindSocketFD(fd); err != nil {
		_ = unix.Close(fd) // 尚未使用的 socket。
		return nil, err
	}
	if n.udp {
		tuneUDPSocketFD(fd)
	}
	return os.NewFile(uintptr(fd), "gateway"), nil
}

// expired 判断 m 是否已到老化时间；到期时从表中删除。
func (n *datagramNAT) expired(m *mapping) bool {
	n.mu.Lock()
	defer n.mu.Unlock()
	if deadline := m.deadline(); time.Now().Before(deadline) {
		return m.file.SetReadDeadline(deadline) != nil
	}
	if n.mappings[m.key] == m {
		delete(n.mappings, m.key)
	}
	return true
}

func (n *datagramNAT) remove(m *mapping) {
	n.mu.Lock()
	if n.mappings[m.key] == m {
		delete(n.mappings, m.key)
	}
	n.mu.Unlock()
	m.close()
}

func (n *datagramNAT) closeAll() {
	n.closeMatching(nil)
}

func (n *datagramNAT) closeMatching(match func(netip.Addr) bool) {
	n.mu.Lock()
	var doomed []*mapping
	for key, m := range n.mappings {
		if match == nil || match(key.guest) {
			delete(n.mappings, key)
			doomed = append(doomed, m)
		}
	}
	n.mu.Unlock()
	for _, m := range doomed {
		m.close()
	}
}

// flowAge 记录数据报流的往来时间（网关时钟），按 conntrack 的规则老化。
type flowAge struct {
	active  atomic.Int64
	replied atomic.Int64 // 首次应答；0 表示尚未收到
}

func (a *flowAge) touch(now time.Duration) {
	a.active.Store(int64(now))
}

func (a *flowAge) reply(now time.Duration) {
	a.active.Store(int64(now))
	a.replied.CompareAndSwap(0, int64(now))
}

// timeout 返回流的老化时长；stream 表示 UDP，可以升级为数据流。
func (a *flowAge) timeout(stream bool) time.Duration {
	replied := a.replied.Load()
	if stream && replied != 0 && time.Duration(a.active.Load()-replied) >= streamDelay {
		return streamTimeout
	}
	return unrepliedTimeout
}

func (a *flowAge) expiry(stream bool) time.Duration {
	return time.Duration(a.active.Load()) + a.timeout(stream)
}

// minPrune 是对端表开始清理过期项的大小；maxPeers 是单个映射保留的对端上限。
const (
	minPrune       = 16
	maxPeers       = 512
	udpTXQueueSize = 256
)

// mapping 是一个 guest 数据报来源与 Android socket 的绑定。
type mapping struct {
	nat    *datagramNAT
	key    flowKey
	file   *os.File
	conn   syscall.RawConn
	closed sync.Once
	age    flowAge

	mu sync.Mutex
	// peers 记录 guest 联系过的对端及最近一次往来，只接受其中未过期的
	// 对端发来的报文。表长到 prune 时清理过期项。
	peers map[netip.AddrPort]time.Duration
	prune int

	// UDP 突发合批发送状态：单包交互（UDP_RR / DNS）走直发快路径，连续突发
	// （QUIC / UDP_STREAM）切换为按需 sendmmsg 批量发送，队列排空后退出协程。
	txBurst   atomic.Uint32
	txMu      sync.Mutex
	txClosed  bool
	txRunning bool
	txQueue   []queuedDatagram
	txHead    int
	txCount   int
}

// close 关闭 socket，唤醒接收 goroutine；老化、接收出错与网关关闭都会调用。
func (m *mapping) close() {
	m.closed.Do(func() {
		m.clearTX(false)
		_ = m.file.Close() // 数据报 socket 的关闭没有待刷出的数据。
		m.nat.g.releaseSocket()
	})
}

func (m *mapping) clearTX(resetRunning bool) {
	m.txMu.Lock()
	m.txClosed = true
	if resetRunning {
		m.txRunning = false
	}
	for i := range m.txCount {
		idx := (m.txHead + i) % len(m.txQueue)
		putUDPPayload(m.txQueue[idx])
		m.txQueue[idx] = queuedDatagram{}
	}
	m.txHead = 0
	m.txCount = 0
	m.txMu.Unlock()
}

func (m *mapping) timeout() time.Duration {
	return m.age.timeout(m.nat.udp)
}

func (m *mapping) deadline() time.Time {
	return m.nat.g.epoch.Add(m.age.expiry(m.nat.udp))
}

func (m *mapping) peer(address netip.Addr, port uint16) netip.AddrPort {
	if !m.nat.udp {
		port = 0
	}
	return netip.AddrPortFrom(address, port)
}

func (m *mapping) allow(to netip.AddrPort, now time.Duration) {
	m.mu.Lock()
	defer m.mu.Unlock()
	peer := m.peer(to.Addr(), to.Port())
	m.peers[peer] = now
	if len(m.peers) < m.prune && len(m.peers) <= maxPeers {
		return
	}
	timeout := m.timeout()
	for p, last := range m.peers {
		if now-last >= timeout {
			delete(m.peers, p)
		}
	}
	for len(m.peers) > maxPeers {
		var oldest netip.AddrPort
		var oldestTime time.Duration
		first := true
		for p, last := range m.peers {
			if p == peer {
				continue
			}
			if first || last < oldestTime {
				oldest, oldestTime, first = p, last, false
			}
		}
		if first {
			break
		}
		delete(m.peers, oldest)
	}
	m.prune = min(max(minPrune, 2*len(m.peers)), maxPeers)
}

func (m *mapping) accept(from netip.AddrPort, now time.Duration) bool {
	m.mu.Lock()
	last, ok := m.peers[from]
	ok = ok && now-last < m.timeout()
	if ok {
		m.peers[from] = now
	}
	m.mu.Unlock()
	if ok {
		m.age.reply(now)
	}
	return ok
}

// write 不阻塞地发送：经 RawConn.Control 直接调 MSG_DONTWAIT Sendto，避免
// Go netpoller 写等待登记；socket 发送队列满时返回 EAGAIN，由调用者丢包。
func (m *mapping) write(message []byte, to netip.AddrPort) error {
	var address unix.Sockaddr = &unix.SockaddrInet6{Port: int(to.Port()), Addr: to.Addr().As16()}
	if to.Addr().Is4() {
		address = &unix.SockaddrInet4{Port: int(to.Port()), Addr: to.Addr().As4()}
	}
	var sendErr error
	if err := m.conn.Control(func(fd uintptr) {
		sendErr = unix.Sendto(int(fd), message, unix.MSG_DONTWAIT, address)
	}); err != nil {
		return err
	}
	return sendErr
}

// sendUDP 对单包请求/应答直发，对无应答间隔的连续突发按需启用 sendmmsg 批量发送。
func (m *mapping) sendUDP(to netip.AddrPort, message []byte, pkt *stack.PacketBuffer) {
	if m.txBurst.Add(1) == 1 {
		m.txMu.Lock()
		idle := !m.txRunning && m.txCount == 0 && !m.txClosed
		m.txMu.Unlock()
		if idle {
			if err := m.write(message, to); err != nil {
				m.handleWriteErr(to, err, pkt)
			}
			return
		}
	}
	item := cloneUDPPayload(message)
	item.to = to
	m.txMu.Lock()
	if m.txClosed || m.txCount >= udpTXQueueSize {
		m.txMu.Unlock()
		putUDPPayload(item)
		return
	}
	if m.txQueue == nil {
		m.txQueue = make([]queuedDatagram, udpTXQueueSize)
	}
	tail := (m.txHead + m.txCount) % len(m.txQueue)
	m.txQueue[tail] = item
	m.txCount++
	needSpawn := !m.txRunning
	if needSpawn {
		m.txRunning = true
	}
	m.txMu.Unlock()
	if needSpawn && !m.nat.g.spawn(m.drainTX) {
		m.clearTX(true)
	}
}

func (m *mapping) drainTX() {
	batch := sendBatchPool.Get().(*mmsgSendBatch)
	defer sendBatchPool.Put(batch)
	var items [mmsgBatchSize]queuedDatagram
	for {
		m.txMu.Lock()
		if m.txClosed || m.txCount == 0 {
			m.txRunning = false
			// 突发队列排空回空闲时复位连续发包计数，避免稀疏无应答流长期滞留批量路径。
			m.txBurst.Store(0)
			m.txMu.Unlock()
			return
		}
		n := min(m.txCount, mmsgBatchSize)
		for i := range n {
			idx := (m.txHead + i) % len(m.txQueue)
			items[i] = m.txQueue[idx]
			m.txQueue[idx] = queuedDatagram{}
		}
		m.txHead = (m.txHead + n) % len(m.txQueue)
		m.txCount -= n
		m.txMu.Unlock()

		m.writeBatch(batch, items[:n])
		for i := range n {
			putUDPPayload(items[i])
			items[i] = queuedDatagram{}
		}
	}
}

func (m *mapping) writeBatch(batch *mmsgSendBatch, items []queuedDatagram) {
	var failures [mmsgBatchSize]sendFailure
	failed := 0
	if err := m.conn.Control(func(fd uintptr) {
		failed = batch.send(int(fd), items, failures[:])
	}); err != nil {
		return
	}
	for i := range failed {
		f := failures[i]
		item := items[f.idx]
		if reason, ok := unreachableReason(f.errno); ok {
			m.nat.g.sendUnreachable(m.key.nic, reason, quoteUDP(m.key.guest, m.key.id, item.to, item.data))
			continue
		}
		log.Debugf("gateway: 批量发往 %v: %v", item.to, f.errno)
	}
}

func (m *mapping) receive() {
	defer m.nat.remove(m)
	if m.file.SetReadDeadline(m.deadline()) != nil {
		return
	}
	for {
		batch, n, err, recvErr := readMMsg(m.conn)
		if errors.Is(err, os.ErrDeadlineExceeded) {
			if m.nat.expired(m) {
				return
			}
			continue
		}
		if err != nil {
			return // Close 关闭了 socket。
		}
		if recvErr != nil {
			log.Debugf("gateway: %v:%d 的 Android socket: %v", m.key.guest, m.key.id, recvErr)
			return
		}
		if batch == nil {
			continue
		}
		now := m.nat.g.now()
		for i := range n {
			peerAddr, ok := batch.from(i)
			if !ok {
				continue
			}
			peer := m.peer(peerAddr.Addr(), peerAddr.Port())
			if m.accept(peer, now) {
				m.txBurst.Store(0)
				m.nat.deliver(m, peer, batch.payload(i), receivedTTL(batch.oob(i)))
			}
		}
		recvBatchPool.Put(batch)
	}
}

// receivedTTL 返回经网关这一跳之后的 TTL 或跳数限制。
func receivedTTL(oob []byte) uint8 {
	for len(oob) > 0 {
		hdr, data, rest, err := unix.ParseOneSocketControlMessage(oob)
		if err != nil {
			break
		}
		ttl := (hdr.Level == unix.IPPROTO_IP && hdr.Type == unix.IP_TTL) ||
			(hdr.Level == unix.IPPROTO_IPV6 && hdr.Type == unix.IPV6_HOPLIMIT)
		if ttl && len(data) >= 4 {
			return uint8(max(int32(binary.NativeEndian.Uint32(data))-1, 1))
		}
		oob = rest
	}
	return defaultTTL
}

// handleUDP 转发 guest 发往外部地址的 UDP。
func (g *Gateway) handleUDP(id stack.TransportEndpointID, pkt *stack.PacketBuffer) bool {
	switch g.classifyPacket(pkt.NICID, id.Remote.Addr(), id.Local.Addr()) {
	case DestLocal:
		if id.Local.Port() == 53 && id.Local.Addr() == familyOf(id.Local.Addr()).dns {
			g.handleDNSUDP(pkt.NICID, id, pkt)
			return true
		}
		return false // 没有监听者的端口，网关栈回 ICMP 端口不可达。
	case DestUnroutable:
		return true
	}
	data := pkt.Data()
	payload, ok := data.PullUp(data.Size())
	if !ok {
		payload = data.AsRange().ToSlice()
	}
	g.udp.send(flowKey{nic: pkt.NICID, guest: id.Remote.Addr(), id: id.Remote.Port()}, id.Local, payload, pkt)
	return true
}

// handleEcho 经 Android 的 ICMP 数据报 socket 转发 guest 的 echo 请求。
func (g *Gateway) handleEcho(id stack.TransportEndpointID, pkt *stack.PacketBuffer) bool {
	var ident uint16
	if pkt.NetworkProtocolNumber == header.IPv6ProtocolNumber {
		request := header.ICMPv6(pkt.TransportHeader().Slice())
		if request.Type() != header.ICMPv6EchoRequest {
			return false
		}
		ident = request.Ident()
	} else {
		request := header.ICMPv4(pkt.TransportHeader().Slice())
		if request.Type() != header.ICMPv4Echo {
			return false
		}
		ident = request.Ident()
	}
	switch g.classifyPacket(pkt.NICID, id.Remote.Addr(), id.Local.Addr()) {
	case DestLocal:
		return false // 网关栈应答自己的地址。
	case DestUnroutable:
		return true
	}
	// Android 内核把标识符改写为 socket 的端口，应答时换回 guest 的值。
	message := stack.PayloadSince(pkt.TransportHeader())
	defer message.Release()
	g.ping.send(flowKey{nic: pkt.NICID, guest: id.Remote.Addr(), id: ident}, netip.AddrPortFrom(id.Local.Addr(), 0), message.AsSlice(), pkt)
	return true
}

func (g *Gateway) deliverUDP(m *mapping, from netip.AddrPort, payload []byte, ttl uint8) {
	var hdr [header.UDPMinimumSize]byte
	header.UDP(hdr[:]).Encode(&header.UDPFields{
		SrcPort: from.Port(), DstPort: m.key.id, Length: uint16(header.UDPMinimumSize + len(payload)),
	})
	g.writeToGuest(m.key.nic, from.Addr(), m.key.guest, header.UDPProtocolNumber, ttl, hdr[:], payload)
}

// deliverEchoReply 把 Android ping socket 收到的 echo 应答交给 guest；
// ICMPv4 与 ICMPv6 的 echo 首部都是 8 字节。
func (g *Gateway) deliverEchoReply(m *mapping, from netip.AddrPort, message []byte, ttl uint8) {
	if len(message) < header.ICMPv4MinimumSize {
		return
	}
	reply, payload := message[:header.ICMPv4MinimumSize], message[header.ICMPv4MinimumSize:]
	protocol := header.ICMPv4ProtocolNumber
	if from.Addr().Is6() {
		header.ICMPv6(reply).SetIdent(m.key.id)
		protocol = header.ICMPv6ProtocolNumber
	} else {
		header.ICMPv4(reply).SetIdent(m.key.id)
	}
	g.writeToGuest(m.key.nic, from.Addr(), m.key.guest, protocol, ttl, reply, payload)
}
