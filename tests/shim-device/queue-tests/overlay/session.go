//go:build arm64

package asl

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"math"
	"os"
	"os/exec"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/asl/wire"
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
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	command := exec.CommandContext(ctx, path, f.arguments()...)
	command.ExtraFiles = []*os.File{f.file}
	command.Stderr = os.Stderr
	input, err := command.StdinPipe()
	if err != nil {
		return err
	}
	defer func() { _ = input.Close() }()
	reader, writer, err := os.Pipe()
	if err != nil {
		return err
	}
	defer func() { _ = reader.Close() }()
	command.Stdout = writer
	if err := command.Start(); err != nil {
		_ = writer.Close()
		return err
	}
	_ = writer.Close()
	exited := make(chan error, 1)
	go func() {
		err := command.Wait()
		f.as.dead.Store(true)
		for i := range wire.MaxContexts {
			raw := &f.as.slots[i]
			if atomic.SwapUint32(&raw.Doorbell, wire.DoorbellUnexpectedDeath)&wire.DoorbellWaitBit != 0 {
				futexWake(&raw.Doorbell, math.MaxInt32)
			}
		}
		exited <- err
	}()
	waited := false
	defer func() {
		if !waited {
			cancel()
			<-exited //nolint:errcheck // cleanup drain after context cancel
		}
	}()
	output := bufio.NewReader(reader)
	line, err := output.ReadString('\n')
	if err != nil || line != "READY\n" {
		return fmt.Errorf("peer readiness: %q %w", line, err)
	}
	start := atomic.LoadUint32(&f.as.queue.raw.Head)
	for round := range rounds {
		if err := f.round(ctx, round, reuse); err != nil {
			return err
		}
	}
	if err := input.Close(); err != nil {
		return err
	}
	if _, err := io.Copy(os.Stdout, output); err != nil {
		return err
	}
	err = <-exited
	waited = true
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if err != nil {
		return fmt.Errorf("rust peer: %w", err)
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
