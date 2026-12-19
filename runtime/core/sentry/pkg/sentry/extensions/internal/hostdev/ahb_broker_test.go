//go:build linux || android

package hostdev

import (
	"sync"
	"sync/atomic"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

func TestAhbBrokerCachesAndInvalidatesChannels(t *testing.T) {
	broker := NewAhbBroker()

	var prodCalls atomic.Int32
	var consCalls atomic.Int32
	attachProd := func(ctrlFD, sideFD int) (uint64, error) {
		if ctrlFD < 0 || sideFD < 0 {
			return 0, linuxerr.EBADF
		}
		// Verify both FDs are valid open sockets during attach.
		if _, err := unix.GetsockoptInt(ctrlFD, unix.SOL_SOCKET, unix.SO_TYPE); err != nil {
			return 0, err
		}
		if _, err := unix.GetsockoptInt(sideFD, unix.SOL_SOCKET, unix.SO_TYPE); err != nil {
			return 0, err
		}
		return uint64(100 + prodCalls.Add(1)), nil
	}
	attachCons := func(ctrlFD, sideFD int) (uint64, error) {
		if ctrlFD < 0 || sideFD < 0 {
			return 0, linuxerr.EBADF
		}
		return uint64(200 + consCalls.Add(1)), nil
	}

	// Concurrent callers on the same pair must single-flight and share one handshake.
	var wg sync.WaitGroup
	results := make([]AhbChannel, 8)
	errs := make([]error, 8)
	for i := range results {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			results[idx], errs[idx] = broker.EnsureChannel("camera:/run/camera", "codec:/run/video", attachProd, attachCons)
		}(i)
	}
	wg.Wait()

	for i, err := range errs {
		if err != nil {
			t.Fatalf("caller %d failed: %v", i, err)
		}
		if results[i].ProducerPeerID != 101 || results[i].ConsumerChannelID != 201 {
			t.Fatalf("caller %d got %+v, want {101 201}", i, results[i])
		}
	}
	if prodCalls.Load() != 1 || consCalls.Load() != 1 {
		t.Fatalf("attach calls = (%d, %d), want (1, 1)", prodCalls.Load(), consCalls.Load())
	}

	// InvalidateKey drops the cached entry so the next EnsureChannel re-attaches.
	broker.InvalidateKey("camera:/run/camera")
	ch2, err := broker.EnsureChannel("camera:/run/camera", "codec:/run/video", attachProd, attachCons)
	if err != nil {
		t.Fatalf("EnsureChannel after invalidate: %v", err)
	}
	if ch2.ProducerPeerID != 102 || ch2.ConsumerChannelID != 202 {
		t.Fatalf("re-attached channel = %+v, want {102 202}", ch2)
	}
}
