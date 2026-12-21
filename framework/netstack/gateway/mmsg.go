//go:build linux || android

package gateway

import (
	"bytes"
	"encoding/binary"
	"math/bits"
	"net"
	"net/netip"
	"os"
	"runtime"
	"strconv"
	"sync"
	"syscall"
	"unsafe"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/rawfile"
)

const (
	// UDPSocketBufferBytes 是宿主 UDP socket 请求的收发缓冲区目标大小（4 MiB）。
	// 内核会自动钳制到 rmem_max / wmem_max，设值失败时忽略，不影响建链。
	UDPSocketBufferBytes = 4 << 20

	mmsgBatchSize       = 32
	sockaddrStorageSize = 128 // Linux struct sockaddr_storage = 128 字节
	udpSmallBufCap      = 2048
	// recvSlotStride 对齐 4 KiB / 16 KiB 系统页且 >= maxDatagram，使匿名 mmap
	// 槽位仅在收到超大报（>1 页）时按需缺页，常规 MTU 包只触碰每槽首页。
	recvSlotStride = 65536
)

var (
	mmsgOOBSize  = max(64, unix.CmsgSpace(unix.SizeofInet6Pktinfo))
	recvPageSize = os.Getpagesize()
)

// UDPPacket 是批量接收到的单条宿主 UDP 数据报视图，仅在单次回调期间有效。
type UDPPacket struct {
	Payload []byte
	OOB     []byte
	From    netip.AddrPort
}

// TuneUDPSocketBuffers 尽力调大宿主 UDP 连接的 SO_RCVBUF 与 SO_SNDBUF，
// 降低 QUIC/UDP 突发流量在宿主内核队列上的尾丢包。
func TuneUDPSocketBuffers(conn *net.UDPConn) {
	if conn == nil {
		return
	}
	_ = conn.SetReadBuffer(UDPSocketBufferBytes)
	_ = conn.SetWriteBuffer(UDPSocketBufferBytes)
}

func tuneUDPSocketFD(fd int) {
	_ = unix.SetsockoptInt(fd, unix.SOL_SOCKET, unix.SO_RCVBUF, UDPSocketBufferBytes)
	_ = unix.SetsockoptInt(fd, unix.SOL_SOCKET, unix.SO_SNDBUF, UDPSocketBufferBytes)
}

type mmsgRecvBatch struct {
	hdrs          [mmsgBatchSize]rawfile.MMsgHdr
	iovs          [mmsgBatchSize]unix.Iovec
	names         [mmsgBatchSize][sockaddrStorageSize]byte
	oobs          []byte
	data          []byte
	mmapped       bool
	oversizedMask uint32
}

var recvBatchPool = sync.Pool{
	New: func() any {
		// 使用按需缺页的匿名 mmap 承载 32×64 KiB 接收槽：保留完整 65535 B UDP/ICMP
		// 承载能力（避免截断回环/分片/EDNS0 大报），同时免去每批 2.1 MiB Go 堆分配与
		// 全零化常驻内存；GC 回收池对象时由 runtime.AddCleanup 归还映射。
		data, err := unix.Mmap(
			-1, 0,
			mmsgBatchSize*recvSlotStride,
			unix.PROT_READ|unix.PROT_WRITE,
			unix.MAP_PRIVATE|unix.MAP_ANONYMOUS,
		)
		mmapped := err == nil
		if !mmapped {
			data = make([]byte, mmsgBatchSize*recvSlotStride)
		}
		b := &mmsgRecvBatch{
			oobs:    make([]byte, mmsgBatchSize*mmsgOOBSize),
			data:    data,
			mmapped: mmapped,
		}
		if mmapped {
			runtime.AddCleanup(b, func(mem []byte) {
				_ = unix.Munmap(mem)
			}, data)
		}
		for i := range mmsgBatchSize {
			b.iovs[i].Base = &b.data[i*recvSlotStride]
			b.iovs[i].SetLen(maxDatagram)
			b.hdrs[i].Msg = unix.Msghdr{
				Name:    &b.names[i][0],
				Iov:     &b.iovs[i],
				Iovlen:  1,
				Control: &b.oobs[i*mmsgOOBSize],
			}
		}
		return b
	},
}

func getRecvBatch() *mmsgRecvBatch {
	return recvBatchPool.Get().(*mmsgRecvBatch)
}

func (b *mmsgRecvBatch) releaseOversizedPages() {
	if b.oversizedMask == 0 {
		return
	}
	if b.mmapped && recvPageSize > 0 && recvPageSize < recvSlotStride {
		mask := b.oversizedMask
		for mask != 0 {
			i := bits.TrailingZeros32(mask)
			mask &= mask - 1
			start := i*recvSlotStride + recvPageSize
			end := (i + 1) * recvSlotStride
			_ = unix.Madvise(b.data[start:end], unix.MADV_DONTNEED)
		}
	}
	b.oversizedMask = 0
}

