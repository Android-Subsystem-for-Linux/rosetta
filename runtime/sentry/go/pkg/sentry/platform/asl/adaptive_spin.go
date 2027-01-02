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

// adaptiveSpin tracks catchable guest wait durations against the slow-path
// futex wake penalty and picks a bounded 2-competitive spin limit in
// [base/4, 2*base] (5-40 us at the default 20 us base).
type adaptiveSpin struct {
	minLimit uint64
	maxLimit uint64
	wait     atomic.Uint64
	wake     atomic.Uint64
	limit    atomic.Uint64
}

func (a *adaptiveSpin) init(baseTicks uint64) {
	minLimit := max(uint64(1), baseTicks/4)
	maxLimit := max(minLimit, 2*baseTicks)
	a.minLimit = minLimit
	a.maxLimit = maxLimit
	a.wait.Store(0)
	a.wake.Store(baseTicks)
	a.limit.Store(max(minLimit, baseTicks))
}

//go:nosplit
func (a *adaptiveSpin) timeout() uint64 {
	return a.limit.Load()
}

// record folds a completed context switch sample into the wait/wake EMAs.
// waited may be 0 on non-sampled rounds; woke is non-zero only when Sentry
// published WaitBit and slept in FUTEX_WAIT.
//
//go:nosplit
func (a *adaptiveSpin) record(waited, woke uint64) {
	wake := a.wake.Load()
	if woke != 0 {
		wake = ema8(wake, min(woke, a.maxLimit))
		a.wake.Store(wake)
	}
	if waited == 0 {
		return
	}
	// 2-competitive ceiling bounded by maxLimit (40 us): never spin longer than
	// 2x the measured slow-path futex wake penalty.
	ceiling := min(a.maxLimit, max(a.minLimit, 2*wake))
	// Only catchable waits (<= ceiling) raise the wait EMA; uncatchable long
	// runs (> ceiling) decay it toward 0 so bimodal workloads (fast syscall
	// bursts + ms compute runs) do not inflate spinning into the empty valley.
	sample := uint64(0)
	if waited <= ceiling {
		sample = waited
	}
	wait := ema8(a.wait.Load(), sample)
	a.wait.Store(wait)
	limit := min(ceiling, max(a.minLimit, 2*wait))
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
