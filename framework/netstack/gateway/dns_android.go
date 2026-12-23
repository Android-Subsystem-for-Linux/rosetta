//go:build android && cgo

package gateway

/*
#cgo LDFLAGS: -landroid
#include <android/multinetwork.h>
#include <stdint.h>
*/
import "C"

import (
	"context"
	"unsafe"

	"golang.org/x/net/dns/dnsmessage"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/waiter"
)

// androidDNSMaxPacket 对齐 AOSP resolv 的 MAXPACKET（8192 B），容纳 EDNS0 / DNSSEC 大包。
const androidDNSMaxPacket = 8192

func exchangeSystemDNS(ctx context.Context, netHandle uint64, query []byte, _ dnsmessage.Question) (dnsExchangeResult, error) {
	if err := ctx.Err(); err != nil {
		return dnsExchangeResult{}, err
	}
	if len(query) == 0 {
		return dnsExchangeResult{}, unix.EINVAL
	}
	fd := int(C.android_res_nsend(
		C.net_handle_t(netHandle),
		(*C.uint8_t)(unsafe.Pointer(&query[0])),
		C.size_t(len(query)),
		0,
	))
	if fd < 0 {
		return dnsExchangeResult{}, unix.Errno(-fd)
	}
	if err := waitDNSResultFD(ctx, int32(fd)); err != nil {
		C.android_res_cancel(C.int(fd))
		return dnsExchangeResult{}, err
	}
	buf := make([]byte, androidDNSMaxPacket)
	var rcode C.int
	n := int(C.android_res_nresult(
		C.int(fd),
		&rcode,
		(*C.uint8_t)(unsafe.Pointer(&buf[0])),
		C.size_t(len(buf)),
	))
	if n < 0 {
		return dnsExchangeResult{}, unix.Errno(-n)
	}
	if n > len(buf) {
		return dnsExchangeResult{rcode: dnsmessage.RCode(rcode), truncated: true}, nil
	}
	return dnsExchangeResult{wire: buf[:n], rcode: dnsmessage.RCode(rcode)}, nil
}

func waitDNSResultFD(ctx context.Context, fd int32) error {
	var queue waiter.Queue
	mask := waiter.ReadableEvents | waiter.EventErr | waiter.EventHUp
	entry, ch := waiter.NewChannelEntry(mask)
	queue.EventRegister(&entry)
	defer queue.EventUnregister(&entry)

	if err := fdnotifier.AddFD(fd, &queue); err != nil {
		return err
	}
	defer fdnotifier.RemoveFD(fd)

	// AddFD 采用 EPOLLET；注册后立即非阻塞探测一次，补齐结果在 AddFD 前已就绪的竞态。
	if fdnotifier.NonBlockingPoll(fd, mask)&mask != 0 {
		return nil
	}
	select {
	case <-ch:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}
