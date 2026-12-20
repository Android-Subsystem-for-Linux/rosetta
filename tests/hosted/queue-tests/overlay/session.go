//go:build arm64

package asl

import (
	"context"
	"fmt"
	"math"
	"os"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
)

// ShimQueueProbeRun uses the actual Go asl DispatchQueue and Doorbell primitives.
func ShimQueueProbeRun(path string, rounds int, timeout time.Duration, reuse, event string) error {
	if rounds <= 0 || timeout <= 0 {
		return fmt.Errorf("rounds and timeout must be positive")
	}
	if reuse != "released" && reuse != "state" && reuse != "affine" {
		return fmt.Errorf("reuse must be released, state, or affine")
	}
	f, err := shimQueueNew(reuse, event)
	if err != nil {
		return err
	}
	defer f.close()
	start := atomic.LoadUint32(&f.as.queue.raw.Head)
	err = runRustPeer(
		path,
		f.arguments(),
		[]*os.File{f.file},
		timeout,
		func() {
			f.as.dead.Store(true)
			for i := range hosted.MaxContexts {
				raw := &f.as.slots[i]
				if atomic.SwapUint32(&raw.Doorbell, hosted.DoorbellUnexpectedDeath)&hosted.DoorbellWaitBit != 0 {
					futexWake(&raw.Doorbell, math.MaxInt32)
				}
			}
		},
		func(ctx context.Context) error {
			for round := range rounds {
				if err := f.round(ctx, round, reuse); err != nil {
					return err
				}
			}
			return nil
		},
	)
	if err != nil {
		return err
	}
	end := atomic.LoadUint32(&f.as.queue.raw.Tail)
	head := atomic.LoadUint32(&f.as.queue.raw.Head)
	if head != end {
		return fmt.Errorf("queue head=%d != tail=%d after %d rounds", head, end, rounds)
	}
	if reuse != "affine" && end != start+uint32(rounds) {
		return fmt.Errorf("queue ticket count differs after %d rounds: start=%d end=%d", rounds, start, end)
	}
	if sleeping := atomic.LoadUint32(&f.as.queue.raw.SleepingThreads); sleeping != 0 {
		return fmt.Errorf("sleeping threads leaked: %d", sleeping)
	}
	restarts := 0
	if event == "syscall" {
		restarts = (rounds + 7) / 8
	}
	fmt.Printf("actual Go asl queue/context interoperation: PASS event=%s reuse=%s rounds=%d restart_low32=%d begin=%d end=%d wrapped=%t affine_hits=%d queued_fallbacks=%d\n",
		event, reuse, rounds, restarts, start, end, end < start, f.affineHits, f.queuedFallbacks)
	return nil
}