func putRecvBatch(b *mmsgRecvBatch) {
	b.releaseOversizedPages()
	recvBatchPool.Put(b)
}

func (b *mmsgRecvBatch) recv(fd int) (int, unix.Errno) {
	for i := range mmsgBatchSize {
		b.hdrs[i].Msg.Namelen = sockaddrStorageSize
		b.hdrs[i].Msg.Controllen = uint64(mmsgOOBSize)
		b.hdrs[i].Msg.Flags = 0
		b.hdrs[i].Len = 0
	}
	for {
		// SAFETY: b 及其内嵌数组与切片存活至 runtime.KeepAlive(b) 之后，
		// mmap 映射由 runtime.AddCleanup 绑定至 b 的生命周期，且所有缓冲区长度与 hdrs 描述一致。
		n, _, errno := unix.RawSyscall6(
			unix.SYS_RECVMMSG,
			uintptr(fd),
			uintptr(unsafe.Pointer(&b.hdrs[0])),
			uintptr(len(b.hdrs)),
			unix.MSG_DONTWAIT,
			0,
			0,
		)
		runtime.KeepAlive(b)
		if errno == unix.EINTR {
			continue
		}
		if errno != 0 {
			return 0, errno
		}
		count := int(n)
		if b.mmapped && recvPageSize > 0 && recvPageSize < recvSlotStride {
			var mask uint32
			for i := range count {
				if int(b.hdrs[i].Len) > recvPageSize {
					mask |= 1 << uint(i)
				}
			}
			b.oversizedMask = mask
		}
		return count, 0
	}
}

func (b *mmsgRecvBatch) payload(i int) []byte {
	n := min(int(b.hdrs[i].Len), maxDatagram)
	start := i * recvSlotStride
	return b.data[start : start+n]
}

func (b *mmsgRecvBatch) oob(i int) []byte {
	n := min(int(b.hdrs[i].Msg.Controllen), mmsgOOBSize)
	start := i * mmsgOOBSize
	return b.oobs[start : start+n]
}

func (b *mmsgRecvBatch) from(i int) (netip.AddrPort, bool) {
	n := min(int(b.hdrs[i].Msg.Namelen), sockaddrStorageSize)
	return decodeSockaddr(b.names[i][:n])
}

// readMMsg 经 RawConn 非阻塞批量读取数据报；等待可读期间不持有批量缓冲。
func readMMsg(raw syscall.RawConn) (*mmsgRecvBatch, int, error, error) {
	var (
		batch   *mmsgRecvBatch
		n       int
		recvErr error
	)
	err := raw.Read(func(fd uintptr) bool {
		b := getRecvBatch()
		count, errno := b.recv(int(fd))
		if errno == unix.EAGAIN || errno == unix.EWOULDBLOCK {
			putRecvBatch(b)
			return false
		}
		if errno != 0 {
			putRecvBatch(b)
			recvErr = errno
			return true
		}
		batch = b
		n = count
		return true
	})
	if err != nil && batch != nil {
		putRecvBatch(batch)
		batch = nil
		n = 0
	}
	return batch, n, err, recvErr
}

// NewUDPBatchReader 返回基于 recvmmsg 的批量读取函数，供 UDPForwarderConfig.ReadBatch 使用。
// 空闲等待可读时不占用批量缓冲；单次唤醒最多经一次系统调用排空 32 个数据报。
func NewUDPBatchReader(conn *net.UDPConn, onErr func(error)) func(func(UDPPacket)) error {
	raw, rawErr := conn.SyscallConn()
	return func(deliver func(UDPPacket)) error {
		if rawErr != nil {
			if onErr != nil {
				onErr(rawErr)
			}
			return rawErr
		}
		batch, n, err, recvErr := readMMsg(raw)
		if err != nil {
			if onErr != nil {
				onErr(err)
			}
			return err
		}
		if recvErr != nil {
			if onErr != nil {
				onErr(recvErr)
			}
			return recvErr
		}
		if batch == nil {
			return nil
		}
		defer putRecvBatch(batch)
		for i := range n {
			from, ok := batch.from(i)
			if !ok {
				continue
			}
			deliver(UDPPacket{
				Payload: batch.payload(i),
				OOB:     batch.oob(i),
				From:    from,
			})
		}
		return nil
	}
}

type queuedDatagram struct {
	to      netip.AddrPort
	data    []byte
	poolBuf *[]byte // 非空时归还 udpPayloadPool，避免放回时的切片头逃逸分配
}

var udpPayloadPool = sync.Pool{
	New: func() any {
		buf := make([]byte, udpSmallBufCap)
		return &buf
	},
}

