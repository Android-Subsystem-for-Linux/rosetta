//go:build arm64

package asl

import "sync/atomic"

const (
	typicalCNTFRQ      = 24 * 1000 * 1000
	deepSleepTimeoutNS = uint64(20_000)
	handshakeTimeoutNS = uint64(500)
)

func spinloop()
func cputicks() int64
func getCNTFRQ() int64

func cputicksFreq() uint64 {
	if freq := getCNTFRQ(); freq > 0 {
		return uint64(freq)
	}
	return typicalCNTFRQ
}

func nsToTicks(ns, freq uint64) uint64 {
	// Split quotient/remainder to avoid uint64 overflow at high counter rates.
	const nsPerSec = 1_000_000_000
	ticks := (ns/nsPerSec)*freq + ((ns%nsPerSec)*freq)/nsPerSec
	if ticks == 0 {
		return 1
	}
	return ticks
}

// adaptiveSpin tracks the recent wait duration against the slow-path futex
// wake penalty and chooses a spin limit (up to 16x wake penalty).
type adaptiveSpin struct {
	base  uint64
	wait  atomic.Uint64
	wake  atomic.Uint64
	limit atomic.Uint64
}

func (a *adaptiveSpin) init(baseTicks uint64) {
	a.base = baseTicks
	a.wait.Store(0)
	a.wake.Store(baseTicks)
	a.limit.Store(baseTicks)
}

//go:nosplit
func (a *adaptiveSpin) timeout() uint64 {
	return a.limit.Load()
}

// record folds a completed context switch sample into the wait/wake EMAs.
// waited may be 0 on non-sampled slow-path rounds; woke is non-zero only when
// Sentry fell asleep in FUTEX_WAIT.
//
//go:nosplit
func (a *adaptiveSpin) record(waited, woke uint64) {
	wake := a.wake.Load()
	if woke != 0 {
		wake = ema8(wake, woke)
		a.wake.Store(wake)
	}
	if waited == 0 {
		return
	}
	// Cap ceiling at 8*base (max limit 4*base = 80 us) so wake latency spikes on
	// mobile SoCs cannot expand busy-spinning to millisecond durations.
	ceiling := min(8*a.base, max(a.base, 16*wake))
	wait := ema8(a.wait.Load(), min(waited, 2*ceiling))
	a.wait.Store(wait)
	limit := a.base
	if 2*wait <= ceiling {
		limit = max(a.base, wait)
	}
	if a.limit.Load() != limit {
		a.limit.Store(limit)
	}
}

//go:nosplit
func ema8(current, sample uint64) uint64 {
	if sample >= current {
		return current + (sample-current)>>3
	}
	return current - (current-sample)>>3
}