func cloneUDPPayload(src []byte) queuedDatagram {
	if len(src) <= udpSmallBufCap {
		bp := udpPayloadPool.Get().(*[]byte)
		buf := (*bp)[:len(src)]
		copy(buf, src)
		return queuedDatagram{data: buf, poolBuf: bp}
	}
	return queuedDatagram{data: bytes.Clone(src)}
}

func putUDPPayload(item queuedDatagram) {
	if item.poolBuf == nil {
		return
	}
	udpPayloadPool.Put(item.poolBuf)
}

type sendFailure struct {
	idx   int
	errno unix.Errno
}

type mmsgSendBatch struct {
	hdrs  [mmsgBatchSize]rawfile.MMsgHdr
	iovs  [mmsgBatchSize]unix.Iovec
	names [mmsgBatchSize][sockaddrStorageSize]byte
}

var sendBatchPool = sync.Pool{
	New: func() any {
		b := &mmsgSendBatch{}
		for i := range mmsgBatchSize {
			b.hdrs[i].Msg = unix.Msghdr{
				Name:   &b.names[i][0],
				Iov:    &b.iovs[i],
				Iovlen: 1,
			}
		}
		return b
	},
}

func (b *mmsgSendBatch) send(fd int, items []queuedDatagram, failures []sendFailure) int {
	count := len(items)
	if count == 0 {
		return 0
	}
	defer func() {
		// 释放指向 payload 底层数组的指针，防止空闲池对象固定旧缓冲。
		for i := range count {
			b.iovs[i].Base = nil
		}
	}()
	for i, item := range items {
		b.hdrs[i].Msg.Namelen = encodeSockaddr(&b.names[i], item.to)
		if len(item.data) > 0 {
			b.iovs[i].Base = &item.data[0]
			b.iovs[i].SetLen(len(item.data))
			b.hdrs[i].Msg.Iovlen = 1
		} else {
			b.iovs[i].Base = nil
			b.iovs[i].SetLen(0)
			b.hdrs[i].Msg.Iovlen = 0
		}
		b.hdrs[i].Len = 0
	}
	total, failed := 0, 0
	for total < count {
		sent, errno := rawfile.NonBlockingSendMMsg(fd, b.hdrs[total:count])
		runtime.KeepAlive(b)
		runtime.KeepAlive(items)
		if errno == unix.EINTR {
			continue
		}
		if errno != 0 {
			if isSocketWideSendErr(errno) {
				return failed
			}
			// 单条目的地址错误（如 ENETUNREACH/EACCES/EMSGSIZE）记录后跳过，不连带丢弃后续有效报。
			if failed < len(failures) {
				failures[failed] = sendFailure{idx: total, errno: errno}
				failed++
			}
			total++
			continue
		}
		if sent <= 0 {
			return failed
		}
		total += sent
	}
	return failed
}

func isSocketWideSendErr(errno unix.Errno) bool {
	switch errno {
	case unix.EAGAIN, unix.ENOBUFS, unix.EBADF, unix.ENOTSOCK:
		return true
	default:
		return false
	}
}

func decodeSockaddr(raw []byte) (netip.AddrPort, bool) {
	if len(raw) < 2 {
		return netip.AddrPort{}, false
	}
	switch binary.NativeEndian.Uint16(raw[0:2]) {
	case unix.AF_INET:
		if len(raw) < 8 {
			return netip.AddrPort{}, false
		}
		port := binary.BigEndian.Uint16(raw[2:4])
		addr := netip.AddrFrom4([4]byte(raw[4:8]))
		return netip.AddrPortFrom(addr, port), true
	case unix.AF_INET6:
		if len(raw) < 28 {
			return netip.AddrPort{}, false
		}
		port := binary.BigEndian.Uint16(raw[2:4])
		addr := netip.AddrFrom16([16]byte(raw[8:24])).Unmap()
		if addr.Is6() && addr.IsLinkLocalUnicast() {
			if scopeID := binary.NativeEndian.Uint32(raw[24:28]); scopeID != 0 {
				addr = addr.WithZone(strconv.FormatUint(uint64(scopeID), 10))
			}
		}
		return netip.AddrPortFrom(addr, port), true
	default:
		return netip.AddrPort{}, false
	}
}

func encodeSockaddr(dst *[sockaddrStorageSize]byte, to netip.AddrPort) uint32 {
	if to.Addr().Is4() {
		clear(dst[:16])
		binary.NativeEndian.PutUint16(dst[0:2], unix.AF_INET)
		binary.BigEndian.PutUint16(dst[2:4], to.Port())
		addr := to.Addr().As4()
		copy(dst[4:8], addr[:])
		return 16
	}
	clear(dst[:28])
	binary.NativeEndian.PutUint16(dst[0:2], unix.AF_INET6)
	binary.BigEndian.PutUint16(dst[2:4], to.Port())
	addr := to.Addr().As16()
	copy(dst[8:24], addr[:])
	return 28
}
